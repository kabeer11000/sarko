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

## 5. How it is built (quality-gates stream, 2026-12-15)

### Record / replay (`scripts/gate/replay.mjs`)
- One HTTP proxy, two browsers: sarko gets `--proxy-server=http://127.0.0.1:<port>` (new
  browser flag, net::set_proxy) and trusts the archive CA through `SARKO_EXTRA_CA`; Edge gets
  `--proxy-server` + `--ignore-certificate-errors`. HTTPS goes through CONNECT and is
  terminated in the proxy with a per-host certificate (openssl, EC P-256) signed by the
  archive's CA. Both browsers therefore see identical bytes with no DNS and no live network.
- Record mode answers from the archive when it can and fetches the rest upstream, resolving
  names through 1.1.1.1 / 8.8.8.8 first (panes.kabeers.network fails on the local resolver).
  `run.mjs --record` loads each site in Edge (load, scroll down/up, idle) and then in sarko
  through the same recording proxy, so the archive covers what either browser asks for; when
  both ask for one URL, the first response recorded is the one both get.
- Replay: exact key (method + URL + POST body hash), else the recorded URL with the same
  method, host and path sharing the most query parameters (cache busters, timestamps), else
  404 (counted as `misses` in the results). Bodies are stored decoded and served without
  Content-Encoding; HSTS, Alt-Svc, NEL and Report-To are dropped.
- Browser-service and identity hosts (edge.microsoft.com, office.com, graph.microsoft.com,
  microsoftonline.com, live.com, msn.com, Safe Browsing ...; bing.com /identity,
  /accountlinking, /api/shopping) get a 403 and are never fetched or stored: on this
  work-joined Windows, Edge signs in implicitly and would record the owner's tokens and
  profile otherwise (seen in the first trial recording, which was deleted).
- Storage (HDD): `E:/Software/sarko/site-archives` (`SARKO_SITE_ARCHIVES`; git-ignored):
  `blobs/<sha256>.br` brotli bodies shared by all sites (stored once), `<site>/index.json`,
  `<site>/edge.json` + `edge.png` (Edge references), `certs/`, `viewport.json`. Caps: 16 MB
  per body, 2 MB per media response (video/audio over it is skipped and answers 404),
  150 MB of new bodies per site per recording.
- Site list: `spikes/blitz-arena/tests/sites/sites.txt` (name url tier; tier gate = the 12 owner
  sites, nightly = the rest). Re-record monthly: delete `<site>/index.json` and run `--record`.

### Real-path measurement (`scripts/gate/run.mjs`, engine hooks)
- sarko runs `browser.exe` itself (not the bench harness, not --headless): the windowed GPU
  path, render thread and vsync presents, display scale 1.25 (`SARKO_SCALE`), a fresh profile
  per site under target-agents/gate-runs. The window is created off-screen
  (`SARKO_WINDOW_POS=-20000,-20000`, vendor/minifb patch: WS_EX_TOOLWINDOW|WS_EX_NOACTIVATE,
  SW_SHOWNOACTIVATE, so it never takes focus or shows on the taskbar; the saved placement is
  not restored while it is set).
- Driven over CDP like Edge (scripts/gate/cdp.mjs): `Page.navigate`, `Runtime.exceptionThrown`,
  `Page.captureScreenshot`, `Sarko.hibernate`/`revive`, `Browser.close`.
- New CDP: `Sarko.getFrameLog {sinceUs}` -> present timestamps (src/framelog.rs ring, recorded
  on the render thread right after `queue.present`), main-thread turns over 50 ms (browser
  loop work before present/idle wait), scripts killed by the watchdog, private bytes, working
  set, CPU ms, renderer name, scale, the tab's first paint. `Input.synthesizeScrollGesture`
  (Chrome's: x, y, xDistance, yDistance, speed) steps the wheel once per frame by elapsed time
  and answers when done. Fixed: `Input.dispatchMouseEvent` mouseWheel scrolled the wrong way.
- Frame time = interval between consecutive presents. Presents are vsync-paced, so a frame is
  on time when its interval is <= 1.2 x 16.7 ms (vsync jitter); `late %` counts the others,
  `p95` is the 95th percentile interval.
- Low-power profile: `WGPU_BACKEND=dx12 WGPU_ADAPTER_NAME="Microsoft Basic Render Driver"`
  (WARP through wgpu's adapter-from-env) and process affinity 0xF (4 logical CPUs).

### Visual diff (`scripts/gate/pngdiff.mjs`)
- Edge reference: headless Edge on the replay, `Emulation.setDeviceMetricsOverride` to the
  sarko window's CSS viewport (`viewport.json`) at scale 1.25, screenshot after load + 2 s.
- Perceptual diff: both images box-downscaled 2x (rasterizer text AA differences vanish,
  layout and colour stay), YIQ distance per pixel (pixelmatch's metric, threshold 0.1); score
  = % of matching pixels, overall and per region (4 x 3 grid). A diff image (`vs-edge.png`,
  red = different) is written per site. The gate fails when the score drops more than 2
  points against the previous results (`--compare`).
- Revive check: before-close vs after-relaunch screenshots at full resolution (threshold 0.05).

### Running
```
# record (or re-record) archives + Edge references; needs a sarko build for its pass
node scripts/gate/run.mjs --record --exe <browser.exe> [--sites panes,icon-kitchen]
# per merge (< 10 min): 12 owner sites
scripts/gate.sh <browser.exe> [--compare old.json] [--out new.json]
# nightly: all sites, memory after 60 s, low-power profile, selftests
scripts/nightly.sh <browser.exe> [--compare old.json]
# pieces
node scripts/gate/replay.mjs <site> [--record] [--port N]     # serve an archive by hand
node scripts/gate/pngdiff.mjs a.png b.png [diff.png]
```
Results: `target-agents/gate-runs/<time>/results.json` (+ per-site screenshots, diff
images, browser.log, profile). The exe must sit next to its `.map` (SpiderMonkey).
