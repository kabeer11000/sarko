# First load: no flash of unstyled content, faster first paint

User report: "page loads and then fonts and stuff change again -- optimize that, rendering
should be really fast even on first loads". Branch `agent/firstload`.

## What was wrong (before)

Per navigation, `engine.rs` did:

1. `document_arrived`: **reset the tab arena at once** (the previous page vanished), parse
   the whole HTML, run every inline/available script, mark the content dirty.
2. The sub-resource requests Blitz queued while parsing were only sent on the **next**
   `pump_network` (one loop iteration later, after the scripts above ran).
3. First paint: Blitz's own gate (`has_pending_critical_resources`) only covers `<link
   rel=stylesheet>` in `<head>`. Not covered: `@import` chains, stylesheets linked from
   `<body>`, **web fonts**. So the first frame showed the page with its head CSS but fallback
   fonts and without imported/body CSS; then each font arrival forced a full restyle and
   relayout of all text (Blitz `load_resource` -> `recascade_subtree` +
   `invalidate_inline_contexts`), visibly swapping fonts and moving content, every time.
4. While Blitz's gate was closed the content area painted nothing (white): new tab and
   navigation both flashed blank.
5. Fonts are discovered only after the stylesheet that declares them is parsed, and those
   requests also waited for the next pump.
6. Every sub-resource arrival marked the content dirty, so each one cost a frame (and a
   resolve), also while nothing could be shown.

## What changed

Files: `spikes/blitz-arena/src/loading.rs` (new: gate, timeline, preload scanner),
`engine.rs` (hooks only; it was already over the 800-line limit, so the logic lives in
loading.rs), `vendor/blitz-dom` (new patch, see below), `bin/bench_parts/firstload.rs` (new
bench suite) + 10 lines in `bin/bench.rs`, `Tab::load` field (bench.rs, sarko_content.rs
constructors).

1. **First-paint gate** (`loading.rs`, `App::check_gate`, `render_content`). After commit the
   document is neither resolved nor painted until:
   - Blitz's render-blocking head stylesheets are in (`has_pending_critical_resources`), and
   - their `@import` chains are in (requests made while a blocking sheet is delivered are
     tagged blocking; Blitz itself does not block on imports), and
   - every web font requested so far whose `unicode-range` covers Latin letters has arrived
     or used up its `font-display` block period: auto/block 3 s, swap/fallback/optional
     100 ms (the spec's "extremely small" period), counted from the font request.
   - Deadline: `FIRST_PAINT_DEADLINE` = 5 s after commit the gate opens regardless; Blitz's
     own block is released with the new `sarko_release_render_blocking` (late sheets still
     apply when they arrive).
   Body stylesheets do not hold first paint (browsers render the content above them), and
   neither do non-Latin font subsets: Blitz fetches every `@font-face` rule, used or not
   (rust-lang.org: 45 faces), so holding for all of them would wait for fonts no text uses.
2. **Previous page stays up** while the gate is closed: `document_arrived` keeps a painted
   page's arena alive in `Tab::load.prev` (the new document gets a fresh slot) and
   `render_content` paints it as it was (no restyle). It is unmapped when the gate opens, or
   on hibernate / close. A new tab shows the blank white initial canvas, never a half-styled
   page. A tab is never hibernated with a held gate (`sleep` calls `load.abandon()`), so a
   snapshot holds nothing of this and revives exactly as before.
3. **Late fonts per spec**: after first paint an `optional` font is never applied and a
   `fallback` font only within 3 s of its request (Blitz's handler gets an error instead of the
   bytes). `swap`/`auto`/`block` fonts still swap in when they arrive late.
4. **Requests go out earlier**:
   - Preload scanner (`scan_preloads`): before the HTML is parsed, a byte scan finds
     `<link rel=stylesheet>` and `<link rel=preload as=style|font>` (skipping comments,
     script/style/template bodies) and requests them; when Blitz asks for the same URL the
     request is adopted (in flight: Blitz's handler gets the response; already arrived: the
     response is delivered on the next pump). Preloaded fonts start one stylesheet round trip
     earlier than Blitz would request them. A preload only holds first paint once Blitz
     adopts it.
   - Parser-discovered requests are sent right after `from_html`, before page scripts run
     (was: the next `pump_network`, after all inline scripts).
   - Fonts and imports requested while a stylesheet is parsed are sent in the same pump (was:
     next loop iteration).
5. **No frames while held**: sub-resource arrivals no longer mark the content dirty while the
   gate is closed (the held frame would be identical); the gate opening does.
6. **Instrumentation**: `Tab::load.t` (`loading::Timeline`) records the per-stage timeline of
   every navigation; `bench --only first` reports it per site, current vs `legacy`.

### vendor/blitz-dom patch (new `[patch.crates-io]` entry, all marked `// sarko patch:`)

