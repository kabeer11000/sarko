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

---

# S3.2: production-shaped V8 backend, measured (2026-12-13)

Decision taken for this phase: process-per-tab on the V8 path (one content process = one
arena = one V8 world). Spike: `spikes/v8-arena`, release build, prebuilt rusty_v8 158.1.0.
The S3.1 "How to run" and V8A_* switches above are superseded by this section.

## How to run
```
cd spikes/v8-arena
export RUSTY_V8_ARCHIVE=E:/Software/sarko/spikes/v8-arena/target/x86_64-pc-windows-msvc/debug/gn_out/obj/rusty_v8.lib
cargo build --release            # also compiles shim/ with MSVC cl (cc crate) and links with /MAP
E=target/x86_64-pc-windows-msvc/release/v8-arena.exe
$E test                          # cross-process revive, jitless + JIT, asserts values and JIT status
$E run [--jit] [--heap MB] [--gc] [--dir D] [--keep]
$E bench ../../.verify/qjit-js <workload> [--jitless]   # V8A_ARENA=1: inside an arena; V8A_THREADS=1: worker pool
sh bench/run.sh ../../.verify/qjit-js 3                  # both engines, after building bench/qjsbench.c
```
qjsbench build: `gcc -O2 -D_GNU_SOURCE -I../../vendor/quickjs-ng -o target/qjs/qjsbench.exe
bench/qjsbench.c ../../vendor/quickjs-ng/{quickjs,libregexp,libunicode,dtoa}.c -lm -lpsapi`.
`$E test` passes both cases: the child sees the parent's closures, Map, class instance and
counter, and survives a full GC. In the JIT case `hot` is still Maglev-optimised (status
101001) before the child's first call.

## 1. Workarounds replaced by mechanisms
| S3.1 workaround | S3.2 mechanism |
|---|---|
| VirtualAlloc2 hook carves every V8 reservation; cppgc cage pinned by a size test in the hook | **A real `v8::PageAllocator`** (`shim/arena_page_allocator.cc`, about 60 lines of C++ built with MSVC against the rusty_v8 headers; the state and the logic are in `src/pages.rs`). It is installed with `v8::internal::SetPlatformPageAllocatorForTesting` and `cppgc::InitializeProcess(&allocator)` after `InitializePlatform` and before `V8::Initialize`. Heap, code range and the cppgc cage all go through it. The 32 GiB cage goes to a pinned world region at 0x2000_0000_0000; everything else is carved out of the slot. The object is stateless and lives in the exe's .data, so V8's pointer to it stays valid in a revived process. |
| Restore IsolateGroup, embedded-blob statics, wasm engine, JIT registry, fill 7-75 null statics, cage page file | **One function pair, `world::save` / `world::adopt`** (see 2) |
| Default platform: 15 worker threads | `new_single_threaded_default_platform` plus `--single-threaded`: 0 V8 threads, so nothing needs draining. Cost measured in 4. |
| V8 flags must match | Flags are V8 statics, so they are adopted with the world |

Hooks that remain, all in `src/hooks.rs` (its header gives the reason for each):
1. The C heap: malloc, calloc, realloc, free, _msize, _aligned_*, and **_strdup** (new: the UCRT
   allocates the copy with its internal malloc; V8's tracing category names went to the
   system heap without it). V8 has no embedder malloc interface.
2. GetProcAddress for VirtualAlloc2, MapViewOfFile3 and DiscardVirtualMemory. V8's
   **VirtualAddressSpace API** (segmented tables, mainly the JSDispatchTable) bypasses the
   PageAllocator and has no embedder override. It still accounts for **640 MB of the 645 MB**
   (jitless) and 640 of the 1156 MB (JIT) that are carved into the slot.
3. VirtualFree, for the ranges in 2.

Building V8 from source is **not required**, so it was not done. It would not remove 1 or 2
through gn args alone; both need V8 source patches (an allocator shim, a
VirtualAddressSpace override). Estimate if it is ever done: the sources already sit in
`v8-crate` (v8 plus third_party). On top of that: a downloaded Chromium clang (about 1-1.5 GB),
gn and ninja, and a release out dir of about 4-8 GB, so about 10 GB in total and 1-2 h on
these 16 cores. The risk is exFAT on E: (no symlinks). C: does not have room.

## 2. Process-global state: `world::save` / `world::adopt` (src/world.rs)
- The child **never initialises V8**. Before any V8 call it adopts the parent's entire V8
  world: every byte of the exe's writable sections that belongs to V8's objects. Ownership
  comes from the linker map (`/MAP`; objects `libv8-*:*.obj` and temporal_rs/capi). The map
  is matched to the exe by its timestamp. That covers 3 ranges, 341 KB. The pinned cage's
  committed pages (128 KB) are saved too. Everything goes into the arena itself, so it ships
  in the snapshot with no sidecar files.
