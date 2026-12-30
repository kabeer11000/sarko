# YouTube end to end (stream: youtube)

Goal (owner, 2026-12-23): YouTube works as in Chrome/Edge: home, search and watch pages render
(guide, icons, search placeholder); video plays smoothly at the right size; seeking, quality
switching and fullscreen work; comments load; no "confirm you're not a bot" interstitial.
Method: spec-correct native implementations, standard Chromium-form UA (owner, 2026-12-31), no
forged tokens or environment values, no site hacks.

## How to reproduce
- Build: `bash E:/Software/sarko/scripts/linux-vm/run.sh youtube 'cargo xwin build --target x86_64-pc-windows-msvc -p blitz-arena --release --bin browser --bin sarko_content'`
  then `run.sh --fetch youtube C:/sarko-build/youtube-vm browser.exe browser.map sarko_content.exe sarko_content.map`.
- Headless page probe: `node tools/compat/probe.mjs <exe|--edge> <url> <out> [expr|@file] --wait=ms --shot`.
- Live playback poll: `node tools/youtube/poll.mjs <exe|--edge> <url> <out> <expr|@file>
  --step=ms --total=ms [--preload=js] [--final=expr] [--ua=...]` loads a page headless and
  evaluates an expression every step; `--preload` runs before page scripts (sarko:
  SARKO_PRELOAD_JS; Edge: Page.addScriptToEvaluateOnNewDocument). Diagnostic preloads:
  `tools/youtube/umptrace.js` (SABR protection status), `tools/youtube/bgtrace.js` (which script
  reads which platform property; `__bgseq()` = BotGuard's reads in order).
- Boot JS can be edited without rebuilding: `SARKO_BOOT_JS_DIR=<dir with src/ layout>`.
- SABR attestation state: UMP part 58 (STREAM_PROTECTION_STATUS) in googlevideo responses,
  payload `0801` = OK, `0802` = pending (grace window), `0803` = attestation required (media stops
  after ~60 s of content, player shows "Something went wrong").

## Findings 2026-12-23

### Positive control
Headless Edge with its default UA (`HeadlessChrome`) and `navigator.webdriver = true` is
rejected exactly like sarko (`0802` then `0803`, error at ~45 s). Headless Edge with a normal UA
and `--disable-blink-features=AutomationControlled` (webdriver false) gets `0801` from the third
request on and plays indefinitely. So the IP is fine and the verdict depends on the environment
BotGuard (`www.google.com/js/th/<hash>.js`) measures.

### What BotGuard reads (tracer diff, Edge accepted vs sarko rejected)
Tracer: wraps platform getters/methods, records the calling script per property (scratch
`bgtrace.js`). In order, Edge's BotGuard reads Math.random, performance.timeOrigin/now,
document.readyState/hidden, requestIdleCallback, an about:blank iframe's contentWindow,
createEvent('MouseEvents'), navigator.webdriver, Date.getTimezoneOffset, screen.*, platform,
connection, devicePixelRatio, history.length, the BarProps, performance.memory, mediaDevices
.enumerateDevices(), hardwareConcurrency, maxTouchPoints, permissions.query, isSecureContext,
keyboard.getLayoutMap, doNotTrack, opener, plugins, userAgent, language, WebGL
UNMASKED_RENDERER, languages, matchMedia(any-pointer), navigator property descriptors,
deviceMemory, connection.*, getEntriesByType, offsetHeight, gpu, outer/inner sizes, hasFocus,
userActivation (117 reads). In sarko it stopped right after the iframe's contentWindow, an
Error.stack and a Function.prototype.toString call (12-65 reads).

Root causes found there (all real conformance bugs):
1. Cross-realm toString leaked source: `iframe.contentWindow.Function.prototype.toString.call(
   document.createElement)` returned the boot JS source. conform.js's platform check could not
   see through the cross-compartment wrapper. Fixed in js_sm `platform_fn` (unwrap, look the
   script up in the function's realm).
2. Platform functions printed as `function () { [native code] }` (no name: arrows/computed
   methods) in Chrome's one-line format, while SpiderMonkey's own built-ins print
   `function max() {\n    [native code]\n}`. Now every platform function prints exactly like an
   engine built-in, and the objects pages inspect carry WebIDL names (`createElement`,
   `get userAgent`).
3. @@toStringTag only on a regex-selected set of interfaces: `createEvent('MouseEvents')`
   printed `[object Event]`, `getContext('webgl')` `[object Object]`. Now every interface.
   conform.js also ran before gpu/forms/dnd/frames installed their interfaces; it is now last.
4. The initial about:blank iframe reported readyState "loading" (Chrome: "complete") and a
   different devicePixelRatio/screen than its parent until the first layout.
5. `window.screen` smaller than the viewport under CDP device emulation (Chrome sizes the screen
   to the emulated device).
6. navigator.languages `["en-US"]` while Accept-Language sends `en-US,en`; hardwareConcurrency a
   constant 4.
7. Missing standard members: BarProp (locationbar...), screenX/Y, navigator.userActivation,
   navigator.permissions, navigator.mediaDevices (webstd/navigator.js).
8. WEBGL_debug_renderer_info reported "sarko (wgpu)"; now the real adapter vendor and name.

Not done (Chromium-only, no standard to implement honestly or not backed by sarko features):
navigator.deviceMemory, navigator.connection, navigator.keyboard, performance.memory,
`window.chrome`, PDF plugin entries (sarko has no PDF viewer, so `plugins` is empty and
`pdfViewerEnabled` false, as the HTML spec says).

### Media (fixed)
- Hardware H.264 decode for MSE (decoder gets the player's D3D11 device; vp.rs converts NV12 to
  BGRA on the GPU, only for frames that are shown). 720p60 Big Buck Bunny: dropped frames
  155/174 -> 0 after startup; YouTube no longer downgrades quality for "perf".
- MSE track buffer rewritten (mse.rs): frames ordered by decode time, overlapping appends replace
  old frames, remove() frees memory, abort() resets the parser, timestampOffset, init segment
  changes (quality switch in one SourceBuffer), appends as bytes instead of Latin-1 strings.
- media.js: the load algorithm pauses a playing element and rejects pending play() (YouTube
  re-attaches a MediaSource and calls play() again; before, the element stayed "playing" with no
  native player playing: 20 s stalls), MediaSource detach (sourceclose), videoWidth/Height
  updated when known later + `resize` event (was 0x0 while playing), setting `src` loaded twice.

### 1080p60 playback vs Edge (2026-12-23, headless, live youtube.com, BBB 60fps forced hd1080)
| | process CPU (20 s window, % of one core) | dropped frames after startup |
|---|---|---|
| sarko (GPU decode, full-size readback) | 108% | ~6/s (~10%) |
| Edge headless (normal UA) | 170% | 0 |
Startup drops: sarko 88 in the first 15 s, Edge 56. The steady drops come from the synchronous
per-frame readback (VP blit + copy + Map of an 8 MB BGRA frame on the decode thread). Since
then: frames are scaled down on the GPU to the element's device size before readback (1080p into
the 950x534 CSS px player at 1.25 = 1186x668: 3.2 MB instead of 8.3 MB per frame), rows copied
without zero-fill. Remaining (perf rules): one allocation per presented frame (the renderer takes
an owned image), and the readback itself; zero-copy needs sharing the D3D11 texture with wgpu.
720p60: 0 dropped after startup (was 155 of the first 174 frames with software decode).
The `<video>` is drawn at its box (950x534 at 1.25) while playing; the earlier "larger than the
player box" report did not reproduce with the current build.

### 1080p60 re-measured after GPU downscale (2026-12-23, same setup, 2 alternating rounds)
| | process CPU (20 s window) | dropped after startup (from ~22 s to ~57 s) |
|---|---|---|
| sarko | 101%, 119% | 30/2110 (1.4%), 38/2114 (1.8%) |
| Edge headless (normal UA) | 165%, 184% | 0, 0 |
Was 108% and ~6 drops/s (~10%) before the downscale. sarko uses ~35% less CPU than Edge; the
remaining drops come in short bursts (the synchronous readback on the decode thread). Startup
drops vary (32 and 215; Edge 0 and 43).
Found on the way: a downscaled frame was published with the video's size, so the CPU
renderer (vello_cpu) asserted on the pixmap length and the tab crashed as soon as the player was
smaller than the video. The image now carries the converted size (mft.rs `bgra` returns it).

### Rendering
- Search box placeholder missing: Blitz built the placeholder only at box construction and a
  `placeholder` attribute set later (YouTube sets it after insertion) did not rebuild it
  (vendor/blitz-dom mutator.rs).
- Mic (voice search) button: YouTube shows it only when SpeechRecognition exists. sarko has none;
  not faked.

### Fullscreen (new)
Fullscreen API (webstd/fullscreen.js, op 1200): requestFullscreen (needs transient user
activation, as in Chromium), exitFullscreen, fullscreenElement/Enabled, fullscreenchange/
fullscreenerror (+ webkit aliases), Escape exits; `:fullscreen` matches (Blitz element state)
and the UA sheet sizes the element to the viewport.
Remaining: the shell does not switch its window to fullscreen (the element fills the tab
viewport, not the monitor), no top layer (maximal z-index stands in).

### The ~60 s playback stop is the attestation, not MSE (2026-12-23)
Live watch page, 130 s poll of currentTime/buffered/UMP part 58 (tools/youtube/poll.mjs with
umptrace.js), same video (aqz-KE-bpKQ):
| | buffered | UMP 58 | result |
|---|---|---|---|
| sarko | 0-62.2 s, then nothing new | 0802 -> 0803 at ~40 s | "Something went wrong" at ~60 s |
| Edge headless, default (HeadlessEdg) UA | 0-60.0 s, then nothing new | 0802 only | same error at ~50 s |
| Edge headless, normal UA | 0-210 s after 120 s | 0802 -> 0801 | plays on |
sarko plays every second the server sends (no MSE error, quota, eviction or gap: buffered is one
continuous range, currentTime advances to its end); the server stops sending media after ~60 s of
content when attestation is not granted, and Edge with a headless UA fails identically. The fix
is the bot check (below), not the player.

### Attestation status after the fixes
Still `0802` -> `0803` on the live watch page (headless sarko, Chrome-compatible UA with the
sarko token). BotGuard now runs its whole read sequence in sarko (48 of Edge's 69 distinct reads;
the rest are Chromium-only or own-property reads the tracer cannot see). Experiments:
- Edge accepted with window.chrome, navigator.connection/deviceMemory/keyboard/serviceWorker/
  bluetooth/usb/... and performance.memory deleted: those are not the signal.
- Remaining honest differences (not faked): SpiderMonkey's Error.stack and error messages,
  SpiderMonkey's native-function toString format, WEBGL UNMASKED_RENDERER not an "ANGLE (...)"
  string (sarko renders with wgpu, not ANGLE), navigator.plugins empty / pdfViewerEnabled false
  (no PDF viewer), userAgentData brand "Chromium" not "Google Chrome".
- Conformance gaps still open that a script can see: document members are own properties of
  `document` (WebIDL: Document.prototype; Edge has one own key, `location`), window has 365
  enumerable own keys (Edge 239), function `length`s differ from WebIDL (createElement 2 vs 1,
  addEventListener 0 vs 2, setTimeout 2 vs 1, fetch 2 vs 1), no Notification API, no
  navigator.serviceWorker. Next step: move document/window members onto their prototypes with
  WebIDL lengths (platform.js/prelude.js, shared with the bindings stream), then rerun the
  `0801` check; then try the same build with an engine-consistent UA experiment (diagnostic
  only) to separate "UA vs engine traits" from "missing APIs".
- Shared with recaptcha: the same environment (toString across realms, @@toStringTag, iframe
  readiness, screen/DPR consistency) is what reCAPTCHA's scripts read.

### Boot cost (per document, release, example.com, 7 alternating runs, medians)
SARKO_BOOT_PROFILE: base (316e5bf2) 94.0 ms, youtube branch 99.4 ms (+5.4 ms, +5.7%).
conform-last.js costs 8.0 ms (conform.js went 6.2 -> 3.1). It was 33 ms in the first version:
the naming pass asked `__sarko_platform_fn` about ~2200 functions and JS_GetFunctionScript
compiled every lazy one; at boot no page code has run, so the pass now skips that check and
does not call the getters of lazily built APIs. Remaining cost is ~1100 `name` redefinitions;
ponytail: the upgrade is naming the functions where boot scripts define them.

### MSE readiness policy
Open-ended MSE (no endOfStream) reports HAVE_ENOUGH_DATA only with 10 s buffered ahead
(fixed lookahead, not a download-rate estimate); autoplay starts at HAVE_FUTURE_DATA, as in
Chromium. WPT media-source 126 -> 145 of 579, no regressions.

### WebIDL surface round 2 (2026-12-23)
- document's members are on Document.prototype (own keys: `location` only, as in Edge);
  interface objects and namespaces on the global are not enumerable, attributes/operations are
  (Object.keys(window) no longer lists ~180 constructors); window's EventTarget methods come from
  Window.prototype; operation lengths come from the spec IDL (tools/webidl-gen/lengths.mjs ->
  bindings/generated/idl-lengths.js, 805 operations of 43 interfaces).
- Notifications API (webstd/navigator.js): permission stays "default" (no prompt UI yet).
- WPT: dom +15, webidl +5, html/dom +1, no regressions (html/webappapis, user-activation equal).
- Live check after these: still 0802 -> 0803 (unchanged).
- navigator.serviceWorker: not added. A container whose register() always rejects would be a
  stub, not the feature; a real one needs a service worker runtime (fetch interception, cache
  storage, lifecycle), a stream of its own.
- Boot cost (same binary, base vs new boot JS via SARKO_BOOT_JS_DIR, 7 alternating runs, under
  load from another agent): conform-last 9.2 -> 16.0 ms, totals within noise (115.3 vs 113.5).
  ponytail: the naming/length pass rewrites ~1100 functions per document; the upgrade is
  declaring names and parameter lists where boot scripts define the functions.
- What is left that a script can see and sarko can honestly change: Document.prototype
  inheriting Element.prototype and localStorage/Storage (recaptcha stream), SpiderMonkey's
  Error.stack/messages (engine), WebGL renderer not ANGLE (real adapter reported), no PDF viewer.
  Edge flips 0803 -> 0801 with a normal UA plus AutomationControlled off (HeadlessEdg vs Edg,
  navigator.webdriver false); sarko's UA claims
  Chrome compatibility while the engine is SpiderMonkey, which BotGuard can tell apart. That
  mismatch may be what remains; not changed (it would need a different UA policy, owner call).

### UA vs automation experiment (2026-12-23, live watch page aqz-KE-bpKQ, UMP part 58)
Edge replaces `--user-agent` on youtube.com with its own site-compatibility UA
("... Chrome/159.0.0.0 Safari/537.36", no Edg/, no Headless): every earlier Edge run on YouTube
had that UA whatever was passed. A CDP override (Emulation.setUserAgentOverride, poll.mjs
`--cdp-ua=`) does apply. Results:
| run | UA seen by the page | navigator.webdriver | part 58 | playback |
|---|---|---|---|---|
| Edge, normal UA, automation flag ON | Chrome/159 (site override) | true | 0802 only | error at ~55 s |
| Edge, normal UA, automation OFF (control) | Chrome/159 (site override) | false | 0801 | plays on |
| Edge, HeadlessChrome UA (CDP), automation OFF | HeadlessChrome/159 ... Edg/159 | false | 0802 only | error at ~55 s |
| Edge, normal Edg UA (CDP), automation OFF (control) | Chrome/159 ... Edg/159 | false | 0801 | plays on |
| sarko --probe, no CDP (playback logger as SARKO_PRELOAD_JS) | sarko default | false, no automation globals | 0802 -> 0803 | error at ~55 s |
| sarko with CDP attached (poll.mjs) | sarko default | false | 0802 -> 0803 | error at ~55 s |
| sarko --probe, no CDP, diagnostic SARKO_UA = plain "Chrome/159 Safari/537.36" | that UA | false | 0802 -> 0803 | error at ~50 s |
| sarko --probe, no CDP, diagnostic SARKO_UA = Firefox 146 on Windows (2026-12-23, later build) | that UA | false | 0802 -> 0803 | error at ~45 s |
| same build, diagnostic SARKO_UA = plain Chrome/159 | that UA | false | 0802 -> 0803 | error at ~45 s |
(SARKO_UA only changes the UA string and header: navigator.vendor, userAgentData, window.chrome
stay as they are, so the Firefox run is not a consistent Firefox identity; diagnostic only.)
So in Edge both a "Headless" UA token and navigator.webdriver=true fail on their own; a CDP
connection does not. In sarko, a plain Chrome UA does not pass either: the UA is not what
fails sarko now. (One no-CDP diagnostic run hung without output and was not reproducible.)

Signals a script can read that still differ from Edge (normal UA, webdriver false), example.com,
tools: values via poll.mjs + an ad-hoc value probe, names via tools/compat/surface.js:
- UA string token `sarko/0.1` instead of `Edg/159`; navigator.vendor "" (Edge "Google Inc.");
  userAgentData brands [Chromium, Not)A;Brand] (Edge adds "Microsoft Edge");
  getHighEntropyValues lacks fullVersionList/platformVersion/wow64 values Edge returns.
