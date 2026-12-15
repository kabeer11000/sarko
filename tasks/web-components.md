# Web components, ES modules, shadow DOM (sarko on Blitz)

Date: 2026-12-13. Goal: component-based sites (YouTube = Polymer, Lit sites, ES-module apps)
render their UI. Files: `spikes/blitz-arena/src/jsdom.rs` (scripts, modules, shadow DOM,
ops 41-50), `spikes/blitz-arena/src/platform.js` (DOM classes, custom elements, polyfills),
`src/prelude.js` (hooks), `csrc/shim.c` + `src/js.rs` (QuickJS module loader),
`spikes/blitz-arena/src/engine.rs` (fetches scripts discovered after load).

## What was built

### ES modules
- `<script type=module>` (inline and external), static `import`/`export ... from`, dynamic
  `import()`, `import.meta.url`, import maps (`<script type=importmap>`, exact and
  `prefix/` keys), `nomodule` classic scripts skipped.
- QuickJS needs a synchronous loader, so the graph is prefetched: when a module's source
  arrives its imports are found with a token scan (`scan_imports`: literal specifiers after
  `import`/`from`/`import(`), resolved, and queued as `Kind::Source` script entries that the
  engine fetches like any script (`pending_script_urls`, polled in `pump_network`). An entry
  runs (`JS_LoadModule` via `sk_load_module`) once every module reachable from it is fetched
  or failed. `import()` parks its promise token in `globalThis.__sarko_imports[id]`
  (`JS_SetDynamicImportFunc`) and settles it (`sk_finish_import`) when its graph is ready,
  so dynamic imports of chunks not seen by the scan still work, just one round trip later.
- Ordering: classic scripts in document order, then modules in document order (deferred).
- The loader/normaliser/dynamic-import callbacks are C functions in the exe image; they are
  re-installed in `sk_revived`. Module sources live in `JsState.mods` (arena) and are handed
  to QuickJS once (taken), so no source is kept twice.
- Also new: `<script>` elements inserted by page JS now run (inline: synchronously at
  insertion; external: fetched, then `load`/`error` events), `document.currentScript`, and
  every script runs at most once (`started` set).

### Custom elements (platform.js)
- `HTMLElement` is a real constructor: `new X()` for a defined class creates the native
  element; upgrades run the class constructor on the existing wrapper (the base
  constructor returns the element being upgraded). Wrappers stay cached per node id.
- Parser-created and `innerHTML`/`cloneNode`/`importNode` elements are upgraded; elements
  inside `<template>` contents (or inert documents) are not (op 50).
- `connectedCallback` / `disconnectedCallback` on insert/remove (fragment-aware),
  `attributeChangedCallback` with `observedAttributes`, `whenDefined`, `upgrade`, `getName`,
  `attachInternals` stub.
- Node class tree: `EventTarget > Node > CharacterData > Text/Comment`,
  `DocumentFragment > ShadowRoot`, `Document`, `HTMLElement` + per-tag classes
  (`HTMLTemplateElement.content`, `HTMLSlotElement.assignedNodes`, media stubs, SVG).
- Also added because the target sites needed them: real comments, `TreeWalker` /
  `NodeIterator`, `document.implementation.createHTMLDocument` (inert), `Range`,
  `getSelection`, `AbortSignal`, `performance.mark/measure`, `DOMParser`, legacy
  `initEvent`/`initCustomEvent`, event subclasses, canvas 2D no-op context, `reportError`,
  `Window`, reflected attributes (`type`, `name`, `rel`, `async`, ...), URLSearchParams
  iterators, `console.error(err)` prints stacks, `queueMicrotask` immune to Promise polyfills,
  MutationObserver (Shady DOM runs its microtask queue through a characterData observer; with
  the old no-op stub its slot distribution never flushed), `navigator.sendBeacon`, request
  bodies and headers for fetch/XHR/Request, resolved `src`/`href` and URL parts on links,
  NamedNodeMap-style `attributes`, `document.scripts/forms/images/links/domain/baseURI`.
- Element-specific accessors (`value`, `checked`, `disabled`, `href`, `src`, `name`, `type`,
  `data`) moved off `Element.prototype` onto their interfaces: on a not-yet-upgraded custom
  element an assignment must create an own property the component adopts on upgrade (YouTube
  renderers receive `data` that way; before, it was swallowed).

