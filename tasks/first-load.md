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
- **Streaming HTML**: net.rs delivers the whole body, so neither parsing nor the preload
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