- `net.rs`: font requests carry the face's `font-display` and whether its `unicode-range`
  covers Latin letters in private headers (`x-sarko-font-display`, `x-sarko-font-latin`);
  head stylesheet links that block rendering carry `x-sarko-blocking` (`mutator.rs`).
  `TabNet::fetch` -> `loading::classify` strips all three before the request leaves.
- `document.rs`: `BaseDocument::sarko_release_render_blocking()` (deadline).

Other streams that vendor blitz-dom must merge with this copy (it is the unmodified
0.3.0-beta.7 source plus these hunks).

### Checked, no change needed

- `set_viewport` is only called when the size changed; `set_viewport_scroll` does not damage;
  `incremental_layout` is on (Blitz default `true`), so resource arrivals relayout only what
  they damage. Exceptions are Blitz's own: a web font arrival recascades the whole tree and
  invalidates every inline layout (`load_resource` -> `invalidate_inline_contexts`), which is
  why holding first paint for fonts matters.
- The browser loop renders at most once per iteration and the GPU present is vsync-locked:
  frames are already coalesced; the waste was frames while nothing could be shown (item 5).
- UA stylesheet: parsed once (`UserAgentStylesheet::default_sheet`, LazyLock, sealed in the
  statics slot); its cascade data comes from the frozen UA cache (Blitz's UA sheet has no
  viewport-dependent @media, so prewarm's entry matches every tab). Font pack bytes are
  pinned and shared; the per-document `FontContext` registration is inside `parse` (0.5 ms on
  example.com in total, see the table), so no per-tab rebuild worth removing.

## Results

All numbers: `bench --only first` on build VM `sarko-vm4` (Azure Korea Central, 4 vCPU, SSD;
VM numbers, not the owner's machine), release build, median of 3 cold runs (fresh process
per load), CPU renderer, 1100x800. `legacy` = the pre-change pipeline in the same binary
(`loading::set_legacy`), run interleaved with `current`, so both see similar network
conditions. Two full runs (VM reports `.verify/bench/20261213-163230Z` and
`20261213-164035Z`; the second includes the final change, releasing Blitz's block for
script-inserted head stylesheets after first paint). ms since navigation start.

The document response time swings by up to 3x between runs on the same site (network), so
the table also gives **first paint minus document response** (what the engine and the
sub-resources add after the HTML is in).

| site | 1st paint, run A legacy -> current | run B legacy -> current | paint - response, A | paint - response, B | css / fonts applied after paint (legacy -> current) | layout passes after paint, B |
|---|---|---|---|---|---|---|
| example | 193 -> 110 | 52 -> 55 | 28 -> 28 | 19 -> 22 | 0/0 -> 0/0 | 1 -> 1 |
| hn | 1030 -> 866 | 913 -> 625 | 522 -> **275** | 457 -> **183** | 0/0 -> 0/0 | 2 -> 3 |
| wikipedia | 955 -> 800 | 860 -> 787 | 479 -> **335** | 443 -> **395** | 0/0 -> 0/0 | 21 -> 24 |
| mdn | 731 -> 531 | 624 -> 1108 | 521 -> 408 | 432 -> 747 | 0/13 -> **0/0** | 38 -> 35 |
| github | 1311 -> 724 | 1239 -> 844 | 1072 -> **545** | 1029 -> **769** | 1-5/0 -> 3/0 | 17 -> 37 |
| rust-lang | 453 -> 358 | 405 -> 791 | 312 -> 230 | 267 -> 379 | 0/45 -> 0/39-45 | 12 -> 14 |
| panes | 465 -> 434 | 910 -> 1051 | 383 -> 340 | 544 -> 753 | 0/6 -> 0/6 | 5 -> 3 |
| docs.rs | 618 -> 976 | 310 -> 488 | 409 -> 830 | 220 -> 413 | 0/18 -> **0/0** | 5 -> **1** |

Timeline of one current run (run B; response / parse / scripts at commit / first
sub-resource request / blocking css done (n) / fonts done (n) / images done (n) / gate open /
first paint / visually stable):

| site | response | parse | scripts | 1st request | blocking css | fonts | images | gate | 1st paint | visually stable |
|---|---|---|---|---|---|---|---|---|---|---|
| example | 33 | 0.3 | 0.1 | - | - | - | - | 34 | 55 | 81 |
| hn | 442 | 3.7 | 0.2 | 442 | 590 (1) | - | 874 (3) | 591 | 625 | 875 |
| wikipedia | 392 | 24 | 14 | 394 | 688 (2) | - | 1105 (17) | 690 | 787 | 1856 |
| mdn | 361 | 26 | 21 | 362 | 911 (18) | 1013 (13) | 3323 (29) | 1014 | 1108 | 3515 |
| github | 75 | 15 | 0.8 | 77 | 688 (15 of 21) | - | 899 (7) | 729 | 844 | 952 |
| rust-lang | 412 | 1.9 | 13 | 412 | 627 (4) | 1523 (45) | 693 (9) | 751 (swap block over) | 791 | 1398 |
| panes | 298 | 3.9 | 354 | 298 | 794 (2) | 1446 (6) | - | 999 (swap block over) | 1051 | 1622 |
| docs.rs | 75 | 1.5 | 12 | 75 | 138 (3) | 441 (18) | - | 443 | 488 | 489 |

Network stages of the document request (curl from the owner's machine, one cold run, s):
DNS / connect / TLS / first byte / total: example 0.01/0.11/0.23/0.33/0.33, hn
0.04/0.31/0.97/1.24/1.24, wikipedia 0.03/0.14/0.26/0.39/0.59, mdn (301) 0.03/0.13/0.71/0.81,
github 0.02/0.07/0.14/0.67/0.77, rust-lang (301) 0.27/0.30/0.89/1.11, panes
0.36/0.38/0.43/0.66/0.66, docs.rs 0.02/0.15/0.31/0.63/0.64. TLS + first byte dominate every
load, and each sub-resource host costs another connect + TLS (net.rs opens one connection
per concurrent request, HTTP/1.1). HTML parse is 0.3-27 ms and a style+layout pass 2-116
ms: the engine side is small next to the network.

### Reading the numbers

- Sites whose first paint waits only for stylesheets get there earlier, consistently: hn
  -40 to -60%, github -30 to -50%, wikipedia -10 to -30% after the response (preload
  scanner, requests sent before scripts run and in the same pump as the sheet that needs
  them).
- The "page changes again" events (stylesheets and fonts applied after first paint) go to
  zero on the sites with `font-display: auto` web fonts: mdn (13 font swaps) and docs.rs
  (17-18); docs.rs now paints once, fully styled, with 1 layout pass instead of 5-6. The
  price is that first paint waits for those fonts (block period up to 3 s per spec):
  docs.rs +200-400 ms, mdn mixed.
- rust-lang and panes declare `font-display: swap`: per spec those get a 100 ms block, then
  the page paints with fallback fonts and swaps when they arrive (39-45 and 6 swaps), same
  as before. See "remaining" for the one-line policy knob.
- "frames changed after paint" (in the bench report) still counts image pop-in (wikipedia 17
  images, mdn 29), which browsers show the same way.
- github: a page script inserts head stylesheets after load; Blitz marked them
  render-blocking and skipped style, layout and paint until they arrived (blank or stale
  frames). Now released after first paint (`render_content`), so they apply when they arrive;
  visually stable 2353 -> 952 ms in run B.

### An earlier variant that was worse

The first version held first paint for every stylesheet requested before first paint
(including body `<link>`s) and every font (all subsets), and capped image requests at 4
while held. On a slower VM (South India) that made first paint later on 6 of 8 sites (mdn
3.2 -> 6.8 s, github 4.9 -> 6.6 s: 18-21 stylesheets and 13-45 fonts, most never needed
for the first screen) and the image cap delayed images (wikipedia images done 1.8 -> 3.8 s)
without speeding CSS up. Hence the narrower rules above (head links + imports, Latin faces
only, no image cap).

## What remains

- **Network is the cost** (networking stream): every sub-resource host pays its own connect +
  TLS, and concurrent requests to one host open parallel HTTP/1.1 connections (github: 21
  stylesheets, last one at 2.9 s). HTTP/2 multiplexing, connection reuse and a disk cache are
  the big wins left for first load. net.rs has no request priorities; no hint parameter was
  added (an image cap at the engine level was tried and made things worse, see above). If
  net.rs grows a scheduler, `loading::Kind` already says what each request is
  (blocking css / font + font-display / image / other).
- **Streaming HTML** (tried, see "Streaming document loads" below): net.rs delivers the whole body, so neither parsing nor the preload
  scanner can start before the last byte. With a streaming response the scanner could run
  per chunk (it is a pure function of the bytes so far).
- **Fonts Blitz fetches but no text uses**: Blitz requests every `@font-face` source (rust-lang
  45, docs.rs 18) and registers faces ignoring `unicode-range`. Only Latin faces hold first
  paint now, but all of them still cost bandwidth, and each arrival after first paint
  recascades the whole tree. Fetching faces lazily on first use (what browsers do) needs a
  Blitz change in font matching.
- **font-display: swap** sites (rust-lang, panes) still swap fonts after first paint, by spec.
  If the owner prefers no swap at all, raising `SHORT_BLOCK` for `swap` (e.g. to 500 ms) is a
  one-line policy change in loading.rs.
- **Parser-blocking scripts**: classic scripts in `<head>` without async/defer do not hold
  first paint (jsdom runs scripts in order as they arrive and treats async/defer alike); a
  page whose head script restyles the document can still change once after first paint.
- **Image pop-in** (wikipedia 17 images, mdn 29) still relayouts when images without width /
  height attributes arrive; browsers do the same.
- `scripts` at commit rose on some sites (wikipedia 14 -> 38 ms, docs.rs 13 -> 185 ms on the
  4-vCPU VM): requests now run while inline scripts execute and their TLS handshakes compete
  for the CPU. Net effect on first paint is still positive; worth re-checking on 16 cores.

## Gates (VM, release build)

- `cargo test -p sarko`: 23 passed, 4 ignored.
- `browser --selftest`: tab 0 and tab 2 pixels identical to parent across processes (HN tab 1
  differs, by design).
- `browser --selftest --jstest`: 12/12 PASS.
- `cargo test -p blitz-arena --release --lib preload_scan`: pass.

## Streaming document loads (experiment, 2026-12-25): behind SARKO_STREAM, default off

`SARKO_STREAM=preload`: the document request is streamed (`Fetcher::start_streaming`) and the
preload scanner runs over the partial body, now also finding external scripts and images, which
the script loader and Blitz adopt. `SARKO_STREAM=paint`: the same, plus a preview when the body
is still incomplete 150 ms after its first bytes and the stylesheets are in.

Code: `spikes/blitz-arena/src/stream.rs` (new), `loading.rs` (scanner, adoption), `engine.rs`
(hooks), `net.rs` (`Response: Clone`).

**Not an incremental html5ever parse.** The preview is a throwaway document parsed from the
prefix (no scripts, no frames, no history entry; cut before the first parser-blocking script).
The real document is parsed once from the whole body and replaces it, so script order,
document.write, charset sniffing and base URL handling are unchanged, and no parser state
outlives a call. A loading tab refuses to hibernate, as before. Cost: the prefix is parsed
twice, one preview per load, scroll is carried over. A preview skips inline head scripts, so a
page whose script restyles the document can flash.

### Trickled page (deterministic; 2 s body, CSS 150-200 ms; median of 5, ms)

| page | off fcp / load | preload | paint |
|---|---|---|---|
| trickled body | 2528 / 2529 | 2514 / 2547 | **252** / 2338 |
| trickled, blocking head script (no preview) | 2512 / 2525 | 2345 / 2362 | 2631 / 2659 |
| body in one piece (9 runs, interleaved) | 366 / 369 | 366 / 368 | 382 / 384 |

Script order, document.write output, windows-1251 text and applied CSS were identical in all
modes. Script: `C:/sarko-build/lead-scratch/stream/trickle.mjs` (`mid.mjs`: hibernate refused
mid-load, navigation away mid-stream, hibernate/revive after, scroll kept).

### Real network (through a tunnelling proxy, interleaved, median of 5, fcp ms)

| site | off | preload | paint |
|---|---|---|---|
| wikipedia article | 906 | 900 | 878 |
| github repo | 824 | 715 | 708 |
| mdn reference | 814 | 948 | 1002 |
| guardian | 1573 | 885 | 1040 |
| bbc news | 1504 | 1377 | 1376 |

Run-to-run spread is as large as most differences (guardian off: 870-1849). The gain is mostly
the earlier requests; the preview adds little on a fast link. These documents take only 0-250 ms
from first to last byte (curl), which bounds what streaming can win.

### Gate replay (wikipedia, github, mdn, guardian, panes; 3 rounds, `--no-revive`)

Median fcp off / preload / paint: panes 384/489/434, wikipedia 329/303/288, github
434/450/416, guardian 715/957/1053, mdn 354/767/361. No consistent difference: the replay
sends bodies whole, and guardian and mdn swing 2-3x between rounds in every mode. 0 JS errors.
So the fcp gap to Edge in the gate is **not** caused by whole-body delivery.

### Default

Off. It clearly helps only when the body is slow; on real sites it is within noise or modest.
To reconsider: more runs on a quiet machine, a slow-link profile, and the full gate with revive.

### Gates

`--selftest --jstest --jsrevive` with `SARKO_STREAM=paint` (and `SARKO_SM_AUDIT=1`): PASS, js
errors 0. `cargo test -p sarko`: 40 passed, 8 ignored. `preload_scan*`: 3 passed.

## Load event vs Edge (2026-12-25)

The gate said Edge loads faster on all 11 sites (x 11524 vs 625 ms). Two things made it unfair:

- sarko's CDP `Page.loadEventFired` fired at **network idle** (`busy()`: any fetch/XHR or lazy
  `import()` still running), Edge's at the window load event. Fixed in `devtools/cdp.rs`: it
  follows `load_fired` (idle remains the fallback when JavaScript is off).
- `edge.json` references are warm-connection loads from another day. New mode
  `node scripts/gate/run.mjs --load N [--sites a,b]`: both browsers cold (new process and
  profile), interleaved on one replay, medians, `<work>/load.json`. The full gate's `load`
  column still compares against the warm references.

### Root causes fixed

- **Whole lazy import graphs were prefetched**: `scan_imports` listed `import("...")` calls and
  `need_module` recursed, so x.com fetched and compiled 1341 chunks (Edge's archive holds a
  few dozen of them) before `load`. Only static imports are prefetched now.
- **Shadow style promotion on every detach** (reddit: 11.5% of samples): `promote_styles` scans
  every style piece and ran once per node inserted, also off-document. It now runs when a
  connected subtree is detached, or on a connected insert while a piece lacks a carrier.
- **`<base href>`** is honoured for parser-found stylesheets, images, iframes and scripts, link
  load events and the preload scanner (vendor/blitz-dom: `sarko_base`, `sarko_base_url()`).
  Link clicks and the other `doc.url().join` users still ignore it.

### Load, ms: cold, median of 3, replay, loaded machine

| site | sarko before | sarko after | Edge |
|---|---|---|---|
| x | 2333 | 825 | 347 |
| reddit | 4002 | 3471 | 1769 |
| guardian | 1148 | 1104 | 555 |
| github | 1299 | 1076 | 534 |
| bing-images | 2232 | 812 | 483 |
| bing | 2951 | 222 | 212 |
| youtube | 2371 | 1652 | 1983 |
| icon-kitchen | 1365 | 405 | 1128 |
| panes | 799 | 340 | 1256 |
| wikipedia | 575 | 470 | 320 |
| mdn | 997 | 339 | 333 |

"Before" is the same tree without these changes, but already with the old event, measured with
`--load`; the shared build folder also picked up other streams' work in progress between builds.

Tried and dropped: fetching `<link rel=modulepreload>` graphs (github): no load gain on the
replay, and first paint went 355 -> 1030 ms because the whole module graph then ran in one
650 ms task before the first frame. Worth retrying with a real-network profile once a frame is
painted before deferred/module scripts run.

### Still behind Edge (x, reddit, guardian, github, bing-images, wikipedia)

Main thread JavaScript, not network. reddit has single tasks of 1.5 s, forced style resolves
(`getBoundingClientRect` and friends) about 20% of samples; guardian and github have 300-650 ms
script tasks before load; bing-images spends about 20% of its first second creating JS contexts
(cold boot cache in a fresh profile). Next: profile those tasks, paint before deferred scripts.

### Gates

`--selftest`: all pixels identical across processes. `--selftest --jstest`: 117 PASS, 0 FAIL, 0
JS errors. `--selftest --cdp`: 67 PASS, 0 FAIL. `cargo test -p blitz-arena --lib scan`: 5
passed. A CDP check (base href requests, load with a hanging fetch, shadow style promotion)
passed. `bench` was not run.


## Big scripts compile off the page thread (2026-12-26)

YouTube home, cold profile, live, `SARKO_PROF_MAIN`: about 630 ms of the page thread was parsing
the big bundles (plus 60 ms XDR encode); the rest of its JS time is execution and on-call
delazification (about 380 ms, unchanged by this).

`stencil::prefetch` (from `jsdom::script_arrived`): an external classic script of 1 MiB or more
that is not cached is compiled on one of the three `sm-helper` threads, allocating in the tab's
arena; only the XDR (system heap) outlives the job and `eval` decodes it as a cache hit.
`run_scripts` holds that script back (4 ms poll) instead of blocking. `world::drain` (park,
freeze) waits for jobs like any helper task; the arena quiesce hook now takes the slot, because
the navigation releasing the previous page (`render_chrome` -> `Arena::unmap`) otherwise waited
470 ms for the new page's compile. SARKO_OT_MIN=<bytes> overrides the threshold (A/B, tests);
SARKO_SM_TRIM_LOG=1 logs each job.

Desktop (GTX 1070), 15 s from navigation, 4-5 interleaved runs, medians, ms:

| | before | after |
|---|---|---|
| sum of long tasks | 2710 | 1823 |
| longest task | 1119 | 665 |

Not measured: the owner's UHD laptop, total load time, `bench --quick`. Not covered: modules,
inline and iframe scripts. ponytail: jobs share the three helper threads with GC and Ion tasks,
so three big compiles at once would delay those; give compiles their own thread if it shows.

Checks (SARKO_OT_MIN=16384 so test pages take the path): `--selftest`, `--jstest`, `--jsrevive`
pass, SpiderMonkey world audit 0 hits. Arena audit heap hits vary 3-76 between runs both with
and without off-thread compile.

## Modules compile off the page thread too (2026-12-28)

x.com is all ES modules (startup bundles 0.4-1.1 MB), and they were parsed on the page thread.
`script_arrived` now prefetches module sources of 256 KiB or more (no delazification collection to
lose, so lower than the 1 MiB classic threshold; SARKO_OT_MIN overrides both). Module scripts and
import() settling wait while any module job runs. x.com replay, process pinned to 2 CPUs, desktop:

| | before | after |
|---|---|---|
| main-thread module parse samples, 10 s profile (2 runs) | 251, 297 | 50, 50 |
| sum of long tasks, median of 7 | 2529 | 2158 |

The longest task did not improve (median 623 -> 730 ms, runs 165-900). `--jstest` 144 PASS and
`--jsrevive` with SARKO_OT_MIN=16384. Not measured: UHD laptop, `bench --quick`.

## GPU start-up: shader disk cache (2026-12-27)
wgpu 30 has no D3D12 pipeline cache, so vendor/wgpu-hal keeps the DXIL in
`<data>/shader-cache` (src/dx12/sarko_cache.rs; 33 files, 640 KB, cap 32 MB;
`SARKO_SHADER_CACHE=0` turns it off). Start-up stages are logged (`stage <name>: N ms`) and sent
as `session` events. GTX 1070, VM release build with dxcompiler.dll beside the exe, medians of 5:
GPU ready off 1358 ms, cold 1373 ms, warm 603 ms; vello pipelines 574 / 612 / 39 ms.
Remaining: adapter and device ~450 ms. Lazy dxcompiler loading is not worth it (instance 27 ms).
Test: `rustc --edition 2021 --test vendor/wgpu-hal/src/dx12/sarko_cache.rs -o t && ./t`.
Note: VM cross builds find no Windows SDK dxcompiler.dll (build.rs), so they embed none and run
on Vulkan unless `DXC_DLL` is set or the DLL sits beside the exe.

## Launch: lock wait and first pixels (2026-12-28)

Owner's laptop telemetry, per start: total 2600-3600 ms, lock wait 1300-2200, GPU ready
2300-3600, session restore 600-960.

### Cause of the lock wait

`lock wait` is only the wait for `<profile>/lock`, i.e. for another sarko process on the same
profile to die. Not the update check (a thread, after the lock), not an IPC single-instance
check (there is none), and the lock file is empty. A start waits only with `--restarted`
(Restart to update) or, since alpha-20261228-2, while `closing` exists; otherwise it takes the
lock at once or shows "already running". So in the builds up to alpha-20261228-1 a value over a
second was a restart: the old process called `relaunch` and then uploaded telemetry (up to 3 s
per batch) with the profile still locked. 3306aea0 removed the upload. This is from the code;
it was not reproduced with a telemetry-enabled release build, and the numbers have not been
rechecked on the laptop. An antivirus stall in the open itself cannot be ruled out from here:
the stage is now `lock wait restart` for restarts, so the next telemetry tells them apart.

### Changes

- The lock is released once the session and telemetry are on disk, not at process death
  (GPU device, SpiderMonkey and arena teardown took about 90 ms here). Poll 50 -> 10 ms.
- The window shows the tab strip and toolbar (CPU renderer) before the active tab is woken
  (`show_window`, `restore_session_after(strikes, listed)`), so it does not stay empty for
  the 0.6-1 s restore measured on the laptop. Not counted in the restore time.
- New stages `window frame` (ms since process start) and `wake tab`.
- Already in place: GPU bring-up runs on its own thread, the first frames are CPU ones.

### Numbers

`python -I scripts/startup-measure.py <browser.exe> --work <dir> --runs 7`: GTX 1070 desktop,
SSD, release build without tag, telemetry off, 6 tabs (5 local pages), off-screen window,
medians in ms since process creation. `cold` = exe and profile dropped from the file cache.

| launch | tab strip before -> after | page before -> after | lock before -> after |
|---|---|---|---|
| warm | 112 -> 70 | 112 -> 124 | 0 -> 0 |
| cold | 144 -> 72 | 144 -> 154 | 0 -> 0 |
| close, start again (from process start) | 206 -> 81 | 206 -> 131 | 101 -> 11 |
| close, start again (from the close) | 225 -> 99 | 225 -> 149 | |

The early frame costs the page about 10 ms. GPU ready is unchanged (~420 ms warm, ~1040 ms on
the first run of a build: DXC extraction and shader compiles). Restore is only 10-40 ms on this
PC, so the gain from the early frame here is small; the laptop's 600-960 ms is what it is for.

`--selftest`, `--jstest` (151 PASS), `--jsrevive`, `--process` pass. `bench` not run.

### Remaining

- Recheck lock wait, `window frame` and `wake tab` in the laptop's telemetry. `wake tab` says
  whether restore is the revive (rebase after a reboot, HDD page-in) or something else.
- Last frame of the page at launch: paint the active tab into a file at exit, blit it in
  `show_window`. Worth it if `wake tab` stays high; it adds a CPU paint and a write to exit.
- First run after each update compiles shaders (tasks/patches/shipped-shaders.patch is held
  back: broke revive after a DLL update).
- A second launch while the window is still coming up gets "already running" instead of
  focusing it. Process-per-tab mode: not measured.

## Shorter main-thread turns while loading (2026-12-28, later)

Owner's UHD laptop telemetry: script stalls median ~200 ms, input delay median 183 ms, p95 seconds.

### Changed

- Off-thread compile from 128 KiB (classic, was 1 MiB) and 64 KiB (modules, was 256 KiB). The
  first decode of a helper-compiled classic script collects delazifications as a page-thread
  compile would (`stencil::FRESH`), so the cache keeps its benefit (seen on the github replay).
- Input turns (`loading::input`, set by the window thread in ui_window.rs, cleared by
  browser.rs as it takes input): while a press, key or wheel turn waits, `pump_network` stops
  after the current response, `run_scripts` after the current script, and `run_timers` does not
  continue a yielded script list in the same turn. Pointer moves do not cut a slice. A single
  long script is still one task. Windows window thread only.
- Idle GC waits until there has been no input (moves included) for 2 s.

### Measured

Replay, cold profile, process pinned to 4 logical CPUs, desktop shared with other agents, long
tasks in the 12 s after navigation, base = eb5be21b, medians, ms:

| site (runs) | sum base -> new | longest | time over 50 ms |
|---|---|---|---|
| github (5) | 1338 -> 1222 | 470 -> 472 | 903 -> 772 |
| github (6, second set) | 1711 -> 1728 | 539 -> 565 | 1161 -> 1228 |
| x (5) | 1589 -> 1544 | 199 -> 199 | 839 -> 794 |
| youtube (5) | 3727 -> 3583 | 1036 -> 1309 | 2927 -> 3033 |
| youtube (6, second set) | 4045 -> 3942 | 1585 -> 1636 | 3409 -> 3292 |
| guardian (5) | 1000 -> 929 | 375 -> 384 | 650 -> 558 |

**No measurable change in long tasks**: every difference is inside the run-to-run spread (the
two github and youtube sets disagree in sign). OT_MIN 64 / 128 / 256 KiB on github were also
indistinguishable, and youtube's big bundles were already off-thread. Compiles of 100-460 KB
scripts took 40-210 ms each on the loaded machine and no longer run on the page thread, but the
longest tasks are something else (execution, style, layout). The input and GC changes are not
measured: nothing here may send OS input, and CDP input does not pass the window thread.
Not measured: UHD laptop, `bench --quick`.

### Style sheets stay on the page thread

Cost on the github replay (temporary log): the large sheets (125-835 KB) took 24-240 ms each
in Blitz's handler, ~300-900 ms in total on a loaded machine pinned to 4 CPUs (noisy: the same
835 KB sheet took 41 and 242 ms). So it is worth doing, but it is not a small change:

