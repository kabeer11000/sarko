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
3. Idle CPU: wikipedia 118 ms/s against 17 * (was 280: its pulsing dot now runs at 20 fps,
   anim/damage.rs `calm`), panes 265 (Edge 183; tasks/compositor.md), reddit 71; bing, youtube, guardian, github, mdn, x 0-21
4. Load: bing-images 2x, bing 1.4x, guardian 1.2x
5. New shader program 11.5 ms against 5.0; 2D text 2.0 against 0.85; 2D rects 1.9 against 1.2 *
6. Scrolling panes: 60 fps, late 2.6%; a busy page no longer stops scrolling (tasks/compositor.md, 2027-01-01)
7. Memory after scrolling (below): panes, youtube
8. WebGL: MAX_TEXTURE_SIZE 8192, missing extensions
## Memory, private working set in MB (Task Manager "Memory")

| site | sarko idle | edge idle | ratio | sarko after scroll | edge after scroll | ratio |
|---|---|---|---|---|---|---|
| panes | 382 | 302 | 1.27x | 745 | 317 | 2.35x |
| icon-kitchen | 260 | 510 | 0.51x | 385 | 525 | 0.73x |
| bing | 175 | 213 | 0.82x | 245 | 231 | 1.06x |
| bing-images | 197 | 315 | 0.62x | 282 | 270 | 1.04x |
| youtube | 387 | 298 | 1.30x | 415 | 289 | 1.43x |
| wikipedia | 165 | 293 | 0.56x | 248 | 300 | 0.82x |
| github | 260 | 268 | 0.97x | 342 | 277 | 1.24x |
| guardian | 270 | 346 | 0.78x | 411 | 321 | 1.28x |
| mdn | 177 | 442 | 0.40x | 247 | 376 | 0.66x |
| reddit | 352 | 613 | 0.57x | 451 | 484 | 0.93x |
| x | 200 | 455 | 0.44x | 253 | 419 | 0.60x |

Ratio is sarko / Edge. Idle: sarko is lower on 9 of 11 (loses panes, youtube). After scroll it
loses on panes, youtube, guardian and github, with bing and bing-images about level. sarko grows
on scroll while Edge mostly holds or falls, so what scrolling allocates and never frees is the
first thing to attribute.

## CPU and timing

Gate results: target-agents/gate-runs/mem-sheet/results.json. The load numbers there were not comparable (tasks/first-load.md, "Load event vs Edge"): measured cold on both, Edge is still ahead on x, reddit, guardian, github, bing-images and wikipedia.
Idle CPU swings widely between runs on this loaded machine (wikipedia 67 then 129 ms/s against
Edge 7; panes 437 then 878 against 172), so it needs repeated quiet runs before ranking.

## Update 19:04

The after-scroll column above is inflated for github, guardian and youtube: the gate's own
screenshot kept about 80 MB alive (fixed, the screenshot renderer is now dropped). After the video
suspend and image fixes (tasks/memory.md), after-scroll / Edge: panes 473 (355 after 10 s) / 317,
youtube 350 / 289, github 262 / 277, guardian 297 / 346. Full 11-site rerun still to do.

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
