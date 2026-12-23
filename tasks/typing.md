# Typing (typing stream, 2026-12-23)

Owner reports: (1) on Instagram (logged in), typing in search, comment and DM boxes ran the
site's keyboard shortcuts instead of entering text; (2) typing "is not fun" (latency, jank).

## 1. Site shortcuts firing while typing (fixed)

Root cause, from Instagram's own bundles (Comet `createKeyCommandWrapper`, `getKeyCommand`,
`applyKeyCommand`): a `window` keydown/keyup listener looks up a key command and skips it
only if `e.target` is editable:
`e instanceof HTMLInputElement ? type != hidden/file && !disabled : select/textarea ? !disabled
: e instanceof HTMLElement && e.isContentEditable`. sarko had no `isContentEditable` (undefined),
so every Lexical box (DMs, comments: contenteditable divs) looked non-editable. The handler ran
the shortcut and called preventDefault, so the text never reached the field. Its other helpers
(the `isContentEditable` module checks `contentEditable === "true" | "plaintext-only"` up the
ancestors) also needed the enumerated `contentEditable` getter (sarko returned the raw attribute).

Fixes (commit c5eb0f96):
- `HTMLElement.isContentEditable` and the enumerated `contentEditable` (true/false/
  plaintext-only/inherit, setter throws SyntaxError) in platform.js.
- `document.activeElement` and `ShadowRoot.activeElement` read Blitz's focus (op 1172,
  input/focus.rs) with retargeting, instead of a JS copy kept from focus events, which went
  stale when Blitz moved focus without events (e.g. a focused node was removed). During
  blur/focusout it is body, as in Chromium.
- Typed characters (`App::text_input`, from WM_CHAR and CDP) now carry `code`, `shiftKey` and
  `keyCode` as on a US keyboard (`keyboard::us_code`; ponytail: non-US layouts get the US key
  for ASCII and "" otherwise; the upgrade is carrying the scan code with WM_CHAR). keydown/keyup
  have charCode 0, and keypress has keyCode = which = charCode (Enter now gets a keypress too).
  Ctrl+Alt (AltGr) characters are typed instead of being dropped.
- Event log for typing "aA!" into an input and a contenteditable (keydown, keypress,
  beforeinput, input, keyup with key/code/shiftKey/keyCode/which/charCode/target ===
  activeElement) is identical to headless Edge.
- Checks: `--selftest --interaction` has 6 new checks (site shortcut handler with Instagram's test,
  for contenteditable and input; isContentEditable/contentEditable; key fields against Edge;
  activeElement after the focused node is removed; the handler still sees keys typed at the page).
  Before the fix the contenteditable check fails (isContentEditable undefined).
