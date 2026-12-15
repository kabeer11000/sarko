# Layout triage: sarko on Blitz vs Edge (no JS)

Date: 2026-12-13. Corpus: 22 sites, 1100x800, first viewport. Reference: headless Edge 159
with JS on and with JS off (CDP `Emulation.setScriptExecutionDisabled`), forced light colour
scheme. Ours: `corpus` bin, same code path as the browser (`App::new_tab`, `pump_network`,
`render_content`), page JS off unless stated.

Artifacts (all under `.verify/corpus/`): `before/` (baseline build), `after/` (fixes in this
change, faithful `render_content`), `after-white/` (same plus the proposed engine.rs canvas fix,
via `CORPUS_WHITE=1`), `after-js/` (page JS on + canvas fix), `edge-nojs/`, `edge-js/`. Every
site has `<name>.png` and `<name>.log` (title, arena, load/render ms, every request with
status/ms/bytes/content-type, failures first).

## What was wrong, in order of how many sites it broke

| # | Cause | Category | Sites | Status |
|---|-------|----------|-------|--------|
| 1 | Uncovered canvas painted **black**: `render_content` drops alpha of the premultiplied Vello buffer, so any page without an html/body background shows black around/under content (dark text on black) | (c) engine glue | hn, bbc, amazon (real page), any page with transparent root; also darkens AA edges | diff below; verified with `CORPUS_WHITE=1` |
| 2 | CSS floats ignored: blitz-dom ships `floats` feature **off** | (c)/(e) build config | wikipedia, lobsters, python, (HN-era and blog layouts generally) | FIXED (Cargo.toml feature) |
| 3 | Fonts: sans-serif mapped to Segoe UI (Edge uses Arial); Verdana, Georgia, Tahoma, Trebuchet, Courier New, Calibri, Comic, Impact, bold/italic faces of Times/Arial/Consolas missing; no symbol font | (b) | hn (Verdana), wikipedia, craigslist, w3c (Trebuchet), ddg, many | FIXED (common.rs) |
| 4 | No script fallback fonts: CJK/Indic text renders as tofu | (b) | w3c (Japanese/Chinese links) | FIXED (common.rs `set_fallbacks`) |
| 5 | `data:` URLs unsupported in net.rs (inline web fonts/images fail) | (a) | python (Source Sans + icon font as data: woff) | FIXED (net.rs) |
| 6 | No Accept / Accept-Language headers | (a) | amazon (empty 202 -> real page or JS check page), npr partially (curl passes with them) | FIXED (net.rs) |
| 7 | No Referer on sub-resources | (a) | apple (SF Pro web fonts 404 without Referer; verified with curl) | net.rs ready (`start_from`), needs engine diff below |
| 8 | Tab arena (1 GiB slot) exhausted by full-resolution image decodes -> process abort | (c) engine/arena | verge (crash: "memory allocation of 17460000 bytes failed") | NOT FIXED (src/arena.rs, not mine) |
| 9 | Bot walls keyed on TLS/HTTP fingerprint (ureq + rustls, HTTP/1.1): 403 even with browser headers | (a) unfixable cheaply | npr (works in Edge), nytimes, arstechnica (405 "Human Verification") | NOT FIXED |

Also noted, not ours: bbc's own CSS has `url(/https://...)` font URLs (Edge 404s them too);
gnu.org connect timeouts from this host (curl also takes 7-40 s) -> load timeout, not a bug.

## Per-site table (no JS)

Before = baseline build. After = this change + engine canvas diff (`after-white/`).

