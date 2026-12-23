# Port survey: Servo, Ladybird and others, mapped onto sarko's gaps

Stream `port-survey` (research only, 2026-12-23). No engine code changed. Sources are sparse,
shallow clones on C: (E: is near its floor):
- Servo `C:/ref/servo` (only `components/` and `Cargo.toml`, commit 7007132e, 2026-12-23, 104 MB).
- Ladybird `C:/ref/ladybird` (only `Libraries/LibWeb`, 81 MB).
- ZeroWeb `E:/Software/ref/zeroweb` (already reviewed in tasks/zeroweb.md; not repeated here).
Line counts below are `wc -l` on those trees.

Two surprises shaped this survey:
1. **Servo's crates are on crates.io** (`servo-xpath`, `servo-media-audio`, `servo-script-webcrypto`,
   all 0.9.0, MPL-2.0), but you can't add them as plain dependencies. Every one of them pulls
   `servo-malloc-size-of`, which depends on `stylo` (crates.io, not our vendored fork),
   `webrender`, `tokio`, `ipc-channel` and others. Ports therefore mean **vendoring a file set
   and removing the `MallocSizeOf` derives and `servo-base` imports**, marked `// sarko patch:`.
2. **Ladybird now has about 660k lines of Rust** in `Libraries/LibWeb/Rust/src` (BSD-2-Clause):
   layout 140k, CSS 241k, painting 69k, editing 21k, animations 19k, SVG 12k and Web Audio
   7.5k. It is built on Ladybird's own CSS engine and its GC, ak and libgfx crates, so it does
   not drop into Blitz. Still, spec-annotated Rust is a much better reference than C++, and the
   permissive license means we can copy algorithm code freely, keeping only the copyright line.

## Licensing (applies to every Servo item)
- MPL-2.0 is copyleft at the file level. A copied or modified Servo file keeps its MPL header
  and stays MPL. Anyone who receives a sarko binary must be able to get the source of those
  files, including our changes. Everything else in sarko keeps whatever license the owner picks,
  closed-source included ("Larger Work", MPL section 3.3). Servo files carry no "Incompatible
  With Secondary Licenses" notice, so they can also be combined with GPL-family code.
- sarko already ships MPL code: Stylo (`vendor/stylo`, MPL-2.0) and SpiderMonkey/mozjs. Adding
  more Servo files puts no new kind of obligation on the project. It only adds files to the
  list whose source must be published.
- Practice: put every Servo-derived file in its own module or vendored crate (`vendor/servo-*`
  or `src/.../servo_*.rs`) with the header intact. Never paste MPL code into an existing
  sarko-original file, or that file becomes MPL too. Record each one in a NOTICE list when
  the license is chosen. "Reference ports" (code rewritten from the spec while reading Servo)
  do not carry the license, but copying line by line does. Decide per item and write the
  decision down.
- Ladybird (BSD-2) and ZeroWeb (MIT, owner-approved) code can go anywhere if the copyright
  notice is kept. The RustCrypto crates, `content-security-policy` and `str0m` are
  MIT OR Apache-2.0.

## Ranked shortlist

