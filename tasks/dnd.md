# dnd stream: HTML drag and drop

Master plan: section 3.1 rows "HTML drag and drop", "Drag from OS into page"; M1 dnd row.
Spec: https://html.spec.whatwg.org/multipage/dnd.html. References: Chromium's
MouseEventManager / DragController (drag start, threshold, cancelled mousedown), Ladybird's
DragAndDropEventHandler (processing model as one state machine), Firefox for the
text-control default actions.

## Design
- `spikes/blitz-arena/src/dnd/mod.rs` (native half): when a drag starts, routing of pointer
  and OS drags, drag image, text-control default actions, native ops 800-802.
- `spikes/blitz-arena/src/webstd/dnd.js` (page half): DataTransfer, DataTransferItemList (a
  Proxy for the indexed getter), DataTransferItem, DragEvent, `draggable` IDL, and the
  processing model steps (fire a DND event with a fresh DataTransfer per event, immediate user
  selection / current target / body fallback, dragenter/dragleave relatedTarget, dropEffect
  table and effectAllowed negotiation, drop default action, dragend).
- `spikes/blitz-arena/src/dnd/os/windows.rs`: OLE `IDropTarget` on the browser window
  (OleInitialize + RegisterDragDrop in browser.rs startup). Callbacks queue `OsEvent`s;
  `os_tick` (from `tick_input`) replays them through the same page steps. CF_HDROP files become
  `File` objects at the drop (bytes via `js::call_bytes`), CF_UNICODETEXT becomes text/plain.
- Blitz's own drag-target code (vendor/blitz-dom driver `UiEventData::DragOver/Drop`) is not
  used: it has no source side, no relatedTarget and no text-control acceptance.

Flow: `press` (pointer down) records the selection under the pointer before Blitz collapses
it; the Bridge reports a cancelled mousedown (no drag then, as in Chromium). A move past 4 CSS
px asks the page to start (`__sarko_dnd(1)`): selection, else nearest draggable ancestor (not
crossing form controls). dragstart not cancelled -> pointercancel to Blitz (ends :active,
capture), the dragged selection is shown again, the drag image is snapshotted; from then on
moves/release belong to the drag (no mouse events, no click, no navigation). Escape or the
pointer leaving the page cancels (dragleave + dragend none).

Hibernation: Rust state is per thread on the system heap and only exists during a drag; the
page's drag state is in its JS heap (arena). Drag images are CPU pixels outside arenas
(`Renderer::snapshot`, `Renderer::draw_image`), redrawn over the content each frame.

## Shared-file hooks (for review)
- input.rs: dnd calls in pointer_down (2), pointer_move, pointer_up, pointer_leave, key_down
  (Escape), tick_input, cursor, Bridge (mousedown prevented); new `pointer_cancel`.
- jsdom.rs: native handle capture, dnd.js eval after forms install, ops `800..=819`.
- engine.rs: `dnd::paint_overlay` at the end of render_content.
- render.rs: `snapshot`, `draw_image`.
- lib.rs `pub mod dnd`; forms/mod.rs re-exports `mime_of`; browser.rs `--dnd` and
  `dnd::os::register(hwnd)`; Cargo.toml windows features Ole, SystemServices, Gdi, Foundation.
- Op registry: dnd owns 800-819 (800 drag image, 801 drop text, 802 delete dragged text).

## Tests
- `browser --selftest --dnd` (tests/dnd.html, 38 checks after dragfix): sortable list (event order, relatedTarget,
  protected mode, drop/dragend effects, pointercancel, no click), drag image pixels, Escape,
  link drag (uri-list, no navigation), text moved between inputs (insertFromDrop /
  deleteByDrag), files from a fake OS source, a mousedown/mousemove slider and a cancelled
  mousedown on a draggable (pointer drags unaffected), cross-process revive then another drag.
- WPT html/editing/dnd: 463 test files upstream; 182 manual, 76 need testdriver Actions,
  the rest are reftests/crashtests or harness tests. The 16 automatable harness tests are in
  tests/wpt/MANIFEST.txt (dropzone_attribute.html and target-origin/202.html test removed
  features and are left out). Run: `browser --selftest --wpt html/editing/dnd`.

