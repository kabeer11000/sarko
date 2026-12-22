# Stream: caches (compiled scripts across visits, process-wide text caches, smaller data, timer coalescing)

Owner-approved items, in order: (1) compiled page scripts across visits, (2) process-wide
glyph / fallback / shaping caches outside arenas, (3) smaller hot structs and interning,
(4) timer and input coalescing. Branch `caches`, worktree C:/sarko-wt/caches, builds on the
Linux VM (cargo xwin, lld-link).

## 1. Compiled page scripts across visits (js_sm/stencil.rs)

### What was there
`stencil.rs` (boot-fast stream) kept XDR-encoded stencils of boot scripts (>= 4 KB) and
classic page scripts (>= 16 KB) in a per-process 64 MB map, cleared all at once when full.
Modules were always parsed (`CompileModule1`). A new process (browser restart, content
process) parsed everything again.

### What changed
- **Modules** go through the cache: `JS::CompileModuleScriptToStencil` on a FrontendContext
  (bound by mangled name: it returns `already_AddRefed` by value, i.e. through a hidden first
  pointer on both MSVC and Itanium; mozjs only has a C glue for the global variant), then
  `InstantiateModuleStencil`. Parse errors fall back to `CompileModule1`, which reports them.
  `import.meta` is still created right after compiling (mod.rs `module`).
- **Disk layer**: external page scripts and modules are written to `<data>/js/` by a writer
  thread (system heap, never enters an arena). File = header + XDR, the same bytes as the
  memory entry. Header (48 bytes): magic, exe build id (`arena::build_id`, now pub), key
  (SipHash of kind + name + source, CRC32 of the source, source length), CRC32 and length of
  the XDR. The file name carries build id + SipHash + CRC32, so another build's files are never
  opened (they age out). A read is accepted only if the header matches exactly (same build,
  same key, whole and undamaged XDR); SpiderMonkey's own XDR build id check stays behind it.
  Writes are temp file + rename: other processes only ever see whole files.
- **LRU**: memory 64 MB (least recently used entry evicted, was clear-all); disk 256 MB per
  profile, by file mtime (a disk hit touches the file; when the writer's tally passes the cap
  it rescans the folder, which counts other processes' files too, and deletes the oldest down
  to 3/4).
- Not persisted: inline scripts (name ends with `)`: they often carry per-load data such as
  `ytInitialData`, so they would only churn the disk) and boot scripts (one parse per process,
  and they change with every boot-JS edit). Both stay in the memory layer as before.
