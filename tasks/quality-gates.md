# Quality gates: catch rendering, performance and memory bugs before the owner does

## Resume here (merged 2026-12-22, ready to fast-forward; rebaseline still to do)
Merge 2026-12-22: master 60ab984e and compat merged in (no conflicts; compat is included so
the lead can fast-forward master compat -> quality-gates -> triage2). Release build gates:
--selftest 4/4 pixels identical, --jstest 48/0, --interaction 0 failed, --forms 43/0,
--jsrevive PASS, --cdp 47/0. gate.sh with checks.sh ran for the first time (--sites wikipedia):
selftest revive/jstest/cdp PASS (cdp failed before the compat sampler fix a8996da4), WPT
dom/nodes 0 regressions (+264), reftest css-flexbox 0 regressions (+3); wikipedia scroll p95
17 ms 61 fps, vis "82.4" against the old 1028x492 refs. Steps 1-5 below were NOT done
(they rewrite the shared site-archives refs and baseline; ~40 min of operational work):
State: branch quality-gates = master bf235a61 + 718067de (fixed viewport, light theme, media
mask, selftests + WPT compare in gate.sh/nightly.sh) + this note. browser.exe for bf235a61
+ the minifb viewport fix: target-agents/quality-gates-vm/ (VM build, fetched; dxcompiler.dll
copied beside it). Nothing is running.

Next steps, in order:
1. `echo '[1200,751.2]' > E:/Software/sarko/site-archives/viewport.json`. With the minifb
   max-size fix the off-screen window now gives a 1200 x 751.2 CSS viewport (was 756.8 before,
   1028 x 492 under a small remote-session display). viewport.json still says [1028,492] (my
   reset to 1200 never ran), so the last Edge references (refs2) were taken at 1028 x 492
   and the interrupted gate run reported "viewport mismatch" (vis -) on every site.
2. Redo the references: `node scripts/gate/run.mjs --edge-refs` (~12 min; light scheme and
   media masks are in the code now). google has no archive (reCAPTCHA from this IP).
3. New baseline on master: `scripts/gate.sh <exe> --save-baseline` (writes
   site-archives/baseline-gate.json; the current one is from 7da9a41 at the wrong viewport).
   Then eyeball vs-edge.png for the low scores (bing-images, youtube, github, guardian) again.
4. `scripts/nightly.sh <exe>` once (with low-power). For a first run keep WPT small:
   `SARKO_NIGHTLY_WPT="dom/nodes/ css/cssom/" SARKO_NIGHTLY_REFTEST="css/css-flexbox/ css/css-display/"`.
   gate.sh's selftest/WPT part (scripts/gate/checks.sh) has not run yet at all.
5. Update section 6 with the new table; commit; report.

Partial numbers from the interrupted run (bf235a61, 5 sites): panes scroll p95 60.6 ms /
29 fps / 97% late, idle 1216 ms/s (Edge 409), private 2345 MB vs 588 MB ws; bing scroll
35 ms, idle 844 (Edge 20); icon-kitchen, bing-images, youtube: revive identical.
Disk: archives ~170 MB; keep E: > 20 GB free (the scripts refuse below that).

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
- Same conditions on both sides (fixed 2026-12-16 after eyeballing the low scores):
  - Viewport: `site-archives/viewport.json` = [1200, 756.8] CSS px. Windows capped the
    off-screen window to the current display, so under a small remote-session display the
    sarko viewport (and references taken from it) shrank to 1028x492; vendor/minifb now
    lifts the cap for SARKO_WINDOW_POS windows and a viewport mismatch fails the site.
  - Colour scheme: sarko profiles get `theme light` (ui.txt), Edge emulates
    `prefers-color-scheme: light` (bing and youtube followed the Windows dark theme on one
    side only).
  - Media: rectangles of video, canvas, iframe, embed and object elements on either side are
    left out of the score (headless Edge paints videos black; frames depend on decode
    timing). Masked pixels are blue in `vs-edge.png`.
  - Timing: both screenshots ~12 s after the load event (after the idle window).