| # | Port | From | sarko target | License | Effort | Payoff | Hazards |
|---|---|---|---|---|---|---|---|
| 1 | **XPath** (`document.evaluate`, XPathEvaluator/Expression/Result, createNSResolver). sarko has none today: `evaluate` exists only in idl-lengths.js. | Servo `components/xpath/src` (3,161 lines: parser 844, tokenizer 566, functions 442, eval 390, value 349, lib 331). Generic over `Dom`/`Node`/`Element` traits (lib.rs:23-116); its only dependencies are `markup5ever 0.40` (same as ours) and `log`. | new `vendor/servo-xpath` (derives stripped) + an adapter implementing the traits over blitz-dom + `jsdom::Shadow` (about 300 lines) + new op range + bindings | MPL (vendored crate, unmodified apart from removing the derives) | S (2-3 days) | WPT `domxpath`. Used by sites, extensions and automation scripts, and integrity scripts probe for it (missing API = bot signal). | None. No statics or threads; results are node ids. The evaluation scratch space is allocated inside the arena during the call, which is correct. |
| 2 | **WebCrypto beyond AES-GCM**: HMAC, AES-CBC/CTR/KW, PBKDF2, HKDF, ECDSA/ECDH P-256/384/521, RSA-OAEP/PSS/PKCS1, Ed25519/X25519, import/export raw/spki/pkcs8/jwk, wrap/unwrapKey | Servo `components/script_webcrypto/subtlecrypto/*_operation.rs` (one file per algorithm, 150-1,300 lines; built on RustCrypto: aes, cbc, ctr, aes-kw, hmac, hkdf, pbkdf2, p256/384/521, ecdsa, rsa 0.10, ed25519-dalek, x25519-dalek), `ec_common.rs` 1,238, `rsa_common.rs` 969, `aes_common.rs` 744, `cryptokey.rs` 743. Skip `subtlecrypto.rs` (7,061 lines, mostly WebIDL dictionary normalisation tied to script_bindings). | `spikes/blitz-arena/src/webstd/crypto.rs` (47 lines, ring AES-GCM, op 1220) + `webstd/crypto.js` (172). Needs a wider op range than 1220-1229 (claim it in CLAUDE.md). | MPL for the copied operation bodies (new `webstd/crypto/servo_*.rs` files); normalisation is ours | M (1.5-2 weeks for the common set; skip ML-KEM/ML-DSA/X448/ChaCha) | High. Logins (instagram already hit AES-GCM), JOSE/JWT libraries, E2E apps, Firebase/Auth SDKs; backlog P2 already lists it. | None structural. RNG is `SysRng` per call (BCryptGenRandom, no static). Keys stay in the CryptoKey slot in the JS heap, as today. RSA keygen takes seconds, so run it on a worker outside the arena and copy the key back. Decide ring vs RustCrypto for AES-GCM: one implementation, so move AES-GCM to RustCrypto too. |
| 3 | **Web Audio graph** (OfflineAudioContext first, then AudioContext output) | Servo `components/media/audio` (8,227 lines: graph 843, param 725, block 688, buffer_source 466, panner 430, biquad 420, render_thread 388, oscillator 193, dynamics_compressor 190, analyser, convolver, delay, IIR, wave shaper, offline_sink 107). Pure Rust (petgraph, realfft, fft-convolver, speexdsp-resampler). Alternative: Ladybird `Rust/src/web_audio` (7,541 lines, BSD-2; younger). | new `src/audio/` + bindings; output through the existing WASAPI sink in `src/media` | MPL (vendor `vendor/servo-media-audio`, removing servo-base/malloc_size_of/player/streams) | M-L (2-3 weeks; Offline + Oscillator + Gain + Compressor + Analyser first, about 1 week) | High for bot checks. youtube.md lists "AudioContext (sampleRate unavailable)" among the missing APIs, and audio fingerprinting renders exactly OfflineAudioContext + Oscillator + DynamicsCompressor. Also games and music sites. | Render thread: start it under `arena::outside` (invariant 4; system heap). Graph state lives outside the arena; the arena keeps a description of the graph and rebuilds it on revive (an AudioContext is "suspended" across hibernation). `parking_lot` locks are fine. No lazy statics found (`OnceLock` only per analyser node). |
| 4 | **Table layout**: anonymous table boxes, auto/fixed table algorithm, collapsed borders | Servo `components/layout/table/` (layout.rs 3,154, construct.rs 1,426, mod.rs 516). Works on Stylo `ComputedValues`, the same style types as Blitz. Spec-annotated reference: Ladybird `Rust/src/layout/table_formatting_context.rs` 4,142 + `tree_plan/table_fixup.rs` 673 (BSD-2). | `vendor/blitz-dom/src/layout/table.rs` (862 lines; tables mapped onto a taffy grid; no anonymous boxes; collapsed borders are one uniform gap) | MPL for the vendored Servo module (keep it as its own file inside blitz-dom, which is MIT/Apache) or BSD-2 if the Ladybird code is followed | L (3-4 weeks) | High for "pages break slightly": CSS2/tables about 250 reftests (wpt-css2.md), Wikipedia infoboxes, HN, email and older sites. | Layout runs inside the arena. Servo's code is single-threaded per table with no statics; check that `rayon` isn't used in the copied part. |
| 5 | **CSP** (and frame-ancestors / X-Frame-Options checks) | crates.io `content-security-policy` 0.9 (MIT OR Apache-2.0, maintained by Servo); wiring reference in Servo `components/net/fetch/methods.rs` (1,515; main fetch, CSP/CORS/mixed-content steps) | `src/net.rs` (972) request path + `jsdom.rs` script/eval/inline checks | MIT/Apache crate, our own wiring | M (1 week) | Security P1 in the backlog. A few sites rely on CSP nonces and Trusted Types reporting. | Parse policies per document inside the arena (or keep them on the net side); audit the crate for lazy statics before adding (hazard checklist). |
| 6 | **IndexedDB on a real store** (replace the JS shim) | Servo `components/storage/indexeddb/` (mod.rs 2,628, engines/sqlite.rs 1,471, sqlite/encoding.rs 339) + `script/dom/indexeddb/key.rs` 859 (key encoding/compare), idbcursor/idbobjectstore as spec reference | `spikes/blitz-arena/src/web/idb.js` (357 lines: whole database in JS memory, rewritten as JSON on every commit, linear scans) + `web/store.rs` (294) | MPL (storage engine) | M-L (2-3 weeks) | Medium-high: YouTube, Gmail, WhatsApp Web, Figma and PWAs keep megabytes in IDB; spec-native policy (no JS shims). | sqlite (rusqlite, bundled C) has global init and mutexes, so it must live only in the broker/profile process outside arenas. Connections are OS handles outside arenas. Values cross as structured-clone bytes (`outside_copy`). |
| 7 | **HSTS + cookie store rules** | Servo `components/net/hsts.rs` (284) + preload list in `components/net/resources`, `cookie.rs` 638 + `cookie_storage.rs` 517 (RFC 6265bis: eviction, SameSite, prefixes, public suffix) | `src/net/cookies.rs` (293), `src/net.rs` | MPL | S-M (3-5 days; overlaps ZeroWeb row 6, so do them together) | Login correctness, the security P1 (HSTS). | `hsts.rs:112` is a `LazyLock` preload list. Fine on net worker threads, but it must never be first touched inside `Arena::enter`: force it at startup. |
| 8 | **SMIL on Web Animations** (animate/animateTransform/animateMotion/set) | Ladybird `Rust/src/svg/animation.rs` (2,230, BSD-2; SMIL mapped onto its Web Animations effects) + `attribute_parser.rs`, `path_parser.rs` 1,212 | `spikes/blitz-arena/src/anim/` (waapi.js 689, effect.js 519, mod.rs) | BSD-2 | M (1-2 weeks) once inline SVG can be animated without a re-parse (see SVG notes) | Medium: spinners and icon animations. The owner's "slow SVG animations" is mostly the re-parse, which no port fixes. | None (arena-side state). |