### Shadow DOM: decision and tradeoff
Blitz 0.3.0-beta.7 has no shadow trees (stylo `as_shadow_root` is a TODO; layout, inline
text, paint and hit testing all walk `node.children`). Options:
1. Patch blitz-dom (vendor it) to render a shadow tree: many traversal sites plus Stylo's
   TShadowRoot; days of work and a large vendored diff.
2. Flatten in JS only (shadow root as a light child): light children render after the
   shadow content instead of in their slots, and JS sees the shadow root among children.
3. **Chosen:** the native Blitz tree is the *composed* (flat) tree, the logical tree is kept
   on the Rust side (`Shadow` in jsdom.rs). Host > `<sarko-shadow-root style=display:contents>`
   > shadow content; each `<slot>` (display: contents) natively holds its assigned light
   nodes or its fallback content; unassigned light nodes are detached. All structural ops
   (parent, children, siblings, insert, remove, textContent, innerHTML, querySelector,
   isConnected) translate between the two trees; event paths use the composed (native)
   ancestors, which is the spec's composed path.
   Blitz styles, lays out and paints the composed tree with no Blitz patch, and all mutation
   goes through Blitz's mutator, so damage, stylesheet loading and image loading stay right.
- Style scoping is approximated: `<style>` text inside a shadow tree is rewritten
  (`scope_css`): every selector is prefixed with the host tag, `:host`, `:host(...)`,
  `:host-context(...)` and `::slotted(...)` are mapped onto light selectors; @media/@supports
  are recursed into, @keyframes/@font-face pass through. Leaks remain: a host-tag prefix
  matches every instance's descendants (including light ones), document styles reach into
  shadow trees, inheritance follows the composed tree (which is what the spec does).
- Constructable stylesheets and `adoptedStyleSheets` (document and shadow roots) work by
  materialising each adopted sheet as a `<style>` element kept in sync with
  `replace`/`insertRule`; in a shadow root it is scoped like any other `<style>`.
- Declarative shadow DOM (`<template shadowrootmode>`) is attached at parse time (lit.dev
  is server-rendered this way).
- YouTube runs Shady DOM (`ShadyDOM={force:true,noPatch:true}`), i.e. its components render
  into light DOM with ShadyCSS class scoping, so YouTube does not depend on the above.

## Per-site results

Probe: `browser --selftest --probe <url>` (25 s, 1100x800). "words" = text outside
script/style/noscript/template (the old metric was always 0: it read the Document node).
Baseline = binary from 15:10 before this work (words not measurable with it).

| Site | Before: scripts / js errors / ink | After: scripts / js errors / words / ink | What changed visibly |
|------|------|------|------|
| youtube.com (home) | 43 / 7 / 2694 (blank) | 49 / 1* / 22 / 7131 | Polymer app runs: masthead with logo, search box, guide button. Feed area empty: logged-out home serves only a "Try searching" nudge (no videos for a fresh profile, same in Chrome), and it is not drawn yet |
| youtube.com/watch?v=dQw4w9WgXcQ | 52 / 9 / 31694 (skeleton) | 57 / 1* / 134 / 606571 | Full masthead (logo, search, Sign in), player chrome ("can't play" from the player, video out of scope), "Show more"; title/related list not yet drawn |
| youtube.com/results?search_query=rust | 42 / 8 / 2694 | 45 / 3 / 23 / 5618 | Masthead, chip bar; result rows are being built but the render job hits the 5 s watchdog ("interrupted") |
| lit.dev | 2 / 0 / 317815 | 29 / 1* / 953 / 175018 | Modules run (was: skipped), declarative shadow DOM attached; page now full width (before: content in a 745 px column next to a grey block), search box, theme switcher, cookie banner rendered by Lit components |
| github.com | 0 / 0 / 79119 | 58 / 1* / 410 / 76511 | Modules + import maps load the React islands; the main "react-app landing-pages" island renders its error boundary ("Error / Looks like something went wrong") with no logged exception: regression in visible content vs the server HTML (open, see gaps) |
| react.dev | 14 / 6 / 147466 | 16 / 1* / 1445 / 147466 | Was an infinite microtask recursion (core-js Promise + queueMicrotask) and later a hydration crash (URLSearchParams.keys); now hydrates and renders as served |
| local test (.verify/wc/site/t1.html) | - | 7 / 1* / 22 / 18465 | static + dynamic import, import.meta, CE ctor/upgrade/callbacks, shadow DOM with named/default slots and fallback, :host scoping, adoptedStyleSheets, inserted <script> load event: all pass |

