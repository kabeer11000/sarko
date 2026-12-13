# quickjs-jit (longbridge) evaluation for Stage 3

Date: 2026-12-13. Spike: `spikes/qjit` (standalone cargo workspace, x86_64-pc-windows-gnu, gcc 15).
Source examined: github.com/longbridge/quickjs-jit main (pushed 2026-12-11), unpacked in
`.verify/qjit-src`. The build uses the crates.io release 0.14.2.

## Verdict
**Do not adopt now.** Its design suits hibernation well: the JS heap holds only integer ids,
and flushing all JIT state is one existing call. That was shown working on Windows x64 (below).
The problem is speed. On browser-like code it is no faster than the interpreter, and often
slower: Octane 0.56x-1.01x, React SSR 0.88x. It wins only on scalar, numeric and
monomorphic-property kernels (2x-40x). That is far below the Stage 3 exit criterion (>= 10x
QuickJS). It does nothing for YouTube-class pages. Keep V8 (tasks/v8-arena.md) as the S3 path
for speed. quickjs-jit could be re-checked in ~6 months with `spikes/qjit` (one command) if its
object, call and closure tiers mature.

## What it is
- A fork of **rquickjs** (Rust bindings) with a tiered JIT written in Rust. Crates:
  `quickjs-jit` (lib name rquickjs), `quickjs-jit-sys`, `quickjs-jit-core`,
  `quickjs-jit-runtime` (the JIT, ~60k lines of Rust). License **MIT** (Cranelift is
  Apache-2.0 with LLVM exception).
- Engine: **quickjs-ng `0fdea21` (0.16.2 + 26 commits)**, not Bellard's QuickJS, plus **35
  patches (~9.4k lines)** in `sys/patches`. These add a versioned C "JIT ABI" (backend vtable,
  hot/feedback probes, entry handles, helper table, shape tokens, inline-frame recovery).
  Fingerprints of internal struct layouts and the opcode table are checked at build time and
  attach time: `jit/build.rs` asserts exactly 252 opcodes and a fixed fingerprint.