### Running
```
# record (or re-record) archives + Edge references; needs a sarko build for its pass
node scripts/gate/run.mjs --record --exe <browser.exe> [--sites panes,icon-kitchen]
# per merge: 12 owner sites vs site-archives/baseline-gate.json (--save-baseline on master),
# then selftests (revive, --jstest, --cdp) and WPT compare: SARKO_GATE_WPT (default
# dom/nodes/) and SARKO_GATE_REFTEST (default css/css-flexbox/) = the dirs a change touches
scripts/gate.sh <browser.exe> [--compare old.json] [--out new.json] [--save-baseline]
# nightly: all sites, memory after 60 s, low-power profile, more selftests, WPT
# (SARKO_NIGHTLY_WPT, SARKO_NIGHTLY_REFTEST)
scripts/nightly.sh <browser.exe> [--compare old.json]
# pieces
node scripts/gate/replay.mjs <site> [--record] [--port N]     # serve an archive by hand
node scripts/gate/pngdiff.mjs a.png b.png [diff.png]
```
Results: `target-agents/gate-runs/<time>/results.json` (+ per-site screenshots, diff
images, browser.log; the profile only when the run crashed or failed). Selftest and WPT logs:
`target-agents/gate-runs/checks/`. Both scripts refuse to start under 20 GB free on E:. The exe must sit next to its `.map` (SpiderMonkey).

## 6. First baseline (2026-12-15, gate suite, one run)
Build: master 7da9a41 + this stream's hooks (VM-built release browser.exe, GTX 1070 D3D12,
scale 1.25, off-screen window); driver a5d4baf1; 10 min for 11 sites (google: archive was a
reCAPTCHA page, deleted, re-record from another IP). Saved as the comparison baseline
`site-archives/baseline-gate.json`; raw: target-agents/gate-runs/baseline2/results.json.
Edge references: median of 3 warm-connection loads on the same archive.