- Instagram's public login page with the new build: `PROBE_CLICK='input[name=email]'
  PROBE_TYPE='jkl/'`, and the value is "jkl/"; keydown targets the input. The logged-in search box is
  an `<input>`, which passed Instagram's test even before the fix unless the focus was elsewhere;
  only a logged-in session can confirm it (owner).

## 2. Latency and jank

Measured with `bench --only typing` (new suite, bench_parts/typing.rs): per keystroke
`text_input` (key events through page JS and the edit), then the input/JS tick and the paint,
with medians per phase, on cpu and gpu. `BENCH_TYPING_PAGE="<url> <selector>"` types into a real
page, and `BENCH_TYPING_PROF=<dir>` samples the keystrokes (scripts/perf/prof.py with bench.map).
The Edge side used a small CDP driver (headless Edge, temp profile, CDP key events, main-thread
TaskDuration per key, which includes one CDP evaluate per key).

Findings (release, ms per keystroke, medians):

| case | sarko gpu total | key | scene | Edge main-thread |
|---|---|---|---|---|
| fixture input (tests/bench/typing.html) | 3.5-3.7 | 0.6-0.7 | 0.8 | - |
| fixture textarea + page handler | 3.5-3.6 | 1.2-1.3 | 0.75 | 6.6 (incl. CDP) |
| Wikipedia search | 3.5 | 0.65 | 1.8 | - |
| YouTube search | 4.5 | 2.9 | 0.7 | 16.5 |
| Lexical playground | 12-13 | 5.7-6.1 | 1.7 | 9.5 |
| 22.8 KB textarea | 7.3 -> 5.5 | 4.9 | 1.44 -> 0.50 | 2.0 |

No whole-document restyle or relayout per keystroke (resolve after a key is about 0.02 ms;
a forced layout after a text change costs 0.26 ms on a 1500-node page, Edge 0.37 ms). What
was slow and is fixed:
- Promise jobs ran 4-7x slower than Edge: SpiderMonkey captured async stacks for every promise
  and await. Now only for debuggee realms, as in Firefox (commit b6d23b00). Microbench, us per
  op (base -> new, Edge): then-chain 1.45/1.58 -> 0.67/0.48 (0.16); new Promise 2.25/2.89 ->
  0.82/0.60 (0.25). Octane quick geomean unchanged (lead 19952, typing 20170, medians of 3).
- The browser loop (commit 9effec1c): keys came from minifb's `get_keys_pressed(KeyRepeat::Yes)`.
  Held keys repeated on minifb's own clock (250 ms delay, one press per 25 ms half-period
  crossed between two updates, so uneven and not at the OS rate), taps shorter than a loop turn
  were lost, and text always went before keys, so on a slow page "abc" Enter "def" arriving in
  one turn became "abcd" Enter "ef". Now there is one ordered stream from the input callback
  (`take_input`, unit test `take_input_keeps_order_and_puts_space_text_first`). On the CPU
  renderers, painted frames are paced by a wait that a key ends (`chrome::win::wait_keys`)
  instead of minifb's sleep after the message pump (up to a frame of delay).
- Long textareas stroked every line on every frame (commit d88ba687): now only the lines near
  the visible part. 22.8 KB textarea: cpu 15.8 -> 10.6 ms, gpu 7.29 -> 5.45 ms per keystroke
  (scene 6.77 -> 2.09 cpu, 1.44 -> 0.50 gpu). Pixels unchanged (textarea reftests 39/68 on base
  and new, scrolled textarea probe).

## Remaining (not done)

- Long textareas reshape all their text per keystroke: parley `PlainEditor::replace_selection`
  -> `update_layout` rebuilds the whole layout (analysis + shaping): 4.9 ms per key for 22.8 KB,
  where Edge spends about 2 ms in total. The upgrade is per-paragraph relayout or a word shape
  cache (Blink's CachingWordShaper) in parley's `shape_text` / `build_into_layout`
  (vendor/parley/src/shape/mod.rs, builder.rs).
- Damage-only repaint for text-control edits: the GPU partial path exists
  (render.rs `paint_document_partial`, used for animations). A keystroke that changed only the
  focused control could repaint its box. This needs a sound "nothing else changed" signal
  (change_gen moves for any mutation, and page input handlers often mutate). Saves about
  1-2 ms per key on gpu.
- Lexical playground: per key 6 ms of key handling and 4.7 ms of tick, mostly page JS. The native
  insertText forces a resolve (`editing::dom::computed` for whitespace canonicalisation). On the
  playground, its TreeView `<pre>` is reshaped up to 3x per key, once per forced layout after it
  changes.
- Clicking past the end of a contenteditable's last line puts the caret at the line start
  (the interaction check types "jk" before "x"); browsers put it at the end.
- Process mode (`SARKO_PROCESS=1`) takes the ordered input stream but still sends text before keys
  within a turn (ponytail in proc_mode.rs).
- Non-US layouts: `code` for typed characters is the US key (see above).

## Reproduce

```
bench --only typing                                    # fixture, cpu+gpu
BENCH_TYPING_PAGE="https://playground.lexical.dev/ [contenteditable=true]" bench --quick --only typing
BENCH_TYPING_PROF=<dir> ...                            # + python scripts/perf/prof.py bench.map <dir>/typing-*.txt
browser --selftest --probe <url>  PROBE_CLICK=<sel> PROBE_TYPE=<text> PROBE_EVAL2=<js>
browser --selftest --interaction                       # site shortcut checks
```