- Engine: SpiderMonkey error messages ("can't access property "x" of null"), Error.stack format
  (`@file:line:col`, no "TypeError: ..." first line), Error.stackTraceLimit 128 (V8 10),
  `InternalError` global, Error fileName/lineNumber/columnNumber, Math.expm1(1) last digit,
  native toString layout across lines (V8 prints one line), eval.toString().length 37 vs 33.
- Missing APIs: deviceMemory, connection, storage, serviceWorker, mediaCapabilities,
  speechSynthesis/SpeechRecognition, AudioContext (sampleRate unavailable), getUserMedia,
  getGamepads, credentials, locks, plugins/mimeTypes (no PDF viewer), window.chrome,
  originAgentCluster, ~620 interface objects Edge exposes (WebAudio, WebCodecs, WebAuthn, ...).
- Media: MediaSource rejects VP9, AV1 and Opus (H.264/AAC only); Edge accepts all.
- WebGL: renderer "NVIDIA GeForce GTX 1070 (Vulkan)" vs "ANGLE (NVIDIA, ... Direct3D11 ...)",
  vendor "NVIDIA Corporation" vs "Google Inc. (NVIDIA)", VERSION "(sarko)" vs "(OpenGL ES 2.0
  Chromium)", 12 vs 35 extensions, MAX_TEXTURE_SIZE 8192 vs 16384; WebGL2-only methods on a
  WebGL1 context.
