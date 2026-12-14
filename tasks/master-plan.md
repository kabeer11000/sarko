# sarko master plan (2026-12-14)

Written by the planning agent from a read of the tree at 114d108 (master) and every file in
tasks/. Nothing was built or run for this plan. Numbers are copied from the task files named
next to them; "not measured" means no task file has the number. Where this plan disagrees with
an older task file, this file wins until the lead edits it. Section 7 lists the sources used.

Owner's goal, short: every site feature works with no shims; drag and drop; high WPT scores
across all shipped APIs (about 95% per directory); stable; hardened; hardware accelerated;
Windows and Linux; exceptional performance and accuracy; multi-threaded renderer and
compositor; devtools; embeddable with the lightest RAM and CPU footprint; native APIs except
algorithmic specs like Streams; do not thrash the HDD.

Contents
1. Current state
2. Architecture decision: native APIs and WebIDL bindings
3. Feature and consistency inventory
4. Roadmap (M1..M6) with streams, file ownership and exit gates
5. WPT at scale: manifest growth, server, reftests, sharding
6. Agent strategy
7. Risks and open questions for the owner
8. Sources

---------------------------------------------------------------------------------------------

## 1. Current state

**Hibernation core.** Arena + snapshot v3 (skips uncommitted, zero and free chunks; keeps page
protections and executable pages) in src/arena.rs (1644 lines, twice the CLAUDE.md limit).
Measured: example.com tab arena 5.1 MB -> 2.36 MB file (snapshot-format.md); Wikipedia
snapshot 23-36 MB; revive in-process 0.14-0.8 ms on E:, 6-8 ms on C: NTFS (bench.md, Defender
suspected); cross-process child revive 0.15-5.8 ms; warm revive into a pre-spawned content
process 3.0-8.4 ms, cold spawn + revive 60-90 ms (process-model.md). `cargo test -p sarko`
25-28 pass. Open: incremental (dirty-chunk) hibernate, decoded images still inside the arena
(perf-plan B9; slots raised to 4 GiB), warm hibernation (multitasking.md, plan only).

**JavaScript.** SpiderMonkey is the default (js_sm/, world per tab, JIT code survives
cross-process revive: `--jsrevive` PASS, 132 KB JIT before and after). Octane in a tab: SM
geomean 18892 vs QuickJS 641 (29.5x; js-engine.md). Memory: per-tab private SM 23.5 MB vs
QuickJS 17.6 MB on the fixture mix; the owner's 5-tab session 1.0 GB vs 330 MB (nursery capped
since, not re-measured). BotGuard: runs but its verdict is negative and its VM takes 8-10 s vs
under 1 s in Chrome. Wasm, SharedArrayBuffer, workers-on-SM threads: not evaluated.

