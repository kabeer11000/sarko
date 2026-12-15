# Editing stream: Range, Selection, execCommand

Branch `editing`. Code: `spikes/blitz-arena/src/editing/` (Rust), `webstd/selection.js` (thin
bindings), `input/` (split from input.rs, no behaviour change).

## What exists

- **Live ranges** (`editing/range.rs`, `hooks.rs`): every Range and the selection's range is a
  native slot in `JsState.editing` (inside the tab arena). DOM mutations (insert, remove,
  replace data, splitText, normalize, replace all) call `editing::hooks` and update boundary
  points per the DOM spec. Hooks return in O(1) when no range is live. Offsets are UTF-16 over
  Blitz's UTF-8 text (`dom::byte_of`, `sub16`).
- **Range API**: setStart/End(+Before/After), collapse, selectNode(Contents), compare*,
  comparePoint, isPointInRange, intersectsNode, toString, delete/extract/cloneContents,
  insertNode, surroundContents, cloneRange; StaticRange; CharacterData replaceData/splitText/
  normalize go through the same native path so ranges stay live.
- **Selection** (`selection.rs`): addRange, removeRange(s), collapse(ToStart/End), extend,
  setBaseAndExtent, selectAllChildren, deleteFromDocument, containsNode, modify (ponytail:
  character/word over DOM text, not layout lines), toString, direction, selectionchange
  (version counter, no bump when points are unchanged).
- **execCommand** (`editing/exec/`): a port of the W3C Editing APIs reference
  (WPT `editing/include/implementation.js`), all commands and queryCommandState/Value/
  Enabled/Indeterm/Supported. Modules: `mod.rs` (active range, overrides, dispatch), `util.rs`
  (editability, line breaks, wrap, allowed children), `values.rs` (command values),
  `inline.rs` (inline formatting), `block.rs` + `blockcmd.rs` (indent/outdent/lists/justify/
  formatBlock), `delete.rs` (delete selection, delete/forwardDelete), `insert.rs` (insert*).
  `contenteditable=plaintext-only` hosts allow only the text insert/delete commands.
  Panics inside a command are caught (`catch_unwind`), logged and return false.
- **DOMImplementation documents** (selection.js): createHTMLDocument/createDocument return
  Document-shaped inert roots (nodeType 9, doctype, documentElement/head/body, createRange).
  ponytail: emulation on an element root; a real Document node type is the upgrade.
- Op numbers 850-899 (table at the top of `editing/mod.rs`).

## Shared-file edits

- `jsdom.rs`: `editing` field in JsState; `insert_children`/`remove_child` factored out of ops
  16/17 and calling the hooks; op 9/10 hooks; dispatch 850..=899; boot eval of selection.js.
- `platform.js`: exports the MutationObserver queue as `__sarko_mo_queue` (characterData
  records for native data changes).
- `vendor/blitz-dom/src/node/serialize.rs` (HTML mode): `<br>` not `<br />`, end tags for
  empty non-void elements, `<!--x-->` comments, `&nbsp;`/`&amp;`/`&lt;`/`&gt;`/`&quot;` escaping.
- `vendor/blitz-dom/src/stylo/presentational_hints.rs`: `<font color>`, case-insensitive
  `align` plus justify/middle.

## Numbers (WPT, release build, 6 jobs)

| dir | before | after |
|---|---|---|
| editing/ | 3463 passes | 98201 / 101731 |
| selection/ | 50 / 805 | 33574 / 34239 |
| dom/ | ~6406 | 6547 / 11960 |

Denominators grow because setup stopped erroring. Reproduce:
`SARKO_WPT_OUT=<json> browser.exe --selftest --wpt editing/ --wpt-jobs 6`, then
`python -I scripts/wpt/report.py compare <json>`.

Remaining editing differences vs the reference (~1000 subtests) are mostly where browsers agree
with each other but not with the spec algorithm (whitespace canonicalisation in delete/
forwardDelete, formatBlock, insertParagraph in white-space:pre*, justifyFull, `<br>` retention
in table cells).

## Known gaps / next

- `getComputedStyle` (webstd op 53) serialises the `white-space` shorthand as
  "collapse wrap"; `editing::dom::computed` maps it, op 53 has the same bug.
- Keyboard editing in contenteditable (typing, Enter, Backspace/Delete, arrows, Ctrl+B/I/U)
  through execCommand with beforeinput/input and inputType (Input Events L2): not wired yet;
  hook point is `input/keyboard.rs`.
- Caret placement on click (Blitz hit test to DOM text offset) and painting the DOM selection.
- Clipboard events (cut/copy/paste) and async Clipboard API behind `api::policy`; OS clipboard
  stays outside the arena (`input/clipboard.rs`).
- Hibernation: all range/selection/exec state is in the arena (JsState); a `--jsrevive` case
  with a live range across revive is still to add.
