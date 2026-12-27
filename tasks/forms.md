# Forms and navigation (stream: forms)

Goal (P0): logins and multi-page flows work.

## Code
- `spikes/blitz-arena/src/forms/mod.rs`: per-document `FormsState` in the tab arena (arena user
  word 2), native ops 400..=499 (`OPS`, handed to forms.js), `document_created`,
  fragment navigation, `files_chosen`.
- `forms/submit.rs`: form owner, entry list (text editors, checkboxes/radios, select via
  `selected` attributes, file inputs from the arena, submitter name/value, image x/y,
  `_charset_`), encodings (urlencoded, multipart/form-data, text/plain, CRLF normalization),
  `submission()` (formaction/formmethod/formenctype/formtarget). Unit test `encodings`.
- `forms/nav.rs` (outside arenas): `tick` (from `App::tick_js`) applies page requests (history
  push/replace/go, navigations, new tabs, file dialogs), meta refresh, auth challenges,
  finished downloads; `same_document` (from `App::load`) handles fragment navigation and
  back/forward to entries the document owns (popstate/hashchange, no reload); `navigate`
  does POST navigations with content-type/referer/origin; `blitz_navigation` turns Blitz's own
  POST submissions (pages without a JS context) into real POSTs; `download_interceptor` saves
  downloads for the browser shell (SARKO_DOWNLOADS or %USERPROFILE%\Downloads).
- `forms/filedlg.rs`: IFileOpenDialog on its own STA thread (browser keeps painting); files are
  read outside arenas, then copied into the tab arena on the main thread.
- `forms/selftest.rs`: `browser --selftest --forms` (loopback HTTP server, no external
  network) and `--selftest --forms --forms-live` (real sites).
- `forms.js`: Blob/File/FileList/FileReader, URLSearchParams (form encoding), FormData,
  `__sarko_body` (fetch/XHR bodies), control properties (value via Blitz editor, checked,
  files, select/option, validity/checkValidity/reportValidity/setCustomValidity, form.elements,
  submit/requestSubmit/reset), default actions (submit buttons, implicit submission on Enter,
  file inputs, `<a target>`, `<a download>`, `javascript:` links, same-document fragment
  links), history, location (assign/replace/reload, part setters), window.open/opener.
- `src/net_auth.rs` + `src/md5.rs` (included by net.rs): HTTP Basic and Digest (MD5,
  MD5-sess, qop=auth), credentials per (origin, realm), preemptive Basic after success,
  `take_challenges` / `set_credentials`. Unit tests `auth_headers`, `md5_vectors`.

## Hook points in shared files (one commented line each unless noted)
- engine.rs: `load` (same_document), `document_arrived` (document_created), `tick_js` (tick);
  `pump_network` passes page fetch headers and binary bodies (3 lines).
- jsdom.rs: `ensure_ctx` (capture, install), `native` (400..=499); `JsFetch` gained
  `headers` and `body: Vec<u8>`; op 40 takes headers (arg 3) and a binary flag (arg 4).
- platform.js: `startFetch` takes headers and encodes bodies through `__sarko_body`; fetch
  passes init/Request headers and body; XHR passes setRequestHeader headers.
- input.rs: `Nav::navigate_to` calls `forms::blitz_navigation` first (the old POST-to-GET
  fallback below it is now unreachable for form bodies; the interaction stream may delete it).
- net.rs: auth around `send`; 303 / POST-301/302 redirects also drop the content-type header.
- embed/netctl.rs: `wants_download`, `save`, `filename` made `pub(crate)` (shared with the
  browser's download handler); `is_download` uses `wants_download`.
- browser.rs: `--forms` selftest branch, download interceptor, HTTP auth prompt in the
  address bar (type `user:password`, the password is masked, Esc cancels).
- bin/corpus.rs: `renderer: None` (base commit did not compile).

## Design notes
- Submission is JS-led when the page has a JS context: window listeners (re-appended so they
  run after the page's) see unprevented clicks/Enter, fire `submit` (SubmitEvent with
  submitter) after validation, prevent Blitz's default, and call op `submit`; Rust builds the
  entry list from Blitz's DOM state (what the user typed lives in Blitz's editors, in the arena).