- How it compiles: the interpreter counts calls (threshold 32) and loop back-edges (56) and
  sends a bytecode *snapshot* (malloc'd copy) to a background worker thread (1 by default).
  The worker compiles with **Cranelift 0.116**. Tier 1 is a baseline translation of bytecode
  that calls C helpers for slow paths. Tier 2 is optimized: type feedback, shape guards,
  polymorphic ICs, inlining, LICM and CSE, with deopt back to the interpreter at bytecode
  boundaries. OSR is supported. A profitability check measures the interpreter and can refuse
  to run native code or blacklist a function.
- Platforms: Linux, macOS and Windows on x86_64 and aarch64. Windows x64 is in CI (msvc and
  gnu). **It built and ran here first try** on windows-gnu: bundled bindings, no bindgen
  needed. Release exe 11.7 MB, vs ~1.7 MB for plain QuickJS. Cranelift is most of that.
- Maturity: the repo was created 2026-08-29 and has had 7 crates.io versions since September.
  27 stars, 7 forks, 7 open issues. It is mostly agent-driven (AGENTS.md, docs/superpowers
  plans) and labeled "Experimental JIT". Its main consumer is Longbridge's gpui-shell.

## Their published numbers (README, Linux x86_64, 2026-09-30)
Compared with the same-version QuickJS: 23 of 35 scenarios are faster, 5 slower and 7 tied.
- Large wins are all scalar or monomorphic kernels: scalar-control-flow 49x, bitops 43x,
  fibonacci-iterative 46x, property-heavy 38x, typed-array traversal 27-37x.
- Roughly 1x or worse on the kinds of code browsers run: collections 0.98x, for-of 1.00x,
  strings-json 0.96x, closures 1.00x, strings-regexp 1.02x, json-codec 0.96x, map-set 0.99x,
  promises 0.98x, methods-dynamic 1.02x, exceptions 0.98x, objects-polymorphic 1.3x.
- Compared with Bun: all 35 are slower, at 0.012x-0.73x of Bun's speed. On the
  object-oriented and dynamic rows it runs at 1-4% of Bun's speed.

## Our measurements (Windows 11, this machine, other agents running; ~10-30% noise)
Baseline "interp" is the same quickjs-jit build with no JIT attached (quickjs-ng 0.16 plus
patches). Sarko's vendored quickjs-ng 0.18 (`spikes/qjit/c/ngbench.c`, gcc -O2) is also shown.

Octane subset (score, higher is better):

| benchmark | ng 0.18 (sarko vendor) | 0.16 interp | quickjs-jit | jit/interp |
| --- | ---: | ---: | ---: | ---: |
| richards | 343 | 313-357 | 293-360 | 0.94-1.01x |
| deltablue | 377 | 427-436 | 235-244 | **0.55x** |
| raytrace | 715 | 882-909 | 726-730 | **0.80x** |
| navier-stokes | 1039 | 840-855 | 814-829 | 0.97x |
| crypto | 477 | 417-418 | 407-410 | 0.98x |
| splay | 1558 | 2064 | 2025 | 0.98x |

Repo microbenchmarks (ms per 10 x workload(2000); two runs):

| workload | interp | jit | speedup |
| --- | ---: | ---: | ---: |
| scalar-loop | 0.79 | 0.04-0.40 | 2x-18x (tier-up timing varies) |
| property-heavy | 2.9-4.7 | 0.07-0.14 | 34-40x |
| objects-polymorphic | 13.5-24.4 | 10.6-15.9 | 1.3-1.5x |
| calls-closures | 6.7 | 6.7-10.6 | 0.6-1.0x |
| methods-dynamic | 33.9-46.0 | 33.2-45.3 | 1.0x |
| strings-json | 5.4-5.7 | 5.6-6.4 | 0.9-1.0x |

Realistic bundles (ms, median of 5 fresh runtimes):

| phase | interp | jit |
| --- | ---: | ---: |
| three.min.js 670 KB, compile only | 70.3 | 69.7 |
| three.min.js parse + top-level run | 62.7 | 64.8 |
| react 18 + react-dom-server 46 KB, parse + run | 4.9 | 5.6 |
| React renderToString 1000-row table, first call | 42.0 | 55.5 |
| React renderToString x30, warm | 1248 | 1417 (**0.88x**) |

JIT metrics after the warm React run: 5 functions installed, 34 blacklisted, 39 compile
failures (29 Tier 1 policy rejections, 9 unsupported opcodes), 15 of 19 profitability checks
rejected, 0 Tier 2 entries, and 89 ms of compile time on the worker. Real framework code mostly
fails to qualify, and what does qualify pays per-call entry overhead. Parsing is unaffected by
design; for large bundles it is the dominant cost.

## Hibernation fit: option (b) works, option (a) is unnecessary
Where code lives: `jit/src/platform/windows.rs`. Each compiled unit gets its own mapping:
`VirtualAlloc(MEM_RESERVE, PAGE_EXECUTE_READ|PAGE_TARGETS_INVALID)`, then commit RW, write,
`VirtualProtect(PAGE_EXECUTE_READ)`, `FlushInstructionCache`, and CFG registration with
`SetProcessValidCallTargets`. All metadata, feedback, IC state and the code cache live in the
Rust backend on the process heap, never in the QuickJS heap.

What the QuickJS heap (arena) holds:
- `JSFunctionBytecode`: `jit_function_id`, `jit_generation` and feedback flags. These are
  plain integers that survive a revive unchanged.
- `JSRuntime`: `jit_backend_vtable` (exe image), `jit_backend_opaque` (Rust heap),
  `jit_cached_entry` (one code pointer plus pin), `jit_fast_state` (Rust heap) and
  `jit_runtime_id`. `jit_active_frame` is set only while native code runs.
- JSContext: retained shapes. These are ordinary GC-traced heap objects.
- No return addresses into JIT code exist at idle. Native frames are ordinary C calls from
  `JS_CallInternal`, and deopt resumes in the interpreter. JIT code does embed heap addresses
  (shape guards) and backend pins. That rules out keeping code across a revive unless the
  whole Rust backend also lived in the arena, so option (a) is out without a rewrite. It is
  also not needed.

**Flush entry point already exists:** `JS_SetJitBackend(rt, NULL, NULL)`. The rquickjs wrapper
calls it when the `Jit` guard is dropped. It requires `jit_backend_active_depth == 0`, i.e. an
idle event loop, which is when sarko hibernates. It joins the compile worker, frees all code
pages, releases the cached entry and the shapes, and nulls opaque, fast-state and vtable.

Prototype (`qjit-spike flush`): a tracking allocator records every live JS-heap block, and a
VirtualQuery scan finds private executable regions.
```
1 JIT attached     : result=654599792  native_entries=1041394 installed=31 code=391 KB
  heap scan with JIT live: exec_regions=27, heap words -> JIT code = 1   (rt->jit_cached_entry)
  detach (flush) took 1.89 ms
  heap scan after detach:  exec_regions=0,  heap words -> JIT code = 0
2 detached (interp): result=654599792  native_entries=0
  re-attach took 0.13 ms
3 re-attached JIT  : result=654599792  native_entries=1040830
OK: same results across JIT -> flush -> interpreter -> re-JIT
```
(The workload is richards and deltablue, both self-checking, plus a hot integer kernel. The
scan's "outside" counts are noise from stale freed slab slots and 32-bit values. They are not
part of the result.)

Patch list if it were ever adopted:
1. Hibernate: call `JS_SetJitBackend(rt, NULL, NULL)` before snapshot (~2 ms).
   Revive: attach a fresh backend (0.13 ms). Code starts cold and re-tiers after 32 calls or
   56 loop iterations.
2. On revive, reassign `rt->jit_runtime_id`. It comes from a process-global counter, and the
   backend keys its code-allocator owner registry by it, so a revived runtime can collide with
   a tab created fresh in the new process. The shim can do this because it includes quickjs.c.
3. `Jit::attach` takes an `rquickjs::Runtime`. Sarko drives raw `JSRuntime*` through
   `csrc/shim.c`, so a small fork is needed to attach the backend to a raw runtime. The vtable
   and helper ABI are already C.
4. Engine version: the fork pins quickjs-ng 0.16 with 35 patches and opcode fingerprints.
   Sarko vendors 0.18.0. Either move to the fork's patched 0.16 or rebase 9.4k lines of
   patches and re-audit all 252+ opcodes. That is the biggest cost.
5. Each tab gets a compile worker thread. The flush joins it, so nothing runs during snapshot.

## Compared with V8 (tasks/v8-arena.md)
- quickjs-jit: drops straight into the existing arena model. Revive stays ~0.1 ms plus a
  0.13 ms re-attach, there is no process-global state, and many tabs per process work. But it
  gives about 1x on real code, so it misses the purpose of Stage 3.
- V8: the only candidate with a credible path to the 10x target. Its tiers are mature on OO,
  dynamic and framework code. The V8 spike itself measured only a ~3x hot probe, in a debug
  build, so a release benchmark is still owed. It also survives a cross-process revive even with live JIT code. But today that only works as
  process-per-tab, with ~10 adopted globals, a pinned cage and 4-7 ms revive. A from-source
  build may be needed to share processes.
- Recommendation: continue S3.2 on V8 (process-per-tab). Do not spend integration effort on
  quickjs-jit. The cheap way to track it is to bump the version in `spikes/qjit/Cargo.toml`
  and rerun `qjit-spike bench`.

## Reproduce
```
cd spikes/qjit && cargo build --release
target/release/qjit-spike.exe bench   ../../.verify/qjit-js   # or octane | micro | bundles
target/release/qjit-spike.exe flush   ../../.verify/qjit-js
gcc -O2 -D_GNU_SOURCE -I../../vendor/quickjs-ng -o target/ngbench.exe c/ngbench.c \
  ../../vendor/quickjs-ng/{quickjs,libregexp,libunicode,dtoa}.c -lm
target/ngbench.exe ../../.verify/qjit-js richards deltablue raytrace navier-stokes crypto splay
```
`.verify/qjit-js` holds the downloaded Octane files (chromium/octane master), react@18.3.1 UMD
builds and three@0.160.0. `spikes/qjit/js` holds six of the repo's own microbenchmark
scripts. `spikes/qjit/target` is 381 MB and can be deleted.