- Atoms are not the blocker: the per-arena table is found from the current slot and locked.
- Needed: a helper job with a drain before snapshot / unmap (`world::push_job` needs a live JS
  world, and style sheets often arrive before one exists); an audit of stylo / selectors /
  cssparser thread-locals and lazy statics first touched on a long-lived helper thread
  (invariant 5); `StylesheetLoader` and `fetch_font_face` call the net provider (`TabNet`)
  during the parse; and `pump_network` assumes synchronous delivery (link `load` events,
  script-blocking sheets, the first-paint gate, `@import` tagging).

### Checks

`--selftest` (pixels identical across processes), `--selftest --jstest` 151 PASS and
`--selftest --jsrevive` with `SARKO_OT_MIN=16384` and `SARKO_SM_AUDIT=1` (world audit 0; arena
audit heap hits vary as on base), lib tests `input_turns` and `stencil`.

Remaining: helper threads are shared with GC and Ion tasks (FIFO), and a world switch drains
every compile; give compiles their own queue if stalls in the laptop's telemetry point there.
`cargo test -p blitz-arena --lib` does not build for Linux (arena_rebase.rs, private imports).

## Frames while a page loads (2026-12-30)

`App::hold_paint` (browser loop, content process, bench drive): after first paint and before the
`load` event, while responses or scripts are queued for the page thread, a content repaint waits
until three times the last frame's style, layout and paint-walk time has passed, at most 100 ms.
Idle thread, loaded page and an active user (input in the last 2 s) paint at once. Chromium's rule
is similar: during load a frame has ordinary priority and is raised once none came for 100 ms
(`main_thread_scheduler_impl.cc`, `kDefaultRenderingStarvationThreshold`).

