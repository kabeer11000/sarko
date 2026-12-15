# sitefix: icon.kitchen (memory, frame rate, icon font, canvas previews, form layout)

Owner report (2026-12-15, GPU renderer, GTX 1070, scale 1.25): on https://icon.kitchen/ the
diagnostics panel showed process private 14291.7 MB (working set 465.8 MB, live arenas 159.4 MB),
2 fps, a script terminated after 10 s, the icon picker as overlapping serif text, empty preview
circles and overlapping "Effect" / "Padding" labels.

## Reproduce (headless, no OS input)
- CDP: `browser --headless --remote-debugging-port=N`, then drive with a small CDP client
  (navigate, Page.captureScreenshot, Runtime.evaluate, Input.dispatchMouseEvent mouseWheel).
- Probe: `browser --selftest --probe https://icon.kitchen/` (`--selftest` is required: without it
  the GUI starts). New: `PROBE_PROF=<file>` samples the main thread with src/prof.rs for
  `PROBE_PROF_SECS` (default PROBE_SECS) and writes the stacks from a helper thread, so a busy
  or blocked loop is profiled too; symbolize with `python -I scripts/perf/prof.py browser.map <file> 40`.
- Edge reference: `msedge --headless --window-size=1280,800 --virtual-time-budget=15000 --screenshot=...`.

## Findings and fixes

### 3. Icon picker text, 4. empty previews: no CSS Font Loading API
The page loads its icon font with `new FontFace('Material Symbols Filled', 'url(...woff2)')`,
`document.fonts.add(face)`, `face.load()`; React then puts `font-family: 'Material Symbols
Filled'` on ~3755 `.material-symbols` spans (1em boxes whose text is a ligature name). sarko had
no FontFace and no document.fonts: the constructor threw, the font never registered, the names
fell back to serif text several em wide and overflowed their 1em boxes (the overlap). The
previews draw the icon on canvas (`ctx.font = "1536px 'Material Symbols Filled'"`,
`fillText(name)`) after awaiting the same load, which rejected, so nothing was drawn; and canvas
text used its own pack-only font context, so it could not have used a web font anyway.

Fix (CSS Font Loading Module Level 3):
- `webstd/fonts.js`: FontFace (string and BinaryData sources, descriptors, status, loaded,
  load()), FontFaceSet as document.fonts (set-like, add/delete/clear/has/forEach/iterators, size,
  status, ready, load(font), check(font), loading/loadingdone/loadingerror events with
  FontFaceSetLoadEvent). url() sources are fetched with the page's fetch() (CORS mode, first
  usable source wins). A face's data is registered when it is loaded and in document.fonts.
- `webstd/fonts.rs`, ops 1140..=1149 (registry in CLAUDE.md): 1140 decodes WOFF/WOFF2 with
  blitz-dom's `decode_font` (shared with `@font-face`), validates the sfnt (read-fonts FileRef)
  and registers it via `BaseDocument::register_web_font` (the `@font-face` path, factored out; it
  now also bumps change_gen so a forced layout later in the same turn sees the face); 1141 lists
  the families the document registered (CSS-connected faces for load()/check(): webfontloader
  polls `document.fonts.load(...)` until it returns a face).
- Canvas text (`web/canvas_text.rs`) shapes with the document's font context (pack + web
  fonts), as the HTML spec's canvas font source is the document's. The canvas-only font pack
  copy (`web::set_fonts`, engine.rs prewarm call) is gone.
- The icon font uses required ligatures (GSUB rlig + rclt), which harfrust applies by default.

### 5. "Effect" / "Padding" overlap: drop-down `<select>` had no box content
icon.kitchen's selects are `appearance: none; height: 100%` flex items in an inline-flex
wrapper. sarko rendered no drop-down select content (options are `display: none`), so a select
without an explicit height was 0 px tall and showed nothing; the row collapsed under the next.
Fix (vendor blitz-dom `layout/select.rs`, blitz-paint `draw_select`, UA css): a drop-down select
(no `multiple`, size <= 1) is a leaf box sized to its widest option label (plus a 4 px inset and
a 20 px arrow area with native appearance), one line high; the selected option's label (last
`selected`, else first enabled) is laid out in the select's font, kept on the element
(`ElementData::select_label`) and painted vertically centred and clipped, with a chevron when
`appearance` is not `none`. UA css: `select { appearance: auto; border: 1px solid #767676;
border-radius: 2px; background: white; font-size: 13.333px }` (Chrome's menulist look).
ponytail: no popup list yet.

### 1. 14 GB private bytes: renderer mirror copies of replaced canvas bitmaps
`render_mirror::Mirror` copies every arena image blob outside the arena before vello sees it and
kept each copy for 300 frames after its last paint. A canvas gets a new arena blob on every
update, so each update left a full-size copy behind (a 1536x1536 canvas is 9.4 MB; 300 of those is
2.8 GB per canvas). Fix: copies and mip levels not painted in the frame just drawn share a
96 MB budget (`IDLE_BUDGET`), least recently painted dropped first; the 300-frame age limit
stays. Retained layers keep what they reference alive through the Arc, so eviction is safe.
Render-path edit is limited to `Mirror::end_frame` (compositor stream: please keep it).

Second leak: canvas bitmaps lived in `WebState.canvases` for the life of the tab, and DOM
reflectors are roots of `RealmDom` for the realm's lifetime, so every scratch canvas a page drew
(`document.createElement('canvas')`, drawn, read, dropped; icon.kitchen creates several
1024-1536 px canvases per preview render) stayed in the tab arena. Fix (bindings/sm.rs, js_sm):
the reflector of a `<canvas>` with no parent and no children is weak: `RealmDom::trace` skips it,
a weak-pointer zones callback per realm (`weak_ctx`, registered with the extra-roots tracer and
never removed: removal goes by callback, and a removed realm's SmCtx stays with a null host)
updates those cells with `JS_UpdateWeakPointerAfterGC` and records the dead ids (in the tab
arena via `arena::with_slot`); `web::tick` drains them (`js::take_dead_nodes`) and
`canvas::drop_canvas` frees the canvas state and the element's bitmap. Such a canvas is
unreachable once its reflector dies (no parent, no children, not in a document). The node itself
stays (nodes are never freed yet).
Follow-up (bindings stream): the general form, every detached subtree collectable, needs
expando/identity preservation for nodes reachable through a live descendant and node freeing.

### 2. 2 fps / 10 s script
See "Numbers" (profile with PROBE_PROF).

## Numbers
(filled in below as measured)

## Regression checks
- `tests/js.html` (jstest): "CSS Font Loading: FontFace, document.fonts, ligatures in layout and
  canvas" (tests/fonts/sym-bolt.woff2: Material Symbols, Apache 2.0, subset to the "bolt"
  ligature, 992 bytes) and "drop-down <select> box: label height, widest-option width".

## Shared files touched
CLAUDE.md (op registry), bindings/sm.rs + js_sm/mod.rs + js.rs (weak canvas reflectors), engine.rs (removed the canvas font-pack prewarm line), jsdom.rs (op
range + boot line), web/mod.rs, bin/browser.rs (PROBE_PROF), render_mirror.rs (end_frame),
vendor/blitz-dom (net.rs decode_font, document.rs register_web_font/web_font_families/font_ctx(),
layout/select.rs, layout/placeholder.rs `line`, node/element.rs select_label, lib.rs export,
assets/default.css), vendor/blitz-paint (render.rs call, render/form_controls.rs draw_select).