**DOM and Web APIs (bindings).** Every DOM call goes through one native `__n(op, ...args)`
(src/prelude.js `N`, spikes/blitz-arena/src/jsdom.rs `native`, 1686 lines). Per call: the
backend converts each argument into `js::Arg` (strings copied into a Rust `String`;
js_sm/mod.rs 172-230), `js::dispatch` wraps the call in `catch_unwind` (src/js.rs 148),
`native` matches the op, and node lists come back as `Ret::List(Vec<f64>)` of node ids that JS
maps through `wrap(id)` (a JS `Map`, plus a `nodeType` op on first sight; prelude.js 15-36).
Op ranges: core 1-66 (jsdom.rs), 52-60 webstd, 200-299 media, 300-399 web, 400-499 forms,
700-799 frames. The cost per call has never been measured (web-components.md gap 1 blames
"~5 native calls per DOM step" for YouTube exceeding the watchdog). Boot JS per tab: prelude.js
579, platform.js 1193, webstd/*.js ~1220, forms.js 687, media.js 402, web.js 261, frames.js,
conform.js, anim.js, all evaluated in every tab.

**Conformance.** Curated WPT runner (`browser --selftest --wpt`, spikes/blitz-arena/src/webstd/
wpt.rs, static file server only; manifest tests/wpt/MANIFEST.txt, 153 entries: dom/events 26,
dom/abort 3, html/webappapis/timers 14, encoding 14, url 18, fetch/api 46, fetch/data-urls 2,
streams 25). Scores: whole manifest 5206/5917 before fetch and streams were added
(handoff.md); fetch/ 590/847 today (coordinator; conformance.md baseline was 361/847);
fetch/data-urls 154/154 (commit aa68f27); streams/ 17/629 (webstd/streams.js is a 4-line stub,
an agent is on it). Per-directory splits for dom/encoding/url are not recorded. test262: no
runner yet. Envcheck (BotGuard environment): SM 40/44.

**Layout and CSS.** Blitz (Stylo, Taffy, Parley) in arenas; floats on; fonts from a pinned
pack of 49 Windows fonts. Known gaps (layout-triage.md, backlog.md, handoff.md): z-index
repros, `position: sticky` (mapped to Taffy Sticky, painted as relative: not verified as
sticky), multi-column, `<select>` widget, scrollbars feature off, smooth scrolling, inline
`<svg>` with filters, `filter: url(#svg)`, getComputedStyle on non-rendered elements. No CSS
reftests run anywhere.

**Rendering and performance.** Vello on wgpu (D3D12 first on Windows since c6a27b4, CPU
fallback), render thread landed (P2): main-thread frame median wikipedia 5.41 ms, hn 2.05,
article 2.38, cards 3.43, glass 6.32, panes 13.9 (perf-plan.md, GTX 1070, +-20%). All CSS
filters on the GPU. Renderer base private memory 635 MB -> 128 MB (render-memory.md). Open:
retained layers/compositor (P3 step 1 landed behind `SARKO_BACKDROP_SEGMENTS`), zero-copy
video (B4, B5, B6, B8), MSE bytes never evicted (B7), decoded images twice (B9), pipeline cache
(A6), event-driven loop (A3). A perf fork is running on this.

**Media.** Media Foundation decode (D3D11 hardware), WASAPI audio, progressive MP4/WebM, MSE
fMP4, controls, hibernate/revive. `--media` 16/16 + child 5/5 (perf-plan.md); handoff lists 3
MSE failures. Frames are read back to system memory each frame (three 8 MB copies at 1080p).
MSE appendBuffer data crosses JS as a latin-1 string. No WebAudio, WebCodecs, getUserMedia,
WebRTC, EME. YouTube playback stops after ~30 s (attestation, not media).

**Interaction.** input.rs through Blitz's EventDriver: hover/active/focus, text editing,
selection drag, clipboard (Win32 text), Tab focus, wheel scroll chaining, pointer capture.
`--interaction` passes except "JS el.blur()". Missing: drag and drop (no `DataTransfer`, only
handler names in webstd/dom.js), IME, touch, `<select>` popup, `document.getSelection()` is a
stub object (platform.js 951), contenteditable/execCommand absent, keyboard scrolling of
overflow boxes, autofocus.

**Forms and navigation.** `--forms` 42/42 incl. cross-process; live logins 4/4. Gaps:
re-POST prompt, form-associated custom elements, `.value` writes the attribute, auth prompt
only in the browser shell.

**Platform APIs.** localStorage (native), sessionStorage, IndexedDB (idb.js: whole-db JSON
write per commit, linear scans), canvas 2D (vello_cpu, bitmap in arena), WebSocket (own
client), EventSource, workers (QuickJS contexts in the tab arena, on the main thread: no
parallelism), Intl (JS stopgap; SM brings ICU), iframes with scripts (realms, `--iframes` 7/7,
cross-origin frames in-process), crypto.getRandomValues/randomUUID/subtle.digest only.
Absent: PerformanceObserver, service workers, Cache API, Notifications (only an embed hook),
Permissions API, WebGL, WebGPU, WebAudio, WebCodecs, WebRTC, Gamepad, popover, scroll-snap.

**Networking.** reqwest/hyper HTTP/2, Chromium-compatible TLS and header shape (nytimes and
npr unblocked), per-profile HTTP cache and cookie jar, brotli/zstd, streaming binary bodies,
Basic/Digest auth. Missing: CORS enforcement, mixed-content blocking, HSTS (no code), CSP (no
code), Referrer-Policy header handling, public-suffix list, certificate error UI, HTTP/3. The
Fetcher spawns a thread per request.

**Process model and security.** Process per tab works (opt-in `SARKO_PROCESS=1`; the code
comment in bin/browser_parts/proc_mode.rs 19-21 says opt-in, process-model.md line 4 says
default: the doc is stale). Restricted token + job object; content processes have no network
(broker fetches). Content processes paint on the CPU (no GPU in process mode). AppContainer
blocked: Windows relocates the exe, so revive is refused (needs a `.reloc`-less content exe).
Restricted mode can still read user files and open sockets. No site isolation, no fuzzing.
Snapshots are trusted by header check only. Crash handling: crash.log + message box
(32600e4), GPU-crash CPU fallback; content-process crashes are contained.

**DevTools.** F12 diagnostics panel (chrome/panel.rs): arena, snapshot and frame numbers,
console of page logs. No element inspector, network panel, profiler or remote protocol.
Tools exist as env vars (SARKO_NET_LOG, SARKO_JS_SAMPLE, SARKO_FRAME_STATS, PROBE_EVAL).

**Embedding.** sarko-host protocol v2 (stdio, child HWND per view, interception, adblock
subset, proxy, cookies, downloads, execute JS, find, IPC bridge), Node/Bun client and an
Electron-shaped facade. sarko-host is not on process-per-tab yet; frames are CPU-blitted (GDI).

**Footprint.** Fixture mix: ~16 MB private per live tab in-process (QuickJS), 13-37 MB per tab
process (atlas off), 7.3 MB empty content process; base with GPU renderer 128 MB; N=20 live
445 MB vs Edge headless 1012 MB; idle CPU 14.8 ms/s with 20 live tabs, 2.6 ms/s with
background tabs hibernated, Edge 55-89 ms/s (bench.md, render-memory.md, process-model.md).
These are QuickJS-era numbers; re-measure on SpiderMonkey.

**Platforms.** Windows only. Linux and macOS: plan only (platform-ports.md: Phase -1 seams,
Phase 0 headless QuickJS on Linux, ...). rust-toolchain.toml pins the Windows MSVC host
(Phase 0 blocker). Linux spot VM (8 vCPU, 32 GB) set up (5a294f5); Windows cross builds with
cargo-xwin not yet validated (lld and the map format).

**Code health.** Over 800 lines: jsdom.rs 1686, arena.rs 1644, embed/mod.rs 1405, platform.js
1193, engine.rs 1141, input.rs 977. No rustfmt/clippy baseline, no CI.

---------------------------------------------------------------------------------------------

## 2. Architecture decision: native APIs and WebIDL bindings

### 2.1 The rule

"Native" means two different things here and the plan separates them:
- **Native bindings**: the JS-visible object is an engine-level native class (SpiderMonkey
  `JSClass` + property/function specs; QuickJS `JSClassDef` + function list) generated from
  WebIDL, whose methods call Rust directly. No `__n`, no op number, no `Arg` vector, no JS
  wrapper `Map`.
- **Native implementation**: the algorithm runs in Rust (spec-step code, Ladybird as the
  reference per web-standards.md "Spec discipline").

Decision per family, judged on four costs: call frequency (calls per frame on real pages),
data volume (bytes per call; typed arrays must not be copied through strings), GC pressure
(objects created per call) and the hibernation invariants (where state lives, what must be
rebuilt).

Rule of thumb that falls out: **anything a page calls in a hot loop or that moves bytes gets
native bindings and a native implementation; anything whose spec is mostly promise and
callback orchestration over JS values stays in boot JS, written as spec steps, with
WebIDL-generated JS glue for brand checks and argument conversion.** The reason for the second
half is concrete: a JS-to-JS call is inlined by SpiderMonkey's JIT, a Rust-to-JS callback is a
full engine re-entry, so moving a callback-heavy algorithm (event listener invocation, stream
pull/write, promise reactions) to Rust makes it slower, not faster.

### 2.2 Per family

| family | bindings | implementation | reasons |
|---|---|---|---|
| DOM core, tree mutation (Node, Element, Document, CharacterData, DocumentFragment, ShadowRoot, childNodes/children live lists) | native, with SM JIT fast paths (`JSJitInfo` getters/methods, as Gecko and Servo do) | Rust over blitz-dom | Highest call frequency (thousands per frame in frameworks: YouTube/Polymer, React reconciliation). Today 1 op + string copies + id->wrapper Map per call. Reflector stores the node id in a reserved slot; reflectors live in the GC heap in the arena, so hibernation is unchanged. |
| attributes (get/set/remove/has/toggleAttribute, Attr, NamedNodeMap, classList/DOMTokenList, dataset, HTML reflected attributes) | native; reflected IDL attributes generated from `[Reflect]` | Rust | Very hot (className/id/href/src/hidden reflect on every render). Generating `[Reflect]` gives hundreds of HTMLxxxElement accessors from data, replacing hand-written JS. |
| style / CSSOM (element.style, CSSStyleDeclaration, getComputedStyle, CSSStyleSheet/CSSRule, insertRule, adoptedStyleSheets, matchMedia) | native | Rust on Stylo declaration blocks and blitz-dom cssom.rs | Animation libraries write `el.style.transform` every frame; string-to-declaration parsing must not round-trip through JS. getComputedStyle must return a live object backed by resolved style (today: inline only per animations.md). |
| events and dispatch (Event subclasses, EventTarget, dispatchEvent) | generated JS glue (brand checks, init dicts) | **dispatch loop and listener lists stay in JS** (webstd/events.js); event path (incl. shadow retargeting) native, one call | Listener invocation is JS->JS (JIT-inlined); in Rust each listener would be an engine re-entry. Event objects are short-lived nursery objects; fine in JS. Native input enters through one call per event, as today. |
| layout queries (getBoundingClientRect, getClientRects, offset*/client*/scroll*, elementFromPoint/elementsFromPoint, IntersectionObserver/ResizeObserver geometry) | native, fast path | Rust: flush style/layout only if dirty, then read Taffy boxes | Called in scroll/resize handlers and by virtual lists; correctness (forced-layout semantics) and speed both need native. DOMRect returned as a native object; no `Ret::List`. |
| fetch / XHR | generated JS glue | network native (net.rs in broker, as now); Request/Response/Body/XHR state machines in JS (spec steps, webstd/fetch.js) | Low call frequency; logic is promise/stream orchestration. Bytes cross as ArrayBuffer (already one copy from the network buffer into the arena; that copy is required by invariant 6 in reverse). |
| Headers | generated JS glue | JS (webstd/headers.js, landed 114d108) | Small, rarely hot; spec is list manipulation. Revisit only if a profile shows it. |
| Streams (Readable/Writable/Transform, byte streams, BYOB, pipeTo, tee) | generated JS glue | JS (webstd/streams.js) | Algorithmic, promise-heavy, owner's explicit exception. Firefox also implements Streams in DOM code, not natively in the engine. Byte streams operate on typed arrays without copies. |
| URL, URLSearchParams | native | Rust (url crate, ops 54/55 today) | Parsing is heavy and hit by every router and fetch; URLSearchParams can stay JS over the native parser. |
| TextEncoder / TextDecoder | native | Rust, encoding_rs, reading/writing typed array memory in place (`encodeInto`) | Large data volume; all WHATWG encodings for free (fixes the encoding WPT failures listed in web-standards.md). |
| timers | existing op is fine; move to native bindings with the rest | Rust scheduling (clamping, nesting level, background throttling per multitasking.md); callbacks stay in the JS heap | Callbacks must stay JS values in the arena for hibernation. |
| requestAnimationFrame | native | driven by the compositor's frame clock (vsync), not a 16 ms timer (animations.md) | Frame alignment is the point. |
| canvas 2D | native, typed-array args zero-copy (getImageData/putImageData) | Rust: commands recorded natively, rastered on the GPU (vello) outside the arena; the bitmap is read back into the arena only at freeze | Hot (games, charts: thousands of calls per frame). Today rastered on the CPU each tick with the bitmap in the arena. |
| WebGL 1/2, WebGPU | native, typed arrays zero-copy | Rust on wgpu (gpu-apis.md): per-tab object table outside the arena, descriptions inside, command stream to the render thread | Extremely hot; WebGL call overhead decides game frame rates. |
| media: HTMLMediaElement, MSE, EME | native | Rust (MF on Windows, FFmpeg/VA-API on Linux) | appendBuffer must take a typed array without the latin-1 string (media.js). Element state stays saved in the arena as today. |
| WebAudio | native | Rust audio graph on a real-time thread outside arenas; graph description in the arena; AudioWorklet = JS on a worklet thread, parked at snapshot | Real-time constraint; nodes are created per sound in games. |
| WebRTC, getUserMedia | native | Rust (capture: MF/WASAPI, PipeWire on Linux) | Data volume; device handles outside arenas. Library choice open (section 7). |
| storage: localStorage | native (exists) | Rust | Synchronous API, hot on startup. |
| storage: IndexedDB | generated JS glue for the request/transaction objects | backend native (Rust, per-origin store in the profile, incremental writes, real indexes) | API is event/promise orchestration; the cost is the backend (today a whole-database JSON write per commit). |
| workers | native (Worker, MessagePort, structured clone) | each dedicated worker gets its own thread and JS context, allocating in its tab's slot (per-slot lock exists), parked at quiescent points for hibernation | Today workers run on the page thread: no parallelism. |
| crypto | native | Rust (ring / RustCrypto): getRandomValues into the typed array, full SubtleCrypto | Data volume; constant-time code must not be JS. Also an attestation signal (envcheck: `crypto.subtle` missing). |

