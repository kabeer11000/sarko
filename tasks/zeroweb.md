# ZeroWeb: what to port into sarko

Source: https://github.com/leizongmin/ZeroWeb (MIT, Copyright 2026 LEI Zongmin). Its owner granted
sarko's owner full access on 2026-12-22. Shallow clone at E:/Software/ref/zeroweb (exFAT: git needs
`safe.directory`). Pristine taffy 0.12.1 at E:/Software/ref/taffy-up and their fork diff at
E:/Software/ref/taffy-zw.diff (both disposable). Review done 2026-12-22 by three read-only reviews
(layout/render, Web APIs, embed/perf/infra); key claims spot-checked by the lead.

## Rules for anything ported
- Port against the spec, using ZeroWeb code and tests as reference: their pure functions carry spec bugs
  (noted per item). Keep the MIT notice where code is copied; vendor changes marked `// sarko patch:`.
- Never copy files wholesale: layout-engine has 430 `ZW_*` env kill-switches and 186 OnceLock/LazyLock
  flags, thread_local page data (intrinsic_sizing.rs:40), a process-global hash seed (node_id_map.rs:34).
  Strip all of them (hibernation invariant 5). Process-global stores become per-tab or broker-owned.
- Their JS<->Rust bridge passes bytes as decimal strings; convert to `&[u8]` native ops in new op ranges
  registered in jsdom.rs.

## Their numbers are not ours
- "94.3% WPT reftest" is on their own curated copy (zeroweb-wpt-data v1.10, 42% css/CSS2, skip list for
  svg/masking/shapes/animations/JS-mutating tests), with 1% pixel tolerance (5% for text/writing-modes/
  fonts), no reference chains, in-process HTML strings. Their own Chromium-screenshot metric: 58.8%.
- On the 4,780 tests both sets share, sarko passes 3,094 (64.7%) under wptrunner rules.
- Their split into renderer and compositor processes has no measurements behind it, and they re-render
  the viewport on every scroll step. Not a performance source.

## Step 0: measurement (do first)
1. Import css/CSS2 (~9k static Ahem tests; we import 15) and css-ui, css-overflow, css-multicol,
   css-tables, css-pseudo, selectors, css-counter-styles, css-lists, css-content, css-box, css-logical,
   css-ruby, html/canvas, import-maps, cookies, content-security-policy. `scripts/wpt/select.py`.
2. Run `.https.` tests (select.py:37 drops them: hides WebCrypto, Cache API, cookies).
3. Runner: blank-page false-pass audit, diff bounding box in failures
   (zeroweb tests/wpt-runner/src/reftest/reftest_compare.rs:15-150), ~50-test smoke tier in check.sh.
4. DOM-ops cross-browser bench over CDP (zeroweb tests/benchmarks/dom-ops/) -> scripts/perf/dom-ops/;
   per-operation time against Edge, to find what drives Speedometer 1.09.
5. Gate rules: per-scroll-frame work counts (0 style/layout passes on a pure scroll frame), idle-CPU gate
   with a work floor (frozen tab must not pass), baselines record git sha/cpu/config, run guard (Job
   Object memory/time limit) for unattended WPT/bench, report JSON tied to exe hash.