**What to start first:** #1 XPath (a quick win that proves the vendoring and MPL path) in
parallel with #2 WebCrypto (largest owner-visible gap). Then #3 Web Audio, which also closes
the biggest bot-check surface gap. #4 tables is the big layout win but needs a dedicated
layout stream.

**What no port fixes:** the owner's P0s (typing feel, shortcuts firing in inputs, scroll and
frame jank, SVG animation speed) are sarko-internal problems. Servo and Ladybird serve as
behaviour references only (see below). Those need in-house profiling first.

## Per-area notes

### Typing, keyboard shortcuts in inputs, focus
- Likely a sarko bug, not a missing component. `input/keyboard.rs:text_input` turns every
  typed character into `key_down` with an empty `code` and no `keypress` distinction. The JS
  `activeElement` is the shim's own `active` (input/bridge.rs), separate from Blitz focus, so
  page shortcut handlers that check `document.activeElement`, `e.target.isContentEditable`,
  `e.target.tagName` or `e.code` can see the wrong value. Check this first: log `e.target`,
  `activeElement` and `e.code` on GitHub/YouTube/Gmail shortcut handlers while typing.
- References: Servo `script/dom/document/document_event_handler.rs:2104 handle_keyboard_event`
  (dispatch to the focused area, keypress for printable keys, default actions after
  dispatch) and `:2233 handle_ime_event`; `script/dom/document/focus.rs` (1,467: focus update
  steps, focus fixup rule, sequential navigation); Ladybird `Page/EventHandler.cpp` (4,773).
  Text control selection is already native in sarko (`forms/textsel.rs`, parley editor). The
  backlog P2 "selection API is a forms.js stub" is stale; Servo's `text_input.rs` (939) and
  `text_control.rs` (656) bring nothing new.
