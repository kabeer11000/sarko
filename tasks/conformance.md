# Conformance push (test262 + WPT), started 2026-12-14

Goal: Firefox-level web compatibility, spec by spec (Ladybird LibWeb as the behaviour
reference, Firefox/Chrome to break ties), so sites and attestation scripts (BotGuard) see a
standards-correct environment. Policy: tasks/web-standards.md "Spec discipline".

## Strategy: keep the HDD quiet
- Builds run on the Linux VM (tasks/agents-vm.md); tests run locally on the fetched exe.
- Most Web API code is boot JS embedded with `boot_js!` (spikes/blitz-arena/src/lib.rs).
  `SARKO_BOOT_JS_DIR=<checkout>/spikes/blitz-arena/src` makes a built binary read those files
  from a source folder instead, so JS-only work iterates with zero builds:
  `SARKO_BOOT_JS_DIR=E:/Software/sarko-wt/<stream>/spikes/blitz-arena/src
   <exe> --selftest --wpt fetch/api/`
  A file missing from the folder falls back to the embedded copy.

## Areas and owners
| area | files | WPT dirs |
|------|-------|----------|
| Fetch, Headers, Request, Response, Body, XHR | platform.js (fetch part; to move into webstd/fetch.js) | fetch/api, xhr |
| Streams | new webstd/streams.js | streams |
| DOM core, events | webstd/dom.js, webstd/events.js, prelude.js | dom |
| URL, encoding | webstd/dom.js (URL), webstd/encoding.js | url, encoding |
| HTML APIs | platform.js, forms.js, web.js | html |

## WPT runner (wpt-infra stream)

### Running
```
browser --selftest --wpt [filter] [--wpt-jobs N] [--wpt-shard i/n]
```
Run from a worktree root (tests resolve to `spikes/blitz-arena/tests/wpt` under the cwd).
In Git Bash set `MSYS_NO_PATHCONV=1` when a filter starts with `/`.
- `filter`: comma-separated; a part ending in `/` is a directory prefix (`dom/nodes/,url/`),
  anything else matches anywhere in the test URL (`Headers`).
- `--wpt-jobs N`: N worker processes (`--wpt-child`), fed one test at a time over stdin. Most
  wall time is harness timeouts (10 s each), not CPU: 12-14 jobs on the 8-core desktop is fine.
- A worker that crashes or produces no result 15 s after the page limit (20 s, 70 s for
  `timeout=long`) is killed and replaced; the test is recorded as CRASH / TIMEOUT and the run
  goes on. Each worker gets its own data folder (`<SARKO_DATA>/wpt<k>`).
- `--wpt-shard i/n` (1-based) keeps the directories whose FNV hash falls in shard i
  (a directory never splits), for runs spread over machines or processes.
- Output: one line per test, then a per-directory table and `WPT TOTAL pass/total`.
  `SARKO_WPT_OUT=<file>` writes a wptreport-style JSON (`results[]` with `test`, `status`,
  `message`, `subtests[]`, `duration`).
- Runner self-check: `SARKO_WPT_MANIFEST=sarko-selftest.txt browser --selftest --wpt`
  (expected 1/2: a never-finishing harness is cut off, the next test still runs).
- Code: spikes/blitz-arena/src/webstd/wpt/ (mod.rs supervisor and report, child.rs worker,
  serve.rs static server). Results come from tests/wpt/sarko-testharnessreport.js (served as
  /resources/testharnessreport.js), which writes JSON into `<pre id=__wpt>`.

### Reports and the regression gate
`scripts/wpt/report.py` reads one or more run JSONs (shards merge):
- `report.py table run.json [--depth N]`: markdown table per directory, most failing first.
- `report.py update run.json`: writes `tests/wpt/expect/<top dir>.txt`, the baseline. Only
  non-PASS subtests are listed per test (Gecko metadata style).
- `report.py compare run.json`: lists regressions (a subtest failing that the baseline does
  not list, or a harness status that was OK and is not) and exits 1. New passes are counted;
  commit the updated baseline with the change that made them pass.

Gate for a stream: `SARKO_NO_DISK_CACHE=1 SARKO_WPT_OUT=run.json browser --selftest --wpt <its dirs> --wpt-jobs 8`
then `report.py compare run.json` shows 0 regressions. A few tests are timing-dependent
(scroll, animation frame, timers); rerun a single regressed test before believing it.

### Importing tests
`scripts/wpt/import.sh [upstream commit]` (from a worktree root, needs the VM): sparse-clones
upstream on the VM (~/wpt), builds the upstream MANIFEST.json (`wpt manifest`), runs
`scripts/wpt/select.py`, and copies back only the selected tests plus the files they reference
(transitively; support files over 2 MB skipped). It rewrites tests/wpt except `expect/`,
`.gitattributes` (byte-exact storage) and `sarko-*` (ours). Upstream commit in
tests/wpt/UPSTREAM; today 924ba05a0e31 (2026-12-14). Directories: `DIRS` in select.py.
To add a directory: add it to DIRS, rerun import.sh with the same commit, run it, `update`.

Selection (select.py): testharness tests whose window variant runs off a plain static
server: no worker/sharedworker/serviceworker/shadowrealm variants, no xhtml/svg, no
`.https.`/`.h2.`/`.www.`/`.sub.` names, no `.headers` file (its own or one of a file it loads),
no `.py` reference in the test itself. testdriver tests are included (see below). Left-out
counts per directory and reason: tests/wpt/skipped.txt. Totals at 924ba05a: 8724 selected
test URLs plus 11 hand-picked ones, 5374 left out (2181 worker variants, 672
https/h2/www names, 337 `.sub.`, 1247 `.headers` (own or of a loaded file), 730 Python
handlers, 207 xhtml/svg). MANIFEST-server.txt holds the `.sub.`, `.headers` and Python
ones (2314).
Other streams that need a test select.py leaves out add its URL to
tests/wpt/sarko-manifest-extra.txt; import.sh imports its files and appends it to
MANIFEST.txt (duplicates dropped). Directories go into `DIRS` in select.py.