- Each word is classified in the parent:
  - Pointers into the slot, the pinned region or the exe, and plain values: adopted as they
    are.
  - Pointers into a system DLL: relocated by module name plus offset (11-13 words), so they
    survive a reboot.
  - Pointers into other committed memory: keep the child's value (9-10 words, set by the
    child's own static constructors).
  - "Ambiguous" (6 jitless, 92 JIT): looked like such a pointer but is null in the child.
    These take the parent's value and are listed by symbol. All of them were checked and are
    scalars: the MachineOperatorGlobalCache fields, the 64 KiB allocate_alignment, counters,
    the ICU locale as wchar.
- adopt takes **0.42-0.58 ms**. Covered by `$E test`.
- The audit of the parent arena finds 1 ucrtbase pointer (the CRT locale table, S3.1 item 11)
  and 1 system-heap pointer. 860 words were judged noise.

## 3. Snapshot format v3 (src/arena.rs, used via `#[path]`; the spike copy is deleted)
V8's reservations are decommitted (reserved only), so v3 skips them. 98-99% of the slot's
chunks are not stored: jitless top is 651 MB, of which **7.6 MB** is stored. Median of 2 runs
each. File = snapshot size. revive = mapping only; adopt adds 0.4-0.6 ms everywhere.

| case (V8 used heap) | file | E: exFAT hibernate / revive | C: NTFS hibernate / revive |
|---|---:|---:|---:|
| jitless, small (1.4 MB) | 7.6 MB | 14 ms / 0.59 ms | 8.8 ms / 1.1 ms |
| JIT, small (0.8 MB) | 6.6 MB | 15 ms / 0.56 ms | 10.5 ms / 1.2 ms |
| jitless, 19.7 MB | 71 MB | 63 ms / 2.4 ms | 59 ms / 4.3 ms |
| JIT, 15.6 MB | 32 MB | 33 ms / 1.3 ms | 41 ms / 2.5 ms |
| jitless, 61.7 MB | 145 MB | 117 ms / 4.5 ms | 114 ms / 8.6 ms |
| JIT, 32.3 MB | 77 MB | 74 ms / 2.5 ms | 72 ms / 5.1 ms |
| jitless 50, `--gc` first (29 MB) | 66 MB | 76-96 ms / 3.9-4.3 ms | - |

Compared with S3.1 (0.67/1.16 GB files with holes, 10.7/22 s hibernate, 4-7 ms revive), this
is about 1000x faster to hibernate and 7-10x faster to revive. Two costs grow with size:
revive with the number of stored runs, and the file at about 2.3x V8's used heap. The
excess comes from V8's pooled and semispace pages and from small free blocks in the arena.
The first child probe is the same speed as the parent's (36 ms JIT, about 100 ms jitless),
and a full GC in the child takes 2-90 ms depending on heap size.

## 4. Release benchmark vs QuickJS (same scripts, one process per run, median of 3)
QuickJS = vendored quickjs-ng (gcc -O2, `bench/qjsbench.c`). V8 = single-threaded platform,
the production config. Octane is a score (higher is better); the others are ms (lower is
better). The speedup is shown so that bigger is better.

| workload | QuickJS | V8 JIT | V8 jitless | JIT vs QJS | jitless vs QJS | peak WS MB QJS / JIT / jitless |
|---|---:|---:|---:|---:|---:|---:|
| richards | 400 | 35189 | 783 | 88x | 2.0x | 5 / 22 / 14 |
| deltablue | 466 | 76499 | 959 | 164x | 2.1x | 6 / 53 / 18 |
| raytrace | 917 | 82213 | 2430 | 90x | 2.6x | 6 / 38 / 18 |
| splay | 2111 | 16877 (2911-17460) | 2806 | 8.0x | 1.3x | 188 / 590 / 321 |
| navier-stokes | 1280 | 42400 | 1080 | 33x | 0.8x | 8 / 27 / 21 |
| crypto | 625 | 36264 | 682 | 58x | 1.1x | 6 / 27 / 16 |
| React 18 + server load (ms) | 5.6 | 3.6 | 3.8 | 1.6x | 1.5x | 6 / 13 / 13 |
| renderToString 1000 rows, 1st (ms) | 43.3 | 15.9 | 19.0 | 2.7x | 2.3x | 9 / 23 / 18 |
| renderToString x30 warm (ms) | 1268 | 61 | 456 | 21x | 2.8x | 11 / 44 / 42 |
| three.min.js compile only (ms) | 75 | 16 | 16 | 4.7x | 4.6x | 14 / 17 / 17 |
| three.min.js parse + run (ms) | 65.5 | 25.3 | 22.5 | 2.6x | 2.9x | 13 / 19 / 17 |

- Memory: V8's baseline is about 13-17 MB of working set, against 5-6 MB for QuickJS. On
  steady workloads the V8 JIT uses 2-8x the peak working set of QuickJS.
- Arena cost (`V8A_ARENA=1`: hooks, page allocator, every malloc in the arena): within noise
  on richards, splay, React and three.js (0-3%), and +1-3 MB of working set.
