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

## wpt-editing stream (2026-12-22): browser behaviour where WPT expects it

Branch `wpt-editing`. Targets ranked from the full-master run (th.json): editing/other
10,488 failing, whitespaces 1,131, run 1,280, plaintext-only 347. The run/ data mostly follow
the spec algorithm; the other/ and whitespaces/ tests encode Gecko/Blink behaviour, so every
change below is scoped to where the two agree or where run/ accepts both.

- **Joining paragraphs with different `white-space`** (`exec/join.rs`, called from the three
  merge branches of `delete_selection`): only the first line of the right paragraph moves (cut
  at a `<br>` or a preserved newline, nested inline ancestors split with shallow clones), and
  its `white-space` is kept: elements get `style="white-space:X"`, text gets a `<span>`. When
  neither side's value is author-specified (UA `<pre>`, initial `normal`) nothing is wrapped;
  `dom::author_white_space` walks the Stylo rule node chain for an author-origin declaration
  of `white-space-collapse`/`text-wrap-mode`. Same-`white-space` joins keep the spec steps.
- **Canonical space sequences** as Blink/Gecko generate them (NBSP/space alternating from an
  NBSP, a lone inner space stays ASCII, a sequence ending a line ends with NBSP). insertParagraph
  re-canonicalizes both edges of the split. Known conflicts (accepted): run/inserttext
  `nowrap>foo&nbsp;[]` + " " expects the spec form only; chrome-compat
  `a &nbsp; | []&nbsp; b` expects Blink's per-text-node normalisation.
- **Deleting before a child block**: a user selection that removes content and ends inside a
  child block no longer unwraps the child's first line (`Flags::caret` keeps the merge for
  ranges delete/forwardDelete build from a caret).
- **insertParagraph** inserts a line break when the editing host cannot contain the paragraph
  separator (`<span>`, `<p>` hosts), not only for inline display. A line break at the end of
  an inline editing host gets its padding `<br>`/linefeed even when a `<br>` follows the host.
- insertText/insertParagraph move a caret placed inside a void element to before it.
- insertHTML collapses the selection (not only the active range) after the inserted nodes:
  consecutive calls no longer insert in reverse order.
- Enter in a plaintext-only host fires insertLineBreak (`__sarko_edit_key`, input path);
  designMode ignores plaintext-only for Enter and for command enablement.
- `window.focus()`/`blur()` exist (no-ops; webstd/dom.js). Unblocks typing-around-link and the
  iframe tests; the iframe ones (delete/insertparagraph-in-child-of-head/html, 16 files) now
  reach their srcdoc reloads and time out at 60 s instead of failing at once (iframe srcdoc
  reload events are not an editing issue).

Numbers (release, 6 jobs, base = branch point db07e52c built the same way, per subtest):

| dir | base | after | gained / lost |
|---|---|---|---|
| editing/other | 5472 / 15977 | 14199 / 16420 | +8730 / -3 (paste: clipboard flake) |
| editing/whitespaces (+chrome-compat) | 523 / 1654 | 1226 / 1654 | +704 / -1 |
| editing/run | 95478 / 96758 | 95532 / 96758 | +55 / -1 |
| editing/plaintext-only | 1262 / 1609 | 1426 / 1609 | +164 / 0 |
| editing/ total | 102915 / 116237 | 112563 / 116680 | +9653 / -5 |
| input-events, selection, clipboard-apis | 36469 | 36470 | +1 / 0 |

The 3 other/ losses are `trailing-linebreak-of-inline-editing-host` paste subtests that flip
between runs on the base build too (system clipboard). The 2 real ones are the conflicts above.

Left alone (would need other streams or conflict with run/): exec-command-with-text-editor
(592: `<input>`/`<textarea>` have no selection API yet, forms.js stubs selectionStart),
typing-around-link (Blink types outside a link at its edges, run/inserttext expects inside),
Blink's selection staying in a Text node at offset 0 after delete, insertParagraph splitting
display:block/inline-block children, clipboard paste tests (the system clipboard is shared by
parallel WPT workers: flaky under --wpt-jobs > 1).

## Known gaps / next

- `getComputedStyle` (webstd op 53) serialises the `white-space` shorthand as
  "collapse wrap"; `editing::dom::computed` maps it, op 53 has the same bug.
- ArrowUp/Down, Home/End (need line geometry from parley), undo/redo (an undo stack of
  DOM changes), IME composition into hosts, caret blinking, a caret in an empty host with no
  inline layout, `getTargetRanges()`.
- `Selection.modify` is character/word over DOM text, not layout lines or bidi.
- Hibernation: all range/selection/exec state is in the arena (JsState); `--jsrevive` checks
  a live Range and the Selection still track mutations after a cross-process revive.

## 2026-12-25: WPT push round (editing/other, input-events, plaintext-only)

| dir | before (master exe) | after |
|---|---|---|
| editing/other | 15087/16761 | 15327/16761 |
| editing/plaintext-only | 1442/1609 | 1458/1609 |
| input-events | 2440/3366 | 2757/3366 |
| editing/run, whitespaces, selection | unchanged | |

- getTargetRanges() of deletions is computed from the DOM as Blink does it
  (selection.js `deletionRange`), not by Selection.modify.
- Native edits (execCommand, Range mutators, splitText, normalize) now produce MutationObserver
  records (editing/hooks.rs log, op 898). No input event when a deletion had nothing to delete.
- Text typed (not execCommand) at a caret on a link's edge goes outside the link; Home/End
  move by <br>-delimited line. A range never deletes part of a <select>. The outermost host
  decides plaintext-only. styleWithCSS / defaultParagraphSeparator are no-ops in text controls.
- Runner: same-origin frames forward testdriver steps to the test page (16 timeouts gone);
  workers use an in-memory clipboard (they read and overwrote the user's before).
- Gates: --jstest, --jsrevive, --interaction, --forms pass. --selftest not run.

Open (subtests failing): typing around links with inline styles or in designMode iframes (~300;
the designMode setup trips the test's leaf walk, likely the one-document-per-tab frame DOM),
insertParagraph white-space/inline wrappers (~240), trailing line break of inline hosts (~110),
insertParagraph/delete in children of head/html (~200), execCommand("paste") in text controls
(policy default deny, 32), input-events join behaviour of list items (innerHTML, ~200) and
multi-cell selections.
