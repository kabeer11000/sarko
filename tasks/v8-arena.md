# S3.1 findings: V8 in a sarko arena, revived in another process

Spike: `spikes/v8-arena` (own cargo workspace, `v8` crate 158.1.0 = rusty_v8, prebuilt
`rusty_v8.lib`, x86_64-pc-windows-msvc). Date: 2026-12-13.

## Result in one line
**It works, with conditions.** A V8 isolate built in an arena keeps working in a fresh child
process: closures, a Map, a class instance and a counter all carry over. This holds jitless and
with the JIT. In the JIT case the parent's Maglev code is still live in the child before the
first call. Scavenges and a full GC (`LowMemoryNotification`) pass in the child. Out of the
box it crashes. It only works after "adopting" about 10 pieces of V8 process-global state from
the parent and pinning the 32 GiB Oilpan cage at a fixed address. Both of those assume **one V8
world per process (process-per-tab)**.

## How to run
```
cd spikes/v8-arena            # rust-toolchain.toml selects 1.99.1-x86_64-pc-windows-msvc
cargo build
target/x86_64-pc-windows-msvc/debug/v8-arena.exe base                   # fixed exe base check
target/x86_64-pc-windows-msvc/debug/v8-arena.exe threads                # platform threads
target/x86_64-pc-windows-msvc/debug/v8-arena.exe run [--jit] [--same] [--all-fixes]
target/x86_64-pc-windows-msvc/debug/v8-arena.exe snapshot 20|50          # fallback timing
```
Without `--all-fixes` the child crashes. That is the baseline. The fixes can also be switched on
one at a time with env vars: V8A_PIN_CAGE, V8A_RESTORE_GROUP, V8A_RESTORE_BLOB, V8A_RESTORE_WASM,
V8A_RESTORE_JIT, V8A_FILL_NULL_STATICS. A further switch, V8A_INIT_OUTSIDE, runs the
process-wide V8 init on the system heap instead of in the arena.

### Infrastructure notes
- The toolchain is msvc: `rustup toolchain install 1.99.1-x86_64-pc-windows-msvc`. Only the
  target is not enough, because the v8 build script must run on an msvc host. rustup's
  self-update failed, so `rustup set auto-self-update disable` was run, which changes a global
  rustup setting.
- E: is **exFAT**. It has no symlinks, junctions or sparse files. The v8 build script symlinks
  its source into `target/` when the two sit on different drives, which fails. Workaround: the
  crate is copied to `spikes/v8-arena/v8-crate` (210 MB) and used via `[patch.crates-io]`.
  `target/` is 1.3 GB. Debug info is off for dependencies, and dependencies build at opt-level 2.
- Non-ASLR link works with `/DYNAMICBASE:NO /HIGHENTROPYVA:NO /STACK:32M` (see
  `.cargo/config.toml`). `main` was at 0x140028f10 in two runs. Even the main-thread stack
  sits at the same address in parent and child (0x23ffxxx).

## How V8 memory was routed into the arena (no V8 patch)
- **C heap**: the exe's own import table is patched for malloc, calloc, realloc, free, _msize,
  _aligned_malloc and _aligned_free (UCRT). V8 and the custom libc++ `operator new` go through
  these. A thread inside `Arena::enter` allocates in the arena; frees are routed by address.
  Result: 4-5k C allocations in the arena and **0 outside** while V8 was created inside the arena.
- **Pages**: V8 fetches `VirtualAlloc2` with GetProcAddress (platform-win32.cc). Patching the
  exe's GetProcAddress import hands V8 a hook. Every reservation is carved out of the slot at
  256 KB alignment. A table of the carved ranges lives in the arena so the child can free them.
  The VirtualFree hook handles release and decommit. In a revived copy-on-write view, commit
  becomes a protect and decommit becomes zero-fill plus no-access. DiscardVirtualMemory is a
  no-op inside slots.
- **Snapshot format** (spike copy of `src/arena.rs`, lightly modified): hibernate walks the
  regions, writes the readable ones and leaves holes for decommitted ones, and records non-RW
  page protections in a `.prot` sidecar. Revive maps the file `PAGE_EXECUTE_WRITECOPY`
  (needed for JIT code) and puts the protections back. The audit gained an `exe-data` class for
  pointers into the exe's writable sections. Those are C++ statics: process state that the
  old audit silently accepted.
