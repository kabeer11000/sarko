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

### Where a tab's arena goes (measured first)
`SARKO_ARENA_STATS=1 bench --child-cmp ...` (626bd413; src/arena_stats.rs counts live
allocations per size class and keeps a call stack per live large block, off unless enabled;
`BENCH_NOJS=1` loads without JS). Sites from their archives through
`target-agents/caches-prof/run.mjs`, after load:

| | wikipedia | github |
|---|---|---|
| arena used | 57 MB | 146 MB |
| allocator live / free lists / engine pages | 39-41 / 1.3 / 16 MB | 97-99 / 3.6 / 45 MB |
| JS GC heap / GC chunks (1 MB) / unused chunks / nursery | 5.7 MB / 10 / 2 / 2 MB | 21 MB / 23 / 0 / 4 MB |
| same page without JS: arena / live | 21.8 / 18.7 MB | 44 / 42 MB |
| nodes / elements / texts | 7759 / 4112 / 3638 | 4131 / 2915 / 1205 |
| Node 208 B, ElementData 344 B, LayoutData 640 B | 1.6 + 1.4 + 0.7 MB | 0.9 + 1.0 + 1.0 MB |
| attribute values all / distinct | 239 / 157 KB | 322 / 131 KB |
| live small blocks: count, 16 B headers, est. class rounding | 94 k, 1.4 MB, 2.2 MB | 362 k, 5.5 MB, 6.4 MB |
| live large blocks (> 32 KB) | 103 blocks, 18 MB | 190 blocks, 33 MB |

Large blocks by call stack (scripts/perf/prof.py over the size-weighted stacks): wikipedia
JSON.stringify string buffers held by the page ~4 MB, the DOM node slab ~3.4 MB (a SlotMap:
capacity doubles, 16384 slots x 216 B), Ion compile LifoAlloc chunks still held ~3 MB;
github Ion LifoAlloc ~8 MB, decoded images ~6 MB, module ScriptSource text ~4 MB.

So the DOM structs are ~7% of wikipedia's arena; JS (malloc + GC pages) is ~60%, the rest
style/layout/resources. Ranked levers and owners:
1. SpiderMonkey memory (perf-js / tab-economy): Ion LifoAlloc chunks kept after compiles
   (3-8 MB), unused GC chunks and the nursery at hibernation (2-6 MB), source compression
   (module/script source text, ~4 MB on github).
2. Allocator overhead (root crate, this stream if approved): the 16-byte header per small block
   is 2.5-4% of the arena (1.4 / 5.5 MB) plus class rounding (~2.2 / 6.4 MB). Dropping the
   header for small classes needs size-segregated runs with a per-run class table (saved in the
   slot), a snapshot VERSION bump and care for tiny arenas (a script-less page is 0.29 MB).
   Done (approved): see "small blocks without a header" below.
3. Decoded images (tab-economy): ~6 MB on github.
4. DOM structs (done below for Node; ElementData and LayoutData next, each < 1.5 MB).
5. Attribute value interning: at most ~80 KB of duplicate bytes + ~0.3 MB of headers on
   wikipedia (9391 strings). Not worth an API change to `Attribute::value` now.

### Done: Node 208 -> 168 bytes (e3780990)
`hoisted_children`, `oof_containing_block` and `sc_contribution_cache` were empty for almost
every node; they moved into `NodeExtra`, boxed on first non-empty use (`Node::extra`,
`extra_or_init`, `oof_containing_block()` / `set_oof_containing_block`); empty writes never
allocate. Each byte saved counts about twice because the node slab doubles.

Hibernation suite (`bench --only hib --quick --no-net`, base = this branch before the change,
same VM build setup, alternating, medians of 5, E: disk):
| page | arena MB base | new | snapshot MB base | new | hibernate ms base | new | revive ms base | new |
|---|---|---|---|---|---|---|---|---|
| simple | 0.29 | 0.29 | 0.31 | 0.31 | 2.07 | 1.78 | 0.09 | 0.09 |
| article | 26.6 | 26.4 | 21.4 | 21.2 | 14.4 | 16.2 | 1.79 | 2.16 |
| cards | 25.6 | 25.3 | 19.9 | 19.8 | 12.8 | 15.8 | 1.97 | 2.07 |
| table | 61.2 | 60.0 | 50.4 | 49.9 | 31.0 | 33.8 | 3.77 | 3.95 |
| timers | 14.7 | 14.7 | 9.69 | 9.81 | 8.17 | 8.55 | 1.27 | 1.28 |
Hibernate/revive times are HDD noise (the machine was ~50% busy). wikipedia after load (one
run each): arena 57.1 -> 55.5 MB. Render suite (`--only render --quick --no-net`, 5
alternating): frame medians within noise (e.g. cards gpu 2.57 -> 2.27, article cpu 8.82 ->
9.12 ms).

Gates (e3780990): `--selftest` pixel-identical, `--jstest` / `--interaction` 0 FAIL,
`--stencil` PASS, `--jsrevive` PASS. WPT reftests css-position (111/261), CSS2/abspos
(24/29), CSS2/zindex (27/31) identical per test; css-overflow differed in 7 tests in the full
run and all of them reproduce as flaky on both builds when rerun (text-overflow-007/009/014/015
pass 3/3 on new; line-clamp-026 flips on both; text-overflow-string-013 fails 6/6 alone on both).

