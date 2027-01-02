# sarko vs Edge datasheet

Target: sarko at or below Edge on every site for memory, idle CPU, first paint and load, as the
median of at least 3 runs on a quiet machine. Not met.

Source: gate runs of 2026-12-25 (commit 5fc128e3 plus uncommitted work), GTX 1070, one run each,
other builds running. Edge is headless; sarko is windowed.

## Gaps, 2027-01-01 (process per tab, uncommitted tree on 46938b34)

Cold load from `node scripts/gate/run.mjs --load 3` (`SARKO_PROCESS=1`, replayed sites, medians, ms;
bing, bing-images, github, guardian and mdn: 5 runs, after the last fix). Edge reports first paint on some runs only.

| site | sarko load | Edge load | sarko first paint | Edge first paint |
|---|---|---|---|---|
| youtube | 463 | 2231 | 181 | 228 |
| icon-kitchen | 259 | 1401 | 401 | 852 |
| reddit | 561 | 1687 | 120 | 1048 |
| panes | 715 | 1194 | 168 | 2128 |
| x | 344 | 369 | 155 | - |
| wikipedia | 328 | 331 | 197 | - |
| mdn | 370 | 366 | 183 | - |
| github | 625 | 595 | 372 | 992 |
| guardian | 760 | 644 | 252 | 1088 |
| bing | 342 | 238 | 184 | 592 |
| bing-images | 1050 | 535 | 215 | - |

Behind Edge, largest first (numbers marked * are from 2026-12-31, not rerun):

1. Speedometer 3.1: 5.5 against 19.4 *
2. canvas -> WebGL texture: 3.1 ms against 0.07 *
3. Idle CPU: wikipedia 19 ms/s against 17 (was 86), panes 189 against 183 (was 316), one run each
   (tasks/compositor.md, 2027-01-01); reddit 71 *; bing, youtube, guardian, github, mdn, x 0-21
4. Load: bing-images 2x, bing 1.4x, guardian 1.2x
5. New shader program 11.5 ms against 5.0; 2D text 2.0 against 0.85; 2D rects 1.9 against 1.2 *
6. Scrolling panes: 60 fps, late 2.6%; a busy page no longer stops scrolling (tasks/compositor.md, 2027-01-01)
7. Memory after scrolling (below): panes, youtube
8. WebGL: MAX_TEXTURE_SIZE 8192, missing extensions
## Memory, private working set in MB (Task Manager "Memory"), 2027-01-02

Binary: C:\sarko-build\lead\release\deps\browser.exe of 2027-01-02 10:42:45 (a copy of it, with its
.map). Median of 3 runs each, order per round: sarko process per tab (`SARKO_PROCESS=1`, the Windows
default), sarko single process (`=0`), Edge headless. Same replay proxy, one tab, fresh profile,
1200x767 at scale 1.25, whole process tree for all three (scripts/gate/browsers.mjs `treeStats`).
"idle" = 8 s after the load event; then the gate's scroll down and up; "scroll" = right after;
"10 s" = 10 s later. No screenshots, no warm-up load for Edge (so not the older edge.json method;
the throwaway driver was not kept). All 99 runs loaded, no errors.

Load: CPU during a run median 24% (7-87%), free RAM 4.8-7.7 GB; another agent's WPT run, the
owner's sarko and a dev server were running. Idle runs of a case mostly agree within 15 MB
(youtube process mode 423/457/458).

| site | idle proc | idle single | idle Edge | scroll proc | scroll single | scroll Edge | 10 s proc | 10 s single | 10 s Edge |
|---|---|---|---|---|---|---|---|---|---|
| panes | 404 | 303 | 322 | 592 | 414 | 378 | 439 | 305 | 310 |
| icon-kitchen | 361 | 294 | 356 | 407 | 354 | 358 | 405 | 348 | 307 |
| bing | 253 | 192 | 270 | 270 | 185 | 269 | 271 | 189 | 216 |
| bing-images | 258 | 187 | 289 | 275 | 203 | 300 | 275 | 188 | 245 |
| youtube | 457 | 376 | 369 | 471 | 380 | 356 | 439 | 350 | 312 |
| wikipedia | 236 | 175 | 271 | 253 | 184 | 267 | 251 | 184 | 215 |
| github | 357 | 294 | 315 | 387 | 286 | 319 | 387 | 286 | 264 |
| guardian | 307 | 256 | 314 | 364 | 323 | 321 | 326 | 260 | 274 |
| mdn | 248 | 191 | 318 | 268 | 186 | 322 | 268 | 186 | 271 |
| reddit | 431 | 361 | 418 | 465 | 378 | 427 | 458 | 366 | 362 |
| x | 341 | 276 | 401 | 343 | 276 | 376 | 343 | 254 | 316 |

youtube and x did not scroll (no scroll range in any browser), so their later columns are only later
samples. Processes: sarko 3 (single: 1), Edge 17-20.

- Process mode idle against Edge: over on panes 1.25x, youtube 1.24x, github 1.13x; level on
  icon-kitchen and reddit; under on the other 6.
- Process mode 10 s after scroll: over Edge on 10 of 11 (github 1.47x, panes 1.42x, youtube 1.41x,
  icon-kitchen 1.32x); level on mdn. Edge gives back 30-70 MB in those 10 s; sarko mostly does not
  (panes excepted).
- Process mode costs 51-101 MB over single process (measured). Likely the spare content process
  (ipc/tabs.rs) and per-process runtime and caches (inferred, not attributed per process).
- Not measured: several tabs, hibernated background tabs, live or logged-in sites, 60 s and longer,
  GPU memory, commit, nightly-tier sites, google.
## CPU and timing

Gate results: target-agents/gate-runs/mem-sheet/results.json. The load numbers there were not comparable (tasks/first-load.md, "Load event vs Edge"): measured cold on both, Edge is still ahead on x, reddit, guardian, github, bing-images and wikipedia.
Idle CPU swings widely between runs on this loaded machine (wikipedia 67 then 129 ms/s against
Edge 7; panes 437 then 878 against 172), so it needs repeated quiet runs before ranking.

## A new document's script set-up (2027-01-01)

`bench --quick --only boot`: 55-65 ms of boot scripts for every document with script, and for
every frame (13 frames: 700-750 ms). It was ~17 ms on 2026-12-14 (tasks/boot-fast.md). Largest
steps: conform-last 14, webstd 11, platform 7, frames 4, conform 3.6.

## DOM call overhead (2027-01-01)

The brand checks of 609e5b5f put a second frame with Reflect.apply around every scripted DOM
member. conform-last.js now calls through (`f.call`, `f.apply(this, arguments)`), which the JIT
inlines. `bench --quick --only dom`, best of 4, ms: before 609e5b5f / with it / now:
class_list 13 / 23 / 15, rect 9.9 / 13 / 11.7, style_write 46 / - / 38. The rest is level.
- 2027-01-01: boot scripts of a page now run during its document request (tasks/boot-fast.md): with 100 ms of network latency wikipedia loads in 554 instead of 719 ms, github 1145 instead of 1280. Frames still pay the full boot. Sarko first-paint numbers above were partly reported too early (same file) and need measuring again.