### 2.3 WebIDL-generated bindings: assessment

What the references do:
- **Servo**: `components/script_bindings/codegen/CodegenRust.py` (Python, Mozilla's WebIDL.py
  parser) generates Rust glue on SpiderMonkey through mozjs: a `FooMethods` trait per
  interface, one method per operation overload, getter/setter pairs for attributes, with
  JSJitInfo so Ion can call DOM getters without the generic native-call path.
- **Ladybird**: the LibWeb bindings generator (now Python, `Meta/Generators/libweb_bindings/`,
  IDL list in `Libraries/LibWeb/idl_files.cmake`) generates C++ for LibJS, and since 2026 can
  emit bindings for interfaces implemented in Rust (`[ImplementedIn=Rust]`, PR 12672;
  TextEncoder moved to Rust). It records unimplemented members as unobservable (PR 11575).
- **Gecko**: dom/bindings/Codegen.py, same design family as Servo.

Decision: **yes, replace the hand-written prelude/platform bindings with WebIDL codegen**, for
SpiderMonkey first and QuickJS second (QuickJS stays a gated fallback, section 7 Q3).

Design:
1. IDL source: the spec .webidl files from webref (`@webref/idl`), vendored into
   `spikes/blitz-arena/webidl/` (tracked; refresh script), plus a small `sarko.webidl` for
   extended attributes we need (`[ImplementedIn=JS]` for families that stay in boot JS).
2. Generator: a Rust tool `tools/webidl-gen` (weedle2 parser), its own workspace member,
   **run by hand, output committed** under `spikes/blitz-arena/src/bindings/gen/`. No build
   script: the HDD pays nothing on a normal build, the generated diff is reviewable, and a
   check (`webidl-gen --check`, part of scripts/check.sh) fails if the committed output is
   stale.
3. Output per interface: (a) SM: static `JSClass`, `JSPropertySpec`/`JSFunctionSpec` arrays
   with `JSJitInfo` for getters and pure methods; (b) QuickJS: `JSClassDef` +
   `JSCFunctionListEntry` table; (c) a Rust trait (`NodeImpl`, `ElementImpl`...) the
   hand-written spec-step code implements once for both engines; (d) for `[ImplementedIn=JS]`
   interfaces, JS glue (conversions, brand checks, `@@toStringTag`, enumerability) wrapping
   the boot JS implementation, which replaces most of conform.js.
4. Conversions follow the WebIDL ES binding rules (DOMString, USVString, unions, sequences,
   dictionaries, callbacks, `[LegacyNullToEmptyString]`, `[Clamp]`, typed arrays by pointer +
   length without copying).
5. Reflectors: one native object per DOM node, created lazily, holding the node id in a
   reserved slot. The node -> reflector link lives in the node's arena data and is traced by a
   GC root hook (SM extra-roots tracer / QuickJS mark function) over the document's live
   nodes. Detached nodes keep their reflector only while JS holds it (Servo's model).
6. Hibernation: generated static class tables live in the exe image (allowed by invariant 2,
   no ASLR). QuickJS-ng `JS_NewClassID(rt, &id)` writes a process static; register classes in
   a fixed order per runtime so the static equals every runtime's id (invariant 5 hazard,
   record in blitz-statics.md). Reflector reserved slots hold ids, never Rust pointers.
7. A side benefit: native classes shrink the boot JS evaluated in every tab, which cuts tab
   creation time and per-tab heap (both are footprint numbers).

Cost of the per-call op dispatch today: **not measured.** M1 adds `bench --only dom`
(microbenchmarks: 1M getAttribute, appendChild/removeChild churn, childNodes iteration,
getBoundingClientRect after a style write, classList.toggle) and Speedometer 3 as the
real-world score, run on SM and QuickJS. Every migration step reports before/after.

Migration path (tree compiles and gates stay green at every step):
1. M1: generator + `bindings/` runtime support + one pilot slice (Node tree accessors,
   Element get/setAttribute, DOMTokenList) behind `SARKO_BINDINGS=gen` (default off). Both
   paths live. Gates: jstest, `--jsrevive`, WPT dom/nodes on both settings, dom microbench.
2. M2: flip the default when the pilot is faster and WPT-equal; then move Node, Element,
   Document, CharacterData, HTMLElement + reflected attributes, CSSStyleDeclaration, DOMRect,
   layout queries, URL, TextEncoder/Decoder. Each interface that moves deletes its prelude/
   platform code and its jsdom ops in the same commit (one source of truth). jsdom.rs is
   split (state/scripts, timers/events, DOM ops, modules) as ops leave it.
3. M3: canvas 2D, media, crypto, workers, IndexedDB backend; boot JS families get generated
   JS glue.
4. QuickJS parity per step is generated from the same IDL; a step may land SM-only with
   QuickJS on the old path while the trait impl is shared.
Budgets per step: WPT never lower per directory, snapshot size +10%, per-tab arena +10%,
Octane -5% (CLAUDE.md), dom microbench must improve.

### 2.4 Tab template snapshots (sarko-specific)

New tabs currently boot every JS context and evaluate all boot scripts. With hibernation we
can do what V8 startup snapshots do, more completely: build one "blank tab" arena at first
start (statics, document, JS world with all boot JS evaluated), hibernate it as a template,
and create each new tab by mapping the template copy-on-write (3-8 ms measured for revive)
then navigating. Pages share the template's clean pages until written. Plan: M3 stream
`template`, gated by a cross-process test and the footprint bench (tab creation ms, private
MB per tab).

---------------------------------------------------------------------------------------------

## 3. Feature and consistency inventory

Status: done / partial / missing, judged from code and task files. Priority: P0 blocks common
sites or the core promise; P1 visible gap; P2 polish; P3 later or niche. Proof: the suite that
must pass (WPT dir, test262 subset, or own selftest). "+rt" = needs the runner upgrades in
section 5 (wptserve, testdriver, reftests).

### 3.1 Site compatibility