\* the remaining error on every page is `TypeError: Cannot convert undefined or null to object at sarko:media:8`
(media agent's file, reported to the lead). Screenshots: `.verify/wc/ro-*.png` in the main tree
(probe with `PROBE_PNG=out.png`; `PROBE_TEXT=1` prints visible text, `PROBE_EVAL='js'` runs JS
after load, `SARKO_LOG_FETCH=1` logs every fetch/XHR with status).

Checks on the final worktree build: `--selftest --jstest` 12/12; `--selftest` tab 0 and tab 2
identical after in-process and cross-process revive (tab 1, HN, also fails with the 15:10
baseline binary: pre-existing); `cargo test -p sarko` 23 passed.

Selftest note: tab 2 (Wikipedia) regressed mid-day because inserted `<script>` elements now run
and their fetches are not counted in `tab.pending`; `wait_loaded` returned early, `App::sleep`
refused ("still loading") and the child reloaded. `wait_loaded` now also waits for `!js.busy()`.

## Remaining gaps
In order of impact on the target sites:
1. **YouTube render work exceeds the 5 s watchdog** on the results page (Shady DOM composition +
   Polymer stamping through ~5 native calls per DOM step in QuickJS). Options: per-job budget
   instead of per-call, native fast paths for childNodes/siblings/classList, or JIT (stage 3).
2. **YouTube home/watch content**: the browse nudge, watch metadata and related list are not
   drawn although their data is present (ytd-browse.data, etc.); the player POST
   (`youtubei/v1/player`) is still sent with an empty body (built through a non-standard
   Request object) and gets 400. Needs another round with `PROBE_EVAL` on the renderer tree.
3. **GitHub landing React island shows its error boundary** (no exception surfaces through
   console/reportError; collector POST carries the error). Before modules ran, the server HTML
   stayed visible, so this is a visible regression on github.com's landing page; repository
   pages were not re-checked.
4. Shadow DOM approximations: style scoping by host-tag prefix (leaks between instances and into
   light DOM, document styles reach shadow content); `getElementById` and unassigned light nodes
   (detached natively) are outside `document.querySelectorAll`; event retargeting not done; slots
   get `style="display: contents"` written as an attribute; no `slotchange` events.
5. Custom elements: no customized built-ins (`is=`), no form-associated callbacks, upgrades of
   unassigned (detached) light children wait until they are slotted.
6. Modules: import scan is lexical (extra prefetches possible, computed `import()` specifiers
   load one round trip later), no import-map `scopes`, no `import.meta.resolve`, no JSON/CSS
   module scripts, request bodies to Rust are text (binary sent as Latin-1).
7. MutationObserver covers JS-initiated mutations only (parser/Blitz-internal changes are not
   reported); records are not coalesced like browsers do.

## Round 2 (after merging master; gated on sarko-vm2)

Gates on the merged branch: `cargo test -p sarko` 28 passed; `--jstest` 12/12; `--selftest`
tabs 0 and 2 identical (tab 1 HN differs as before).

| Site | Result | Fix |
|------|--------|-----|
| github.com | 57 scripts, 1251 words (server HTML + islands render; the "Error" page is gone) | `URL.canParse` was missing; the landing island threw inside its React error boundary. Found with `SARKO_PRELOAD_JS` hooking `Symbol.for("errorBoundaryMetadata")` |
| youtube.com/watch | ytd-watch-flexy, metadata, related renderer and comments ("2,463,675 Comments") now built; 5489 words, ink 601929 | `classList` was not iterable (YouTube now serves its ES2021 bundle, which does `for (const c of el.classList)` while building action paths) |
| youtube.com | masthead + browse page; feed still empty (logged-out nudge) | - |
| youtube.com/results | first 4 ytd-video-renderer built, then the 5 s watchdog interrupts | (moot with SpiderMonkey) |

New debug hook: `SARKO_PRELOAD_JS=<code>` runs before any page script (after platform/web/forms
installs), e.g. to hook console, error boundaries or fetch.

Open from this round:
- Watch page: arena 1.0 GB / JS heap 734 MB after 25 s (other pages 60-250 MB), and one run
  ended with exit code 0xC0000005 after the probe line (teardown). Not yet attributed; candidates:
  videoplayback segments (885 KB each) and emoji JSON held as JS strings, MutationObserver
  records retained by observers that never take them.
- Watch layout: player is in the full-width theater container and the title block between
  player and "Show more" has no height; related list sits below (single column at 1100 px).
- Player API POST still has an empty body (400).
- The Shady DOM `__shady of null` the jsengine stream hit is the missing-MutationObserver
  failure fixed in round 1 (Shady flushes slot distribution through a characterData observer);
  it does not reproduce on this branch.
- Shadow DOM event retargeting / `slotchange` / native `composedPath` across shadow roots: not done.

## Round 3: conformance (shadow-dom stream, 2026-12-15)

Code: `spikes/blitz-arena/src/shadow/` (moved out of jsdom.rs: `mod.rs` logical tree, slot
distribution, scoped styles; `html.rs` flags, attachShadow, declarative roots, serialization,
logical clone, ops 900-919), `webstd/shadow.js` (API surface), custom element registry in
platform.js. Hooks in shared files: jsdom.rs boot line for shadow.js, dispatcher arm 900..=919,
op 10 (setHTMLUnsafe flag), op 29 (innerHTML via the serializer), op 43 (logical clone when
shadow roots exist), op 14 (createElementNS namespaces), `declarative_shadow` body.

### Crashes (conformance.md cluster 12): all 13 fixed at the source
- Frame documents were freed in place when an iframe was removed or navigated, while
  `frames::step` (and scripts up the stack) still held `*mut Root` to them: use-after-free in
  `pending_script_urls` / `navigate`, garbage allocation sizes ("capacity overflow"). Frame
  now owns a `Box<Root>`; its Drop hands the Root to the top document's graveyard
  (`Link.graveyard`), released at the next tick or freeze (`reap`). A released grave becomes its
  own top so nested frames go with it. `step` looks the frame up again after any JS.
- Preload scanner stepped past the end after an unclosed `<template>`/`<script>` at EOF
  (`loading.rs`, unit test `preload_scan_unclosed_raw_text`).
- A stylesheet finishing for a freed `<link>` indexed a dead node (vendor/blitz-dom sarko patch).
- Finding them: run one test in a worker directly, `printf '/path.html\t20\n' | browser.exe
  --selftest --wpt-child` prints `CRASH stack 0x...`; symbolize against browser.map (MSVC map:
  third column is the address; a 15-line bisect script does it).

### Spec work
- Shadow root flags kept natively (`Shadow.flags`): mode, delegatesFocus, clonable,
  serializable, declarative, slotAssignment. attachShadow: HTML namespace, valid shadow host
  names (allow list or valid custom element name), a declarative root is returned emptied to
  the first attachShadow with the same mode, else NotSupportedError; `disabledFeatures:
  ["shadow"]` of the global registry's definition.
- Declarative shadow roots: `Shadow::declarative` walks a freshly parsed subtree (document
  parse, iframe documents, setHTMLUnsafe; not innerHTML/DOMParser/createContextualFragment), in
  document order and inside template contents; the context element of a fragment parse never
  becomes a host; an existing host keeps the template as a normal element.
  `shadowrootmode/delegatesfocus/clonable/serializable/slotassignment`; template IDL reflection.
- HTML fragment serialization algorithm natively over the logical tree (light children, slot
  fallback, template contents, shadow roots when serializable+serializableShadowRoots or listed
  in shadowRoots), spec escaping (attribute mode escapes `"`, `<`, `>`), void and raw-text
  elements, foreign attribute prefixes. innerHTML/outerHTML/getHTML all use it.
- `slot { display: contents }` is now a UA rule (vendor default.css) instead of a style
  attribute (it leaked into innerHTML).
- cloneNode/importNode clone the logical tree when shadow roots exist (a host's native children
  are the composed tree), including clonable shadow roots.
- customElements.define per spec (valid custom element name natively, op 904; constructor,
  prototype, callbacks, observedAttributes/disabledFeatures as sequences, formAssociated
  callbacks, re-entrancy, extends validated), whenDefined rejects invalid names; the
  attributeChangedCallback namespace argument; upgrade fails for a host when the definition
  disables shadow.

### Numbers (SpiderMonkey, 6 jobs)
| | before | after |
|---|---|---|
| shadow-dom/ (subtests) | 455 / 8886 | 8336 / 8887 |
| custom-elements/ | 822 / 4627 | 2907 / 4612 |
| shadow-dom/declarative/gethtml.html | 0 / 6908 | 6908 / 6908 |
| custom-elements/registries/valid-custom-element-names.html | 418 / 2371 | 2368 / 2371 |
| dom/ | baseline | 6511 / 11500; "regressions" are former CRASH tests now FAIL and non-HTML createElementNS elements now really tested |
| html/ | baseline | 51824 / 85013 (+650 new passes; changed outerHTML-based subtest names) |

Gates (branch head, SpiderMonkey): --jstest 0 js errors, --selftest tabs identical after revive,
--forms 43/43, --dnd 36/36, --iframes 7/7, --jsrevive with SARKO_SM_AUDIT=1 passed 4 of 5 runs
(one run under parallel WPT load reported 2 pointers out of the worlds; not reproduced after).

### Remaining (in payoff order)
- Scoped custom element registries (`new CustomElementRegistry`, `customElementRegistry`
  options/attribute): ~300 subtests in custom-elements/registries; tentative.
- Customized built-ins (`is=`, `extends`): builtin-coverage 198, reactions/customized-builtins.
- CE reactions for other documents (createHTMLDocument/new Document are inert fake objects;
  `new Document()` throws "Illegal constructor"), iframe documents; createAttribute /
  getAttributeNode / insertAdjacentElement (dom core) for reactions/Element.
- slotchange events, imperative slot API (`assign`), event retargeting/relatedTarget,
  elementFromPoint through shadow roots.
- Declarative roots during script execution in the parser (scripts that run before the
  template closes; MutationObserver attaching first): the document is parsed whole before
  scripts run.
- Document.parseHTMLUnsafe parses into the body of an inert document (head content lands in
  the body); getHTML-ordering needs NodeIterator removal steps (dom core).

## Round 4: slots, events, internals, built-ins (shadow-dom stream, 2026-12-15)

Code: `shadow/slots.rs` (ops 906-910), `webstd/internals.js` (new boot script after
shadow.js), platform.js custom element registry, prelude.js dispatch (shared: takes the path
object from `D.path`), vendor/blitz-html `parse_document_into` (sarko patch). Shared-file
hooks: jsdom.rs `native` now wraps `dispatch` and calls `shadow::after_op` (slotchange
signal), `set_attr` also calls it and redistributes the tree a renamed slot is in; op 17 takes
the host list from `Shadow::detach`; op 41 also lists elements with an `is` attribute.
forms.js reads `ev.__origin` (the target before retargeting, set by prelude dispatch) for
default actions, so a click retargeted to a host still submits/toggles the inner control.
vendor/blitz-dom (sarko patches): `get_client_bounding_rect` returns zeros for nodes without
a box chain and `physical_unrounded_geometry` tolerates removed nodes (stale containing
blocks once unassigned nodes moved under the holder, below).

- **Slots**: distribution records each slot's assigned nodes (`Shadow.assigned`) and signals
  slots whose assignment changed, including slots that left the tree; the engine then calls
  `__sarko_slotchange`, which fires `slotchange` from a microtask. Manual slot assignment
  (`slotAssignment: "manual"`, `slot.assign()`), `assignedNodes({flatten})`,
  `assignedElements`, `assignedSlot` (null for closed trees) natively. A slot that is itself a
  light child of a nested host redistributes both trees. Unassigned light children are moved
  under a `<sarko-unassigned style="display: none">` holder inside the host (not a light
  child, invisible to the logical tree) so they stay in the native tree: querySelectorAll,
  getElementById and focusability keep working on them.
- **Events**: the dispatch path follows DOM: a slotted node's parent is its slot, non-composed
  events stop at the target's shadow root, `event.target` is retargeted per listener, a host
  reached from its shadow tree is AT_TARGET in both passes, the target is cleared after
  dispatch when it is inside a shadow tree, `composedPath()` hides closed trees from outside
  (spec algorithm with root-of-closed-tree / slot-in-closed-tree flags). Without shadow roots
  op 906 returns the plain ancestor list (no extra work). relatedTarget is retargeted per
  item; an event whose relatedTarget retargets to the target itself is not dispatched.
- **ElementInternals**: attachInternals per spec, CustomStateSet (setlike; `:state()` does not
  match in CSS), shadowRoot only when "available to element internals" (root flag 64: attached
  while custom/constructing, or declarative), ARIA default semantics stored, form-associated
  value/validity/willValidate/checkValidity/reportValidity/labels/form. ponytail: FACEs are
  not part of form submission/reset/disabled propagation yet (formResetCallback,
  formDisabledCallback, formAssociatedCallback; forms stream owns forms).
- **Customized built-ins**: `define(name, C, {extends})`, `new C()`, `createElement(tag, {is})`,
  parser `is=` attributes, cloneNode keeps the is value. Remaining builtin-coverage failures are
  missing interface classes (HTMLQuoteElement, HTMLTableSectionElement, ...).
- **Document.parseHTMLUnsafe**: the whole document is parsed (html/head/body structure, quirks
  mode) under an inert root with scripting disabled; the document object is still the inert
  plain object (no real Document instance, `new Document()` still throws).

### Numbers
| | before (merged master) | after |
|---|---|---|
| shadow-dom/ (subtests) | 8651 / 9544 | 8842 / 9549 |
| custom-elements/ | 2913 / 4718 | 3505 / 4850 |
| custom-elements/builtin-coverage | 176 / 374 | 352 / 374 |
| html/ + dom/ + shadow-dom/ + custom-elements/ vs baselines | | +1706 new passes |

Before: the round-3 merged build (lead's numbers). After: 2e902c9 (master d7cdd00 merged),
10 jobs, 8 shards. Tests that still regress against the old baselines were left at their old
baseline so the gate keeps flagging them; all of them fail the same way on the lead's master
build: interestfor-css-properties (native cssom: `interest-delay-*` unsupported),
sheet-with-disconnected-style (cssom), custom-elements/reactions/Range (insertNode /
surroundContents connected reactions), ranges-and-selections/test-001 (Selection: Illegal
invocation), form submission into a named iframe (html-forms/test-003, url-encoded,
sandbox_030, iframe_sandbox_navigate_history_go_back), and timeouts that are flaky or
pre-existing (focusing-focused-noop, srcset/avoid-reload-on-resize, interestfor-keyboard,
image-loading-lazy-move-into-script-disabled-iframe). One accepted change:
event-propagate-disabled-keyboard "Untrusted key events on custom-control ... observed from
form" now fails by spec: the event is dispatched non-composed at a node in the shadow tree,
so it stops at the shadow root.

Merge with master 3d9fa7f (d3ed369): master reverted "createDocument starts empty", so the
2e902c9 workaround (`__root` on inert documents, selection.js reading it) was dropped; the
inert document keeps the `parsed` path for parseHTMLUnsafe. Baselines for html/, dom/,
shadow-dom/ and custom-elements/ regenerated from a full run on d3ed369 (html 70286/92531,
dom 7153/12187, custom-elements 3506/4850, shadow-dom 8843/9549); tests that also fail on
the lead's master build or are flaky when rerun alone kept their old blocks (14 tests).

Bench (release, quick, vs a master build): dom suite inner_html 20.8 -> 10.5 ms, clone_deep
203 -> 155 ms, clone_deep_shadow 174 -> 115 ms (one run). On the merged build (2e902c9) the machine was loaded
(~34% CPU from other processes; runs varied 2x): two alternating `--only dom` pairs against the
pre-merge master bench gave inner_html 18-36 vs 26-31 ms, clone_deep 185-211 vs 180-218,
clone_deep_shadow 148-170 vs 158-180; repeat on a quiet machine before trusting either. Hibernation over 4 alternating
`--only hib` runs: hibernate time unchanged (timers median 17.5 vs 17.3 ms; an earlier +24%
was noise), snapshot at most +0.3 MB (timers +4.8%). Arena used: timers +10.5% (10.89 ->
12.03 MB), cards +5.3%; accepted by the lead as GC timing, not growth: the value moves in
~1 MB steps with where the collector stops, not with boot JS size. Evidence: with
`SARKO_BOOT_JS_DIR` serving internals.js minus its ARIA accessor block (26 lines), timers is
10.37 MB (5% under master) and article 22.18 MB, below both master (23.82) and the build
with no internals.js at all (23.16).

### Not done (next)
- Custom element reactions in other documents: needs real Document objects for
  createHTMLDocument/createDocument/`new Document()` (inert documents are plain objects, their
  nodes are not "connected"), per-node owner document and adoptNode with adoptedCallback.
- Focus delegation (delegatesFocus), focus events through shadow roots, elementFromPoint
  through shadow roots.
- Element ARIA reflection (cluster #2, generated reflection).
