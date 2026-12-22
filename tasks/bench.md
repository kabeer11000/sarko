# sarko benchmark suite

One command, five suites, timestamped markdown + JSON so runs can be diffed.

```
cargo build -p blitz-arena --release --bin bench
target/release/bench                 # full (~5-8 min, needs network for real sites, runs Edge)
target/release/bench --quick         # quick (~2 min): fewer sites/iterations, 3 s idle windows, no Edge
target/release/bench --only hib,js   # subset: hib, mem (= mem + cpu), load, js, first
target/release/bench --no-net        # local fixtures only
target/release/bench --edge          # with --quick: include the Edge comparison
target/release/bench --compare .verify/bench/<old>/report.json [<new>/report.json]
```

Output: `.verify/bench/<UTC yyyymmdd-hhmmssZ>/report.md` and `report.json`. `--compare` flattens
both JSON files (array items keyed by their `name`), prints every metric that changed with
delta and %, and defaults the new side to the latest report. Profile/scratch data:
`.verify/bench/data` (E:, exFAT) and `%TEMP%\sarko-bench` (C:, NTFS; deleted after the run).

Files: `spikes/blitz-arena/src/bin/bench.rs`; fixtures in `spikes/blitz-arena/tests/bench/`
(`simple`, `article` (JS-built ~120 KB text, floats), `cards` (240 grid/flex cards, gradients,
shadows), `table` (800-row table), `timers` (100 ms + 1 s intervals and a rAF loop mutating
the DOM), `js/jsbench.html` + Octane files, `sites.txt` (real sites; first 3 are quick mode)).
Cargo.toml: appended a `cfg(target_os = "windows")` windows-sys table with ProcessStatus,
ToolHelp, Storage_FileSystem features.

## Methodology

Setup is the browser's own (browser.rs selftest): per-arena atom tables, profile hash seed,
font pack, statics prewarmed in slot 0, chrome arena in slot 1, tabs from slot 2, viewport
1100x800 content, page JS on. Everything goes through `engine::App` (new_tab, pump_network,
tick_js, render_content, sleep/wake), so the numbers move with the engine and with arena.rs
(the suite measures whatever snapshot format arena.rs writes: snapshot size is the file size
on disk).

1. **Hibernation.** Per page: load, paint (hash of the content pixels, CPU renderer for
   determinism), then per disk (E: exFAT data dir, C: NTFS temp) `iterations` cycles of
   `App::sleep` -> file size -> `App::wake` -> paint + compare hash. `hibernate` is the first
   cycle (fresh, never-hibernated arena: the common case); `re-hibernate` is the median of the
   rest (arena mapped from the previous snapshot). All cycles use one folder, as the browser
   does, so `re-hibernate` is the incremental in-place write (only pages written since the
   revive; tasks/snapshot-perf.md). Before 2026-12-14 cycles alternated two folders and
   `re-hibernate` was a full rewrite that faulted the whole view back in. `revive` follows its
   hibernate at once and can include the end of the background unmapping of the slot
   (arena-release thread); `revive 200 ms later` is one more cycle with a pause, the usual case.
   `revive` = `App::wake` (map + on_revive); `1st paint after revive` = render_content +
   present right after wake (includes page-ins of the lazily mapped file). Then cross-process:
   hibernate, spawn `bench --child-revive`, which boots like the browser (`child boot` = exe
   start to ready, mostly prewarm), revives the file, paints and compares to the parent's hash.
   `child wall` = parent's spawn-to-exit. The snapshot is in the OS file cache (written just
   before): this is warm-cache revive, not cold disk.