- **No disk on the page thread for a miss**: the folder is listed once when the cache starts
  (an in-memory index of this build's keys); only a real hit reads a file. The first version
  probed the folder per miss, and on the busy exFAT HDD that probe waited behind the writer:
  github's cold JS took 5-10 s in 2 of 3 runs (0.9 s without the disk layer).
- **Writes after the load, at low priority**: the writer batches jobs until 2 s pass without
  new ones, then writes in Windows background mode (low CPU, I/O and memory priority). Writing
  at once made youtube's cold and reload JS ~10% slower.
- A/B without a rebuild: `SARKO_STENCIL_DISK=0` (memory only), `SARKO_BOOT_CACHE=nost` (no
  script cache at all).

### Cache card (perf-rules)
| cache | key | invalidation | bound | lives |
|---|---|---|---|---|
| memory stencils | kind + name + source (SipHash, CRC32, length) | content-addressed: a changed source is a new key | 64 MB, LRU | process, system heap; arenas get decoded copies |
| disk stencils | same + exe build id | new build = new file names; damaged / foreign files rejected by header + CRC | 256 MB per profile, LRU by mtime | `<data>/js/`; rebuildable (a miss parses) |

Hibernation: decoding copies (borrowBuffer off) stencil, ScriptSource (with source text, so
lazy functions compile after a revive) and scripts into the tab's arena; nothing in an arena
points at either layer.

### Overlaps
- perf-js also works in js_sm: this stream touched only `stencil.rs` and `mod.rs::module`
  (module compile now calls `stencil::module`), the `mod stencil` visibility (pub(crate), for
  the selftest's stats) and one comment in `mod.rs::eval`.
- `src/arena.rs`: `build_id` made `pub` (no behaviour change).
- Shared files, small edits: `bin/browser.rs` (`--stencil` dispatch), `lib.rs`
  (`stencil_selftest`), `bin/bench.rs` (`--proxy-server=`), `bench_parts/cmp.rs` (`load`
  profile phase).

### Proof
- `browser --selftest --stencil` (src/stencil_selftest.rs): process 1 loads a page with a
  37 KB classic script and a 45 KB module (compiled, written); process 2 loads it again (both
  decoded from disk, nothing compiled) and hibernates; process 3 revives that session and calls
  a function compiled lazily from the decoded source for the first time; then the script
  changes under the same URL and process 4 must run the new code (compiled; the unchanged
  module still from disk).
- Unit tests in stencil.rs: header rejects other source / kind / name / build, truncation and
  damage; eviction keeps the newest files.

### Numbers (release, VM cross build of b0b25d51; this PC, data dir on E: = exFAT HDD)

**JS time per load** (loading.rs `js_ms`: script compile + run on the page thread, so a
direct measure of what the cache saves), bench `--child-reload` through the gate site archives
(`node scripts/perf/repeat-load.mjs --bench <bench.exe>`), one binary, disk layer on vs
`SARKO_STENCIL_DISK=0`, alternating, medians of 5. `newproc` = a new process on the same
profile (browser restart, content process): the disk layer's case. cold / reload / revisit
are one process (reload and revisit hit the memory layer on both sides).

Quiet machine, writes not yet deferred (run of b6352cf1):
| site | side | cold | reload | revisit | new process |
|---|---|---|---|---|---|
| github | disk | 918 | 435 | 513 | **552** |
| github | memory only | 842 | 436 | 400 | 876 |
| youtube | disk | 1752 | 1277 | 1177 | **1218** |
| youtube | memory only | 1612 | 964 | 1181 | 1597 |

Final build (deferred background writes), machine at ~50% CPU from other work:
| site | side | cold | reload | revisit | new process |
|---|---|---|---|---|---|
| github | disk | 1204 | 635 | 674 | **880** |
| github | memory only | 1279 | 701 | 633 | 1232 |
| youtube | disk | 2427 | 1428 | 1368 | **1880** |
| youtube | memory only | 2262 | 1391 | 1961 | 1998 |

New process: github -37% (quiet) / -29% (loaded), youtube -24% (quiet) / -6% (loaded, runs
spread 1.66-2.20 s). With deferred writes the cold github load no longer pays for the disk
layer. reddit: 70-130 ms of JS per load from its archive (a light shell), below the noise.
Run 1 of each site starts with the exe out of the file cache and the disk side goes first:
read the medians, not run 1.

**Wall time to the load event** (browser.exe, windowed GPU path as in the gates, HTTP disk
cache off; `node scripts/perf/repeat-load.mjs --exe base=... --exe new=... --edge`), base =
master e746cdd3 VM build, new = 52528955, medians of 5, alternating; Edge = headless, cache
disabled for `first`, third load with HTTP + V8 code cache for `repeat`:
| site | side | first | same process | new process / repeat |
|---|---|---|---|---|
| youtube | base | 3243 | 2866 | 3518 |
| youtube | new | 3671 | 2733 | **2894** |
| youtube | Edge | 4392 | - | 914 |
| reddit | base | 10559 | 12837 | 11251 |
| reddit | new | 10866 | 14049 | 10088 |
| reddit | Edge | 2363 | - | 1899 |
| github | base | 1561 | 1482 | 1674 |
| github | new | 2974 | 1450 | 1532 |
| github | Edge | 603 | - | 2074 |
The load event is dominated by everything but compile (reddit's never comes before ~10 s in
sarko; Edge's own runs spread 0.35-9.4 s on github), so these only say "no large regression,
youtube's restart load -18%". github's slower `first` came from the per-miss probe that
b6352cf1 removed. The JS table above is the measure. Gap to Edge's repeat load is not
script compile: it is the rest of sarko's load (tasks/perf2.md).

Logs: E:/Software/sarko/target-agents/repeat-load-keep (bench.log = quiet run, bench3.log =
final, *.json).

### Gates (final build b0b25d51)
- `--selftest`: cross-process restore pixel-identical (example, HN, Wikipedia).
- `--selftest --jstest`: 0 FAIL. `--selftest --interaction`: 0 FAIL.
- `--selftest --stencil`: PASS (four processes: compile + write, decode from disk, revive with
  a lazy function compiled after the revive, changed script recompiled).
- `--selftest --jsrevive`: child OK in 5 of 5 runs, including runs whose react.dev tab was
  built from disk-decoded stencils before the cross-process revive. The parent verdict failed
  in 2 runs on the known world-audit false positive (`= 0x110000`, ICU UnicodeSet data;
  tasks/boot-fast.md "Flaky world audit"), not on anything this change touches.
- Not run: `cargo test -p sarko` (src/arena.rs only made `build_id` pub), stencil.rs unit tests
  (the VM cross-builds Windows binaries and cannot run tests; the selftest covers the same
  checks end to end), WPT (no DOM/CSS change), bench --quick hibernation suite (snapshots and
  arena contents are unchanged: decoded stencils are the same arena data as before).

### For tasks/blitz-statics.md (lead)
`js_sm/stencil.rs`: `CACHE` (process-global, system heap) now also holds the disk index and the
`stencil-disk` writer thread's channel; the writer never enters an arena and holds only
system-heap `Arc<Vec<u8>>` copies. `STATS` (three atomic counters, diagnostics). No arena
pointer anywhere; rebuildable (a miss parses).

## 2. Process-wide text caches: measured, not built (recommend deferring)

Profile of the load (bench `--child-cmp` with SARKO_PROF, new `load` phase, wikipedia from its
archive): style + layout during the whole load = 145 ms of samples; inline layout 26 ms, of
which parley shaping 15 ms and fontique (fallback, charmap) 4 ms. Scroll frames: glyph drawing
3%, font table reads 2%, no shaping. What exists already:
- Glyph rasterization: one cache per process already. The Renderer (system heap) owns vello's
  `Resolver` glyph cache (GPU) and vello_cpu's glyph atlas (CPU, one per region size); pinned
  font-pack data gives every tab the same blob, so tabs share entries (render_mirror.rs).
- Font fallback: fontique keeps a one-entry fallback cache per Collection, and the Collection
  is per document in the tab arena (common::pack_font_ctx; a script-less page's whole arena is
  0.29 MB, so the duplicate per tab is small).
- Shaping: no cache. parley_engine shapes every run on every layout.
A process-wide shape cache outside arenas would mean vendoring parley_engine, keying by font
blob + size + variations + features + text, and copying results into the arena. That's an
estimated ~10 ms per wikipedia load and on relayout (resize). Not worth the patch surface
now; the per-document Collection could be cloned from a template only if fontique's
`std::sync::Arc`s were made static-aware like servo_arc (hazard 4). Owner call.

Side finding for item 4: wikipedia and guardian idle at 300-330 ms/s of CPU in the cmp child
(61 painted frames/s for one pulsating CSS animation each: `mw-pulsating-dot`,
`launch-premiere-glow`).

## 3. Smaller data
Not started.

## 4. Timer and input coalescing
Not started.