| Site | Before (vs Edge no-JS) | Category | Fixed? | Remaining (category) |
|------|------------------------|----------|--------|----------------------|
| example.com | matches | - | - | - |
| news.ycombinator.com | black canvas outside table; Segoe instead of Verdana | (c) (b) | yes (canvas needs engine diff) | vote arrows never requested: `background: url(triangle.svg), linear-gradient(...)` layer (e) |
| en.wikipedia.org/wiki/Web_browser | no floats (lock icon, thumbs in flow); Segoe vs Arial | (e-config) (b) | yes | floated thumbnail figure collapses to ~100px with image unpainted (e: float shrink-to-fit with replaced child); mask-image icons missing (e) |
| lobste.rs | voters column in flow (float) | (e-config) | yes, near pixel match | tag pills: inline-box border/padding/radius not painted (e); SVG logo text (e) |
| developer.mozilla.org | icons/badges missing, filter box missing | (e) | - | `mask-image` icons (e); browser badges / filter input (e) |
| github.com/servo/servo | near match | (b) | partly | `::placeholder` not rendered (e); Segoe UI Semibold registers as its own family, so weight 600 falls back to bold/regular (b, open) |
| www.rust-lang.org | `<select>` shows no selected text, placed inline | (e) | - | select rendering (e) |
| docs.rs | near match | - | - | `::placeholder` (e); `text-overflow: ellipsis` (e) |
| stackoverflow.com/questions | Cloudflare 403 "Just a moment" | (d) | - | Edge no-JS also blocked ("Enable JavaScript and cookies") |
| old.reddit.com | served the new shreddit app; blank | (d) | - | Edge headless also blocked |
| www.bbc.com/news | black section backgrounds (text unreadable) | (c) | yes (engine diff) | site's broken font URL (not ours); minor grid width diffs |
| www.theverge.com | process abort (arena OOM) | (c) | NO | arena slot size / image decode at full res |
| html.duckduckgo.com | good (Edge got a captcha) | - | - | - |
| www.craigslist.org | only noscript text (same as Edge); Segoe vs Arial | (d) (b) | font yes | needs JS |
| www.python.org | floats; data: web fonts and icon font failed | (e-config) (a) | yes | Donate button position (absolute/float interplay) (e); `::placeholder` (e) |
| www.gnu.org | load timeout | network | - | host connectivity |
| arstechnica.com | 405 human verification | (a, fingerprint) | no | - |
| www.apple.com | SF Pro fonts 404 (no Referer); CTA buttons stacked | (a) (e) | needs engine diff | CTA links stack vertically instead of row (e) |
| www.w3.org | CJK tofu; Segoe vs Trebuchet | (b) | yes | - |
| www.npr.org | 403 (Edge renders fine) | (a, fingerprint) | no | TLS/HTTP2 fingerprint |
| www.amazon.com | empty 202 | (a)/(d) | headers: now gets page or "JavaScript is disabled" check | bot check needs JS (d); real page needs canvas diff |
| www.nytimes.com | 403 | (a, fingerprint)/(d) | no | - |

## Page JS on (`CORPUS_JS=1`, QuickJS engine.rs, `after-js/`)

- Same as no-JS (static pages, scripts are progressive): example, hn, wikipedia, lobsters, mdn,
  github, rustlang, docsrs, ddg, w3c, apple.
- python: switches to its JS layout (notice gone, main nav appears), but the code-sample
  carousel area renders empty (Edge JS shows code + "Functions Defined").
- craigslist: scripts run, 2 failed requests, page still the noscript fallback.
- stackoverflow (Cloudflare): `TypeError: cannot read property 'appendChild' of undefined`
  in the challenge script; oldreddit: `TypeError: no setter for property` in `_createScript`
  (setting a property on a created script element). Both still blocked.
- **bbc.com/news hangs the process with JS on** (reproducible; no output after 120 s while the
  load loop is capped at 20 s, so it is stuck inside `pump_network`/`tick_js`, most likely a
  script loop). JS-engine owner to investigate.
- arstechnica, npr, nytimes, amazon: unchanged (blocked before any script matters).
- verge: aborts on arena exhaustion with or without JS.

## Blitz/Stylo/Taffy limitations, ranked by sites affected in this corpus

1. `::placeholder` not rendered - github, docs.rs, python, (mdn, ddg forms) - 3-5 sites
2. `mask-image` (CSS icon sprites) - wikipedia, mdn - 2
3. Inline-box decorations (border/padding/border-radius on inline elements) - lobsters, (hn) - 1-2
4. Floats with replaced content / shrink-to-fit (newly enabled feature, still immature) - wikipedia, python (Donate) - 2
5. Layered `background` with url() + gradient never fetching the url - hn - 1
6. `text-overflow: ellipsis` - docs.rs - 1
7. `<select>` rendering (selected option text) - rust-lang - 1
8. Full-resolution image decode (no downscale to layout size) - verge (combined with the arena cap it aborts) - 1

## engine.rs diffs (owner: engine engineer)

### 1. White initial canvas (fixes black backgrounds) - verified via `CORPUS_WHITE=1`

```diff
@@ pub fn render_content(&mut self, buf: &mut [u32]) {
                 let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(|s| blitz_paint::paint_scene(s, doc, 1.0, vw, vh, 0, 0), vw, vh);
                 for (px, c) in content.iter_mut().zip(rgba.chunks_exact(4)) {
-                    *px = (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
+                    // Vello output is premultiplied RGBA; composite over the white initial canvas.
+                    let bg = 255 - c[3] as u32;
+                    *px = (c[0] as u32 + bg) << 16 | (c[1] as u32 + bg) << 8 | (c[2] as u32 + bg);
                 }
```