| site | scroll p95 ms / fps / late | idle anim p95 ms | idle CPU ms/s (Edge) | private/ws MB after load | after cycles | fcp / load ms (Edge) | visual vs Edge | JS err / long tasks / killed | cross-process revive |
|---|---|---|---|---|---|---|---|---|---|
| panes | hang: `Sarko.getFrameLog` unanswered 15 s after load | - | - | - | - | - | - | - | - |
| icon-kitchen | not scrollable | static | 208 (86) | 323/206 | 503/271 | 9008 / no load in 15 s (144/1585) | 71.4 | 0/12/0 | snapshot, identical |
| bing | **95.8 / 27 / 7.1%** | **182** | 762 (429) | 332/214 | 513/268 | 1700 / - (148/465) | 85.9 | 3/33/**2** | reloaded, 49% |
| bing-images | 17.1 / 60 / 0% | **496** | 150 (263) | 417/245 | 585/309 | 3541 / - (384/2236) | 3.5 | 0/18/0 | snapshot, identical |
| youtube | not scrollable | 32.7 | 264 (133) | 616/441 | 675/284 | 2998 / 9920 (2216/5598) | 0.3 | 0/11/0 | snapshot, identical |
| wikipedia | 17.0 / 60 / 0% | 17.0 | **501 (23)** | 371/234 | 588/285 | 1486 / 6501 (1280/2235) | 85.0 | 1/14/0 | snapshot, 99.9% |
| github | 17.4 / 57 / 4.1% | static | 16 (193) | 519/346 | 653/462 (no cycles: never quiet) | 856 / - (12280/28976) | 7.5 | 0/23/0 | reloaded, 96.6% |
| guardian | 17.1 / 59 / 2.7% | 17.0 | 416 (133) | 536/370 | 970/376 | 1149 / 10454 (504/2085) | 49.9 | 0/33/0 | snapshot, identical |
| mdn | 17.0 / 60 / 0.6% | static | 5 (81) | 393/256 | 572/338 (never quiet) | 2444 / - (1548/2345) | 1.5 | 0/13/0 | reloaded, 99% |
| reddit | hang: `Sarko.getFrameLog` unanswered 15 s after load | - | - | - | - | - | - | - | - |
| x | not scrollable | static | 15 (685) | 447/271 | 524/348 (never quiet) | 581 / - (1972/3929) | 7.1 | 1/3/0 | reloaded, 88% |

Reading it:
- panes: in an earlier single-site run (same build) scroll was **52 ms p95, 30 fps, 99% late**,
  idle 937 ms/s vs Edge 210-477, private 1239 MB vs 385 MB working set (over 3x), +1.3 GB
  private after the first hibernate. In this run its main thread did not answer for 15 s after
  load (counted as a hang); reddit the same. Both need a profile (SARKO_PROF) of the load.
- Frame times: on most sites scrolling makes vsync (p95 ~17 ms); bing (96 ms) and the earlier
  panes run do not. Idle animations miss frames on bing / bing-images / youtube.
- Idle CPU over Edge x1.2 on icon-kitchen, bing, youtube, wikipedia (22x), guardian.
- Pages that never stop loading cannot hibernate (github, mdn, x, bing): the session restores
  them by reload, so cross-process revive is untested there. That is a hibernation gap, not
  only a gate result.
- Visual scores under ~50 (bing-images, youtube, github, mdn, x) need eyeballing before
  trusting: references include video frames, consent/overlay states and lazily loaded
  content that differ in timing; per-site diff images are in the run's `vs-edge.png`.
- Load events: several pages never fire `load` within the gate's 15 s cap in sarko.
- Earlier run only: wikipedia's process died during hibernate cycles (CDP connection closed),
  and every launch after github's failed with 0xC0000142 (STATUS_DLL_INIT_FAILED; process mode
  off, no orphaned processes found). Neither recurred in this run; the driver now keeps the
  crashed profile (crash.log) and exit code, and retries a failed launch once
  (`launch_retries` in the results).

Archive hygiene (2026-12-15): all index.json headers and all 1931 bodies scanned for Microsoft
account hosts, Authorization headers, MSA/AAD cookies (ESTSAUTH, MSPAuth, RPSSecAuth, _U) and
the owner's addresses: none.

## Live smoke (2026-12-31)

`scripts/gate.sh --live <browser.exe> [--sites a,b] [--work dir]` (scripts/smoke/live.mjs): real
sites, signed out, in the windowed browser off-screen, about 3 minutes, needs 2 GB free, network
and a desktop session (node, python with Pillow). release-alpha.sh runs it on the packaged exe
before it tags; `SARKO_SKIP_LIVE=1` skips it. Always SARKO_PORTABLE=1, SARKO_TELEMETRY=0 and a
scratch profile per site, deleted afterwards unless the browser crashed.

- Sites: gemini.google.com, the Instagram login page, a YouTube watch page (muted), maps.google.com,
  wheeler.build/gnar, in the default mode (a process per tab), and the YouTube page and gnar
  again in one process (`youtube-one`, `gnar-one`: `SARKO_PROCESS=0`). All but gnar also get a click and "smoke test" typed into an input over CDP;
  nothing is submitted and nothing signs in.
- FAIL: crash, panic, error dialog, hang, missing selector, click or typing that does not land,
  blank page, flashing. BLOCKED (not a failure): captcha page. YouTube's bot check stopping
  playback is printed (video position, player message), not failed. No retries.
- Flashing: frames read from the window (scripts/stress/winshot.py) about every 150 ms. Either what
  was drawn goes blank and comes back, or over a quarter of the page changes and returns within
  about 1 s. The failing frames are saved as `<work>/<site>/flash-*.png`.
- Every run first proves the detector on built-in `data:` pages: two that must pass (animation;
  splash, blank, content) and three that must fail (blank, blanking, red overlay blinking).
- Limits: a one-vsync flash can fall between samples. Light only: page viewports are always
  `ColorScheme::Light` (engine.rs, chrome/mod.rs, devtools/domains.rs), whatever the browser's theme,
  and there is no switch; dark runs would test the same pages again.

Open (first runs, master 12edd5fd-era build of 2026-12-31 00:37): YouTube FAILS. The thumbnail
appears, the player turns empty white with only the controls for a few frames (0.3-0.6 s), then
video starts. Seen in the last 4 runs, not in the 2 before. Not compared with Edge. It blocks a
release until fixed or skipped.

## Stability stress (2026-12-27)

`node scripts/stress/stress.mjs --exe <browser.exe> --mode <mode> --seed <n> --secs <n> --tabs <n>` drives an off-screen
GPU window over CDP and checks its pixels; runs land in .verify/stress, `node scripts/stress/sum.mjs [filter]`
lists them, `python scripts/stress/sym.py <map> <log>` names the frames of a `CRASH fault` line.
- `click` (4 tabs): clicks while the shown page stalls the engine. alpha-20261227-3: 48 and 14 wrong
  frames in 100 s; now 0 in 3 runs.
- `evict` (8 tabs): a sleeping tab is activated while four others go to sleep. Never woke in 18 of 19;
  now 0 of 168 activations.
- `wake`, `insta`: big sites asleep and awake as fast as they allow. Open: tasks/backlog.md, a full slot.
`scripts/gate/tab-mix.sh <browser.exe>`: tasks/gpu-render.md, "Tab mixing".