| item | status | P | proof |
|---|---|---|---|
| HTML drag and drop (draggable, dragstart..drop, DataTransfer, effectAllowed/dropEffect, drag image) | missing | P0 | html/editing/dnd (+rt testdriver actions), new `--selftest --dnd` |
| Pointer-driven drag (pointer events, capture, touch-action, `user-select: none` during drag) | partial (pointer capture landed; no touch-action) | P0 | pointerevents (+rt), uievents |
| Drag from OS into page (files, text) and from page to OS | missing | P1 | `--dnd` (OLE IDropTarget/IDropSource on Windows; XDND/wl_data_device on Linux) |
| Selection API (getSelection, Range, Selection, selectionchange) | partial (Blitz drag selection; JS API is a stub) | P0 | selection, dom/ranges |
| Clipboard (async Clipboard API, copy/cut/paste events, DataTransfer) | partial (Win32 text, shell-side; brokered clipboard missing in process mode) | P1 | clipboard-apis (+rt) |
| contenteditable, execCommand, beforeinput/input, InputEvent.getTargetRanges | missing | P1 | editing, input-events |
| Forms (all controls, validation, select popup, date/color pickers, form-associated CE) | partial (42/42 own; no select widget) | P0 | html/semantics/forms, `--forms` |
| Focus and keyboard (tabindex order, autofocus, focus-visible, accesskey, keyboard scrolling of overflow boxes) | partial | P0 | html/interaction/focus, uievents, `--interaction` |
| IME (composition events, TSF on Windows, IBus/Fcitx via text-input on Linux) | missing | P1 | uievents/keyboard composition tests (+rt), manual |
| Scrolling: smooth (`scroll-behavior`), programmatic | partial (scroll()/scrollTo landed 75bb054; no smooth) | P1 | cssom-view |
| position: sticky | partial (parsed, not verified sticky) | P0 | css/css-position reftests (+rt) |
| scroll-snap | missing | P2 | css/css-scroll-snap |
| overscroll-behavior, scrollbars, scrollbar-gutter | missing (scrollbars feature off) | P2 | css/css-overscroll-behavior, css/css-scrollbars |
| IntersectionObserver / ResizeObserver | partial (webstd/dom.js, real geometry; timing not per spec) | P0 | intersection-observer, resize-observer |
| PerformanceObserver, performance timeline, user timing, resource timing, navigation timing | missing | P1 | performance-timeline, user-timing, hr-time, resource-timing, navigation-timing |
| MutationObserver (parser and internal mutations, coalescing) | partial | P0 | dom/nodes MutationObserver-* |
| CSS features Stylo parses but Blitz/Taffy may not lay out or paint (multicol, writing modes, tables details, sticky, container queries, `:has()` invalidation, subgrid) | partial, per spec unknown | P1 | css-* reftests (+rt), see 5.1 |
| Fonts (@font-face edge cases, font-display, unicode-range, variable fonts, per-script fallback, Linux font set) | partial | P1 | css/css-fonts |
| Images (AVIF/HEIF/JXL via WIC landed; srcset/sizes, lazy loading, decode(), image-set, color management) | partial | P1 | html/semantics/embedded-content/the-img-element |
| SVG (inline SVG with filters, `filter: url(#)`, SMIL, text, markers, patterns) | partial (SVGGeometryElement, filtered SVG images via resvg) | P1 | svg |
| iframes (scripts, realms, postMessage, sandbox, srcdoc, lazy, cross-origin isolation, out-of-process) | partial (`--iframes` 7/7; in-process only) | P0 | html/browsers/windows, html/webappapis/messaging, html/semantics/embedded-content/the-iframe-element (+rt multi-origin) |
| Popups (window.open with features, opener, noopener, COOP) | partial (opener stub) | P1 | html/browsers/the-window-object (+rt) |
| Auth (Basic/Digest done; WebAuthn/passkeys, FedCM) | partial | P2 (WebAuthn P2, FedCM P3) | own forms-live, webauthn (+rt virtual authenticator) |
| Cookies (SameSite, PSL, partitioned/CHIPS, storage partitioning by top-level site) | partial (jar + SameSite; no PSL, no partitioning) | P1 | cookies (+rt), storage-access-api |
| Service workers, Cache API, offline, push | missing | P1 | service-workers (+rt) |
| Notifications | missing (embed hook only) | P2 | notifications (+rt) |
| Permissions API | missing (embed bootstrap decision only) | P2 | permissions |
| Web components (shadow style scoping, retargeting, slotchange, customized built-ins, form-associated) | partial (web-components.md gaps 4-5) | P0 | shadow-dom, custom-elements, css/css-scoping |
| History, navigation API, bfcache | partial (history done; Navigation API, bfcache missing) | P1 | html/browsers/history, navigation-api |
| Event loop semantics (microtask checkpoints, task sources, rendering steps) | partial | P0 | html/webappapis/scripting/event-loops |
| WebAssembly, SharedArrayBuffer/Atomics (COOP/COEP) | not evaluated on SM | P1 | wasm/jsapi, test262 Atomics, html/cross-origin-embedder-policy (+rt) |
| Accessibility tree (accesskit in blitz-dom; UIA on Windows, AT-SPI on Linux) | missing (not wired) | P1 | accname, wai-aria (+rt testdriver get_computed_role) |
| Printing / PDF | missing | P3 | print reftests |

### 3.2 Media

| item | status | P | proof |
|---|---|---|---|
| Video pipeline as a compositor layer (no page repaint per frame, B8) | missing | P0 | `--media`, bench video case |
| Hardware decode Windows (MF D3D11) | done | - | `--media` |
| Hardware decode Linux (VA-API via FFmpeg) | missing | P1 | `--media` on Linux |
| Zero-copy: NV12 texture + WGSL conversion (P4.1), then D3D11 shared handle -> Vulkan/D3D12 import (P4.2); dmabuf -> Vulkan on Linux | missing | P0 (P4.1), P1 (P4.2) | bench video: decoder ms, main-thread ms per frame, dropped frames |
| MSE: eviction (B7), WebM in MSE, seeking non-linear, `changeType`, typed-array append | partial | P0 | mediasource (static files) |
| Media elements WPT | not run | P1 | html/semantics/embedded-content/media-elements |
| EME: ClearKey | missing | P2 | encrypted-media (clearkey) |
| EME: Widevine/PlayReady | out of scope (licensing) | P3 | - |
| WebAudio | missing | P1 | webaudio |
| WebCodecs | missing | P2 | webcodecs |
| getUserMedia, MediaRecorder, screen capture | missing | P2 | mediacapture-streams (+rt fake devices), mediacapture-record |
| WebRTC | missing | P2 | webrtc (+rt) |
| playbackRate audio time-stretch, Picture-in-Picture, Media Session | missing | P2-P3 | media-elements, mediasession |

### 3.3 Graphics

| item | status | P | proof |
|---|---|---|---|
| GPU raster (vello/wgpu), CPU fallback | done | - | `--selftest`, bench render |
| Render thread (encode, submit, vsync off main) | done | - | bench render |
| Compositor: segments + cache (P3 step 2), retained layers (step 3: scroll as transform, video/canvas textures, transform/opacity animations off main thread) | partial (step 1 opt-in) | P0 | bench render (scroll, panes, glass), `--anim`, `--selftest` pixels |
| Threaded/async scrolling (compositor applies scroll between main-thread frames, APZ-style, Blitz stays the source of truth after commit) | missing | P1 | bench render with a busy main thread (timers fixture) |
| Damage tracking / partial raster on CPU path | partial | P2 | bench render cpu |
| GPU raster in process mode (content records scene, broker/GPU process rasters) | missing | P0 | `--process`, bench mem |
| Pipeline cache on disk (A6), event-driven loop (A3), present mode/latency | missing | P1 | bench startup, idle CPU |
| Decoded images outside arenas, shared image store, GPU upload once (B9) | missing | P0 | bench hib (snapshot size), `--selftest` |
| Canvas 2D on GPU, OffscreenCanvas | missing | P1 | html/canvas/element (+rt reftests), html/canvas/offscreen |
| WebGPU | missing | P1 | webgpu CTS subset (Linux VM via lavapipe, Windows locally) |
| WebGL 1/2 | missing | P1 | webgl conformance subset |
| HDR, color management (wide gamut images) | missing | P3 | css/css-color reftests |

### 3.4 Stability

