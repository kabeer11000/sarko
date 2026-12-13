# Interaction (browser input)

Code: `spikes/blitz-arena/src/input.rs` (all logic, `impl App`), input section of
`spikes/blitz-arena/src/bin/browser.rs` (minifb glue), fixture `spikes/blitz-arena/tests/interaction.html`.
Cargo.toml: added `keyboard-types`, `cursor-icon` (already in the lock via Blitz) and windows-sys
features `Win32_System_DataExchange`, `Win32_System_Memory` (clipboard).

## Design

Every input goes through Blitz's own `EventDriver` (`blitz_dom::events`), not hand-rolled hit
testing. That gives, for free and consistent with Blitz: :hover / :active / :focus /
:focus-visible / :focus-within state, text editing in `<input>`/`<textarea>` (caret, selection,
word moves, Ctrl+A/C/V/X), checkbox / radio / `<details>` / `<label>` activation, link
navigation, GET form submission (button click or Enter), page text selection by drag (+ Ctrl+C),
double-click, and wheel scrolling of the innermost `overflow: auto/scroll` box, chaining to the
viewport. The tab's `Root::scroll` is synced to and from Blitz's viewport scroll around each event.

A custom `EventHandler` (`Bridge`) mirrors every DOM event the driver dispatches to page JS via
`__sarko_input(id, json)`, defined by a shim evaluated once per context (guarded; installed on
first input or by `tick_input`). The shim reuses prelude's `__sarko_event` dispatcher to find the
wrapper, then dispatches a real `MouseEvent` / `PointerEvent` / `WheelEvent` / `KeyboardEvent` /
`FocusEvent` / `InputEvent` (classes created only if missing) with clientX/pageX/offsetX, button(s),
modifier keys, key/code/keyCode, deltaY, etc. `preventDefault()` cancels Blitz's default action.
It also adds: keypress after an unprevented printable keydown, `change` for checkboxes/radios and
for edited text fields on blur, live `.value` / `.checked` (own accessors on the wrapper),
`document.activeElement`, and `el.focus()` / `el.blur()` (queued in JS, applied by `tick_input`).
mousemove/pointermove reach JS at most every 16 ms; Blitz state still updates on every move.

Repaint: Blitz's `request_redraw` (shell provider) or a scroll change sets `content_dirty`; moving
within the same hovered element does not repaint.

Providers (`Nav`, `Shell`) are zero-sized and installed per event batch (same pattern as
`TabNet`): navigations land in a system-heap queue read by `take_navigation`.

## Embedder API (on `App`, window coordinates, content starts at y = CHROME_H)

`pointer_move(x, y, mods)`, `pointer_down/up(x, y, button 0|1|2, mods)`, `pointer_leave()`,
`wheel(x, y, dx, dy)` (DOM sign), `key_down(key, code, mods) -> bool` (true: page took it, skip
shell bindings), `key_up`, `text_input(str) -> bool`, `tick_input()` (per frame),
`take_navigation() -> Option<(tab index, url)>` (per frame), `cursor() -> CursorIcon`,
`hover_link()`, `link_at(x, y)`, `focused()`, `editable_focus()`,
`input::set_clipboard_owner(hwnd)`, `input::use_fake_clipboard()` (tests). `key`/`code` are DOM
`KeyboardEvent.key` / `.code` strings. `Mods { ctrl, shift, alt }`.

## Browser shell

- Typed characters (minifb char callback) -> `text_input`; named keys and Ctrl+letter -> `key_down`;
  released named keys -> `key_up`. Browser shortcuts (Ctrl+L/T/W/Tab/H, F5, Alt+arrows) stay with
  the shell; arrows/Page/Home/End/Space scroll only when the page did not take the key.
- Tab / Shift+Tab move focus (first Tab starts at the first focusable), focused element is
  scrolled into view; Enter/Space activate focused links/buttons/checkboxes.
- Left/middle/right buttons forwarded; middle-click on a link and Ctrl+click open a background
  tab; right-click only fires `contextmenu`.
- Wheel: spread over frames (a third of the remaining distance each frame).
- CSS cursor mapped to minifb (`Ibeam`, `ClosedHand` = IDC_HAND for pointer, resize, crosshair).
- Status bar shows the hovered link (`hover_link`, hover is re-resolved after scrolling).
- Clipboard: Win32 CF_UNICODETEXT, owned by the browser window.

## Testing

`browser --selftest --interaction` (headless, SARKO_DATA scratch dir, fake clipboard) loads the
fixture, synthesizes events through the App methods, renders with the CPU path and checks pixels
and DOM/JS state: :hover colour + no repaint on same-target moves, mouseover/enter/leave, :active
press/release, mousedown/pointerup/click as MouseEvent, click focus + :focus style, text cursor,
typing + input events + JS preventDefault, Backspace, Ctrl+A/C/V/X, Shift+arrow selection,
unicode, Tab/Shift+Tab, blur+change, Space toggles checkbox (+change), Enter form submit URL,
pointer cursor + hover_link + link navigation, right click no-op, wheel scrolls overflow box vs
page, hit testing after scroll, drag text selection + Ctrl+C, JS focus()/blur()/activeElement/value.
Never touches the real desktop or clipboard. `SARKO_INPUT_DEBUG=1` logs focus/blur events and JS
focus requests to stderr.

Build/run (own target dir): `CARGO_TARGET_DIR=E:/Software/sarko/target-agents/interaction
cargo build -p blitz-arena --profile fast --bin browser`, then
`SARKO_DATA=<scratch> target-agents/interaction/fast/browser.exe --selftest --interaction`.

## Gaps

- `<select>`: Blitz has no select widget (options are display:none); no popup, not interactive.
- POST forms: engine has no POST document load; converted to GET with query, dropped if a field
  name contains "pass". No JS `submit` event before submission.
- Scrollbars: Blitz's `scrollbars` feature not enabled (its fade timing needs real frame times,
  the engine resolves at time origin). No smooth `scroll-behavior` animations for the same reason.
- `el.focus()` during initial script execution (before the shim exists) is lost; no `autofocus`.
- Clicks no longer go through `App::click` / `jsdom::click` (engine.rs); those remain for other
  callers. `App::page_hit` uses client coordinates (wrong when scrolled); `link_at` is correct.
- Blitz's `get_focussed_node_id` falls back to the root element; `App::focused` filters that out.
- No IME composition, no drag and drop, no touch, no keyboard scrolling of overflow boxes.
- JS handlers run while Blitz's driver holds the document (same raw-pointer model as jsdom);
  a removed target skips the default action and a panic inside dispatch is caught.
