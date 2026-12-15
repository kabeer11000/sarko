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
- Reftests (`--wpt-reftest`, CPU renderer, fuzzy matching): not started.
- test262 runner: not started.

## Baselines

### Older (2026-12-14, SpiderMonkey, commit c6a27b4, curated 153-file manifest)
- WPT fetch/ (48 files): 361/847. streams/ (25 files): 17/629.
- Branch `streams` (2026-12-14, both engines): streams/ 688/688, fetch/ 605/859 (fetch bodies
  are ReadableStreams).

### Full static baseline (2026-12-15, SpiderMonkey, wpt-infra after merging master 81a7e2a)
**81804 / 206835 subtests (39.6%)** over 6836 test files: 5461 files OK, 1248 TIMEOUT, 111 ERROR,
15 CRASH. The run took 59 min at 8 jobs. The baseline is tests/wpt/expect/*.txt. Before the merge it was
80331/206239. Comparing the two runs with `report.py compare` gives 24 regressions,
mostly timing-dependent (lazy-loading img/iframe, webmessaging event.source, lastModified),
and 1973 new passes, mostly streams.
The timeouts are real, not load: 149 of 150 sampled TIMEOUT tests timed out again at 6 jobs.

By top directory, most failing subtests first:

| directory | files | pass | total | % | failing | files not OK |
|---|---:|---:|---:|---:|---:|---:|
| editing | 292 | 3463 | 46498 | 7.4 | 43035 | 84 |
| html | 2608 | 51235 | 85271 | 60.1 | 34036 | 568 |
| encoding | 62 | 3870 | 18401 | 21.0 | 14531 | 11 |
| shadow-dom | 188 | 455 | 8886 | 5.1 | 8431 | 20 |
| dom | 621 | 5082 | 11484 | 44.3 | 6402 | 94 |
| custom-elements | 210 | 822 | 4627 | 17.8 | 3805 | 55 |
| url | 44 | 5579 | 9232 | 60.4 | 3653 | 0 |
| css | 503 | 2098 | 4252 | 49.3 | 2154 | 69 |
| web-animations | 141 | 2022 | 4172 | 48.5 | 2150 | 27 |
| IndexedDB | 230 | 470 | 1376 | 34.2 | 906 | 23 |
| webaudio | 237 | 694 | 1482 | 46.8 | 788 | 19 |
| selection | 136 | 50 | 781 | 6.4 | 731 | 33 |
| fetch | 139 | 1050 | 1768 | 59.4 | 718 | 14 |
| workers | 222 | 193 | 826 | 23.4 | 633 | 92 |
| xhr | 148 | 125 | 481 | 26.0 | 356 | 38 |
| FileAPI | 62 | 371 | 712 | 52.1 | 341 | 11 |
| media-source | 94 | 91 | 431 | 21.1 | 340 | 22 |
| compression | 19 | 0 | 319 | 0.0 | 319 | 0 |
| resource-timing | 89 | 6 | 314 | 1.9 | 308 | 27 |
| webidl | 44 | 110 | 340 | 32.4 | 230 | 4 |
| intersection-observer | 156 | 128 | 327 | 39.1 | 199 | 23 |
| wasm | 88 | 849 | 1025 | 82.8 | 176 | 11 |
| streams | 89 | 1115 | 1252 | 89.1 | 137 | 9 |
| user-timing | 36 | 60 | 181 | 33.1 | 121 | 8 |
| webstorage | 54 | 1186 | 1301 | 91.2 | 115 | 24 |
| webmessaging | 121 | 124 | 218 | 56.9 | 94 | 26 |
| navigation-timing | 44 | 52 | 123 | 42.3 | 71 | 22 |
| performance-timeline | 50 | 5 | 74 | 6.8 | 69 | 18 |
| pointerevents | 14 | 308 | 352 | 87.5 | 44 | 3 |
| uievents | 17 | 88 | 118 | 74.6 | 30 | 2 |
| eventsource | 17 | 2 | 27 | 7.4 | 25 | 8 |
| resize-observer | 35 | 36 | 60 | 60.0 | 24 | 9 |
| input-events | 3 | 7 | 29 | 24.1 | 22 | 0 |
| console | 7 | 7 | 24 | 29.2 | 17 | 0 |
| WebCryptoAPI | 2 | 30 | 42 | 71.4 | 12 | 0 |
| hr-time | 10 | 10 | 17 | 58.8 | 7 | 1 |
| clipboard-apis | 4 | 11 | 12 | 91.7 | 1 | 0 |
| **total** | 6836 | 81804 | 206835 | 39.6 | 125031 | |

By second-level directory (top 60 by failing subtests; full list: `report.py table --depth 2`):

| directory | files | pass | total | % | failing | files not OK |
|---|---:|---:|---:|---:|---:|---:|
| editing/run | 118 | 3409 | 43397 | 7.9 | 39988 | 65 |
| html/dom | 227 | 43155 | 65419 | 66.0 | 22264 | 21 |
| html/semantics | 1593 | 3641 | 12470 | 29.2 | 8829 | 380 |
| shadow-dom/declarative | 57 | 121 | 7795 | 1.6 | 7674 | 12 |
| encoding | 38 | 3868 | 11227 | 34.5 | 7359 | 2 |
| encoding/legacy-mb-tchinese | 7 | 0 | 6399 | 0.0 | 6399 | 7 |
| dom/nodes | 372 | 4395 | 9674 | 45.4 | 5279 | 36 |
| url | 44 | 5579 | 9232 | 60.4 | 3653 | 0 |
| custom-elements/registries | 54 | 458 | 2975 | 15.4 | 2517 | 6 |
| editing/whitespaces | 10 | 0 | 1482 | 0.0 | 1482 | 3 |
| html/webappapis | 310 | 991 | 2446 | 40.5 | 1455 | 62 |
| css/cssom-view | 232 | 922 | 2141 | 43.1 | 1219 | 48 |
| web-animations/animation-model | 27 | 1653 | 2826 | 58.5 | 1173 | 1 |
| css/cssom | 271 | 1176 | 2111 | 55.7 | 935 | 21 |
| editing/other | 138 | 39 | 969 | 4.0 | 930 | 14 |
| IndexedDB | 229 | 469 | 1375 | 34.1 | 906 | 23 |
| webaudio/the-audio-api | 236 | 691 | 1475 | 46.8 | 784 | 19 |
| html/syntax | 266 | 2527 | 3198 | 79.0 | 671 | 19 |
| encoding/legacy-mb-schinese | 4 | 2 | 660 | 0.3 | 658 | 0 |
| custom-elements | 46 | 275 | 927 | 29.7 | 652 | 16 |
| shadow-dom | 63 | 153 | 761 | 20.1 | 608 | 4 |
| web-animations/interfaces | 44 | 250 | 841 | 29.7 | 591 | 13 |
| editing/plaintext-only | 22 | 0 | 452 | 0.0 | 452 | 2 |
| custom-elements/reactions | 57 | 56 | 504 | 11.1 | 448 | 22 |
| html/infrastructure | 104 | 328 | 771 | 42.5 | 443 | 66 |
| dom/events | 101 | 348 | 703 | 49.5 | 355 | 20 |
| xhr | 131 | 58 | 401 | 14.5 | 343 | 38 |
| dom/ranges | 66 | 55 | 380 | 14.5 | 325 | 25 |
| compression | 19 | 0 | 319 | 0.0 | 319 | 0 |
| web-animations/timing-model | 28 | 88 | 403 | 21.8 | 315 | 12 |
| fetch/api | 85 | 851 | 1154 | 73.7 | 303 | 7 |
| dom/observable | 31 | 0 | 259 | 0.0 | 259 | 6 |
| media-source | 77 | 90 | 348 | 25.9 | 258 | 17 |
| workers/semantics | 25 | 73 | 330 | 22.1 | 257 | 19 |
| selection | 104 | 30 | 271 | 11.1 | 241 | 32 |
| resource-timing | 54 | 6 | 242 | 2.5 | 236 | 22 |
| selection/contenteditable | 8 | 0 | 226 | 0.0 | 226 | 0 |
| fetch/h1-parsing | 17 | 2 | 204 | 1.0 | 202 | 0 |
| html/interaction | 59 | 139 | 339 | 41.0 | 200 | 11 |
| webidl/ecmascript-binding | 42 | 109 | 306 | 35.6 | 197 | 4 |
| wasm/jsapi | 88 | 849 | 1025 | 82.8 | 176 | 11 |
| html/editing | 48 | 453 | 626 | 72.4 | 173 | 9 |
| editing | 1 | 14 | 180 | 7.8 | 166 | 0 |
| intersection-observer | 110 | 95 | 239 | 39.7 | 144 | 18 |
| FileAPI/file | 15 | 66 | 207 | 31.9 | 141 | 0 |
| fetch/http-cache | 13 | 0 | 141 | 0.0 | 141 | 0 |
| workers | 94 | 54 | 193 | 28.0 | 139 | 35 |
| user-timing | 36 | 60 | 181 | 33.1 | 121 | 8 |
| workers/modules | 20 | 3 | 119 | 2.5 | 116 | 16 |
| webstorage | 54 | 1186 | 1301 | 91.2 | 115 | 24 |
| encoding/streams | 12 | 0 | 114 | 0.0 | 114 | 1 |
| selection/shadow-dom | 14 | 2 | 105 | 1.9 | 103 | 0 |
| selection/bidi | 4 | 0 | 100 | 0.0 | 100 | 0 |
| shadow-dom/untriaged | 54 | 169 | 251 | 67.3 | 82 | 2 |
| workers/interfaces | 50 | 36 | 118 | 30.5 | 82 | 5 |
| custom-elements/form-associated | 24 | 5 | 86 | 5.8 | 81 | 2 |
| streams/transferable | 10 | 0 | 79 | 0.0 | 79 | 3 |
| FileAPI/blob | 15 | 258 | 334 | 77.2 | 76 | 0 |
| FileAPI/url | 9 | 19 | 93 | 20.4 | 74 | 7 |
| navigation-timing | 44 | 52 | 123 | 42.3 | 71 | 22 |
| **total** | 6836 | 81804 | 206835 | 39.6 | 125031 | |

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

### Top failure clusters (root-cause guesses, biggest first)
Counts are failing subtests that share a message, from the run above.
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