### Done: small blocks without a header (arena v5)
Approved by the lead (lever 2 above). Design and format: tasks/snapshot-format.md v5. Small
blocks come from per-class page runs and a one-byte-per-page class table; large blocks keep their
header. Base = this branch before the change (master d6f751d9 merged), same VM build setup.

Alloc/free throughput (`sarko-test.exe --ignored --exact arena::tests::alloc_throughput`, 2M
mixed ops in a 10k live window + Vec/String growth, medians of 5 alternating): mixed **27.2 ->
17.1 ns/op** (-37%: no header writes, class from the table, no first-fit walk for mid sizes);
growth 10.6 -> 10.1 ms (noise).

Hibernation suite (`bench --only hib --quick --no-net`, E: disk, medians of 5 alternating):
| page | arena MB base | new | snapshot MB base | new | hibernate ms base | new | re-hibernate base | new | revive base | new | child revive base | new |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| simple | 0.29 | 0.35 | 0.31 | 0.38 | 1.73 | 2.14 | 0.24 | 0.19 | 0.10 | 0.11 | 0.17 | 0.15 |
| article | 26.5 | 26.7 | 21.4 | 21.2 | 18.4 | 15.1 | 3.64 | 3.00 | 1.99 | 1.77 | 0.98 | 0.73 |
| cards | 25.5 | 24.3 | 20.1 | 19.4 | 16.6 | 12.9 | 3.47 | 3.09 | 2.45 | 1.94 | 0.95 | 0.84 |
| table | 60.1 | 57.9 | 50.3 | 48.6 | 35.9 | 32.5 | 4.39 | 3.46 | 3.94 | 3.62 | 0.98 | 1.27 |
| timers | 14.8 | 14.0 | 9.94 | 9.63 | 11.2 | 9.21 | 3.14 | 2.51 | 1.63 | 1.23 | 0.62 | 0.65 |

Sites after load (`SARKO_ARENA_STATS`, medians of 3 alternating): wikipedia arena 56.1 -> 54.9
MB (-2.2%), allocator live 39.0 -> 35.4 MB (-9%); github arena 144.2 -> 142.3 MB (-1.3%), live
97.2 -> 91.2 MB (-6%). Live drops more than arena used: freed bytes partly stay as run tails and
free blocks in pages already committed.

Budget note: the script-less page (simple) grows 0.29 -> 0.35 MB arena and 0.31 -> 0.38 MB
snapshot (+20%, +0.06 MB): one partly used run (>= one page) per size class it touches plus
the header's page. Every page with content shrinks (cards -4.7%, table -3.7%, timers -5.4% arena;
snapshots -1..-3.4%); article's arena +0.8% is inside the budget. Hibernate / revive times did
not regress (HDD noise; medians mostly lower).

Gates (new build): `cargo test -p sarko` 31/31 in 5 runs (cross-process revive tests included;
the old src/e2e.rs is gone, its role is arena::tests::revive_in_child_process and the v3/v4
child tests); `--selftest` pixel-identical across processes; `--jstest`, `--interaction` 0 FAIL;
`--stencil` PASS; `--jsrevive` 4/4 PASS (real world audits 0; arena audit heap-looking words
3-4 parent / 1 child, as on base); `SARKO_PROCESS=1 --selftest --process` PASS;
`sarko_host --selftest-canvas` 0 failures; v4 snapshot refused cleanly (unit test).

## World audit false positives (jsrevive gate; f117e16f)
`SARKO_SM_AUDIT=1` flagged words in SpiderMonkey's statics that look like heap pointers in about
1 of 4 `--jsrevive` runs. Found by symbol (a temporary dump of every low word with its linker-map
symbol):
- `0x36ee80` = 3,600,000 at `gRawGMT + 0x74` / `gRawUNKNOWN + 0x74`: ICU's two static
  `SimpleTimeZone` objects (timezone.cpp, built lazily by `initStaticTimeZones` when page code
  reaches ICU time zones), field `dstSavings = U_MILLIS_PER_HOUR`. The audit stepped 8 bytes
  from each symbol's start; symbols start 4-aligned, so it read this int32 plus a zero int32 as
  a word. Fix: only 8-aligned addresses are read (pointers are naturally aligned on x64). This is
  stricter than before, not weaker.
- `0x110000` at irregexp `CaseFolding::IgnoreSet + 0xc8`: an ICU UnicodeSet inline code point
  list ending in UNICODESET_HIGH. Aligned, so it is allow-listed by symbol + offset + value.
- `gc::gMappedMemorySizeBytes`: a byte counter in 64 KiB steps that can equal a mapped address;
  allow-listed by symbol + offset.
The allow-list (`NOT_POINTERS` in js_sm/statics.rs) is matched through the linker map only for
hits; without a map nothing is skipped. Every audit also plants a live heap pointer into a copy
of the world and counts a failure unless the audit finds it, so the filters cannot hide a real
pointer. Hits print `<symbol + offset>`. Result: `--jsrevive` 8/8 PASS; the IgnoreSet word was
skipped in 2 of the 8 (the old audit would have failed those); 16/16 planted pointers caught.
tasks/backlog.md "P3 jsrevive world audit" can be closed (lead).

## 4. Timer and input coalescing
Not started.