| item | status | P | proof |
|---|---|---|---|
| Crash log + message box, GPU crash fallback | done | - | - |
| Content-process crash containment, sad-tab reload | done (process mode) | - | `--process` |
| Minidumps / symbolized crash reports (local only, no telemetry) | missing | P1 | crash test switch `SARKO_CRASH_TEST` |
| Hang watchdog: JS (done: 10 s SM), render thread, network, content process heartbeat | partial | P1 | selftests with injected hangs |
| Fuzzing: HTML/CSS/JS (cargo-fuzz on the VM), snapshot `read_info`, IPC frame decoding, embed protocol | missing | P1 | fuzz targets run nightly on the VM, corpus in tests/fuzz |
| Memory limits per tab (job object 2 GiB exists), arena exhaustion handling (verge) | partial | P1 | bench mem stress |
| Long-run soak (24 h corpus browse, hibernate/revive loops) | missing | P1 | `corpus --soak` on the VM |

### 3.5 Security hardening

| item | status | P | proof |
|---|---|---|---|
| Sandbox per tab process (Windows: restricted token + job; AppContainer after `.reloc` fix; win32k lockdown once no GPU/UI in content) | partial | P0 | `--process`, `SARKO_PROBE=1` sandbox probe |
| Sandbox Linux (seccomp-bpf, user/pid/net namespaces, landlock) | missing | P0 (with Linux) | probe on Linux |
| Site isolation (process per site; cross-origin iframes out of process) | missing | P1 (site per process), P2 (OOPIF) | html/browsers/origin, own `--iframes` |
| Same-origin enforcement in JS (storage, cookies, frames: done for frames) | partial | P0 | html/browsers/origin (+rt) |
| CORS for fetch/XHR, CORB/ORB | missing | P0 | fetch/api/cors, cors, fetch/orb (+rt) |
| CSP (script-src, nonces, hashes, frame-ancestors), X-Frame-Options | missing | P1 | content-security-policy (+rt), x-frame-options |
| Mixed content blocking/upgrading | missing | P1 | mixed-content (+rt) |
| HSTS (preload list + header), certificate errors UI, revocation | missing | P1 | own net tests |
| Spectre: process isolation, COOP/COEP, timer coarsening (100 us, 5 us when cross-origin isolated) | missing | P1 | hr-time, html/cross-origin-opener-policy (+rt) |
| Untrusted input parsing: snapshots (keyed MAC), IPC (no panics, exists), images/fonts/media decoders out of the content process or sandboxed | partial | P1 | fuzz targets |
| Referrer-Policy (header, meta, per element) | partial | P1 | referrer-policy (+rt) |

### 3.6 DevTools

| item | status | P | proof |
|---|---|---|---|
| Remote protocol: CDP subset over WebSocket (Runtime.evaluate/console, DOM.getDocument/querySelector, CSS computed style, Network events, Page.navigate/captureScreenshot, Input.dispatch*, Target for tabs) | missing | P1 | own CDP selftest; Puppeteer/Playwright `connectOverCDP` smoke script |
| Console (exists in F12 panel), element inspector, network panel, performance profiler (SARKO_JS_SAMPLE + frame stats as a trace) | partial (console) | P1 | chrome selftest |
| Front end: Chrome DevTools frontend in any Chromium via CDP first; a native inspector panel in sarko's chrome later | missing | P2 | manual |

Decision: CDP subset first. One protocol serves the embedder (Panes), automation, the owner's
debugging, and later a WebDriver BiDi bridge for wptrunner if we ever want it.

### 3.7 Embedding (Panes)

| item | status | P | proof |
|---|---|---|---|
| Protocol v2, Node/Bun client, Electron facade | done | - | `sarko-host --selftest`, embed-js/test.mjs |
| sarko-host on process per tab (Tabs table keyed by view id) | missing | P0 | `sarko-host --selftest` with `SARKO_PROCESS=1` |
| Frame delivery: shared-memory frames (offscreen, Wayland) and GPU presentation (shared texture / DirectComposition) instead of GDI blit | missing | P0 | embed selftest, bench |
| Cross-process restore across host restarts | partial (per-tab folders in process mode) | P1 | embed selftest |
| Rounded corners, airspace, onHeadersReceived, auth events | missing | P1-P2 | embed selftest |
| Footprint contract (documented settings, budget events, keep-alive API from multitasking.md) | missing | P1 | bench mem through sarko-host |

### 3.8 Memory and CPU footprint

| item | status | P | proof |
|---|---|---|---|
| Idle CPU ~0 (event-driven loop A3; tabs with no due timer never wake) | partial (60 Hz idle loop) | P0 | bench idle CPU |
| Background throttling, freeze, warm hibernation, budget manager (multitasking.md) | partial (idle hibernate after 90 s in process mode) | P0 | bench mem, new `--lifecycle` selftest |
| Per-tab RAM on SM (nursery, GC tuning, JIT tiers for background tabs) | partial | P0 | bench mem on SM, owner's 5-tab session |
| Lazy init (GPU device in background, Intl/IDB lazy, boot JS shrink via bindings, tab templates) | partial | P1 | bench startup, tab creation ms |
| One settings file (profile `settings.toml`) replacing scattered env vars for policy knobs, exposed through the embed API | missing | P1 | selftest reads/writes settings |
| Fetcher thread per request -> async pool | missing | P2 | bench mem threads count |

### 3.9 Linux and Windows parity

| item | status | P | proof |
|---|---|---|---|
| Phase -1 seams on Windows (arena split, platform module, toolchain file) | missing | P0 | Windows gates unchanged |
| Phase 0: Linux headless, QuickJS, CPU renderer, arena + cross-process revive | missing | P0 | `cargo test -p sarko` on Linux, `--selftest` |
| Phase 1: SpiderMonkey on Linux (--wrap hooks, GNU map, TLS) | missing | P0 | `--jsrevive` on Linux |
| Phase 2-5: process+sandbox, window+GPU, media, embedding on Linux | missing | P1 | stream selftests on Linux |
| Every gate and WPT run reported per OS | missing | P1 | check.sh per OS |

---------------------------------------------------------------------------------------------

## 4. Roadmap

Milestones are ordered by dependency, not dates. Each milestone lists streams that can run in
parallel: each owns its files; shared files (engine.rs, jsdom.rs, browser.rs, Cargo.toml,
src/arena.rs, .cargo/config.toml, CLAUDE.md) stay with the lead, and a stream that needs a
change there writes it into its task file for the lead to apply (CLAUDE.md "Working style").
Hook lines into shared files stay one commented line each, as the existing streams do.

Global targets (all milestones measure against them; numbers are release builds, GTX 1070
machine for GPU, medians, report machine load):
- WPT: about 95% per curated directory by M5 (interim targets per milestone below).
- Frame time: main-thread median < 6.9 ms (144 Hz) on every bench render page; scroll-only
  frames < 3 ms after compositor step 3.
- Idle CPU: < 1 ms/s with 20 tabs (19 hibernated), < 5 ms/s with 20 live idle tabs (today
  2.6 and 14.8, QuickJS era).
- RAM: per live tab private <= 15 MB median on the fixture mix on SM; empty content process
  <= 7 MB; broker+GPU base <= 100 MB.
- Revive: in-process < 1 ms, warm cross-process < 5 ms, first frame after revive < 16 ms
  (needs the saved last frame or GPU raster).
- JS: Octane/JetStream SM never -5%; Speedometer 3 tracked from M1.

### M1: foundations (conformance infrastructure, bindings pilot, DnD, compositor cache)