- Control experiment `run --same` revives in the same process. It passes, including a full GC.
  So the snapshot and view mechanics are sound. Every child failure below is process-global
  state.

## Numbers (debug main crate, dependencies at opt 2; small heap: 1.4 MB used)
| | jitless | JIT |
|---|---|---|
| parent: isolate, context and script setup | 108 ms | 818 ms (includes 20 warm-up calls) |
| probe (`hot(2e6)` plus state reads) | 85-115 ms | 36-38 ms |
| V8 reservations carved into the slot | 645 MB (22 ranges) | 1156 MB (19 ranges) |
| committed data actually in the snapshot | 11 MB | 9.7 MB |
| hibernate (exFAT writes the holes as zeros) | 10.7 s | 22 s |
| revive (map 0.67 / 1.16 GB view, reapply 36 protection runs) | 4.0-4.7 ms | 6.7-7.0 ms |
| first child probe | 103 ms, correct values | 36 ms, still Maglev-optimised |

Large reservations, all reserved-only: 512 MB, the JSDispatchTable (512 MB in jitless mode, a
second 512 MB range in JIT mode), and a 128 MB table. QuickJS revive by comparison: about
0.1 ms. The 4-7 ms here is the size of the mapped view plus the protection fix-ups. It should
fall to sub-millisecond once the format stops storing the holes.

**Threads** (`threads` mode): the default platform goes from 4 to **19** OS threads
(15 V8 workers). `--single-threaded` plus `new_single_threaded_default_platform` gives
**0 extra threads**, measured after isolate creation, a GC and JIT. Cost: no concurrent or
parallel GC and no background compilation, so all of that work moves to the main thread.

**Fallback: V8 startup snapshot** of a context (`SnapshotCreator`), objects, strings, arrays,
closures and a Map:
| heap used | serialize | blob | deserialize (new isolate + context) |
|---|---|---|---|
| 32 MB | 1191 ms | 17 MB | 74-77 ms |
| 78 MB | 3200 ms | 41 MB | 244-252 ms |

`create_blob` consumes the isolate. The isolate must also have been created as a
SnapshotCreator from the start, and external references must be registered. That makes it a
hibernate-and-destroy path, not a checkpoint of a running tab.

## Blockers, in the order they appeared, with severity
1. **Oilpan caged heap: one 16 GiB cage per process** (reserved as 32 GiB for alignment),
   created in `V8::Initialize`. Every isolate gets a default CppHeap inside it, and live
   objects such as the isolate's MicrotaskQueue live there. It cannot fit in a slot.
   *Spike fix:* reserve the cage at a fixed address (0x2000_0000_0000), save its committed
   pages (128 KB) next to the arena, and copy them back in the child.
   **HIGH for many tabs per process** (one cage shared by all isolates).
   **LOW for process-per-tab.** Real fix for shared processes: build V8 from source with
   `cppgc_enable_caged_heap=false` so CppHeap pages go through the page allocator.
2. **The process-wide IsolateGroup**: `default_isolate_group_`, which owns the shared read-only
   heap, the read-only artifacts, the code-range bookkeeping and the isolate set. The child's
   `V8::Initialize` builds its own group. The parent's isolate then calls through the child's
   group and hits null at group+0x3208 inside `Execution::Call`.
   *Fix:* point the static at the parent's group, which lives in the arena because V8 was
   initialised inside it. **HIGH for many tabs per process**: groups are shared unless V8 is
   built multi-cage from source. **LOW for process-per-tab.**
3. **Embedded-blob statics** in an anonymous namespace of isolate.cc. `Isolate::Init` sets them;
   a revived isolate never runs Init, so stack iteration in the GC crashes. *Fix:* decode their
   addresses from the public getter instructions and write the parent's values back. They are
   identical because the exe is the same. **LOW.** Initialising them is a one-line V8 patch.
4. **WasmEngine / `global_wasm_state`**: a process singleton holding a per-isolate info map.
   Full GC epilogues crash on it. *Fix:* adopt the parent's object. **MEDIUM**: this is
   process-wide again, and wasm-heavy sites would also need the WasmCodeManager and the
   process-wide WasmCodePointerTable.