Measured on the Linux VM (release `bench --child-firstload`, CPU renderer, 4 cores, medians):

| page | layout passes | layout ms | load event ms | first paint ms |
|---|---|---|---|---|
| synthetic (1500 rows, 150 scripts of 4 ms), 3 runs | 67 -> 22 | 199 -> 112 | 1457 -> 1053 | 127 -> 129 |
| youtube.com, 7 runs | 38 -> 40 | 4 -> 4 | 1802 -> 1797 | 427 -> 416 |
| wikipedia article, 5 runs, until load | 5 -> 5 | 25 -> 26 | 353 -> 357 | 266 -> 275 |

Real pages with 1-3 ms frames barely change on that machine: the gain needs expensive frames.
Remains: measure on the UHD laptop.

## Launch: window before the snapshot opens (2026-12-30)

Owner's laptop telemetry: `restore open` median 260 ms to 2.6 s, `window frame` up to 3.5 s. On
the desktop SSD it is 1-6 ms; with the profile on its hard disk (E:) and dropped from the file
cache it is 100-240 ms for 5 hibernated tabs (~25-40 ms per `Hibernated::open`: open, header,
footer, table). The laptop's disk and tab count are not known here.

Change (session.rs): the tabs are listed and painted first, the snapshot files opened after.
`listed` must not create an arena (the slots are claimed by the opens). Same binary and same
session, order switched by a temporary env var, medians of 9 cold launches:

