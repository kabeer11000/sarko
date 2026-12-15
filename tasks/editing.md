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
- **User editing** (`editing/caret.rs`, `input/`): a press/drag makes the DOM Selection
  follow Blitz's text selection; script or command changes to the DOM selection repaint
  Blitz's highlight and a caret (`BaseDocument::caret`, drawn by blitz-paint) once per frame.
  Mapping goes through parley_web's `TextOffsetMap` (white-space collapsing included).
  contenteditable elements are focusable; `focus()` on a host puts the caret at its start.
  Keys in the focused host (`input/keyboard.rs edit_key` -> `__sarko_edit_key`): typing,
  Backspace/Delete (Ctrl: word), Enter/Shift+Enter, Left/Right (Shift extends, Ctrl by word),
  Ctrl+B/I/U/A, each as beforeinput (cancelable) + command + input with the Input Events L2
  inputType. execCommand fires input (no beforeinput), as browsers do.
- **Clipboard**: Ctrl+C/X/V in a host and execCommand copy/cut/paste fire ClipboardEvents
  with a DataTransfer; the default action reads/writes the system clipboard (ops 896/897,
  outside the arena). `navigator.clipboard.readText/writeText` (text only) ask
  `api::policy::permission` ("clipboard-read": default deny; "clipboard-write": default
  allow). ponytail: the policy gets tab 0 (no tab id reaches native ops); script paste via
  execCommand is policy-gated too.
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
- `vendor/blitz-dom`: `BaseDocument::caret` + `text_selection_points()` (document.rs),
  `TextAffinity` re-export (lib.rs), contenteditable focusability (node/element.rs,
  mutator.rs). `vendor/blitz-paint`: caret drawing (render.rs, text/parley.rs).
- `api/policy.rs`: `permission()` wrapper for the existing hook. `jsrevive.rs`: live range
  check. `input/bridge.rs` focus() calls `__sarko_focus_host`.

## Numbers (WPT, release build, 6 jobs)

| dir | before | after |
|---|---|---|
| editing/ | 3463 passes | 98378 / 101731 |
| selection/ | 50 / 805 | 33753 / 34239 |
| dom/ | ~6406 | 6551 / 11960 (3 regressions: cross-realm bindings, not editing) |
| input-events/ | 7 / 24 | 300 / 314 |
| clipboard-apis/ | 10 / 12 | 11 / 12 |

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
- ArrowUp/Down, Home/End (need line geometry from parley), undo/redo (an undo stack of
  DOM changes), IME composition into hosts, caret blinking, a caret in an empty host with no
  inline layout, `getTargetRanges()`.
- `Selection.modify` is character/word over DOM text, not layout lines or bidi.
- Hibernation: all range/selection/exec state is in the arena (JsState); `--jsrevive` checks
  a live Range and the Selection still track mutations after a cross-process revive.