(The same applies to any other place that copies a page buffer, e.g. the embed host / GPU path
if it clears to transparent.)

### 2. Referer + Blitz's per-request headers on sub-resources (fixes apple web fonts)

```diff
 pub struct PendingFetch {
     tab: u64,
     url: String,
+    headers: Vec<(String, String)>,
     handler: Box<dyn NetHandler>,
 }
@@ impl NetProvider for TabNet {
         arena::outside(|| {
             let url = request.url.to_string();
-            QUEUE.lock().unwrap().push(PendingFetch { tab, url, handler });
+            // Blitz sets e.g. accept: text/css for stylesheets.
+            let headers = request.headers.iter().filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned()))).collect();
+            QUEUE.lock().unwrap().push(PendingFetch { tab, url, headers, handler });
         });
@@ pub fn pump_network(&mut self) {
-            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == p.tab) {
-                t.pending += 1;
-            }
-            self.fetcher.start(p.tab, id, p.url);
+            let mut headers = p.headers;
+            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == p.tab) {
+                t.pending += 1;
+                if t.url().starts_with("http") {
+                    headers.push(("referer".into(), t.url().to_owned()));
+                }
+            }
+            self.fetcher.start_with(p.tab, id, p.url, "GET".into(), None, headers);
             self.handlers.insert(id, (p.tab, p.handler));
```

(`forget_handlers` constructs no PendingFetch, so nothing else changes. `request.headers` is
read inside `arena::outside`, the strings are system-heap.)

### 3. Not observed in this corpus, but a known gap

`document_arrived` decodes every document with `String::from_utf8_lossy`; pages in
windows-1252/Shift_JIS/GBK would get replacement characters. Needs a charset sniff
(`content-type` charset / `<meta charset>`) and `encoding_rs` (already in Cargo.lock via
html5ever deps, but would need adding to blitz-arena's Cargo.toml).

### 4. Arena exhaustion (verge)

A 1 GiB tab slot (`src/arena.rs` SLOT_SIZE) is exhausted by Blitz decoding ~40 large images at
full resolution; allocation failure aborts the whole browser. Options: bigger slots, or make
image decode failure non-fatal (image crate `try_reserve` path still panics), or downscale.
Owner: arena.

## Changes made

- `spikes/blitz-arena/src/bin/corpus.rs` (new): headless corpus driver.
- `spikes/blitz-arena/Cargo.toml` (appended): target table with `png` and
  `blitz-dom = { features = ["floats"] }` (feature unification turns floats on for every
  binary of the crate, including browser.exe on its next build).
- `spikes/blitz-arena/src/common.rs`: FILES extended (appended only; 49 entries) with missing
  faces, core web fonts, Segoe UI Symbol, CJK/Korean/Indic/Ethiopic fallbacks; generic families
  now follow Edge (sans-serif Arial, serif Times, monospace Consolas, system-ui Segoe UI,
  cursive Comic Sans, fantasy Impact; emoji + symbol appended); per-script `set_fallbacks`.
  Statics fingerprint changes, so old hibernated snapshots are discarded and reloaded (the
  existing path handles that).
- `src/net.rs` (public API kept): `data:` URLs (unit test `net::data_urls` passes: `cargo test -p blitz-arena --release --lib data_urls`), default Accept and
  Accept-Language, `TRACE` hook for the corpus, and new
  `fetch_from(url, referrer)`, `fetch_with(url, method, body, headers)`,
  `Fetcher::start_from(tab, req, url, referrer: Option<String>)`,
  `Fetcher::start_with(tab, req, url: String, method: String, body: Option<Vec<u8>>, headers: Vec<(String, String)>)`
  (caller headers replace the defaults of the same name).

## Re-running

```sh
cargo build -p blitz-arena --release --bin corpus
target/release/corpus.exe urls.txt .verify/corpus/out            # all sites (a child process each)
target/release/corpus.exe urls.txt .verify/corpus/out hn w3c    # selected sites
CORPUS_NOJS=1 ...    # page JS off (on by default since the corpus stream, tasks/corpus.md)
CORPUS_SECS=40 ...   # longer load cap (default 20 s)
node cdp.mjs nojs [name...]   # Edge references (JS off), node cdp.mjs js for JS on
```

`urls.txt` is `name url` per line. Outputs `out/<name>.png`, `out/<name>.log`, `out/results.jsonl`,
`results.csv` and `summary.md` (tasks/corpus.md). `CORPUS_WHITE` is gone: render_content has the fix.