- History: `Tab.history` (outside, saved in session.txt) stays the list of URLs; the document's
  `FormsState.entries` records which indices it owns; JS keeps `history.state` per index in its
  heap. Both live in the arena, so a cross-process revive keeps entries and states.
- Same-document traversal is decided in `App::load`: a target index the document owns and is
  not current = popstate (+hashchange); the current index = reload.

## Hibernation
FormsState, chosen files (bytes), history states and typed values are arena data. Outside:
OUTSIDE/OPENED/PICKS/CHALLENGES/PROMPTS/DOWNLOADS queues (system heap, keyed by tab id), file
dialog threads, credentials. A file dialog or download in flight while a tab hibernates is
dropped (ponytail).

## Gaps (ponytail)
- POST result entries reload with GET on back/forward/reload (no re-POST prompt).
- `<dialog>` method, image-button coordinates (0,0), form-associated custom elements, `dirname`.
- fetch responses expose only content-type; binary responses are UTF-8 decoded (engine path).
- window.opener is a stub (no cross-tab scripting); the flag is set when the document is created.
  `window.close()` closes a tab a page opened, never one the user opened (op 419).
- Auth prompt only in the browser shell; sarko-host ignores challenges (needs a protocol event).
- File dialog: no `accept` filter, no owner window; whole files (<= 64 MiB) copied into the arena.
- Drag-and-drop of files not done.

## Status / results (2026-12-13, build VM, fast profile)
- `browser --selftest --forms`: 42/42, including the child process (cross-process revive keeps
  the typed value, the chosen file and its bytes, history entries and history.state; back to
  the original entry is same-document; multipart submit after revive works).
- `browser --selftest --forms --forms-live`: 4/4 -- the-internet.herokuapp.com/login ->
  /secure (tomsmith), httpbin.org/forms/post (page without JS, Blitz path) -> POST /post with
  the typed field, practicetestautomation.com login -> logged-in-successfully, github.com/login
  renders the form (no login attempted).