2. **Memory.** A fresh `bench --child-mem N` process per N (1, 5, 20), tab mix cycling
   simple, timers, article, cards, table; renderer = GPU offscreen with readback (the
   browser's minifb fallback path; CPU if no adapter). `base` = after boot + renderer, before
   tabs. `live` = all N loaded and painted once. `bg hibernated` = tabs 1..N hibernated,
   tab 0 visible. `all hibernated` = every tab hibernated. Private bytes =
   `PROCESS_MEMORY_COUNTERS_EX.PrivateUsage` (commit charge), WS = working set.
   `per-tab private` = (live - base) / N. `bg hibernated` is sampled after the idle window (hibernated arenas are unmapped on the
   arena-release thread), `all hibernated` 300 ms after the last sleep. `SARKO_MEM_BREAKDOWN=1`,
   `SARKO_BENCH_RENDER=cpu`, `WGPU_BACKEND`: tasks/tab-economy.md R2.3. `arena used` = sum of `Arena::used()` (bump top).
   **Edge**: msedge.exe 159 `--headless=new`, own `--user-data-dir` under `.verify/bench`
   (deleted after), first fixture on the command line, the rest opened with
   `PUT /json/new?<url>` on the DevTools HTTP endpoint (headless refuses multiple command-line
   targets), 8 s settle, then private/WS summed over the browser process tree (browser, GPU,
   utility, crashpad, renderers). Summed WS double-counts shared pages; private is the fair
   column. Edge's total includes its own browser/GPU processes, so compare totals with sarko's
   `live private` (which includes sarko's base), not per-tab deltas. Edge is killed by PID tree
   (never by image name: the user's Edge may be running).
3. **Load and render.** Per site (+ fixtures): `load` = new_tab until no document/sub-resource
   request, no pending script or fetch (cap 12 s quick / 20 s full, flagged `(cap)`; includes
   network, parsing and running page scripts); `style+layout` = set_viewport + handle_messages
   + resolve inside the arena; `1st paint` = render_content + present (CPU renderer, first frame
   includes glyph cache warm-up). Scroll: after one warm-up frame, N frames each scrolling
   100 px (wrapping at the bottom), render_content + present per frame, on vello_cpu and on the
   GPU without readback (= surface cost; present waits for the GPU). JS errors =
   `JsState::errors` (console.error + uncaught exceptions).
4. **JS speed.** `tests/bench/js/jsbench.html` loads Octane v2 `base.js` + richards, deltablue,
   raytrace, navier-stokes in a sarko tab (QuickJS-ng interpreter in the tab arena, all of
   platform.js loaded). The harness runs each benchmark for >= 1 s, self-checks results, and
   chains steps through setTimeout so no turn hits the 5 s watchdog. Score = Octane score
   (higher is better), geomean in bold. This is the baseline the V8 work must beat (Stage 3
   exit: >= 10x). Reference: quickjs-ng 0.18 standalone gcc -O2 scored richards 343, deltablue
   377, raytrace 715, navier-stokes 1039 (tasks/quickjs-jit.md).
5. **CPU at idle.** Same child processes as memory: a ~60 Hz main loop (pump_network,
   tick_js, repaint the visible tab when dirty; same shape as browser.rs) for 10 s (3 s quick),
   CPU = user + kernel time of the process from `GetProcessTimes`, reported as CPU ms per
   wall second (1000 = one core busy). Visible tab = static simple.html, so the cost is the
   loop + background tabs' timers. Measured all live, then with background tabs hibernated.
   Edge's idle CPU (same window, summed over its tree) is in the Edge table. Both throttle
   background-tab timers to one wake-up per second (sarko since tab-economy,
   tasks/tab-economy.md). N = 1, 5, 10, 20.

6. **First load** (`--only first`, needs network; `src/bin/bench_parts/firstload.rs`,
   details in tasks/first-load.md). 8 real sites (example, hn, wikipedia, mdn, github,
   rustlang, panes, docsrs), each loaded cold in a fresh `bench --child-firstload` process
   (1 run quick, 3 full, medians), driven like browser.rs at ~60 Hz with the CPU renderer,
   once with the current pipeline and once with `legacy` (the pre-gate pipeline via
   `loading::set_legacy`), so every report shows the gate's effect. Columns come from the
   engine's per-tab timeline (`Tab::load.t`, loading.rs): document response, HTML parse,
   scripts at commit, first sub-resource request, CSS / fonts / images count and last
   arrival, gate open, **first paint**, stable layout (last style/layout pass), visually
   stable (last frame whose pixels changed; ends with the 1.5 s settle window when the page
   keeps animating), layout passes (and how many after first paint), layout ms, visible
   changes after first paint (frames whose pixels differ from the previous frame), held
   frames (previous page or blank shown while the gate was closed).

Noise: other agents' builds share the machine; expect +-15% on times. Compare runs made under
similar load, and look at sizes (deterministic) before times.

## Hooks requested (engine changes that would make measurements better)

- `App::sleep` returns the time of `Arena::hibernate*` only and `a.used()` as bytes; with
  format v3 the useful number is bytes written. A `Hibernated::file_bytes()` (or returning it
  from hibernate) would save the bench a metadata call and make the in-app note accurate.
- A way to drop the OS file cache for one snapshot (or `FILE_FLAG_NO_BUFFERING` read path) to
  measure cold-disk revive; today the child revive is warm-cache.
- `JsState` counters for timers fired and DOM mutations per tick, so idle CPU can be split into
  "page work" vs "loop overhead".
- `App::render_content` split into `resolve(i)` and `paint(i)` (pub), so the bench does not
  re-implement the resolve step to time style+layout separately.

## Results

Latest full run: see the newest `.verify/bench/*/report.md`. Headline numbers are copied below
after each notable run.

### 2026-12-13 full run (`.verify/bench/20261213-112537Z`, 252 s wall, GTX 1070, 16 threads)

- Hibernation: snapshot is slightly smaller than `used()` (format v3 skipping is in effect):
  table 49.7 MB arena -> 42 MB file, wikipedia 24.5 -> 23.0 MB. Hibernate 7-42 ms on E:
  (1.4-25 ms on C:, except one 83 ms outlier). Revive on E: 0.14-0.8 ms (hn 6.5 ms);
  **revive on C: (NTFS, %TEMP%) is 6-8 ms every time**: looks like a per-open cost on that
  volume (Defender real-time scan of a freshly written file is the likely cause; not
  confirmed). In-process pixels identical on every page. Cross-process: child revive
  0.15-5.8 ms, child boot (exe start to ready) ~10 ms, child first paint 20-50 ms; 1-50 pixels
  differ with max channel difference 1 (rounding-level, not layout).
- Memory: per live tab ~16 MB private (arena ~15 MB) on the fixture mix; all tabs hibernated
  returns to base +4 MB (N=20: 955 -> 640 MB, base 636). Base is ~635 MB private because
  the GPU (Vulkan) device + vello pipelines dominate it. Edge headless: 50.6 MB per tab at
  N=20 (1012 MB tree total vs sarko 955 MB total incl. its GPU base).
- Idle CPU: 14.8 ms/s with 20 live tabs, 2.6 ms/s with background tabs hibernated; Edge
  55-89 ms/s.
- Load/render: scroll frames 1-8 ms on the GPU, 2-25 ms on vello_cpu (cards and python ~20+
  ms CPU: box-shadows/gradients). mdn: 5.8 s load, 1.2 s style+layout (55 scripts). gnu.org
  never answered within 20 s.
- JS (Octane, QuickJS-ng interpreter in tab): richards 407, deltablue 462, raytrace 924,
  navier-stokes 1225, geomean 679.
- Fixture load times jitter (simple 6-350 ms, timers 34-500 ms) between runs: fetcher
  thread wake-up, not page work. Compare loads on real sites with care.