- IME: ZeroWeb row 13 + Servo `TextInput` composition handling (`end_composition`,
  `take_interrupted_composition`) as reference.

### Scrolling and frame jank
- Servo `components/paint` (6,239) is a WebRender compositor; porting means swapping the
  renderer. Avoid.
- Design references only: Ladybird `Rust/src/layout/partial_relayout.rs`,
  `memo_invalidations.rs`, `fc_run_cache.rs`, `parallel_layout.rs`, `paint_stage.rs` (how
  they avoid full relayout/repaint), Servo's `layout/display_list/stacking_context.rs`
  (1,650) for scroll-tree separation. compositor.md's open items (async scroll, tiles,
  compositor animations) remain in-house work.

### SVG and SVG animation
- Servo does the same as Blitz: it serializes the inline `<svg>` subtree and rasterizes it
  with resvg (`script/dom/svg/svgsvgelement.rs:86 serialize_and_cache_subtree`, invalidated on
  any mutation). It has no SMIL. Nothing to port.
- Ladybird renders SVG natively (`Rust/src/layout/svg_formatting_context.rs`, `Rust/src/svg/`
  12k lines: geometry, paint servers, markers, filters, use_element, text) and runs SMIL
  through Web Animations. That is the model for fixing "slow SVG animations": SVG elements as
  layout nodes painted directly with vello (no usvg re-parse per frame), so an animated
  transform or opacity only repaints. L-sized; a smaller first step is caching the usvg tree
  per subtree and handling transform/opacity on the root as a layer.

### Layout gaps ("pages break slightly")
- Tables: shortlist #4. Floats: taffy has its own (`vendor/taffy/src/compute/float.rs`, 891);
  Servo `layout/flow/float.rs` (1,132) + `layout/tests/floats.rs` (853 lines of float
  placement tests) are worth porting as **tests** for taffy's float code (MPL test file, S).
- Inline: Servo `layout/flow/inline/mod.rs` (3,670) and Ladybird
  `inline_formatting_context.rs` (6,246) are references for inline box edges (wpt-css2.md's
  next item). Their text stacks differ from parley; use them for reference only.
- Servo uses taffy 0.17 for flex/grid too (`layout/taffy/`), and Stylo at the same lineage.
  Stylo patches Servo lands upstream are the cheapest "port": watch servo/stylo for fixes
  before writing our own (vendor/stylo).

### Bot checks: Turnstile, YouTube BotGuard
- recaptcha.md shows sarko now matches headless Edge's request sequence on the Cloudflare
  managed challenge. The remaining signals are missing APIs (youtube.md:220-245), codecs, the
  TLS fingerprint and engine traits.