- `browser --selftest`: tab 0 and 2 identical across processes (HN differs by design).
- `cargo test -p sarko`: 25 passed (default test profile). With `--profile fast` the e2e
  audit test reports heap pointers (also unrelated to this stream's code paths; about:home only).
- `--selftest --jstest`: 12/12. Unit tests encodings, auth_headers, md5_vectors pass.
- `--selftest --interaction`: "JS el.blur()" fails with and without forms.js loaded (not caused
  by this stream). "Enter submits form (GET)" passes: same-tab GET submissions are queued
  through input.rs `queue_navigation` (the shell's NAV queue), like Blitz's own.
- Not measured: bench (per-frame cost is one arena-header read per live tab when idle).

## Text control selection (stream forms-sel, 2026-12-23)

HTML "APIs for the text control selections" for `<input>` (text, search, url, tel, password,
and invalid types, which are text) and `<textarea>`: selectionStart/End/Direction,
setSelectionRange, setRangeText (all four modes), select(), the `select` event and the
coalesced `selectionchange` at the element; other input types return null and throw
InvalidStateError. Plus execCommand in a focused text control.

- Code: `forms/textsel.rs` (ops `selection`, `setSelection`, `rangeText`, `setValue`, `tcEdit`,
  `tcCan` in `forms/mod.rs`), bindings and events in `forms.js`; `webstd/selection.js` asks
  forms.js (`__sarko_textctl`) first in execCommand / queryCommandEnabled and reports
  cut/copy/paste/undo/redo as supported.
- Source of truth: the control's Blitz editor (parley PlainEditor, tab arena). Script, caret
  keys, mouse, typing and IME all move the same selection; it hibernates with the page.
  Controls without an editor (disconnected, not laid out) get one on demand; layout keeps it.
  Direction: anchor after focus = backward; a collapsed backward caret is remembered in
  `FormsState::back` (dropped once the caret moves). "none" reads as "forward" (allowed by the
  spec, Chrome/Firefox on Windows).
- Events: script changes queue `select` (only if start/end/direction changed) and schedule one
  `selectionchange` per element per task. User changes are seen on focus/keyup/mouseup/input
  (selectionchange, plus select for a new non-empty selection).
- Value: the sp-react dirty-value setter (`set_text_control_value`) now gets sanitized values
  (newlines stripped for inputs, CRLF/CR -> LF for textareas) and forgets undo steps.
  setRangeText sets the dirty flag. A non-dirty textarea follows its child text when script
  reads value/selection (`sync_textarea`).
- execCommand in a focused text control: delete, forwardDelete, insertText, insertHTML (as
  text), insertLineBreak/insertParagraph (textarea only), selectAll, cut/copy/paste (clipboard
  events at the control), undo/redo of these edits (native per-control stacks in FormsState);
  formatting commands disabled; input events with Input Events inputTypes, no beforeinput.
- blitz-dom patch (events/keyboard.rs): readonly/disabled text controls ignore editing keys.
- Hibernation: `--selftest --forms` child checks a selection (2..7 backward) and a collapsed
  backward caret survive a cross-process revive.

Numbers (release, 4 jobs, base = master ebf2b113 built by the lead, per subtest, 0 regressions):

| dir | base | after | gained |
|---|---|---|---|
| html/semantics/forms | 2076 / 5698 | 2923 / 5746 | +847 (textfieldselection 115/731 -> 786/795) |
| editing/ (all) | 112767 / 116680 | 113423 / 117020 | +656 (exec-command-with-text-editor +578) |
| editing/other | 14399 / 16420 | 15059 / 16760 | +660 |
| selection/ | 34027 / 34577 | 34079 / 34577 | +52 (textcontrols 27/78 -> 76/78) |
| input-events, clipboard-apis | 2450 | 2451 | +1 |

The editing/other paste subtests of trailing-linebreak-of-inline-editing-host flip under
--wpt-jobs 4 (shared system clipboard); run alone they match the base. Gates: --selftest
(tabs 0/2 pixel-identical), --jstest (57 PASS, 0 FAIL), --interaction (0 failed), --jsrevive
PASS, --forms 44/44 (child 7/7), unit test `forms::textsel::tests::range_text_modes`. Not
measured: bench (no per-frame work; listeners run on focus/keyup/mouseup/input only).
Reproduce: `SARKO_WPT_OUT=<json> browser.exe --selftest --wpt html/semantics/forms/textfieldselection/`.

Overlap: wpt-html's unmerged 3ffd5510 also implements the selection APIs, storing value and
selection in a separate `SarkoControl` beside the editor. This stream keeps the editor as the
only store (caret, typing and IME stay consistent with script); when both land, keep one model.

Gaps (ponytail):
- parley snaps offsets to grapheme cluster starts (a range inside a combining sequence moves).
- Only script edits are undoable; Blitz's own typing records no undo steps.
- Non-dirty textareas repaint new child text only once script reads value/selection.
- styleWithCSS/defaultParagraphSeparator subtests in exec-command-with-text-editor expect
  `container.isContentEditable` (not implemented: returns undefined); undo/redo "enabled"
  before any edit and paste (script clipboard read is denied by policy) stay failing.
- Value sanitization on type change (shortening when switching to url/color), scrollLeft
  preservation on select(), IME commit into readonly controls.
- Overlap with wpt-html: textfieldselection and the value setter touch html/semantics/forms;
  `typeOf` now maps invalid/unknown input types to "text" (spec), which also changes `.type`.

## Other observations
- media.js throws "Cannot convert undefined or null to object" at load on every page
  (`globalThis.__sarko_dom` is already deleted by platform.js); media stream.
- Pages often rely on named element globals (`window[id]`), which the DOM layer lacks.