- Implementation leaks: underscore-prefixed own state on canvas 2D and WebGL contexts (`_q`,
  `_flush`, `_attrs`, ...), window[0..31] as accessors on the global, lazily built interfaces
  (Path2D, IDB*, GPU*) as accessors instead of data properties, Document.prototype inheriting
  Element (aria*, animate, after on document; recaptcha stream), screen not an EventTarget,
  localStorage not a Storage.
- Environment (legitimately different here): screen size, prefers-color-scheme, hasFocus.
Which of these BotGuard weighs is not observable. The fixable-without-faking group is the
missing APIs, codecs and implementation leaks; the UA token and engine traits are owner calls.

### conform-last cost: the walk, not the renames (2026-12-23)
Naming the event handler and reflected-attribute accessors where they are made (computed
accessor keys, prelude.js defineHandlers and bindings/reflect.js) cut the per-document renames
from ~1100 to 640, but conform-last went only 18.2 -> 17.6 ms (7 alternating runs, same binary,
loaded machine). Instrumented split of the pass: global walk ~7 ms (toStringTag 1.4, names 2.5,
enumerability 1), interface prototypes: names ~3 ms, lengths ~4 ms (descriptor lookups for 805
operations, 58 changed). Lookups of names the global lacks are slow because window's named-access
proxy queries the document. The cost goes away only when the pass is deleted, which needs every
remaining site fixed at its definition: 640 function names in ~15 boot scripts (fetch.js,
media.js, platform.js, prelude.js, webstd/*, frames, gpu/web lazy getters, ...), 58 lengths,
@@toStringTag on ~200 classes, non-enumerable interface objects (~180 globals), and a jstest
check that lists offenders so they stay fixed. Alternative: the same pass in Rust over JSAPI
(one file, no interpreter, no descriptor objects).

### MSE codecs: VP9, AV1, Opus and WebM (2026-12-23)
MSE now takes the WebM byte stream format (media/webm.rs) and VP9 / AV1 / Opus in either
container, decoded by Media Foundation: the VP9 and AV1 Store extensions (MFTEnumEx; VP9 on the
GPU here) and Windows' Opus decoder. isTypeSupported/canPlayType report a codec only where its
decoder is installed; AV1 additionally needs a GPU AV1 decoder (D3D11 AV1 profile): with the
software fallback YouTube chose AV1 720p60 and dropped ~12% of frames on this GTX 1070.
Live watch page now: vp9 (itag 302, 720p60) + opus (251), 2 dropped frames in 30 s after startup.
Edge offers AV1 in software too but YouTube asks MediaCapabilities there (decodingInfo, owned
by the recaptcha stream now); once it reports smooth/powerEfficient honestly, the AV1 gate can go.
Selftest: MSE WebM VP9+Opus and MSE MP4 AV1+Opus (SARKO_MEDIA_AV1=1 without a GPU AV1 decoder).
Also fixed: a closed tab's players kept running and a new tab in the same arena slot painted
the old video frame.

## Standard UA round (2026-12-31): still refused
Changed (all ordinary conformance, none of it unblocks playback):
- UA without the `sarko/0.1` token; navigator.vendor "Google Inc." under a Chrome UA (HTML
  compatibility mode).
- userAgentData is a real `NavigatorUAData` interface, secure contexts only, now also in
  workers (webstd/uadata.js).
- WebGL extension objects stringify with their extension name (were `[object Object]`).

Live watch page aqz-KE-bpKQ, signed out, muted, `browser --probe` 90 s, before and after:
UMP 58 `0802` -> `0803` at ~30 s, player error at ~50 s (media buffered to 60 s). Headless Edge
with the same UA string and automation off, same hour: `0801` from ~15 s, playing at 60 s.

Traced both again (same request set: /player, BotGuard script, att/log; neither calls
GenerateIT today). bgtrace: BotGuard now completes its read sequence in sarko (112 distinct
reads vs Edge 118; the IDL placement items in tasks/todo.md are done). Left that differs:
no PDF viewer (`plugins` empty), no performance.memory / navigator.keyboard (Chrome-only; Edge
passed with them deleted on 12-23), WebGL renderer string is wgpu's and not ANGLE's,
SpiderMonkey's engine traits, and timing/screen values. Which one the server weighs cannot be
observed. Real features that could be tried: a PDF viewer, WebGL over ANGLE, V8
(spikes/v8-arena). Reporting any of them without having it would be spoofing: not done.
Also missing, not a known signal: Accept-CH high-entropy client hint request headers.

## Coordination (2026-12-23)
Already implemented on the youtube branch (recaptcha's "Shared findings" lists some of these; do
not redo them): BarProp locationbar/menubar/personalbar/scrollbars/statusbar/toolbar,
screenX/screenY/screenLeft/screenTop, navigator.userActivation, navigator.permissions,
navigator.mediaDevices (webstd/navigator.js); cross-realm built-in toString, WebIDL names and
@@toStringTag on every interface incl. lazily built canvas/IndexedDB/WebGL/WebGPU classes
(conform-last.js, js_sm platform_fn); initial about:blank readiness and parent DPR/screen in
frames; navigator.languages/hardwareConcurrency; Fullscreen API. Not done here (left to
recaptcha/bindings): Document.prototype inheriting from Element, localStorage/Storage.prototype,
screen as EventTarget, moveTo/resizeTo, visualViewport, navigator.storage/connection,
trustedTypes, MouseEvent layerX/fromElement, innerText.

### Implementation leaks closed (2026-12-23)
- Canvas 2D: CanvasRenderingContext2D, CanvasGradient, CanvasPattern and Path2D keep their
  state in class private fields (`#q`, `#s`, `#spec`, `#c`, ...); `canvas` is a prototype getter.
  Module code that needs another object's state (drawImage flushing a source canvas, toDataURL,
  resize, Path2D commands, gradient specs) goes through functions the classes' `static {}`
  blocks assign. Reading an attribute off the prototype now throws TypeError, as in Chrome.
- WebGL: the context's state lives in Base's private `#s` (contexts are made with `new` and a
  module token; `new WebGLRenderingContext()` still throws). The former `_c/_o/_w/_err/_sync/
  _drew` methods are module functions `gl/obj/wrap/err/sync/drew`. Object wrappers and uniform
  locations carry their generation/location behind symbols (like ID and CTX). The canvas
  element no longer gets `_glctx` / `_gpuctx`: webgl.js and webgpu.js keep WeakMaps and export
  `owns(canvas)` for getContext's cross-kind refusal. WebGL conformance
  `constants-and-properties.html` went 3/17 -> 4/4 ("no extra properties").
- window[i]: no longer 32 own accessors on the global; the named-access proxy in Window's
  prototype chain (frames.js) answers indices first, then frame names. Remaining difference:
  `Object.getOwnPropertyDescriptor(window, '0')` is undefined while a frame exists (a
  WindowProxy-level indexed getter needs an exotic global).
- Still open: ImageBitmap `_rgba` (boot.js), MutationObserver/IDB/media `_x` state, and the
  lazily built interfaces (Path2D, CanvasRenderingContext2D, IDB*, GPU*, WebGL*) which are
  accessors on window. Building them eagerly costs ~11 ms per document (first touch measured:
  canvas 2.0, IDB 1.0, WebGPU 1.8, WebGL 6.0 ms), so they stay lazy; making them data
  properties needs a resolve hook on the global's JSClass (js_sm, SpiderMonkey's own lazy
  standard classes use the same mechanism) plus newEnumerate so getOwnPropertyNames lists them.
- Gate: jstest check "no implementation state on canvas, WebGL and window".

### WebGL items: stashed, not gated (2026-12-23)
`git stash list` on branch youtube: "youtube WIP: WebGL1/2 method split, MAX_TEXTURE_SIZE from
adapter, ...". It compiles (VM release build) but has not been run. Contents:
- webgl.js: uniform{1-4}ui[v] and the non-square uniformMatrix*x*fv only on WebGL2's prototype
  (the WebGL1 context had them); extension objects for EXT_texture_filter_anisotropic and
  KHR_parallel_shader_compile.
- MAX_TEXTURE_SIZE / CUBE_MAP / RENDERBUFFER / VIEWPORT_DIMS and texture validation from the
  adapter (render::texture_limit, capped at 16384, Chromium's value) instead of 8192. The
  renderer's device requests that 1D/2D size (render::renderer_limits) and GL devices request
  the same, so they keep sharing it; WebGPU devices still start from device_limits defaults.
- Extensions, only where real: EXT_texture_filter_anisotropic (Sampling.aniso, wgpu
  anisotropy_clamp when all filters are linear, MAX 16, pname INVALID_ENUM unless enabled),
  KHR_parallel_shader_compile (COMPLETION_STATUS_KHR true: compiles are synchronous),
  OES_texture_half_float_linear on WebGL1 (half floats already filter). 12 -> 15 on WebGL1,
  4 -> 6 on WebGL2. Ctx::ext() replaces the repeated extension scans.
- Before landing: selftest, jstest (add `!('uniform1ui' in gl)` to the leak check), gpu-apis,
  sarko-webgl WPT vs base, and bench --quick (renderer device limits changed).
- Not doable without new GPU features: OES_texture_float_linear and EXT_float_blend (wgpu
  FLOAT32_FILTERABLE / FLOAT32_BLENDABLE on the shared device), WEBGL_debug_shaders
  (translation happens per program at link, not per shader), WEBGL_multi_draw (gl_DrawID).
