# Quality gates: catch rendering, performance and memory bugs before the owner does

Why this exists (2026-12-15): WPT reached 79.6% while the owner hit 12 fps scrolling on Panes,
2 fps and 14 GB private memory on icon.kitchen, and overlapping icon-font text. perf2 had fixed
main-thread jank, but measured main-thread ms in an offscreen harness, not frames presented in a
real window, and never measured private memory. Rule from now on: **measure what the user sees,
on the path the user runs, on the sites the user uses.**

## 1. What every gate measures
| signal | how | budget (fail above) |
|---|---|---|
| frame time while scrolling | present timestamps in the real windowed GPU path (hidden window, scale 1.25), scripted wheel via engine input | p95 <= 16.7 ms, frames over 16.7 ms <= 2% |
| frame time while idle-animating | same, 5 s with CSS animations running | p95 <= 16.7 ms |
| low-power profile | same at 4 cores (affinity) + WARP/iGPU adapter | p95 <= 33 ms (target 16.7) |
| idle CPU | 10 s after load, no input | <= Edge x 1.2 per site |
| memory | private bytes and working set after load, after 60 s, after 5 hibernate/revive cycles | private <= 3 x working set; growth over cycles <= 5% |
| first paint / load | navigation start -> first paint, load event | track vs Edge; regressions > 20% fail |
| visual correctness | screenshot vs Edge reference, perceptual diff per region; WPT reftests | diff score regression fails; new reftest failures fail |
| JS health | uncaught errors, long tasks > 50 ms, scripts killed by the 10 s guard | no new errors; no killed scripts |
| crash / hang | any panic, abort, hang > 10 s | zero |
| hibernation | revive in a fresh process, pixel-identical, JS still runs | 100% of suite |

## 2. Test inputs
- **Site suite** (`tests/sites/`): the owner's daily sites first (panes.kabeers.network,
  icon.kitchen, bing + bing images, youtube, wikipedia, github, the Guardian, MDN, reddit, x,
  google search, maps) then the top-50. Recorded once with a record/replay HTTP archive so runs are
  offline and deterministic (no live-network flakes, no DNS). Re-record monthly.
- **Edge references**: screenshots + perf numbers from headless Edge on the same archive and
  viewport (scripts/perf/edge.mjs), stored next to the archive.
- **WPT reftests** (reftest stream): css/ + html/rendering with baselines in expect/.
- **Top-500 corpus** (corpus stream): live sites, nightly only (crash, blank, revive).

## 3. When gates run
- **Per merge (lead, < 10 min):** 12 owner sites x {scroll fps, memory, screenshot diff, revive}
  + selftests + WPT compare of touched dirs + reftest compare of css/ subset.
- **Nightly (VM, Linux + Windows exe):** full site suite, low-power profile, top-500 corpus,
  full WPT static + reftests, 30-minute soak (7 tabs, hibernate cycles, memory growth).
- Every merge commit message carries the gate summary line; a red gate blocks the merge unless
  the owner accepts the regression explicitly.

## 4. Owners
- quality-gates stream: site archive + replay, real-path frame/memory measurement, Edge
  references, `scripts/gate.sh` (per-merge) and `scripts/nightly.sh`.
- reftest stream: WPT reftests + Interop scores (feeds section 1 "visual correctness").
- corpus stream: top-500 + Speedometer (feeds nightly).
- compositor / sitefix streams: fix what the gates find (scroll fps, icon.kitchen).