### wptserve mode (works for one host today)
`scripts/wpt/wptserve.sh` starts upstream `wpt serve` on the VM (our report script swapped
in) and tunnels port 8000 to localhost; then
`SARKO_WPT_SERVER=http://127.0.0.1:8000 browser --selftest --wpt [filter]` runs
tests/wpt/MANIFEST-server.txt (2314 tests that need Python handlers, `.headers` or `.sub.`
on one plain-http host) against it. First results: xhr/ 256/796 subtests (209 files). A partial full run (paused 2026-12-15, 1109 of 1126 tests: the 1106 non-legacy-mb ones plus a 20-test legacy-mb sample, 8 jobs) gave 1420/8555 subtests. The 1192 encoding/legacy-mb decode variants each time out after 60 s (0/1, iframe decode never reports), about 2.5 h at 8 jobs, so leave them out of routine server runs. This run wrote no JSON because it was stopped; rerun with SARKO_WPT_MANIFEST=<list without legacy-mb> to get the per-dir table.
Tests that address `web-platform.test`, `www1.` etc. (cross-origin) need the host rules below;
https tests need the CA too.

Switches in src/net.rs (wpt-infra owns these few lines, marked `wpt-infra:`):
- `SARKO_HOST_RULES="name1,name2=127.0.0.1;name3=10.0.0.2"` resolves those host names to
  that address (`ClientBuilder::resolve`, port 0 = the URL's port is kept; checked in the
  reqwest 0.13 source). For wpt map `web-platform.test`, `not-web-platform.test` and their
  `www.`, `www1.`, `www2.`, `xn--n8j6ds53lwwkrqhv28a.`, `xn--lve-6lad.` subdomains
  (12 names) to 127.0.0.1, and tunnel 8000, 8001 (http) and 8443, 8444 (https).
- `SARKO_EXTRA_CA=<pem>` adds certificates to the root store (wpt's
  `tools/certs/cacert.pem`), parsed with rustls-pki-types' `PemObject::pem_slice_iter`.
- `SARKO_NO_DISK_CACHE=1` makes every request uncacheable (no reads or writes of the HTTP
  disk cache). Use it for every WPT run.
Not wired yet: wptserve.sh tunnels only 8000, and select.py still leaves `.https.`/`.www.`
tests out. Next step: tunnel all four ports, set the two variables, move those tests
into MANIFEST-server.txt and point `SARKO_WPT_SERVER` at `http://web-platform.test:8000`.

### testdriver.js
tests/wpt/sarko-testdriver-vendor.js is served as /resources/testdriver-vendor.js (and copied
over the VM checkout by wptserve.sh). It implements `test_driver_internal.click`,
`send_keys` and `action_sequence` (pointer move/down/up, key down/up, pause and wheel scroll;
the origin can be the viewport, the pointer or an element), and with them `bless`. Calls queue
numeric steps in the page; webstd/wpt/driver.rs reads them between event-loop turns and plays
them through input.rs `App::pointer_*`, `key_*` and `wheel`, the same path as real input.
WebDriver PUA key codes map to key names. Other testdriver calls (set_permission, cookies,
computed role/label, window state, BiDi) still reject with upstream's "not implemented".
action_sequence into other browsing contexts is rejected.
First check, uievents/: 116/485 over 75 files (it was 88/118 over 17 files without
testdriver). The input arrives, but many tests fail on missing engine behaviour:
mouseover/mouseenter are not fired on pointer move (119), AltGraph/CapsLock modifier
state, layerX, getTargetRanges.

### Not done yet (next steps, in payoff order)
- testdriver: set_permission, get_computed_role/label (needs accessibility), multiple
  browsing contexts, touch/pen pointer types (all play as mouse today).
- Worker variants (2181 left out): run `.any.worker.html` once dedicated workers are
  complete (workers stream); the static server would need the worker wrapper
  (`x.any.worker.js` = importScripts testharness + test).
- https (WebCryptoAPI 168 `.https.` tests need a secure context), multi-host: net.rs above.
- Reftests: done (`--wpt-reftest`, tasks/reftest.md); next is importing the testharness
  tests of the Interop CSS dirs (css-flexbox, css-grid, ...) so Interop scores cover them.
- test262 runner: not started.

## Baselines

### Older (2026-12-14, SpiderMonkey, commit c6a27b4, curated 153-file manifest)
- WPT fetch/ (48 files): 361/847. streams/ (25 files): 17/629.
- Branch `streams` (2026-12-14, both engines): streams/ 688/688, fetch/ 605/859 (fetch bodies
  are ReadableStreams).

