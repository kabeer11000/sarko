# Performance advice: five changes for the Intel UHD laptop (2026-12-30)

Advisory. Written from the code at bee995e2 and the task notes; nothing was built or run.
Target: the owner's i5 (10th gen) with UHD graphics, where telemetry shows long "slow js" and
"slow build" turns and 1-3 s of first-launch GPU set-up.

- **Measured** = a number from the named task file, almost always from the GTX 1070 desktop.
  **Estimate** = argued from code, not measured. No change below has a number from the laptop.
- Effort: S = one or two functions, M = a few files, L = its own stream.
- Paths without a folder are under `spikes/blitz-arena/src/`.

## Summary

| # | Change | Telemetry it targets | Effort | Risk to hibernation | Start now? |
|---|---|---|---|---|---|
| 1 | Pace frames while a page loads | slow resolve, paint; load time | S | none | yes |
| 2 | Fonts, then style sheets, off the page thread; fetch only used faces | slow net; load; memory | S + M + M | none, low, **high** | decode: yes; lazy fetch: after it; sheets: audit first |
| 3 | First-launch shaders without a compile, then driver pipelines on disk | GPU set-up | S-M + M | none if kept out of the exe image | yes |
| 4 | Release build with PGO and one codegen unit | slow resolve, paint, net | M | low, but touches the linker map | yes, as an experiment |
| 5 | One process per tab as the default | one page freezing all others | L (mostly built) | medium | gaps only; the flip is the owner's call |

"Start now" is about the code. Building is blocked: C: has 4.9 GB free and E: 4.0 GB.

**Before ranking further:** read the laptop's split telemetry. Since eb5be21b "slow js" arrives as
net / script / frames / sleep / devtools / checkpoint / tick and "slow build" as resolve / paint
(`bin/browser.rs:119-127`). If `script` dominates, 1, 2 and 4 help little with those turns: that
time is SpiderMonkey running page code, and only 5 keeps it from freezing the rest.

## 1. Pace frames while a page loads

**Evidence**
- Responses and scripts yield after a fixed 8 ms: `jsdom.rs:903` (`TIMER_SLICE`), used at
  `jsdom.rs:787` and `engine.rs:1241`.
- Every handled script or resource marks the content dirty (`engine.rs:1281`, `:1356`), and the
  loop paints on every dirty turn once the renderer is free (`bin/browser.rs:1865-1889`). Each
  such paint is a style, layout and paint-walk pass on the page thread.
- Measured layout passes after first paint in one load: github 37, mdn 35, wikipedia 24
  (first-load.md, 2026-12-13; recount first, the pipeline has changed since).
- The slice does not know what a frame costs. With 8 ms of scripts and a 40 ms frame, loading gets
  17% of the thread; with a 5 ms frame it gets 60%. A slow machine loses most. (Illustration, not
  a measurement; one long script overruns the slice anyway.)

**Change.** After first paint, while work is left over (`load.ready` not empty, or `js.yielded`)
and no input waits (`loading::input_waiting`), hold a content repaint until about three times the
last frame's build cost has passed, at most 250 ms. Dirty flags stay set, so the final state is
always painted. Input, scrolling and the first paint are never held.

**Gain (estimate).** Most passes between first paint and load go. At 30 passes of 20-40 ms that
is 0.4-0.8 s of page thread per heavy load on the laptop; close to nothing on the desktop.

**Measure.** `bench --only first` already reports `layout_passes`, `relayouts_after_paint` and
`layout_ms_total` (`bin/bench_parts/firstload.rs:51`). Then
`node scripts/gate/run.mjs --load 5 --sites github,x,guardian,youtube`, old and new alternating,
pinned to 4 threads, and on the laptop. **Drop it if** layout time per load falls under 20%.

**Risk.** Hibernation: none, only loop timing outside the arenas. Visible: content appears in
fewer, larger steps; requestAnimationFrame must keep its normal rate.

## 2. Fonts and style sheets off the page thread

**Evidence**
- Sheets are parsed in the response handler, on the page thread, inside the arena:
  `vendor/blitz-dom/src/net.rs:193` and `:316`, called from `engine.rs:1310`. Measured on the
  github replay, 4 CPUs, loaded machine: 24-240 ms per large sheet, about 300-900 ms in total
  (first-load.md, "Style sheets stay on the page thread").
