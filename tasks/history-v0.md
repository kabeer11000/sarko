# sarko v0 -- hibernating web engine

Goal: simple browsing engine whose core property is that each tab's whole state lives
in one fixed-address arena, so a tab can be written to disk and revived by mmap.

## Decisions (2026-12-13)
- Own small engine: own HTML parser (html5ever's global atom table would leak into arenas),
  own CSS subset, block/inline/table/flex-row layout, fontdue text, CPU raster via minifb.
- quickjs-ng compiled in (single TU: csrc/shim.c includes quickjs.c), allocator hooked to the tab arena.
- DOM API implemented in a JS prelude over one native dispatcher (only C types cross FFI).
- Snapshot protection: header check only (magic, build id, base address, code address).
- TLS via rustls + ring (aws-lc needs nasm/cmake); ring lacks post-quantum kx.
- Build dir stays on E:. Blitz/GPU stack planned later once disk space is added.

## Invariants
1. Tab arena = slot at 0x1000_0000_0000 + slot * 1 GiB. Header at slot base holds allocator
   state + root Page pointer.
2. Nothing in the arena points outside it except into the exe image (exe built with
   --disable-dynamicbase so code/rodata addresses are stable across runs).
3. Snapshots only taken between event-loop tasks (no native stack to capture).
4. OS resources (fonts, glyph cache, framebuffer, sockets, threads) live outside arenas.
   Anything lazily created during page work must use `arena::outside` (see fonts.rs fallback).
5. Revive: map file copy-on-write at the same address, reserve the rest, JS_UpdateStackTop,
   reseed Math.random, fire `resume`; in-flight requests are re-issued from page.requests.

## Tasks
- [x] Project skeleton, non-ASLR link flags, quickjs-ng vendored + building
- [x] arena.rs: slot allocator, global allocator routing, hibernate/revive (file mapping)
- [x] arena self-check: allocate in arena, hibernate, revive in a fresh process, verify data
- [x] js: shim.c + prelude.js + Rust dispatcher; JS runtime inside arena
- [x] dom.rs + html.rs: node tree + tolerant HTML parser
- [x] css.rs + style.rs: parser, selectors, indexed cascade, UA stylesheet, presentational attrs
- [x] layout.rs: block + inline + table + flex row -> display list
- [x] paint.rs + fonts.rs: raster, glyph cache, lazy symbol/CJK fallback (outside arena)
- [x] net.rs: fetch on worker threads (http/https/file/about), subresources (css, scripts)
- [x] main.rs: window, tabs, URL bar, scroll, click -> links + JS events, timers
- [x] session: hibernate all tabs on exit, revive on start; Ctrl+H round trip; idle auto-hibernate
- [x] Verify: JS page state survives process restart (e2e test); real sites render

## Review
- 18 tests pass (`cargo test`); 3 ignored helpers/network tests
  (`cargo test e2e -- --include-ignored --nocapture` also loads example.com and HN).
- Cross-process revive of the home page: ~0.4 ms; clicks, notes, random token, listeners and a
  running setInterval all continue in the new process.
- HN: 1212 nodes, style+layout 2.7 ms (dev profile), 2.1 MB arena.
- Real window verified by screenshot: home page renders, interval ticks, Ctrl+H round trip works.

### Known gaps (v0)
- No images, no text input editing, no fetch/XHR, no dynamic <script>/<link> insertion,
  no position:absolute/fixed, grid is stacked, no inline padding/borders, calc() single term.
- Large-block allocator has no coalescing (ponytail note in arena.rs).
- Snapshots are tied to the exact exe (size + mtime + code address); after a rebuild, saved
  tabs reload from their URL instead of reviving.
- Snapshot write is full (no dirty-page tracking yet); no saved-frame bitmap.