### Full static baseline (2026-12-15, SpiderMonkey, wpt-infra at master d7cdd00)
**239395 / 300578 subtests (79.6%)** over 8904 test files (testdriver tests included):
7485 files OK, 1284 TIMEOUT, 132 ERROR, 2 CRASH. 58 min at 8 jobs. tests/wpt/expect/*.txt
is this run. Earlier runs: 81804/206835 before testdriver (pre-editing master);
203118/284054 at master 4104b10 (execCommand landed).

Real regressions from 4104b10 to d7cdd00 (200 subtests, plus 51 tests whose harness status
dropped from OK; the rest is the usual lazy-loading/timing noise):
- `d.documentElement is null` on documents made by DOMImplementation/createDocument/
  DOMParser (59 subtests plus harness errors in dom/nodes Document-createAttribute,
  DocumentType-remove, append/prepend-on-Document): a created document lost its root element.
- CSSOM serialization: longhands such as alignment-baseline, orphans, outline-color auto and
  page-break-* no longer parse in inline style (css/cssom/serialize-values 24,
  historical 7), cssom-pagerule selectorText (5), CSSFontFeatureValuesRule.family setter.
- `<area>.host` returns "x" for IDNA inputs (url/toascii 14, url-setters-a-area 2).
- html/semantics/interestfor (tentative) CSS properties gone (62).
- Crash: fetch/api/request/request-clone-readable-stream-body.any.html.

By top directory, most failing subtests first:

| directory | files | pass | total | % | failing | files not OK |
|---|---:|---:|---:|---:|---:|---:|
| html | 3338 | 70341 | 92607 | 76.0 | 22266 | 632 |
| editing | 725 | 102772 | 116235 | 88.4 | 13463 | 13 |
| dom | 731 | 7279 | 12447 | 58.5 | 5168 | 121 |
| url | 44 | 6234 | 9308 | 67.0 | 3074 | 0 |
| web-animations | 144 | 2190 | 4393 | 49.9 | 2203 | 25 |
| input-events | 34 | 1430 | 3366 | 42.5 | 1936 | 2 |
| css | 509 | 4689 | 6615 | 70.9 | 1926 | 52 |
| custom-elements | 214 | 3090 | 4860 | 63.6 | 1770 | 14 |
| IndexedDB | 230 | 540 | 1582 | 34.1 | 1042 | 24 |
| shadow-dom | 365 | 8660 | 9552 | 90.7 | 892 | 23 |
| webaudio | 240 | 694 | 1486 | 46.7 | 792 | 19 |
| fetch | 139 | 1054 | 1770 | 59.5 | 716 | 9 |
| sarko-webgpu | 169 | 4369 | 5026 | 86.9 | 657 | 9 |
| workers | 222 | 192 | 829 | 23.2 | 637 | 92 |
| selection | 178 | 548 | 1143 | 47.9 | 595 | 35 |
| xhr | 149 | 185 | 677 | 27.3 | 492 | 36 |
| uievents | 75 | 175 | 632 | 27.7 | 457 | 28 |
| media-source | 95 | 125 | 579 | 21.6 | 454 | 23 |
| FileAPI | 62 | 446 | 890 | 50.1 | 444 | 11 |
| pointerevents | 238 | 510 | 924 | 55.2 | 414 | 53 |
| compression | 19 | 0 | 319 | 0.0 | 319 | 0 |
| webidl | 44 | 187 | 498 | 37.6 | 311 | 4 |
| resource-timing | 91 | 150 | 398 | 37.7 | 248 | 24 |
| wasm | 88 | 851 | 1025 | 83.0 | 174 | 12 |
| intersection-observer | 159 | 265 | 423 | 62.6 | 158 | 24 |
| streams | 89 | 1409 | 1536 | 91.7 | 127 | 6 |
| webstorage | 54 | 1188 | 1301 | 91.3 | 113 | 24 |
| webmessaging | 121 | 127 | 218 | 58.3 | 91 | 24 |
| navigation-timing | 46 | 274 | 330 | 83.0 | 56 | 19 |
| paint-timing | 59 | 34 | 77 | 44.2 | 43 | 23 |
| console | 12 | 25 | 56 | 44.6 | 31 | 0 |
| encoding | 62 | 18442 | 18469 | 99.9 | 27 | 1 |
| performance-timeline | 50 | 104 | 130 | 80.0 | 26 | 18 |
| eventsource | 17 | 2 | 27 | 7.4 | 25 | 8 |
| resize-observer | 39 | 94 | 115 | 81.7 | 21 | 11 |
| WebCryptoAPI | 2 | 30 | 42 | 71.4 | 12 | 0 |
| hr-time | 10 | 49 | 51 | 96.1 | 2 | 0 |
| clipboard-apis | 5 | 12 | 13 | 92.3 | 1 | 0 |
| user-timing | 36 | 629 | 629 | 100.0 | 0 | 0 |
| **total** | 8904 | 239395 | 300578 | 79.6 | 61183 | |

By second-level directory (top 60 by failing subtests; full list: `report.py table --depth 2`):

| directory | files | pass | total | % | failing | files not OK |
|---|---:|---:|---:|---:|---:|---:|
| html/semantics | 1938 | 4430 | 18595 | 23.8 | 14165 | 396 |
| editing/other | 524 | 5336 | 15975 | 33.4 | 10639 | 9 |
| html/dom | 229 | 60564 | 65434 | 92.6 | 4870 | 18 |
| dom/nodes | 378 | 6212 | 9666 | 64.3 | 3454 | 36 |
| url | 44 | 6234 | 9308 | 67.0 | 3074 | 0 |
| input-events | 34 | 1430 | 3366 | 42.5 | 1936 | 2 |
| html/webappapis | 312 | 1172 | 2468 | 47.5 | 1296 | 61 |
| editing/run | 127 | 95473 | 96758 | 98.7 | 1285 | 0 |
| editing/whitespaces | 26 | 512 | 1654 | 31.0 | 1142 | 0 |
| css/cssom-view | 238 | 1068 | 2166 | 49.3 | 1098 | 41 |
| web-animations/animation-model | 27 | 1744 | 2826 | 61.7 | 1082 | 1 |
| IndexedDB | 229 | 539 | 1581 | 34.1 | 1042 | 24 |
| css/cssom | 271 | 3621 | 4449 | 81.4 | 828 | 11 |
| webaudio/the-audio-api | 239 | 691 | 1479 | 46.7 | 788 | 19 |
| custom-elements | 48 | 364 | 1114 | 32.7 | 750 | 8 |
| sarko-webgpu | 169 | 4369 | 5026 | 86.9 | 657 | 9 |
| html/interaction | 208 | 234 | 843 | 27.8 | 609 | 39 |
| web-animations/interfaces | 44 | 252 | 842 | 29.9 | 590 | 12 |
| dom | 10 | 278 | 824 | 33.7 | 546 | 2 |
| html/infrastructure | 104 | 397 | 927 | 42.8 | 530 | 52 |
| custom-elements/registries | 54 | 2465 | 2975 | 82.9 | 510 | 3 |
| dom/events | 202 | 393 | 890 | 44.2 | 497 | 50 |
| xhr | 131 | 118 | 596 | 19.8 | 478 | 36 |
| html/syntax | 266 | 2999 | 3441 | 87.2 | 442 | 0 |
| media-source | 78 | 124 | 496 | 25.0 | 372 | 18 |
| pointerevents | 209 | 472 | 840 | 56.2 | 368 | 50 |
| editing/plaintext-only | 32 | 1271 | 1609 | 79.0 | 338 | 0 |
| shadow-dom | 70 | 438 | 771 | 56.8 | 333 | 6 |
| custom-elements/reactions | 57 | 213 | 538 | 39.6 | 325 | 0 |
| compression | 19 | 0 | 319 | 0.0 | 319 | 0 |
| web-animations/timing-model | 28 | 88 | 403 | 21.8 | 315 | 11 |
| html/editing | 238 | 543 | 848 | 64.0 | 305 | 33 |
| fetch/api | 85 | 852 | 1154 | 73.8 | 302 | 5 |
| dom/observable | 31 | 2 | 294 | 0.7 | 292 | 6 |
| uievents/mouse | 24 | 74 | 361 | 20.5 | 287 | 10 |
| dom/ranges | 69 | 159 | 426 | 37.3 | 267 | 24 |
| workers/semantics | 25 | 73 | 330 | 22.1 | 257 | 19 |
| selection | 127 | 278 | 497 | 55.9 | 219 | 34 |
| fetch/h1-parsing | 17 | 2 | 204 | 1.0 | 202 | 0 |
| webidl/ecmascript-binding | 42 | 110 | 306 | 35.9 | 196 | 4 |
| shadow-dom/focus-navigation | 126 | 2 | 189 | 1.1 | 187 | 2 |
| resource-timing | 56 | 143 | 322 | 44.4 | 179 | 19 |
| wasm/jsapi | 88 | 851 | 1025 | 83.0 | 174 | 12 |
| selection/contenteditable | 12 | 107 | 252 | 42.5 | 145 | 0 |
| web-animations | 1 | 73 | 218 | 33.5 | 145 | 0 |
| FileAPI/file | 15 | 66 | 207 | 31.9 | 141 | 0 |
| fetch/http-cache | 13 | 0 | 141 | 0.0 | 141 | 0 |
| workers | 94 | 53 | 193 | 27.5 | 140 | 35 |
| workers/modules | 20 | 3 | 122 | 2.5 | 119 | 16 |
| webidl | 2 | 77 | 192 | 40.1 | 115 | 0 |
| webstorage | 54 | 1188 | 1301 | 91.3 | 113 | 24 |
| shadow-dom/reference-target | 16 | 303 | 415 | 73.0 | 112 | 3 |
| FileAPI | 5 | 82 | 193 | 42.5 | 111 | 1 |
| uievents | 4 | 67 | 174 | 38.5 | 107 | 0 |
| intersection-observer | 113 | 232 | 335 | 69.3 | 103 | 20 |
| shadow-dom/focus | 38 | 13 | 113 | 11.5 | 100 | 2 |
| custom-elements/form-associated | 26 | 5 | 98 | 5.1 | 93 | 2 |
| selection/bidi | 8 | 53 | 142 | 37.3 | 89 | 0 |
| shadow-dom/untriaged | 54 | 168 | 251 | 66.9 | 83 | 2 |
| workers/interfaces | 50 | 36 | 118 | 30.5 | 82 | 5 |
| **total** | 8904 | 239395 | 300578 | 79.6 | 61183 | |

### WebGPU CTS subset (2026-12-15, gpu-apis, GTX 1070 Vulkan, release build)
`tests/wpt/sarko-webgpu/` holds gpuweb/cts 4bb3570b7ec5 built for WPT (`scripts/wpt/webgpu-cts.sh`):
26 spec files (adapter/device, buffers and mapping, labels, uncaptured errors, idl constants,
basic rendering, createBuffer/createTexture/createBindGroup validation), one manifest URL per
CTS test (169) in sarko-manifest-extra.txt. Run: `browser --selftest --wpt sarko-webgpu
--wpt-jobs 6` (2-4 min); baseline `expect/sarko-webgpu.txt`.
- Per-spec URLs, before the module fixes: 132/1762 (dynamic import() and inline-module order
  were broken, every page timed out).
- Per-test URLs: 975/4077 -> 4149-4220 of ~4850 subtests (85-86%) after buffer/texture usage
  validation, requestDevice limit checks, synchronous mapAsync validation, WebIDL error types,
  adapter consumption and the long harness timeout.
- Left: ~620 NOTRUN in createTexture/createBindGroup tests that need more than 60 s at ~50 ms
  per case (the count varies by run and job count), external textures, render bundles,
  mappedAtCreation on invalid buffers, ArrayBuffer detach on postMessage.

### Khronos WebGL conformance subset (2026-12-15, gpu-apis, GTX 1070, release build)
`tests/wpt/sarko-webgl/` holds KhronosGroup/WebGL 39443210f7f8 sdk/tests (js/, resources/ and
conformance/{rendering,state,buffers,canvas,context,textures/misc},
conformance2/{rendering,state,buffers}; `scripts/wpt/webgl-conformance.sh`), with an adapter
prepended to js/js-test-pre.js that turns testPassed/testFailed into runner subtests. One
manifest line per page (235). Run: `browser --selftest --wpt sarko-webgl --wpt-jobs 8`
(about 3 min); baseline `expect/sarko-webgl.txt`.
- Before WebGL: 6/246 (no context; most pages timed out).
- WebGL 2/1 on wgpu: 20695/22399 subtests (92.4%): conformance/buffers 252/257, canvas
  662/846, context 1210/1274, rendering 980/987, state 659/665, textures/misc 11112/11411;
  conformance2/buffers 1603/1687, rendering 4123/5173, state 94/99.
- Biggest failure groups: drawImage of a WebGL canvas into a 2D canvas, 16-bit and float
  texture conversions, copyTexImage format validation, conformance2/rendering blit and
  multisample cases (tasks/gpu-apis.md, WebGL ponytail limits).

### wptserve baseline (2026-12-15, master 4104b10, MANIFEST-server.txt without legacy-mb)
**1958 / 6495 subtests** over 1122 files, 8 jobs, one plain-http host. Cross-origin and
https tests still fail until the host rules and CA are wired in (see above).

| directory | files | pass | total | % | failing | files not OK |
|---|---:|---:|---:|---:|---:|---:|
| fetch/metadata | 34 | 0 | 783 | 0.0 | 783 | 18 |
| fetch/api | 93 | 456 | 1196 | 38.1 | 740 | 21 |
| html/semantics | 263 | 149 | 847 | 17.6 | 698 | 146 |
| xhr | 209 | 303 | 807 | 37.5 | 504 | 21 |
| encoding | 9 | 572 | 813 | 70.4 | 241 | 0 |
| resource-timing | 38 | 9 | 191 | 4.7 | 182 | 17 |
| html/syntax | 142 | 85 | 221 | 38.5 | 136 | 67 |
| fetch/content-type | 2 | 21 | 152 | 13.8 | 131 | 1 |
| fetch/redirect-navigate | 2 | 0 | 121 | 0.0 | 121 | 2 |
| html/infrastructure | 17 | 37 | 158 | 23.4 | 121 | 7 |
| workers/modules | 4 | 0 | 96 | 0.0 | 96 | 4 |
| custom-elements/form-associated | 2 | 4 | 96 | 4.2 | 92 | 2 |
| fetch/orb | 12 | 98 | 148 | 66.2 | 50 | 4 |
| webaudio/the-audio-api | 50 | 0 | 50 | 0.0 | 50 | 31 |
| html/dom | 22 | 4 | 52 | 7.7 | 48 | 11 |
| eventsource | 47 | 22 | 69 | 31.9 | 47 | 21 |
| html/webappapis | 13 | 10 | 55 | 18.2 | 45 | 5 |
| fetch/nosniff | 5 | 21 | 64 | 32.8 | 43 | 0 |
| fetch/origin | 1 | 0 | 43 | 0.0 | 43 | 1 |
| dom/nodes | 10 | 23 | 60 | 38.3 | 37 | 0 |
| fetch/corb | 13 | 47 | 75 | 62.7 | 28 | 5 |
| navigation-timing | 12 | 0 | 24 | 0.0 | 24 | 10 |
| resource-timing/initiator-type | 7 | 7 | 31 | 22.6 | 24 | 3 |
| fetch/cross-origin-resource-policy | 7 | 16 | 38 | 42.1 | 22 | 2 |
| intersection-observer | 5 | 0 | 20 | 0.0 | 20 | 5 |
| webmessaging | 18 | 1 | 21 | 4.8 | 20 | 18 |
| fetch/content-length | 3 | 19 | 38 | 50.0 | 19 | 1 |
| fetch/security | 2 | 1 | 20 | 5.0 | 19 | 2 |
| workers | 3 | 1 | 18 | 5.6 | 17 | 3 |
| html/user-activation | 12 | 0 | 14 | 0.0 | 14 | 5 |
| **total** | 1122 | 1958 | 6495 | 30.1 | 4537 | |

### Top failure clusters (root-cause guesses, from the 81804/206835 run)
Counts are failing subtests that share a message, from that run; clusters 1 (execCommand), 4
(shadow DOM serialization) and parts of 2 and 5 have since been worked on by streams.
1. **execCommand and editing (about 45k: editing/run, editing/other, selection)**:
   `document.execCommand` is missing ("is not a function", 7.3k; editing/run reports it as
   "An exception must not be thrown", 31k). Needs execCommand and
   queryCommandState/Value/Enabled/Supported on top of Selection/Range. Also
   `Selection.addRange` with several ranges (933) and selection/contenteditable 0/226.
2. **Attribute reflection (about 15k, html/dom)**: ARIA reflection (`ariaChecked` etc., 13k in
   aria-attribute-reflection*) and reflected IDL attributes missing on HTML elements (getters
   return undefined: reflection-embedded/forms/obsolete). A table-driven or generated
   reflection layer (bindings stream) fixes this in bulk.
3. **TextDecoder labels (about 7k, encoding/)** [fixed 2026-12-15 by the encoding stream:
   encoding/ 18382/18403, tasks/encoding.md]: only a few encodings are known. ISO-8859-x,
   windows-125x, KOI8-R/U, macintosh, x-mac-cyrillic, IBM866, gb18030/gbk and big5 throw "label
   is invalid". Use encoding_rs for every WHATWG encoding (the master plan already plans it).
   encoding/legacy-mb-tchinese big5-encode-form (6.4k NOTRUN) also needs form submission that
   encodes with the document's charset. The legacy multi-byte decode tests rely on `.headers`
   charsets and are now in MANIFEST-server.txt.
4. **Declarative shadow DOM and HTML serialization (about 8k, shadow-dom/declarative)**:
   `setHTMLUnsafe` (3.9k), `getHTML` (380), `Document.parseHTMLUnsafe`, and parsing of
   `<template shadowrootmode>`.
5. **DOM core gaps (dom/nodes, 5.3k failing)**: `createProcessingInstruction` is missing (harness
   errors in selection/ and dom/); constructors throw "Illegal constructor" (30 files abort);
   the `webkitMatchesSelector` alias is missing (591); `getElementsByTagNameNS` is missing on
   elements; the base URL of cloned documents is wrong (851 "Invalid URL").
6. **Custom elements (3.8k)**: `customElements.define` accepts invalid names (1951); scoped
   registries (tentative) are missing; reactions/ is at 11%.
7. **URL on `<a>`/`<area>` (about 2k of url/)**: HTMLHyperlinkElementUtils is incomplete
   (`username`/`password` undefined, href setters), plus IDNA/UTS46 gaps (IdnaTestV2 1919/2676,
   toascii 506/784).
8. **Blob / FileAPI (about 1.5k)**: Blob constructor conversions, the FileReader state machine
   (888 "did not throw"), and Blob.stream, which needs ReadableStream (fixed on master by streams).
9. **CSSOM (2.1k)**: CSSStyleSheet/CSSRule interface attributes are undefined (1.1k); insertRule
   throws the wrong error type (935: it must throw a SyntaxError DOMException); the cssom-view
   scroll APIs (smooth scrolling, scroll events, scrollIntoView) fail on about 600, mostly as
   timeouts.
10. **IndexedDB (906)**: cursor update/value plumbing (941 undefined values), key injection,
    error attributes.
11. **Timeouts (1251 files)**: html/semantics 364 (load events of iframe/img/object/link,
    navigations from form submission, script loading order), html/infrastructure 65,
    html/webappapis 57, editing/run 65 (execCommand), css/cssom-view 47 (scroll events).
    A missing event usually shows up as a 10 s TIMEOUT, not a FAIL.
12. **Crashes (15 files after the merge, adding dom/nodes/Document-cloneNode-about-base-url.window and the-video-element/video-loading-load-preload-auto-deferred; real engine bugs, the worker process died)**: navigated or discarded
    iframes (dom/events/event-listener-not-fully-active-{adopted-node,navigated},
    dom/traversal/TreeWalker-acceptNode-filter-cross-realm-null-browsing-context,
    web-animations/interfaces/Animatable/getAnimations-iframe,
    html/infrastructure/urls/base-url/matches-about-blank-base-url.window,
    xhr/open-url-multi-window-{2,3}); edge cases in `<template>` parsing
    (html/semantics/scripting-1/the-template-element/template-for/{template-for-eof,
    template-for-navigateerror-dynamic-markup-insertion},
    html/syntax/parsing/template/creating-an-element-for-the-token/template-owner-document);
    document.open with type text/plain
    (html/webappapis/dynamic-markup-insertion/opening-the-input-stream/type-argument-plaintext.window);
    eventsource/eventsource-constructor-non-same-origin.window;
    resource-timing/render-blocking-status-link.
13. **Smaller and cheap**: compression 0/319 (CompressionStream/DecompressionStream are
    missing), dom/observable 0/259 (Observable is missing; tentative), "ReadableStream is not
    defined" in fetch (fixed on master), OfflineAudioContext is missing (webaudio).

## triage2 (2026-12-15): Web Animations, input events, UI events
Details: tasks/triage2.md. web-animations 2190/4393 -> 3225/3617 (total drops: unsupported
properties are no longer generated as subtests), input-events 1430/3366 -> 2435/3366,
uievents 175/632 -> 302/670. Baselines updated.

### Reftest baseline (2026-12-15, reftest stream, CPU renderer, 9908 tests)
**5288 / 9908 (53.4%)**, 26 min at 8 jobs: `browser --selftest --wpt --wpt-reftest --wpt-jobs 8`
(tasks/reftest.md: how it works, failure clusters). Baselines: expect/<top>.reftest.txt.
The 11 requested directories plus every Interop-labelled reftest elsewhere:

| directory | files | pass | total | % | failing | files not OK |
|---|---:|---:|---:|---:|---:|---:|
| css/css-grid | 1836 | 780 | 1836 | 42.5 | 1056 | 1056 |
| css/css-text | 1656 | 1032 | 1656 | 62.3 | 624 | 624 |
| css/css-transforms | 778 | 468 | 778 | 60.2 | 310 | 310 |
| css/css-images | 465 | 182 | 465 | 39.1 | 283 | 283 |
| css/css-borders | 385 | 113 | 385 | 29.4 | 272 | 272 |
| css/css-view-transitions | 206 | 4 | 206 | 1.9 | 202 | 202 |
| css/css-fonts | 367 | 187 | 367 | 51.0 | 180 | 180 |
| css/css-contain | 367 | 196 | 367 | 53.4 | 171 | 171 |
| css/css-backgrounds | 599 | 429 | 599 | 71.6 | 170 | 170 |
| css/css-flexbox | 1027 | 865 | 1027 | 84.2 | 162 | 162 |
| css/css-position | 261 | 99 | 261 | 37.9 | 162 | 162 |
| css/css-display | 226 | 96 | 226 | 42.5 | 130 | 130 |
| html/rendering | 343 | 214 | 343 | 62.4 | 129 | 129 |
| css/css-writing-modes | 129 | 8 | 129 | 6.2 | 121 | 121 |
| html/dom | 93 | 0 | 93 | 0.0 | 93 | 93 |
| css/css-masking | 220 | 133 | 220 | 60.5 | 87 | 87 |
| css/selectors | 89 | 6 | 89 | 6.7 | 83 | 83 |
| css/css-sizing | 173 | 96 | 173 | 55.5 | 77 | 77 |
| css/css-anchor-position | 77 | 1 | 77 | 1.3 | 76 | 76 |
| css/motion | 59 | 3 | 59 | 5.1 | 56 | 56 |
| html/semantics | 47 | 10 | 47 | 21.3 | 37 | 37 |
| css/filter-effects | 60 | 31 | 60 | 51.7 | 29 | 29 |
| css/css-conditional | 26 | 2 | 26 | 7.7 | 24 | 24 |
| css/css-scroll-snap | 19 | 1 | 19 | 5.3 | 18 | 18 |
| css/css-shapes | 16 | 0 | 16 | 0.0 | 16 | 16 |
| css/mediaqueries | 41 | 32 | 41 | 78.0 | 9 | 9 |
| css/css-text-decor | 13 | 5 | 13 | 38.5 | 8 | 8 |
| css/css-values | 12 | 4 | 12 | 33.3 | 8 | 8 |
| css/css-viewport | 25 | 20 | 25 | 80.0 | 5 | 5 |
| css/css-cascade | 20 | 16 | 20 | 80.0 | 4 | 4 |
| css/css-color | 190 | 186 | 190 | 97.9 | 4 | 4 |
| css/css-shadow | 5 | 2 | 5 | 40.0 | 3 | 3 |
| html/editing | 4 | 1 | 4 | 25.0 | 3 | 3 |
| css/CSS2 | 15 | 13 | 15 | 86.7 | 2 | 2 |
| shadow-dom/focus | 3 | 1 | 3 | 33.3 | 2 | 2 |
| css/css-multicol | 1 | 0 | 1 | 0.0 | 1 | 1 |
| css/css-nesting | 15 | 14 | 15 | 93.3 | 1 | 1 |
| css/css-overflow | 12 | 11 | 12 | 91.7 | 1 | 1 |
| custom-elements/form-associated | 1 | 0 | 1 | 0.0 | 1 | 1 |
| css/css-lists | 1 | 1 | 1 | 100.0 | 0 | 0 |
| css/css-pseudo | 1 | 1 | 1 | 100.0 | 0 | 0 |
| css/css-scrollbars | 7 | 7 | 7 | 100.0 | 0 | 0 |
| css/css-ui | 17 | 17 | 17 | 100.0 | 0 | 0 |
| css/cssom | 1 | 1 | 1 | 100.0 | 0 | 0 |
| **total** | 9908 | 5288 | 9908 | 53.4 | 4620 | |

### Interop focus areas (report.py interop, 2026-12-15)
wpt.fyi scoring: a test scores its passing fraction (reftest 0/1), an area the mean over its
tests, a year the mean over the areas that count. Results: all expect/ baselines (testharness
and reftest). Tests we do not import score 0; `run` is coverage, `run score` the score over
the tests we ran. Areas from wpt.fyi interop-data.json, labels from wpt-metadata
(tests/wpt/interop/, scripts/wpt/interop.sh). Only the areas that count are listed here;
`report.py interop` also prints the carried-over ones.

#### Interop 2023

| focus area | tests | run | score % | run score % |
|---|---:|---:|---:|---:|
| Transforms | 751 | 675 | 55.5 | 61.8 |
| Scrolling | 109 | 32 | 3.7 | 12.7 |
| Subgrid | 75 | 64 | 18.7 | 21.9 |
| Color Spaces and Functions | 210 | 183 | 82.4 | 94.5 |
| Containment | 474 | 395 | 41.8 | 50.1 |
| Container Queries | 121 | 24 | 1.7 | 8.3 |
| Border Image | 76 | 49 | 5.3 | 8.2 |
| Masking | 352 | 220 | 37.8 | 60.5 |
| Pointer and Mouse Events | 42 | 40 | 20.6 | 21.7 |
| Flexbox | 1135 | 823 | 63.8 | 88.0 |
| Font Feature Detection and Palettes | 55 | 44 | 40.0 | 50.0 |
| Forms | 230 | 182 | 32.3 | 40.9 |
| Grid | 1042 | 545 | 43.4 | 82.9 |
| :has() | 38 | 6 | 0.0 | 0.0 |
| Inert | 19 | 0 | 0.0 | - |
| CSS Math Functions | 39 | 0 | 0.0 | - |
| Media Queries 4 | 49 | 41 | 65.3 | 78.0 |
| Modules | 48 | 12 | 0.3 | 1.4 |
| Motion Path | 94 | 59 | 3.2 | 5.1 |
| Offscreen Canvas | 1711 | 1 | 0.0 | 0.0 |
| Custom Properties | 15 | 0 | 0.0 | - |
| CSS Pseudo-classes | 92 | 83 | 6.5 | 7.2 |
| URL | 25 | 14 | 40.5 | 72.4 |
| Web Codecs (video) | 66 | 0 | 0.0 | - |
| Web Compat 2023 | 88 | 84 | 46.1 | 48.3 |
| Web Components | 89 | 85 | 15.7 | 16.4 |
| **Interop 2023 score** (mean of 26 areas) | | | **24.0** | |

#### Interop 2024

| focus area | tests | run | score % | run score % |
|---|---:|---:|---:|---:|
| Pointer and Mouse Events | 42 | 40 | 20.6 | 21.7 |
| Custom Properties | 15 | 0 | 0.0 | - |
| URL | 25 | 14 | 40.5 | 72.4 |
| Accessibility | 42 | 3 | 0.4 | 6.2 |
| Text Directionality | 100 | 100 | 0.0 | 0.0 |
| Declarative Shadow DOM | 11 | 11 | 55.2 | 55.2 |
| font-size-adjust | 25 | 18 | 20.0 | 27.8 |
| IndexedDB | 192 | 136 | 18.4 | 26.0 |
| Layout | 2252 | 1432 | 52.8 | 83.1 |
| CSS Nesting | 39 | 20 | 41.0 | 80.0 |
| Popover | 43 | 41 | 7.1 | 7.4 |
| Relative Color Syntax | 20 | 16 | 75.0 | 93.8 |
| Scrollbar Styling | 49 | 18 | 34.7 | 94.4 |
| @starting-style & transition-behavior | 12 | 0 | 0.0 | - |
| text-wrap: balance | 17 | 5 | 17.6 | 60.0 |
| requestVideoFrameCallback | 6 | 0 | 0.0 | - |
| HTTPS URLs for WebSocket | 7 | 0 | 0.0 | - |
| **Interop 2024 score** (mean of 17 areas) | | | **22.6** | |

#### Interop 2025

| focus area | tests | run | score % | run score % |
|---|---:|---:|---:|---:|
| Pointer and mouse events | 42 | 40 | 20.6 | 21.7 |
| Layout | 2252 | 1432 | 52.8 | 83.1 |
| CSS anchor positioning | 234 | 77 | 0.4 | 1.3 |
| backdrop-filter | 69 | 60 | 44.9 | 51.7 |
| Core Web Vitals | 117 | 0 | 0.0 | - |
| <details> element | 46 | 39 | 28.4 | 33.5 |
| Modules | 30 | 13 | 13.9 | 32.1 |
| Navigation API | 378 | 0 | 0.0 | - |
| Remove mutation events | 1 | 1 | 100.0 | 100.0 |
| @scope | 29 | 4 | 3.4 | 25.0 |
| scrollend event | 28 | 28 | 0.9 | 0.9 |
| Storage Access API | 22 | 0 | 0.0 | - |
| text-decoration | 16 | 0 | 0.0 | - |
| URLPattern | 12 | 0 | 0.0 | - |
| View Transition API | 263 | 206 | 1.5 | 1.9 |
| WebAssembly | 12 | 6 | 30.8 | 61.7 |
| Web compat | 82 | 30 | 25.9 | 70.7 |
| WebRTC | 11 | 0 | 0.0 | - |
| Writing modes | 167 | 142 | 9.6 | 11.3 |
| **Interop 2025 score** (mean of 19 areas) | | | **17.5** | |

## Post-editing-merge regression fixes (regfix stream, 2026-12-15)
A WPT compare after merging editing (7467570) flagged three tests. Fixes (branch `regfix`):
- **dom/nodes/case.html** `getElementsByTagName a:ABC/a:Abc` (also `ABC`/`Abc`): already failing
  in the baseline, not an editing regression. Root cause: blitz-dom's Stylo glue
  (`vendor/blitz-dom/src/stylo/dom.rs` `is_html_element_in_html_document`) returned true for
  every element, so selectors (getElementsByTagName goes through querySelectorAll) lowercased
  the name for SVG/foreign elements too. Now true only for HTML-namespace elements. 92 -> 96/285.
- **Document.body.html** "Setting document.body to a new body element": the editing stream's
  `asDocument` (webstd/selection.js) made `body` a getter only, so the assignment was dropped.
  Implemented the HTML getter (body or frameset child of the html root) and setter (replace, or
  append to the document element, HierarchyRequestError otherwise). 11 -> 23/26; the remaining 3
  are the main `document.body` setter not throwing and HTMLFrameSetElement missing.
- **dialog-canceling.html** CRASH at `Node::inline_root_ancestor` (`with(id).unwrap()`): layout
  reconstruction re-parents only the children it keeps. Collapsed whitespace, and the whitespace
  inside a whitespace-only anonymous block that construction drops, kept `layout_parent` pointing
  at a freed anonymous block (slab keys are versioned, so `with` panicked). The editing caret
  (`editing/caret.rs` `to_blitz`) walks such nodes every frame; here the trailing whitespace of
  a dialog after `button.remove()`. Fix: `resolve_layout_children` clears `layout_parent` of the
  container's children before collecting (collection sets it again for those kept), and
  `DocumentMutator::remove_node` clears it on detach. The test now runs (OK, fails on
  `sendEscKey` from close-watcher helpers not being defined).
  ponytail: hoisted children of display:contents that are left out are not cleared; clear
  recursively through contents nodes if that crash site shows up again.
- Compare vs baseline: dom/nodes 0 regressions (+177 new passes vs the 12-15 baseline),
  html/dom 0 (+38), html/semantics/interactive-elements 0.

## triage1 stream (2026-12-15): url/ and html/ timeouts
Details and remaining work: tasks/triage1.md. Run: url-patched release exe, boot JS from the
branch (SARKO_BOOT_JS_DIR), 6-8 jobs, under load from other agents.
| directory | before (expect/) | after | regressions |
|---|---:|---:|---:|
| url | 6234 / 9308 | 9175 / 9308 | 0 |
| dom (JS changes: baseURI, URL) | 7279 / 12447 | 8070 / 14158 | 0 (baseline predates master drift) |
| fetch, xhr, FileAPI | baseline | +6 | 2 expected (xhr: `www1.127.0.0.1` is an invalid host, open() now throws) |
| html (JS changes only) | 70341 / 92607 | 70440 / 92571 | 0 real: interestfor CSS (known master regression) and lazy-image/render-blocking flakes reproduce on master |
Head build (master merged; `<style>` load event, javascript: iframe src): html/semantics/
document-metadata, the-iframe-element, dom/render-blocking, execution-timing: +35 subtests,
0 regressions after reruns (iframe lazy/sandbox-history and sheet-with-disconnected-style
fail on master's exe too). url/failure.html times out under machine load (225 iframes; see
tasks/triage1.md); it passes on a quiet machine. html/ baseline not updated (no full run of
the head build: the machine was too loaded for a 3338-file run).
Root causes fixed: see tasks/triage1.md (URL Standard domain parser in vendor/url, document
base URL and `<base>`, HTMLHyperlinkElementUtils, URL validation in XHR/beacon/Location/open,
one URLSearchParams).