- Ports that shrink the missing-API list: #3 Web Audio, #2 WebCrypto, #1 XPath. Codecs (VP9,
  Opus in MSE): ZeroWeb row 16.
- TLS fingerprint (rustls under a Chromium UA): the option is the `boring` crate (BoringSSL
  bindings, as used by Chromium-fingerprint HTTP clients) for a Chromium-shaped ClientHello.
  This is the owner's call (CLAUDE.md: no identity spoofing beyond a generic Chromium UA), and
  it adds a C dependency to the net side only (outside arenas). Not a Servo item: Servo uses
  rustls too.

### WebGL / WebGPU
- sarko already has both (src/gpu: WebGPU on wgpu, WebGL translated to wgpu; gpu-apis.md).
- Servo WebGL (`components/webgl` 4,712 + `script/dom/webgl` 20,036) drives native GL through
  surfman (ANGLE on Windows) on its own thread. Avoid as a port. Its validation code is a good
  conformance reference: `script/dom/webgl/validations/tex_image_2d.rs` (928),
  `webglrenderingcontext.rs` (5,941) parameter checks and `extensions/` (12 vs Edge's 35
  extensions in youtube.md).
- Servo WebGPU (`script_webgpu` 9,645 + `components/webgpu` 1,929) uses wgpu-core 31 over IPC;
  sarko's direct wgpu use is simpler. Reference only for error-scope and validation behaviour.

### Canvas 2D
- Servo `components/canvas` (2,074) rasterizes with vello_cpu, like sarko (`web/canvas.rs`
  710). Its `script/dom/canvas/2d/canvas_state.rs` (3,102) is the spec state machine
  (argument validation, compositing, image smoothing, getImageData edge cases). Use it as a
  conformance reference; canvas fingerprinting is part of the bot surface. S-M, no structural
  port. `vello_cpu_backend.rs:28` has a `thread_local!` (avoid copying it into arena code).