| stream | owns | work | exit |
|---|---|---|---|
| wpt-infra | webstd/wpt.rs (split into webstd/wpt/ if it grows), tests/wpt/**, scripts/wpt/**, tasks/conformance.md | Section 5 steps 1-4: upstream MANIFEST.json, expectations files, external wptserve over an SSH tunnel, testdriver.js backed by input.rs App methods, reftest mode (CPU renderer), sharding, wptreport JSON. Needs from the lead: a host-resolver rule and extra-CA switch in src/net.rs | runner runs dom/, url/, encoding/, fetch/ (incl. .py tests) against wptserve; first reftest dir (css/css-flexbox) produces numbers |
| streams | webstd/streams.js | Streams per spec, byte streams, BYOB, pipeTo, tee; Response.body becomes a real ReadableStream (platform.js fetch body section by arrangement with fetch stream) | streams/ >= 95% (from 17/629) |
| fetch | webstd/headers.js, new webstd/fetch.js (fetch/Request/Response/Body/XHR move out of platform.js), forms.js body encoding hooks | Fetch spec steps; CORS mode/credentials/redirect semantics in JS with the enforcement point requested in net.rs from the lead | fetch/ >= 800/847 (from 590); xhr/ baseline recorded |
| bindings | tools/webidl-gen, spikes/blitz-arena/webidl/, src/bindings/ (new), js_sm/ (class registration only), src/js_quickjs.rs + csrc/shim.c (class registration only) | Section 2.3 step 1 and `bench --only dom` (bench_parts/dom.rs) + Speedometer 3 fixture | pilot behind SARKO_BINDINGS=gen; dom microbench numbers both settings; jstest, jsrevive green |
| dnd | new spikes/blitz-arena/src/dnd/ (mod.rs, datatransfer, os/windows.rs OLE), new webstd/dnd.js; one hook line in input.rs | HTML DnD processing model (drag start on draggable after threshold, dragenter/over/leave/drop/end, DataTransfer + items + files, drop effects, drag image as a snapshot of the element); OS drop target/source in the broker | new `--selftest --dnd` (sortable list, file drop from a fake source, cross-process revive mid-page); html/editing/dnd >= 80% |
| perf (running fork) | render*.rs, vendor/vello, vendor/blitz-paint | P3 step 2 (segment cache), A3 event-driven loop request, A6 pipeline cache | panes/glass GPU ms below the old filter-cache path; idle CPU < 1 ms/s with all background tabs hibernated |
| lead | shared files, merges, gates | Phase -1 seams (arena.rs split per code-health.md, platform module, rust-toolchain.toml channel), cargo-xwin validation (build-vm.md 4 steps), net.rs switches for wpt-infra, jsdom.rs hook lines | Windows gates unchanged; Linux `cargo check` of the root crate passes on the VM |

M1 exit gates: check.sh; `--jstest` both engines; `--jsrevive`; `--process`; `--media`;
`--anim`; `--interaction`; `--forms`; `--iframes`; new `--dnd`; WPT fetch/ >= 800/847,
streams/ >= 95%, data-urls 154/154 kept, dom/events + dom/abort + timers + encoding + url
reported per directory with no regression from 5206/5917; bench --quick compared.

### M2: native DOM, CSSOM, interaction depth, Linux headless

| stream | owns | work | exit |
|---|---|---|---|
| bindings | src/bindings/**, jsdom.rs DOM-op arms as they are deleted (lead approves each), prelude.js/platform.js sections that move | Section 2.3 step 2: Node, Element, Document, CharacterData, HTML reflected attributes, CSSStyleDeclaration, DOMRect + layout queries, URL, TextEncoder/Decoder (encoding_rs) | dom/nodes, dom/ranges (partial), html/dom reflection >= 90%; encoding/ >= 95%; url/ >= 98%; dom microbench >= 3x faster than M1 baseline (target, to verify) |
| cssom | new webstd/cssom/ (Rust) + vendor/blitz-dom cssom.rs patches | getComputedStyle on resolved style (incl. non-rendered elements), CSSOM sheets/rules, matchMedia live, cssom-view geometry | cssom/ >= 85%, cssom-view/ >= 80% |
| editing | input.rs (selection/editing parts; lead splits input.rs into pointer / keyboard+editing / focus first), new webstd/selection | Selection API over Blitz selection, Range, contenteditable basics, execCommand subset, clipboard events + async Clipboard API, brokered clipboard in process mode, keyboard scrolling of overflow boxes, select popup (shell-drawn) | selection/ >= 80%, editing/ basics, clipboard-apis >= 80%, uievents >= 85%, pointerevents >= 80% |
| observers | webstd/dom.js observer parts, new webstd/perf.js | IntersectionObserver/ResizeObserver timing in the rendering steps, PerformanceObserver, user timing, hr-time, event loop rendering steps with rAF on the frame clock | intersection-observer, resize-observer, performance-timeline, user-timing, hr-time >= 90% |
| linux | src/arena/os/linux.rs, platform/linux.rs, scripts/linux-vm/**, Cargo target sections (via lead) | Phase 0 and Phase 1 (platform-ports.md): headless, CPU renderer, QuickJS then SpiderMonkey, font set | `cargo test -p sarko`, `--selftest`, `--jsrevive` pass on Linux; WPT runs on Linux |
| perf (fork) | as M1 | P3 step 3 (layers: scroll transform, video/canvas textures, compositor-run transform/opacity animations), P4.1 NV12 video texture, B7/B9 | wikipedia/panes scroll frame < 3 ms; video frame does not dirty the page |

M2 exit gates: all M1 gates; WPT per-dir targets above; first css reftest dirs reported
(css-flexbox, css-display, css-box, css-backgrounds) with baselines; Linux gates green.

### M3: security and process model, GPU in process mode, workers, footprint

| stream | owns | work | exit |
|---|---|---|---|
| process | ipc/**, bin/browser_parts/proc_mode.rs, bin/sarko_content.rs | GPU raster in the broker from scene encodings, shared image store, brokered features (auth prompt, file pickers, downloads, clipboard), process grouping per site, sarko-host on process per tab, then default on | `--process` with GPU; sarko-host selftest in process mode; process mode default |
| sandbox | ipc/win.rs, new ipc/linux_sandbox.rs, .cargo/config.toml content-exe flags (via lead) | `.reloc`-less content exe + AppContainer, win32k lockdown, seccomp/namespaces/landlock on Linux, snapshot keyed MAC | sandbox probe table all "denied" for files/network; revive in AppContainer |
| websec | new src/net/policy/ (cors.rs, csp.rs, mixed.rs, hsts.rs, psl), hook lines in net.rs | CORS, ORB, CSP, mixed content, HSTS + preload, Referrer-Policy, cookie PSL + partitioning, COOP/COEP + timer coarsening | fetch/api/cors, cors/, content-security-policy (core dirs), mixed-content, referrer-policy >= 85%; cookies/ >= 80% |
| workers | web/worker.rs, web/worker.js, new web/thread.rs | dedicated workers on their own threads (own context, tab slot, parked at freeze), module workers, SharedWorker, structured clone native, transferables | workers/ >= 85%, webmessaging >= 90%; cross-process revive with a running worker |
| storage | web/store.rs, web/idb.js, new web/idb/ backend | native IndexedDB backend (incremental, indexes), storage partitioning, quotas, StorageManager | IndexedDB/ >= 90%, webstorage/ >= 95% |
| template | new src/tmpl.rs (tab template snapshot), one hook in engine.rs | section 2.4 | new tab ms and per-tab private MB down vs M2; cross-process test |
| lifecycle | new src/lifecycle/ (budget manager), multitasking.md | tab states, background throttling, freeze, warm hibernation, keep-alive API, settings.toml | `--lifecycle` selftest; idle CPU target met |

M3 exit gates: M2 gates; process mode default with GPU; sandbox probe; footprint targets
(idle CPU, per-tab RAM on SM) met or explained in the commit message.

### M4: media, graphics APIs, devtools

| stream | owns | work | exit |
|---|---|---|---|
| media | media/** , media.js | zero-copy P4.2 (D3D11 -> wgpu import; VA-API dmabuf on Linux), MSE typed-array append + WebM + eviction, media-elements WPT, WebAudio (native graph, cpal/WASAPI output), WebCodecs | mediasource >= 90%, media-elements >= 80%, webaudio >= 70% (first pass), bench video targets |
| gpu-apis | new web/gpu/ (webgpu.rs, webgl/), gpu.webidl bindings | WebGPU on wgpu (gpu-apis.md steps 1-3), WebGL2 subset on wgpu, canvas 2D on GPU, OffscreenCanvas | WebGPU CTS subset, WebGL conformance subset, html/canvas >= 85%, hibernate/revive of GPU state cross-process |
| devtools | new src/devtools/ (CDP server in the broker), chrome/panel.rs | CDP subset (3.6), inspector panel basics, network panel from SARKO_NET_LOG data, trace export of frame stats + JS samples | CDP selftest; Playwright connectOverCDP smoke runs |
| linux-desktop | platform/linux window, GPU, media, embedding (Phases 2-5) | X11 + Wayland via minifb/wgpu Vulkan, PipeWire/ALSA audio, FFmpeg | `--media`, `--process`, sarko-host selftest on Linux |

### M5: breadth to 95% and hardening at scale

Streams by remaining WPT gap (section 5.1 table): service workers + Cache API, Navigation API
+ bfcache, accessibility (accesskit -> UIA, AT-SPI), web components gaps (style scoping,
retargeting, slotchange, customized built-ins), CSS layout gaps found by reftests (sticky,
multicol, tables, writing modes, scroll-snap), getUserMedia/WebRTC, permissions/
notifications, fuzzing on the VM nightly, 24 h soak, test262 subsets on both OSes.
Exit: every curated directory >= 95% or an owner-approved exception with the reason;
fuzzers clean for 72 h; soak without crash; footprint and frame targets held.

### M6: beta

backlog.md "decent engine" definition met on the top-30 corpus on both OSes; Panes branch
hosts sarko tabs; alpha releases only on owner request (unchanged policy).

---------------------------------------------------------------------------------------------

## 5. WPT at scale

### 5.1 Directories, server needs, today, milestone, target

"Today" is measured only where a task file or the coordinator gives it; otherwise "not run".
Server column: S = static files suffice (today's runner); W = needs wptserve (Python handlers
`*.py`, `.sub.` substitution, `*.headers` files, multiple hosts/ports, https, WebSocket
handlers); T = needs testdriver.js (synthetic input, permissions, etc.); R = reftests.

| directory | server | today | milestone | target |
|---|---|---|---|---|
| fetch/api | S+W (cors, redirect, inspect-headers .py) | fetch/ 590/847 | M1 | 95% (800+) |
| fetch/data-urls | S | 154/154 | M1 | keep 100% |
| fetch/ (cors, orb, metadata, range, stale-while-revalidate, private-network-access) | W | not run | M3 | 95% |
| xhr | W (nearly all .py) | not run | M1 baseline, M3 | 95% |
| streams | S | 17/629 | M1 | 95% |
| url | S | in 5206/5917 aggregate, per-dir not recorded | M1 | 98% |
| encoding | S (+W for a few legacy decode .py) | in aggregate; legacy encodings fail | M2 (encoding_rs) | 95% |
| dom (events, abort, nodes, ranges, traversal, collections, lists) | S (+W .sub few) | events/abort in aggregate; nodes/ranges not run | M1-M2 | 95% |
| html/webappapis (timers, scripting/event-loops, microtask, structured-clone, atob) | S/W | timers in aggregate | M2 | 95% |
| html/dom (reflection, documents, elements) | S | not run | M2 | 95% |
| html/semantics (forms, scripting-1, embedded-content/the-img-element, the-iframe-element, interactive-elements) | S/W/T | not run | M2-M3 | 90% M3, 95% M5 |
| html/semantics/embedded-content/media-elements | S/W | not run | M4 | 95% |
| html/browsers (windows, history, origin, the-window-object, browsing-the-web) | W (multi-origin) | not run | M3-M5 | 95% |
| html/editing/dnd | T | not run | M1 | 80% M1, 95% M5 |
| html/canvas | S+R | not run | M4 | 90% |
| uievents, pointerevents | T | not run | M2 | 95% |
| selection, editing, input-events | T | not run | M2-M5 | 80% M2, 95% M5 |
| clipboard-apis | T | not run | M2 | 95% |
| webstorage | W (.sub, multi-origin for events) | not run | M3 | 95% |
| IndexedDB | S/W | not run | M3 | 95% |
| workers, webmessaging, html/infrastructure/safe-passing-of-structured-data | W | not run | M3 | 95% |
| websockets | W (pywebsocket `_wsh.py` handlers) | not run | M3 | 95% |
| eventsource | W | not run | M3 | 95% |
| FileAPI | S/W | not run | M2 | 95% |
| intersection-observer, resize-observer | S (+R some) | not run | M2 | 95% |
| performance-timeline, hr-time, user-timing, resource-timing, navigation-timing | S/W | not run (APIs mostly missing) | M2-M3 | 95% |
| web-animations | S (+R) | not run | M2 | 90% M2, 95% M5 |
| cssom, cssom-view | S (+R some) | not run | M2 | 95% |
| css/css-* where Stylo/Blitz implement (flexbox, grid, box, display, position, overflow, backgrounds, color, values, variables, cascade, selectors, fonts, text, transforms, transitions, animations, masking, filter-effects, contain, sizing, align, inline, tables, writing-modes) | S+R | not run | M2 first dirs, M5 all | 80% M3, 95% M5 (layout dirs like tables/writing-modes may need owner-approved exceptions) |
| svg | S+R | not run | M4-M5 | 90% |
| shadow-dom, custom-elements, css/css-scoping | S/T | not run | M2-M5 | 95% |
| service-workers | W (https, scope) | not run (missing) | M5 | 90% |
| content-security-policy, mixed-content, referrer-policy, cors, cookies, html/cross-origin-* | W | not run (missing) | M3 | 85% M3, 95% M5 |
| mediasource | S | not run | M4 | 95% |
| webaudio | S | not run (missing) | M4 | 70% M4, 90% M5 |
| webcodecs | S | not run (missing) | M4-M5 | 85% |
| webgpu (CTS), webgl (Khronos conformance) | separate suites | not run (missing) | M4 | CTS subset 90% |
| accname, wai-aria | T | not run | M5 | 90% |
| wasm/jsapi | S | not run | M3 | 95% |

### 5.2 Runner upgrades (wpt-infra stream, M1)

Our runner stays the executor (in-process, headless, tabs reused, no WebDriver): it is faster
than wptrunner + a WebDriver bridge and needs no Python on Windows. What changes:
1. **Upstream manifest**: run `wpt manifest` on the VM, ship the relevant part as
   tests/wpt/MANIFEST.json (or a filtered text export). Selection by directory, not by
   hand-picked files; the curated list becomes a list of directories.
2. **Expectations**: `tests/wpt/expect/<dir>.txt` with per-subtest PASS/FAIL baselines (like
   Gecko's metadata .ini files). The gate is "no subtest regresses", not a total count; new
   passes update the file in the same commit.
3. **Real wptserve**: run upstream `./wpt serve` on the Linux VM (Python, already there).
   - Phase A (M1, Windows binary): SSH tunnel the VM's ports (8000, 8001, 8443, 8444, 9000,
     9443 etc. per wpt's config) to localhost; the browser maps `web-platform.test`,
     `www.web-platform.test`, `www1`, `www2`, `xn--...` hosts to 127.0.0.1 through a new
     host-resolver rule (`SARKO_HOST_RULES`, like Chromium's --host-resolver-rules) and trusts
     wpt's test CA (`SARKO_EXTRA_CA=<pem>`), both in src/net.rs (lead). HTTP disk cache off
     for WPT runs (`SARKO_NO_DISK_CACHE=1`), so test files never touch the local HDD.
   - Phase B (after Linux Phase 0/1): the Linux build runs on the VM next to wptserve.
   - A minimal Rust wptserve subset was considered and rejected: the handlers are Python
     (`*.py`, pipes, `.sub.` substitution, pywebsocket handlers); reimplementing them is
     unbounded work, while the real server is free.
4. **testdriver.js**: vendor implementation backed by engine calls: `test_driver.click`,
   `send_keys`, `action_sequence` (pointer/key/wheel), `set_permission`, `bless`, clipboard
   permissions, `get_computed_role/label` later. Implemented inside the engine through
   input.rs `App` methods (never OS input; CLAUDE.md rule).
5. **Reftests**: `--wpt-reftest`: load test and reference at 800x600 with the CPU renderer
   (deterministic), wait for `reftest-wait` removal and fonts loaded, compare pixels honouring
   `<meta name=fuzzy>` (maxDifference, totalPixels); `==` and `!=` refs from the manifest;
   chains resolved. Failing pairs write PNGs (test, ref, diff) only on the VM. GPU reftest
   mode later (Windows local, opt-in).
6. **Sharding**: `--wpt-chunk k/n` with directory hashing (a directory never splits, as
   wptrunner's dir_hash), one headless browser process per shard, a supervisor restarting a
   shard after a crash or timeout (CRASH/TIMEOUT recorded, run continues), per-test timeout
   10 s (`timeout=long` 60 s). On the 8 vCPU VM: 6 shards.
7. **Reports**: wptreport-compatible JSON per run plus a per-directory markdown table in
   tasks/conformance.md; `--compare` like bench.
8. **test262**: same runner shape (`--test262 <dir>`) on the VM, curated to builtins touched
   by conform.js, Intl, Atomics/SAB, host hooks; both engines.

Rules for the local machine: during development an agent runs only the directory it is
fixing (`--wpt <dir>`), against the tunnelled server, with the disk cache off. Full and
sharded runs happen only on the VM. When the VM is down, full runs wait.

---------------------------------------------------------------------------------------------

## 6. Agent strategy

Constraints: E: is an HDD (one local build queue); the Linux spot VM (8 vCPU, 32 GB, NVMe)
is the main build machine and can vanish; the owner's machine has the only GPU (GTX 1070)
and Media Foundation; JS-only work needs no build (SARKO_BOOT_JS_DIR).

- **How many at once**: the lead plus at most **3 stream agents** plus the running **perf
  fork** = 4 writers. Two builds at a time on the VM (4 jobs each), one local build queue
  (`target-agents/lead`, 4 jobs) owned by the lead. More agents than builds only when the
  extra agents are JS-only.
- **Which agents need Windows**: perf/compositor (GPU), media (MF, WASAPI, D3D11), sandbox
  (AppContainer, job objects), dnd OS side (OLE), editing (TSF IME, clipboard), devtools front
  end checks, accessibility (UIA). They edit source in worktrees and build on the VM when
  cargo-xwin is validated; until then their Windows builds go through the lead's local queue.
  Test runs needing the GPU happen locally, one at a time.
- **VM-only agents**: wpt-infra, streams, fetch, bindings (codegen and check), linux, websec,
  workers, storage, fuzzing, test262. JS-only ones (streams, fetch, most webstd work) iterate
  with SARKO_BOOT_JS_DIR against a binary the lead built once.
- **No local churn**: no agent runs a release build locally; `cargo check` and builds go to the
  VM (`scripts/linux-vm/run.sh`); WPT full runs only on the VM; bench release runs locally
  only by the lead, batched, with nothing else building.
- **Merge flow** (unchanged from handoff.md): agents never run git; the lead commits agent
  work on `agent/<stream>`, merges master into it in the worktree, runs the gates (VM for
  build + headless gates, local for GPU/media/sandbox gates), merges into master, pushes
  master + integration. Snapshot backup before usage limits (.verify/snapshot-all.sh).
- **Gates per merge**: check.sh; the stream's selftests; WPT directories the stream touches
  (no subtest regression against the expectations files); `--jsrevive` and cross-process
  revive for anything touching engine state; bench for hot paths with the CLAUDE.md budgets.
- **Spot VM loss**: nothing authoritative there; worktrees rebuild from pushed commits; a lost
  run is rerun. Long WPT runs write results incrementally (avoid the empty-report-on-crash
  problem seen in third-party wptrunner CI).
- **Exploration subagents** (searches only) run on Haiku per the owner's global rule.

---------------------------------------------------------------------------------------------

## 7. Risks and open questions for the owner

Risks
1. **Bindings migration touches every hot path.** Mitigation: SARKO_BINDINGS switch, both
   paths live until the default flips, per-interface commits, WPT expectations as the gate.
2. **SpiderMonkey per-tab memory** (1 GB for 5 tabs reported) can defeat the footprint goal.
   Re-measure in M1; tab templates (2.4) and GC/nursery tuning are the levers; if still high,
   QuickJS for background-only tabs is a fallback.
3. **YouTube and Google attestation** depend on BotGuard's verdict on our environment, not on
   features; WPT and envcheck progress helps but may not be enough.
4. **Cross-built Windows binaries** need lld + a second map format (build-vm.md); until
   validated, Windows builds stay local and slow.
5. **Linux address space and noexec mounts** (platform-ports.md 1.1) can disable hibernation
   on some systems; the startup check must degrade to "no hibernation", not crash.
6. **wgpu on the VM has no GPU**: GPU gates on Linux rely on lavapipe (Mesa software Vulkan);
   assumption, not checked. Real GPU numbers stay Windows-local.
7. **Compositor-owned scrolling** conflicts with perf-plan's rule that Blitz owns scroll
   state; the APZ-style plan keeps Blitz authoritative after each commit, but async scroll
   adds a second source of truth between commits. Needs care and tests.
8. **WPT 95% everywhere** includes layout directories where Taffy/Blitz lack features
   (tables, writing modes, multicol); those need upstream Blitz/Taffy work or patches in
   vendor/, which is slow.
9. Doc drift: process-model.md says process mode is the default; the code says opt-in.

Open questions
1. **License**: still undecided (README). Porting Ladybird code (BSD-2) and vendoring WPT and
   webref IDL is fine under most choices; WebRTC/FFmpeg choices depend on it.
2. **lld rule**: approve lifting the lld ban for the cross-compiled Windows target once the
   four checks in build-vm.md pass?
3. **QuickJS parity**: keep generating QuickJS bindings for every interface (doubles binding
   test work) or freeze QuickJS at M2 level as a fallback engine? Recommendation: keep it
   generated (it is the same IDL) but gate only SM on new APIs.
4. **WebRTC library**: libwebrtc (large C++ build, battle-tested) vs a Rust stack (str0m or
   webrtc-rs; smaller, less proven). Needs a spike in M4; owner preference on binary size?
5. **EME**: ClearKey only (Widevine needs a Google license). Confirm DRM sites are out of
   scope.
6. **DevTools front end**: rely on Chrome DevTools frontend over CDP (needs any Chromium to
   view), or invest in a native inspector in sarko's chrome? Recommendation: CDP first.
7. **Moving CARGO_TARGET_DIR to the C: SSD** (20-40 GB free needed) would make the local queue
   several times faster (handoff.md). Decide when the VM is unavailable.
8. **Linux distros/fonts**: which distro is the reference for Linux pixel gates (VM is Ubuntu
   24.04), and is shipping a font bundle acceptable (platform-ports.md option B)?
9. **Settings surface**: one `settings.toml` in the profile replacing policy env vars (idle
   hibernate seconds, background throttling, nursery, glyph atlas, spare process, process
   grouping): approve the file and its exposure through the embed protocol?
10. **Snapshot trust**: keyed MAC per profile (M3) or keep header-only as chosen earlier?

---------------------------------------------------------------------------------------------

## 8. Sources

Repository: README, CLAUDE.md and every tasks/*.md as of 114d108; code read in src/js.rs,
src/prelude.js, spikes/blitz-arena/src/jsdom.rs (native dispatcher), js_sm/mod.rs (`__n`),
webstd/wpt.rs, tests/wpt/MANIFEST.txt, bin/browser_parts/proc_mode.rs, vendor/quickjs-ng
quickjs.h (JS_NewClassID), vendor/stylo_taffy convert.rs (sticky).

External (used for section 2.3 and 5.2):
- Servo WebIDL codegen: https://doc.servo.org/script/dom/bindings/index.html ,
  https://github.com/servo/servo/wiki/Servo-and-SpiderMonkey-Report ,
  https://github.com/servo/servo/pull/47794
- Ladybird bindings generator: https://deepwiki.com/LadybirdBrowser/ladybird/1.2-build-system-and-code-generation ,
  https://github.com/LadybirdBrowser/ladybird/pull/12672 (Rust-implemented interfaces),
  https://github.com/LadybirdBrowser/ladybird/pull/12678 , https://github.com/LadybirdBrowser/ladybird/pull/11575
- wptrunner sharding and reftest flags: https://web-platform-tests.org/running-tests/command-line-arguments.html ,
  https://github.com/ericc-ch/tinybrowser/pull/86 (chunked full-suite runs; empty report on crash)