## Results (2026-12-14, release exe from the Linux VM, run locally)
- `--selftest --dnd`: 30/30 (SpiderMonkey and QuickJS), including the cross-process child (4/4).
- WPT html/editing/dnd (16 files): 417/420. Not dnd failures: (1) draggable-enumerated-ascii-
  case-insensitive.html has no `<title>` and `document.title = ...` without a title element is
  a no-op here, so the runner never sees the result (same for any title-less page; platform
  stream); (2) `createElement('image')` does not inherit HTMLElement.prototype (2 subtests).
- Full curated WPT A/B (same exe, dnd.js stubbed via SARKO_BOOT_JS_DIR): every non-dnd file
  identical; total 6502 -> 6722 / 7813.
- Gates: --jstest 44/44 (both engines), --selftest identical except HN (by design),
  --interaction 0 failed, --forms 43/43, --anim 29/29, --iframes 7/7. Not run: cargo test -p
  sarko (no local cargo; root crate untouched), bench (no hot-path change: dnd code only runs
  on a press of the main button and during drags; one RefCell check per pointer move).

## dragfix (2026-12-15): transformed elements dragged with pointer events
Owner report: on panes.kabeers.network the logo stickers rendered below-right of the pointer
while dragged. The page (main.js) moves a `translate: -50% -50%; rotate: ...` sticker with
pointer events and takes the grab offset from `getBoundingClientRect()`'s centre. Blitz's
`get_client_bounding_rect` ignored CSS transforms, so the rect centre was half the sticker's
size below-right of the painted centre and the sticker jumped by that much on pointerdown (not
HTML DnD, not chrome height or DPR). Fix: vendor/blitz-dom `transformed_bounds` (sarko patch)
maps the border box through the transforms of the node and its containing blocks, as
`Node::hit` does (translations are stored in device pixels). Regression: `--dnd` sticker check
at scale 1 and 1.5 (before: `180 122 40 44`, after: `160 100 0 0`).

## Not done / next
- Drag from the page to other applications: done (dnd2). When the pointer leaves the window
  (not into the chrome) the page fires dragleave and hands its data over (op 803); a shell data
  object (SHCreateDataObject) gets CF_UNICODETEXT and UniformResourceLocatorW, DoDragDrop runs
  modally with an IDropSource (button up drops, Escape cancels), and dragend reports the
  target's operation (a move out of a text control deletes the text). The selftest covers it
  with a fake OS drag (`set_drag_out_hook`) plus a data-object round trip; the real
  DoDragDrop needs a person at the mouse and is untested by automation. Not done: files
  (CF_HDROP for dragged images), a drag image for the OS drag (IDragSourceHelper), dropping
  back into this window during the modal loop (our target only queues). Linux: XDND /
  wl_data_device.
- Process mode (SARKO_PROCESS=1): page drags work in the content process (same App code).
  OS drops: done (dnd2). The broker's OLE target queues as usual; proc_mode forwards the
  events to the active tab as `Msg::OsDrag` (ipc code 20), the content process replays them
  through `os_tick` and answers `Msg::DragOp` (73), which sets the effect the broker's OLE
  target reports. Tested: IPC round trip in `--dnd`, `--process` gate passes; no end-to-end
  OS drop into a content process in automation. Ceilings: the content process reads dropped
  files by path (a sandboxed one needs the bytes from the broker); drag-out from a content
  process is not wired (its drags cancel when the pointer leaves).
- Drops into iframes: done for same-origin frames (dnd2: hit testing descends through
  contentDocument, events built in the frame's realm with frame coordinates); text inserts into
  frame text controls and cross-origin frames are not done. Contenteditable targets,
  `drag` events every 350 ms without movement, selection drag image (text rendering),
  the 76 testdriver tests (wpt-infra stream: testdriver Actions -> App pointer methods).
- minifb has no copy / no-drop cursors (shown as the arrow).