| profile on | shown before -> after | page before -> after |
|---|---|---|
| hard disk | 277 -> 167 | 1220 -> 1220 |
| SSD | 86 -> 80 | 172 -> 167 |

The first tab's page is not faster. `--selftest` and `--selftest --jsrevive` pass.

Tried and dropped: a thread reading the snapshots into the file cache from the first
instruction. No measurable difference on the hard disk (4 variants, 8 runs each).

Where the time goes on a cold hard disk: `wake tab` ~700 ms for a 52 MB snapshot (the disk),
`restore open` ~120 ms, GPU ready ~1.4 s (in parallel, CPU frames meanwhile). Next step if the
laptop's `wake tab` is high: the last frame of the page saved at exit and shown in `show_window`
(see "Remaining" above). Comparing two builds on a hard disk needs care: the same code gave
`wake tab` 1.0 s and 1.5 s from two profiles (file placement on a full disk).

## White flashing during a navigation (2026-12-31)

Head style sheets added after first paint were released only while `first_paint_ms` was set,
and `Load::navigate()` resets it. So while a navigation waited, any script-added sheet made
Blitz paint nothing until it arrived (white frames, alternating with the page). The release now
lives in `check_gate`: with no gate, nothing holds a paint (animation-only frames included).
Local repro (release alpha-20261230-4, GTX 1070): script sets `location.href` to a URL that
never answers and appends a 200 ms sheet every 400 ms; white share of sampled frames went
100/0/100 before, 0 after. A sheet appended every 100 ms from before first paint left the
page white for good before, shows it after. Check: `--selftest --chrome`.
Not covered: iframe documents (their late sheets still blank the frame until they arrive);
script-inserted sheets added before first paint still hold the gate (HTML says they should not).