## Port list, ranked
| # | What | ZeroWeb | sarko target | Effort | Impact | Notes |
|---|---|---|---|---|---|---|
| 1 | DONE 2026-12-22 (0/319 -> 298/319; flate2/brotli write coders, not their hand framing) CompressionStream/DecompressionStream | crates/engine/src/js_dom_bridge/compress.rs:183-690 | native ops + TransformStream binding near webstd/streams*.js | S | WPT compression 0/319 today | global stream table -> per-stream state; deps already in lock (flate2, crc32fast, brotli) |
| 2 | DONE 2026-12-22 (WPT import-maps 15/264 -> 258/264, data-driven 239/239; see "Rows 2-3" below) Import maps (scopes, null blocking, merge, normalisation) | crates/script-sandbox/src/import_map.rs | spikes/blitz-arena/src/webstd/import_map.rs | S | no-build/esm.sh/importmap-rails sites | spec merge (first rule wins + resolved module set), not their override merge |
| 3 | DONE 2026-12-22 (WPT css/css-images reftests CPU 181/465 -> 199/465, gradient/ 49/84 -> 65/84; see "Rows 2-3" below) Gradient interpolation spaces (Stylo method -> peniko interpolation_cs/hue) | (own code; theirs clamps to sRGB u8) | vendor/blitz-paint gradient.rs, vendor/vello_encoding ramp_cache.rs, vendor/vello_common encode.rs | S | many of 66 failing gradient tests | |
| 4 | DONE 2026-12-22 (css-borders 114 -> 219/385, corner-shape dir 16 -> 121/178; written from the spec algorithm, not their polygons) corner-shape formulas (css-borders-4 3.9.4.2) | crates/engine/src/paint/helpers.rs:159-345 | vendor/blitz-paint kurbo_css css_box.rs, non_uniform_radii.rs | M | most of 208/240 failing | drop 4 env OnceLocks |
| 5 | DONE 2026-12-22 (css-lists 95 -> 144/205, css-counter-styles 19 -> 183/423, CSS2/lists 23 -> 109/156, CSS2/generated-content 129 -> 177/225) Counters + @counter-style formatters, with tests | crates/engine/src/paint/painter/text/text_list.rs:22-1224, tests 2273-2950 | new vendor/blitz-dom/src/layout/counters.rs | S-M | real sites; css-lists/counter-styles | theirs ignores `fallback`, display:none, implicit list-item |
| 6 | Cookie hardening (__Secure-/__Host-/__Http-, CRLF/NUL, 4096 cap, public suffix Domain=) | crates/net/src/cookie.rs:364-504 | src/net/cookies.rs | S | login correctness | use `psl` crate, not zero-psl; init outside arenas; lift checks not parser |
| 7 | WebCrypto primitives | crates/engine/src/js_dom_bridge/crypto.rs, crypto_asym.rs | native SubtleCrypto (sarko has digest only) | M-L | auth SDKs, JWT, E2E apps | algorithm normalisation/CryptoKey logic is their JS: write natively. Prefer ring (in lock) + RustCrypto rsa/aes-cbc/ctr/kw only |
| 8 | border-image tiling | crates/engine/src/paint/painter/border.rs:1418-1445 | new vendor/blitz-paint/src/render/border_image.rs | M | ~50-65 tests | their `space` with one tile stretches; spec centres |
| 9 | content-visibility: hidden | idea only (layout-engine tree.rs:4995) | vendor/blitz-dom construct.rs | S | part of 39/74 | write ourselves |
| 10 | Cache API store (Vary, ignoreSearch/Method, persistence) | crates/storage/src/cache_api.rs, persistence.rs | broker profile store beside web/store.rs + `caches` bindings | M | PWA/Workbox | outside arenas; outside_copy bodies |
| 11 | OPFS | crates/storage/src/opfs.rs | broker profile store | M | SQLite-WASM apps; sync handles need workers | getrandom 0.3 vs our 0.2/0.4 |
| 12 | Vendor taffy 0.16.1, then: float subdivide_segment assert guard; flex/grid/block last-baseline; flex base-size probe | taffy-zw.diff 4111-4122; 2540-3135, 5201-5585, 535-551, 1133-1166; 377-455, 2170-2199 | vendor/taffy, vendor/stylo_taffy convert.rs:599 | S / L / M | crash safety on CSS2; part of 149/241 baseline cluster | their fork omits new probe flags from the cache key (cache.rs:113-125) |
| 13 | IME composition + caret-rect event for the host candidate window | crates/protocol message.rs:2487-2510, apps/browser/src/app_platform.rs:120-165 | input.rs, editing, src/api event | M | required for the canvas host | cancel composition before snapshot |
| 14 | display: run-in rules (checklist) | crates/layout-engine/src/tree.rs:352-520 | Stylo patch + blitz construct.rs | M | up to 79/133 | rewrite |
| 15 | Test vectors only: CSP (csp_tests.rs), HSTS/mixed content/iframe sandbox/COOP/COEP | crates/security/src/* | new, spec-first with Ladybird LibWeb as reference | M / S | security | their code has spec bugs (unsafe-inline with nonce, :80 kept, ws:// ignored) |
| 16 | Pure-Rust media (WebM demux, VP9, Opus, AAC, H.264) for non-Windows and VP9 MSE | crates/media/src/* | media stream | L | Linux/macOS playback, YouTube VP9 | symphonia MPL-2.0, openh264 patents, rusty_vp9 immature: decide before starting |
| 17 | Serve Chrome DevTools frontend | apps/browser/src/headless/devtools_serve.rs | devtools/server.rs | S | low until CDP gaps close | |

## Rows 2-3: notes (2026-12-22, branch ports-a)

### Import maps (row 2)
- Code: `spikes/blitz-arena/src/webstd/import_map.rs` (parse, merge with the resolved module set,
  resolve; 8 unit tests: `cargo test -p blitz-arena --release --lib import_map`). Wired in
  jsdom.rs (`resolve`, `doc_base`, `script_for`), import.meta.resolve in js_sm/mod.rs
  (`meta_hook`/`meta_resolve`), `HTMLScriptElement.supports` in platform.js.
- Cheap lookups: no sorted scan. Exact key, then the longest "/"-terminated prefix of the
  specifier (one hash probe per "/"); scopes the same on the base URL. Maps are normalized once
  at registration. Recording the resolved module set allocates only for a new (base, specifier).
- JSON member order is kept (own serde visitor; serde_json's Map sorts keys).
- Side fixes found by the WPT run: inline modules inserted after load never ran (jsdom.rs
  run_timers now resumes the queue); `document.close()` was missing (prelude.js).
- WPT (cwd main tree, `SARKO_WPT_MANIFEST` = the import-maps lines): 15/264 -> 258/264 with the
  pre-change build of this branch; base-master on the main tree reads 4/36 because the import
  missed support files (below). Left: `.sub.js` tests need wptserve (multiple-import-maps 0/2,
  not-overridden 6/9), not-as-classic-script 4/5 (Already Started flag not copied by cloneNode).
- Import gap: select.py missed `import-maps/data-driven/resources/*.json` (named by `?x.json`
  variants) and `test-helper-iframe.js` (referenced as `${location.origin}/import-maps/...`).
  Copy them from E:/Software/ref/wpt-work/wpt/import-maps/data-driven/resources/ into the main
  tree (17 files) or teach select.py those two reference forms.
- Not done: module `integrity` map (parsed and validated, not enforced: no module SRI).

### Gradient interpolation spaces (row 3)
- blitz-paint gradient.rs maps Stylo's `color_interpolation_method` (already defaulted per CSS
  Images 4: oklab for modern colour syntax, srgb for legacy) to peniko `interpolation_cs` /
  `hue_direction`; hint sub-stops interpolate in that space.
- GPU: vendor/vello_encoding (vendored 0.12.1, first commit pristine): the ramp cache keys and
  builds ramps on colour space + hue + alpha space (`Interpolation`); ramps stay cached (built
  only on a miss, 512 samples). Process mode serializes the new fields (ipc/scene.rs, SCN2).
- CPU: vendor/vello_common (vendored 0.5.0): approximation tolerance 0.01 -> 0.001 (0.01 was up
  to 20/255 off near steep ends).
- Both renderers: a segment between bit-identical colours is solid, so `longer hue` does not
  spin the padding stops (area before the first / after the last stop) or single-stop
  gradients. Deviation: explicit equal stops in `longer hue` are solid too, not a full turn.
- Stylo: colour functions resolved at computed time (calc(), relative colours) and colours
  with `none` count as modern syntax for the default (vendor/stylo specified/image.rs).
- Found on the way: colour stop fixup (unpositioned stops were placed at index/(n-1) of the
  whole gradient, hints counted) and hints applied to every later stop.
- WPT css/css-images reftests (CPU, the default): 181/465 -> 199/465, no regressions; gradient/
  49/84 -> 65/84. GPU (`SARKO_WPT_GPU=1`): 116 -> 174 of 465 (base GPU run is noisy); 3 GPU
  tests now differ by 1/255 on 1-74 pixels (gradient-hue-direction, gradient-infinity-003,
  color-stop-currentcolor-invalidation). Left in gradient/: eval-* (huge offsets), powerless hue,
  `none` interpolation, to-transparent, longer-hue-*-001/002/006 (1-2/255 approximation).

### Gates (after merging master 2bc2c6c4)
- `browser --selftest` cross-process revive pixel-identical; `--jstest` 48 PASS, 0 FAIL;
  `cargo test -p sarko` ok; WPT import-maps 258/264, css/css-images reftests 200/465.
- `bench --quick` vs base-master: no usable timing signal. Both runs shared the machine with
  another agent's build (one slot busy); two base runs differ from each other by up to 90% on
  hibernate/revive. Sizes: snapshot -2%, arena flat. No bench case renders non-sRGB gradients;
  their cost is a ramp build on a cache miss (GPU) and ~3x the sub-stops (CPU, per encode).

## Rows 4-5 notes (ports-b, 2026-12-22)
Measured with A/B runs (base-master browser.exe and the ports-b build back to back, same load,
`--wpt-reftest --wpt-jobs 6`, main-tree WPT). Neutral elsewhere: css-backgrounds 432/599 both,
css-masking/clip-path 52/107 both (one animation TIMEOUT moved), css-content 10/67 both.

**corner-shape** (vendor/blitz-paint/src/kurbo_css/corner_shape.rs): css-borders-4 3.9.4.2
"border contour path" and 3.9.5 opposite-corner radius constraint, ported from the spec text.
One `CornerShapes` (border box, used radii, K per corner) on `CssBox`; padding/content box,
border slices, outline and shadow spread are the contour at an inset, so they share one function.
K = +-1 and -1 < K < 0 are exact (affine kurbo arcs); other superellipses are sampled ~2px.
Corners leaving the target rect (offset bevels, concave inner contours) are clipped back to it.
Borders: one ring fill when sides match, else each edge filled inside a wedge clip. Shadows:
unblurred shaped shadows are drawn as contours; blurred ones still use the rounded-rect shadow
(ponytail in box_shadow.rs). Background under an opaque border stops at half the border so its
anti-aliased edge does not tint the border. `clip-path: <geometry-box>` now uses the box contour
(border-radius and corner-shape). Not done: blurred shaped shadows, `outline-style: auto`,
overflow-clip-margin, backdrop-filter/replaced-element clips (corner-shape-*-border, -backdrop-*),
the inner-corner-* tests (Chromium-specific inner contour approximations); render-corner-shape
variants are flaky under parallel load (pass individually). WPT refs come from Chromium's cubic
approximation; ours follows the spec, inside the fuzz for most tests.

**Counters** (vendor/blitz-dom/src/layout/counters.rs + counter_style.rs): one document-order
walk (::before/::after included, display:none skipped) on frames that construct boxes; results
cached in `doc.scratch.counters`, nodes whose marker/text changed get construction damage (then
a second, flag-gated damage propagation). Counter-property changes now count as construction
damage (damage.rs). Implicit `list-item` increment, `ol start/reversed`, `li value`,
`counter-set`, `counters()`, counters used before a reset live at document scope (as browsers
do). Reversed start follows the WPT li-value-reversed expectations (comment on
`reversed_start`). Formatter: all six systems, range, pad, negative, prefix/suffix, fallback
(chains bounded), extends; predefined simple styles are a UA @counter-style sheet copied from the
spec (vendor/blitz-dom/assets/counter-styles.css, symbols quoted); decimal/disc/circle/square/
disclosure-* and the complex styles (longhand CJK extended range, ethiopic-numeric) are in Rust.
Stylo patch: servo builds now parse `@counter-style` (rule_parser.rs). Atoms are compared by
text: UA-sheet atoms live in the statics arena's atom table. Tests: counter_style_tests.rs
(formatter vectors partly from ZeroWeb's tests, MIT notice there). Not done: `::marker` styling
(content-counter-004 needs `::marker { font-family }`), shadow-DOM slot order, quotes/attr() in
content, `ol reversed` with an author `counter-reset: list-item` override (li-value-reversed-024).

## Canvas host API: what carries over
ZeroWebView returns display lists, not textures, and has almost no real embedders; take shapes only:
the input enum (host-runtime/src/event.rs: pixel vs line wheel deltas, IME preedit cursor, touch) and
the IME message. From branch embed-gpu keep `Renderer::set_readback`, `frame_texture()`,
`Engine::render_to`, and exporting the GPU device. Gap: `frame_texture()` returns None when the renderer
runs on its own thread, the path offscreen views take. Open decisions: host accepts sarko's link rules
(no ASLR, arena global allocator) or runs out of process; wgpu version pin.

## Not worth porting
Their custom layout for floats/tables/multicol/writing modes (post-passes over a HashMap, Ahem-tuned);
collapsed table borders (wrong precedence: write ~40 lines from CSS 2.1 17.6.2.1); sticky (absent) and
anchor positioning (Stylo has better); text-wrap: balance; their CPU rasterizer (render-foundation);
canvas crate (own polygon rasterizer; use its `2d.*`-named tests as a checklist); Web Audio (364 lines;
look at the `web-audio-api` crate instead); net client/HTTP cache/websocket (sarko equivalent or better);
workers/service workers (bound to their sandbox runtime); es_module/wasm-sandbox (SpiderMonkey does it);
JS-shim-only APIs (URLPattern: use the `urlpattern` crate); zero-psl; WebDriver; their CDP (same size as
ours); compositor/renderer split and frame transport; glibc malloc_trim; WPT Python-endpoint emulation;
their pixel tolerances.