5. **ThreadIsolation JIT page registry** (`trusted_data_`: allocator, mutex, JitPageMap).
   The sweeper `CHECK`s every code page against it ("Check failed: jit_page.has_value()").
   *Fix:* adopt the parent's two words. **MEDIUM** (process-wide, JIT only).
6. **Lazily created process state**: 7 statics in jitless mode, 75 in JIT mode, that point into
   the arena in the parent but are still null in the child. Examples found by tracing code
   references: ICU default locale and data directory, cppgc HeapRegistry, ETW isolate list,
   process-wide WasmCodePointerTable, zone/IC stats. *Fix:* adopt them only where the child's
   value is still null. Adopting all 685 statics wholesale broke Rust std state.
   **MEDIUM**: works, but it is a heuristic. The real version is "one V8 world per process,
   saved and adopted whole".
7. **Placeholder-based virtual address subspaces** (JSDispatchTable and other segmented tables
   use VirtualAlloc2 placeholders, which cannot be carved from an ordinary reservation).
   *Fix:* hide `MapViewOfFile3` so `CanAllocateSubspaces()` is false and V8 falls back to an
   emulated subspace. **LOW.**
8. **Address space per isolate**: 0.65 GB jitless, 1.16 GB JIT, which does not fit 1 GiB slots.
   The spike uses 4 GiB slots. The snapshot must not store reservation holes: use sparse files
   (NTFS) or one view per data run. **LOW to MEDIUM**: engineering, not a dead end.
9. **Snapshot needs the same V8 flags.** The arena holds 728-796 pointers into the exe's .data
   (the flag table and static descriptor tables). These are stable addresses, but their
   contents must match, so the flags belong in the snapshot header. **LOW.**
10. **JIT unwind info** (`RtlAddGrowableFunctionTable` for the code range) is not registered
    again in the child. Windows unwinding through JIT frames (crash reports, SEH) would fail.
    Not exercised. **LOW to MEDIUM**: register it again on revive.
11. **One pointer into ucrtbase data** (a CRT locale table) is fine within one boot and dangles
    after a reboot. **LOW.**
12. **Prebuilt rusty_v8 forces the hooks.** IAT and GetProcAddress patching works but is
    fragile. Production would use a patched V8 or rusty_v8 with a real PageAllocator override
    and an allocator shim. **MEDIUM** effort, and V8 is a large, fast-moving dependency to patch.

Not evaluated: SpiderMonkey, wasm, workers or SharedArrayBuffer, many isolates per process,
and heaps larger than a few MB in the arena path.

## Recommendation
- **Keep QuickJS as the shipping engine for now.** Its 0.1 ms revive with no global state is
  much better than anything else measured here.
- **The V8-in-arena direction is viable, but only as process-per-tab.** Each tab process holds
  exactly one V8 world: the platform, flags, IsolateGroup, read-only heap, cppgc cage, JIT
  registry and wasm engine all live in that process's arena or at pinned addresses, and are
  saved and adopted as a whole. This spike proves the core claim: JIT code, the heap and GC
  all survive a cross-process revive. Many V8 isolates sharing one process with independent
  arenas is not realistic without building V8 from source with large patches (multi-cage,
  no caged cppgc, per-isolate JIT registry and wasm engine). There is not enough disk space
  for that build today: about 8 GB free on E:.
- **V8 SnapshotCreator** is not a substitute for mmap revive. Serialize takes about 1.2-3.2 s
  and deserialize about 75-250 ms for a 32-78 MB heap, and it destroys the isolate. It is a
  reasonable cross-version upgrade path for old snapshots.
- **Proposed S3.2**, if process-per-tab is acceptable: (a) a hole-free snapshot format plus
  4 GiB slots; (b) replace the IAT hooks with a rusty_v8 fork providing a PageAllocator
  override and malloc routing; (c) adopt the V8 world wholesale (save the address list of
  V8-owned statics at build time) instead of the per-static heuristics; (d) a real benchmark
  against QuickJS with release builds. SpiderMonkey only if process-per-tab is ruled out.