## A load bar that stays (2026-12-31)

The bar ends at the window `load` event, or after 1.5 s with no document, sub-resource or script
request open (chrome/progress.rs; a new document request starts a new bar). fetch, XHR,
WebSocket, EventSource and import() do not hold it. So it stays only while something both delays
`load` and is requested. Three things did that and do not in browsers: `loading=lazy` images, an
image request the element no longer wants (src removed or changed; it could also land on top of
the new source), and a `<link rel=stylesheet>` removed while loading. Fixed (vendor/blitz-dom
`sarko_images_loading`, `sarko_live_pending_sheets`, `load_image`; jsdom.rs). Checks:
`--selftest --chrome`, each confirmed to fail with its fix disabled.

A load over 30 s now logs what it waits for (slowload.rs, `warn` area `load`, no query strings).

**Not reproduced:** the owner's Instagram report. Signed out, instagram.com/accounts/login,
youtube.com and mail.google.com fire `load` in 2-5 s. Ask for the `load:` lines from the
owner's log. Not covered: a reload loop whose every load completes within 30 s of the chain's
start is only reported if the next navigation follows within 2 s. `bench` not run.

## Launch: no snapshot opened before its tab wakes (2026-12-31)

Laptop telemetry showed `restore open` at 8-16 s. Restore opened every tab's snapshot (header,
footer, table) on the window thread; now it only claims the slot (`Hibernated::deferred`) and
the wake opens the file and checks the stamp. A background rebase after a reboot still runs
(a wake cancels it while queued, waits while running). Process mode no longer starts kept
old engines before the window shows.

Local repro (GTX 1070, profile on the E: hard disk, 6 tabs of ~118 MB, fresh copies, dropped
from the file cache, 3 runs): `restore open` 215 / 470 / 1493 ms -> 1 ms; `wake tab`
3.0-5.5 s -> 2.1-2.2 s; first frame 5.3-11.9 s -> 2.5-5.3 s (GPU start is noisy). The first
revive of a freshly written snapshot took up to 7.5 s once ("revive map"), 2-8 ms after:
probably the virus scanner, not fixed. The laptop's 8-16 s was not reproduced.

Remains: after an update, unusable snapshots of tabs never visited stay on disk until the tab
is woken or closed (before, restore deleted them). `bench` was not run.