- WOFF2 is decompressed there too: `net.rs:358` calls `decode_font` (`net.rs:369`). Its cost has
  not been measured.
- Every `@font-face` in every sheet is fetched, used or not (`net.rs:430-475`): 150 requests on a
  YouTube search reload (real-sites.md), 45 on rust-lang. Each one is decompressed and registered,
  and invalidates all inline text (`document.rs:2255`). Decompressed fonts are among the large
  arena blocks (backlog.md), so they also cost memory and snapshot size.

**Change, in this order**
- a. (S) Run `decode_font` on a worker. It is bytes in, bytes out: allocate on the system heap and
  copy into the arena at delivery on the page thread. Keep the tab's pending count up until then,
  so it cannot hibernate with a font in flight.
- b. (M) Fetch a face when a style first uses its family and `unicode-range`, as browsers do. The
  first-paint gate must wait only for those. `document.fonts` has to report the rest as unloaded.
- c. (M) Parse large sheets on a helper. Not a small step, see the risk.

**Gain.** c: up to the 300-900 ms above leaves the page thread on github-like pages, though
first paint still waits for the sheet. b: fewer requests and passes, smaller arenas (estimate, size
unknown). a: unknown; time it first with a log line.

**Measure.** `t.sub_ms` (`engine.rs:1347`) is the page-thread time in these handlers. Add font count
and bytes. Load on github, youtube, guardian; arena and snapshot size from `bench --only hib,mem`.

**Risk to the invariants**
- a: none if the output is a system-heap copy (invariant 6).
- b: low. The list of unfetched faces is plain data in the arena.
- c: **high.** It needs a job drain before snapshot and unmap that works before a JS world exists
  (`world::push_job` needs a live one), an audit of stylo, selectors and cssparser lazy statics and
  thread-locals on a long-lived thread (invariant 5), and import and font requests sent back to the
  page thread. The audit is the first deliverable; no code before it.

## 3. GPU set-up: ship the shaders, then keep the driver's pipelines

**Evidence**
- `render/device.rs:236-242` builds vello's pipelines at launch. DXIL is cached on disk after the
  first launch: vello pipelines 574 -> 39 ms, GPU ready 1358 -> 603 ms (measured, first-load.md).
- With the shaders shipped in the exe, a first launch went from 1164 to 528 ms (measured,
  `tasks/patches/shipped-shaders.patch`). It is held back because `--jsrevive` under
  `SARKO_TEST_DLL_UPDATE=1` then fails 8 of 8 (backlog.md); the cause is not known.
- Drivers still turn DXIL into machine code. We pass no cached result:
  `vendor/wgpu-hal/src/dx12/device.rs:2242` sets `CachedPSO` to its default.
- About 400-450 ms is the driver opening the adapter and device. Nothing here removes that.
- Telemetry trap: the stage "adapter and device" is timed from the same start as "instance"
  (`render/device.rs:148`, `:162`, `:196`), so it includes it. Do not add the two.

**Change**
- a. (S-M) Ship the same shader pack outside the mapped image: a file beside the exe in the zip, or
  bytes appended to the end of the exe and read as a file. `sarko_cache.rs` keeps its key and
  checksum test. The exe's sections stay as they are, which should avoid the failure above; that
  is a guess until the test passes.
- b. (M) Save `GetCachedBlob` per pipeline next to the DXIL, keyed by adapter and driver version,
  and pass it as `CachedPSO`. If creation fails, retry without it. First check on the laptop that
  "vello pipelines" is still large on a second launch; if not, skip b.

**Gain.** a: about 0.6 s of a first launch on the desktop; more on the laptop (estimate, its CPU
compiles slower). The pack comes from the release machine: a GPU with another shader model misses and
compiles as today, so check for a hit on the UHD. b: unknown.

**Measure.** Stages `instance`, `adapter and device`, `vello pipelines` and "GPU renderer ready";
`scripts/startup-measure.py` with an empty profile, 5 runs. The laptop's telemetry is the verdict.

**Risk.** Hibernation: none by design, GPU objects live outside arenas (invariant 4).
Required gate: `--selftest --jsrevive` with `SARKO_TEST_DLL_UPDATE=1`, at least 8 runs.

## 4. Release build with PGO and one codegen unit

**Evidence**
- `Cargo.toml` has no `[profile.release]`, and `scripts/release-alpha.sh:34` is a plain
  `cargo build --release`: 16 codegen units, no profile data.