### Networking: fetch, CORS, CSP, cookies, HSTS, HTTP cache
- Servo `net/fetch/methods.rs` (1,515) is a near-literal Fetch spec "main fetch"; `cors_cache.rs`
  (230); `http_loader.rs` (3,316); `http_cache.rs` (1,292); `subresource_integrity.rs` (211).
  sarko's `src/net.rs` (972) + `net/cache.rs` (560) already cover the HTTP cache and a CORS
  mode. Take CSP (#5), HSTS/cookies (#7) and SRI (S, MPL, self-contained) as ports. CORS
  preflight and its cache can follow `methods.rs`/`cors_cache.rs` as a reference port.
- Threads: sarko's net workers never enter an arena, so Servo's `LazyLock`s are acceptable
  there, provided they are initialised before any page thread can touch them.

### Service workers / Cache API
- Servo `script/dom/serviceworker/` (~5k lines) depends on its constellation and thread
  model (`serviceworker_manager.rs` 1,070). Avoid. In sarko a service worker needs its own
  global and arena, plus process-model decisions; design from the spec with Ladybird
  `ServiceWorker/` (HandleFetch.cpp, RustIntegration.cpp) as reference. Cache API store: Servo
  `storage/cache_storage.rs` (594, sqlite) or ZeroWeb row 10, whichever fits the broker store.

### WebRTC
- Servo's is GStreamer webrtcbin (`components/webrtc` 112 + `media/webrtc` 436 glue). Avoid:
  GStreamer is a large LGPL runtime. Use **str0m** (MIT OR Apache-2.0, sans-IO: no runtime and
  no threads, driven by our own loop). It fits sarko well: the peer connection state machine
  lives outside the arena in the broker, sockets are OS handles there, and the arena keeps only
  the JS-visible state. Start with data channels (M), then media via Media Foundation (L).
  DOM reference: Servo `script/dom/webrtc/rtcpeerconnection.rs` (1,684), `rtcdatachannel.rs`
  (426).

### Media
- Servo media playback is GStreamer (`media/backends/gstreamer` 5,769). Avoid. sarko's Media
  Foundation path (src/media, 3,381) is the right base. Only the Web Audio graph (#3) and
  `script/dom/media/mediafragmentparser.rs` (323, media fragment URIs, S) are worth taking.

### WebIDL codegen and bindings
- Servo `script_bindings/codegen/codegen.py` (10,482 lines of Python) emits code for its
  `DomRoot`/`Reflector`/traced-GC object model (DOM objects owned by JS). sarko's reflectors
  are node-id slots over blitz-dom (bindings.md), so the generated code won't fit. Avoid a
  wholesale port; keep extending `tools/webidl-gen/gen.mjs`.
- Worth reading when gen.mjs grows: `script_bindings/conversions.rs` (WebIDL conversions for
  dictionaries, unions, sequences, enums), `codegen.py` union and dictionary emitters, and
  `proxyhandler.rs` (legacy platform objects: named/indexed getters, like Storage). Servo pins
  mozjs 0.28.0 and sarko 0.29.1: close enough that small conversion helpers port with minor
  edits.

### Upstream Blitz / parley
- sarko's vendor/blitz-dom has diverged heavily (sarko patches throughout), so upstream merges
  are costly. Cherry-pick by topic (text input/IME on parley's PlainEditor, accessibility)
  rather than rebasing.

## Avoid list
| What | Why |
|---|---|
| Servo `script` DOM wholesale (298,653 lines) | Bound to its `DomRoot`/`Dom<T>` GC object model, its constellation, IPC and script thread. sarko's DOM is blitz-dom nodes + JS shims + native ops. Port algorithms, never files that `use crate::dom::bindings::*`. |
| Servo `layout` as a replacement for Blitz layout (54,090) | Its own box and fragment tree and display list for WebRender; parallel traversal with rayon (statics hazard). Only the table module (#4) is a sensible extraction. |
| Servo `paint`/WebRender, `constellation`, `servo` (embedding) | A different rendering and process architecture; the renderer would have to be swapped. |
| Servo WebGL (surfman/native GL) and GStreamer media/WebRTC | Native GL thread with ANGLE; GStreamer is a heavy LGPL runtime; sarko already has wgpu WebGL and Media Foundation. |
| Servo service worker manager | Coupled to the constellation and its thread model; sarko needs per-arena globals and a process design first. |
| Servo devtools (11,702) | Firefox remote protocol; sarko speaks CDP (devtools.md). |
| Servo WebIDL codegen | Emits code for a different object model (see above). |
| Depending on published `servo-*` crates directly | They pull `servo-malloc-size-of`, which brings crates.io `stylo`, `webrender`, `tokio` and `ipc-channel`. Conflicts with vendored Stylo and bloats the build. Vendor and strip instead. |
| Ladybird Rust modules as code drops | Built on its own CSS engine (240k lines), GC (`libgc_api`), `ak` and `libgfx_rust`. Copy algorithms (BSD-2 makes that easy), not modules. |
| Servo `hsts.rs` / `vello_cpu_backend.rs` statics copied into arena-side code | `LazyLock` / `thread_local!` first touched inside an arena breaks invariant 5. |

## Reproduce
```
git clone --depth 1 --filter=blob:none --sparse https://github.com/servo/servo C:/ref/servo
git -C C:/ref/servo sparse-checkout set components && git -C C:/ref/servo sparse-checkout add --skip-checks Cargo.toml
git clone --depth 1 --filter=blob:none --sparse https://github.com/LadybirdBrowser/ladybird C:/ref/ladybird
git -C C:/ref/ladybird sparse-checkout set Libraries/LibWeb
```
Both are disposable (185 MB total); delete them when the ports are done.