- Single-threaded cost (`V8A_THREADS=1` for comparison): splay 18.6k against 24.0k (-22%),
  React warm 62-75 ms against 47-50 ms (-25%), deltablue unchanged. Single-threaded splay
  also peaks at 595 MB against 245 MB, because there is no concurrent marking. A drainable
  worker pool (rusty_v8 `PlatformImpl` with workers that allocate in the tab's arena and are
  parked before hibernate) is the upgrade path.
- Splay is GC-bound and noisy with the single-threaded GC: 1.4-8.3x across runs.

## 5. Integration sketch: V8 behind the same native-op interface
Today `src/js.rs` holds the QuickJS bindings. `src/prelude.js` builds the whole DOM in JS
over one dispatcher, `__n(op, ...args)`. The host side is `js::set_host(NativeFn, LogFn)`,
with `NativeFn = fn(host_ptr, op, &[Arg]) -> Ret`, and page.rs implements it. Nothing in
prelude.js is engine-specific, which is what makes the swap cheap.
- **Shape.** Split js.rs into `js/mod.rs` and two backends, `js/quickjs.rs` and `js/v8.rs`.
  mod.rs keeps Arg, Ret, NativeFn, LogFn, ModuleHost and the host registry. The backend is
  chosen with a cargo feature (`engine-v8`), because one process runs exactly one engine.
  Both backends export the same functions: new_context, eval, call, revived, heap_size,
  load_module, finish_import. `Context` is a pointer to an arena-resident
  `V8Tab { isolate: OwnedIsolate, context: Global<Context>, host: *mut c_void, pending imports }`.
- **The `__n` binding.** A `v8::FunctionTemplate` whose callback converts arguments:
  - Number becomes Arg::Num; String becomes Arg::Str (UTF-8); Boolean becomes Num.
  - Anything else becomes Arg::None.
  - It calls the same `NativeFn` with the host pointer, taken from the context's embedder
    data.
  - Return mapping: Undef/Null/Bool/Num/Str map directly; List becomes a JS array of numbers;
    Throw becomes `isolate.throw_exception(Error)`.
  The callback address is exe code, so it is valid after a revive. No external-reference
  table is needed because nothing goes through SnapshotCreator.
- **Tasks and microtasks.** After each host task, run `perform_microtask_checkpoint`; this
  takes the place of QuickJS's pending-job loop. Timers stay in prelude.js and page.rs.
- **ES modules.** Use `v8::Module::instantiate` with a resolve callback that calls
  ModuleHost.resolve and ModuleHost.source. `import()` goes through
  `set_host_import_module_dynamically_callback`, which returns a PromiseResolver stored in
  V8Tab; `finish_import` resolves it.
- **Content-process lifecycle.**
  - Boot: `hooks::install`, `Arena::create`, `pages::bind`. Inside `enter`: the
    single-threaded platform, then `pages::install`, then `V8::initialize`, then
    `new_context`.
  - Hibernate: between tasks, `isolate.exit()`; optionally `low_memory_notification`;
    `world::save`; `Arena::hibernate`.
  - Revive in a fresh process: `hooks::install`, revive, `pages::bind`, `world::adopt`,
    `isolate.enter()`.
  - Rule: no `v8::Local` and no V8 frame may live across a task boundary, the same rule the
    arena already enforces for QuickJS.
- **Later (S3.3).** Replace the `__n` switch with per-interface FunctionTemplates and
  accessors (WebIDL-style). A single megamorphic `__n` call site leaves most of V8's inline
  caching unused.

## Remaining issues
1. The VirtualAddressSpace and malloc hooks (above).
2. The arena commits each carved reservation before V8 decommits it. That is a transient
   1.2 GB commit charge at isolate creation. The arena needs a reserve-only carve, for
   example `Arena::reserve(len, align)`, which is not in src/arena.rs today.
3. The snapshot is about 2.3x V8's used heap. Options: release V8's pooled pages before
   hibernate, and skip small free blocks in the arena.
4. JIT unwind info is not registered again in the child (S3.1 item 10, unchanged).
5. The world range list is read from the `.map` file at runtime. Production should embed it
   at link time with a post-link step.
6. The single-threaded platform costs 20-25% on GC-heavy and React workloads (see 4).
7. Not evaluated: wasm, workers, SharedArrayBuffer, and heaps over about 60 MB.

## Go/no-go
**GO for building the content-process V8 backend (process-per-tab).** What decides it:
- Cross-process revive with live JIT code is tested and repeatable.
- Process state is handled by one mechanism (adopt) instead of about 10 fixes.
- Snapshots are about 7 MB at idle; hibernate takes about 15 ms and revive about 1 ms.
- Measured speedups over QuickJS: 33-164x on Octane compute, 21x on warm React SSR, and
  2.6-4.7x on parse-bound bundle loads.

That clears the stage exit (>= 10x) on compute and warm framework code, but not on
first-load parsing. Keep QuickJS for low-memory and many-tabs-per-process modes; V8 costs
about 10-15 MB more working set per tab.