- What it would speed up is our own Rust: style, layout, paint walk, HTML and CSS parsing, DOM
  bindings. That is the resolve and paint part of the slow frames.
- Thin LTO was measured at about 1% on Speedometer for an 11% larger exe (speedometer.md). Skip it.

**Change.** Try `codegen-units = 1` alone first, since it costs one line. Then PGO with the steps in
perf-js.md ("PGO for releases"). Train on page loads and scrolling as well as Speedometer.

**Gain (estimate).** 10-20% of CPU-bound style, layout and paint (chromium-gap.md item 7). SpiderMonkey
is prebuilt and JIT code is unaffected, so nothing for time spent in page scripts.

**Measure.** Same commit, `scripts/perf/ab-bench.py`: `bench --quick --only load,render`,
`node scripts/perf/reflow.mjs`, Speedometer. **Drop PGO if** load and layout gain under 5%.

**Risk.** Low for the invariants: no data layout or allocation changes. But the SpiderMonkey
statics layout is read from the linker map (`js_sm/statics.rs`), so the shipped exe must pass
`--selftest`, `--jsrevive`, the relocated-exe revive and the DLL-update test. Cost: two full release
builds plus a training run on Windows, in a separate target folder.

## 5. One process per tab as the default

This is the real multithreading step. Tabs cannot run scripts on threads of one process:
SpiderMonkey keeps process-wide state, so exactly one tab's "world" is live and the others are
swapped out (`js_sm/world.rs:1-9`, `CURRENT` at `:59`). A switch also waits for background compiles.

**Evidence** (measured, process2.md sections 8 and 9)

| | one process | process per tab |
|---|---|---|
| page busy for 3 s: longest turn of the browser loop | 3001 ms | 3 ms |
| leave a tab stuck in a loop | 10.0 s | 0.58 s |
| scroll frame, Wikipedia, median | 2.6 ms | 2.6 ms |
| private memory, 5 tabs | 378 MB | 472 MB |
| private working set, 5 tabs | 171 MB | 308 MB |
| warm start: page shown, screen scale 150% | 129 ms | 309 ms |

**Gain.** The toolbar, other tabs and tab switching stay live while a page runs a 1-10 s script, and
tabs use several cores. The busy page itself is not faster.

**What is left before the default**
1. The page is laid out twice at 150% scale at start (process2.md section 9: about 180 ms).
2. Retained layers and GPU filters for content frames, or proof that the UHD does not need them:
   the broker rasters whole scenes today, which is what a weak GPU does worst.
3. Memory. Hibernation is our answer: a sleeping tab needs no process. Test hibernating sooner and
   ending that process, with a 10-tab session against Edge.

**Measure.** `scripts/perf/proc-measure.py`, `--selftest --process --compare`, `bench --only proc`,
all on the laptop.

**Risk.** Medium. The arena format does not change, and one world per process is simpler than
swapping. But every hibernate and wake then crosses a process, so rebase and revive bugs that only
some sessions meet today would reach every tab. Run the stress test (many heavy tabs, sleep and
wake for hours) before the flip. It also costs memory, the project's second goal: owner's decision.

## Considered, not in the five

- **Paint reuse by generation counter** (`C:/sarko-wt/paint`, uncommitted): in its own test the key
  never stayed equal, so it reused nothing. First stop the scroll path writing to nodes. The paint
  walk is 0.3-1 ms per scroll frame on the desktop.
- **Construction damage climbing to the root** (`vendor/blitz-dom/src/layout/damage.rs`) and
  uncached margin measurements (`vendor/taffy/src/tree/cache.rs:326`): real, but after the
  2026-12-28 round small changes cost 1.1-1.7x Edge. Next in line if telemetry says `resolve`.
- **Larger JS nursery** (4 MB, `js_sm/mod.rs:869`): no gain on Speedometer, and it costs memory.
- **Idle garbage collection in slices** (`engine.rs:1790`): one 15-50 ms pause on the desktop, only
  after 2 s without input. Do it if telemetry shows `tick`.
- **Streaming HTML**: measured, within noise on real sites.

## Order

1. Free disk space; read the split telemetry from the laptop.
2. Change 1, then 2a and 3a: small, independent, none adds state to an arena.
3. Change 4 as an A/B on the same commit, so its gain is not mixed with the others.
4. 2b, and the audit for 2c.
5. Close the gaps of 5, measure on the laptop, then the owner decides on the default.
