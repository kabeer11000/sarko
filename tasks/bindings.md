# Bindings: WebIDL-generated native DOM bindings

Stream `bindings` (M1 pilot) and `bindings2` (M2, branch `bindings2`). Plan: master-plan.md 7.3
and the M2 bindings row. Status (2026-12-15): native reflectors and JIT-callable members are the
only path (no `SARKO_BINDINGS` switch any more).

## What exists (M2)
- `spikes/blitz-arena/webidl/dom.webidl`: the bound members, lines copied from the DOM Standard
  IDL. Node: nodeType, nodeName, parentNode, parentElement, hasChildNodes(), childNodes,
  first/lastChild, previous/nextSibling, textContent (getter), contains(). Element: localName,
  tagName, id and className (getters), get/set/remove/hasAttribute, matches, children,
  first/lastElementChild, childElementCount, querySelector(All), previous/nextElementSibling.
- `tools/webidl-gen/gen.mjs` (node, no dependencies, run by hand, output committed; `--check`
  fails when stale) writes `src/bindings/generated/dom.rs`: an `<Iface>Impl` trait per
  interface plus, per member, a SpiderMonkey JIT op (WebIDL conversion of the arguments, the
  trait call, conversion of the result), its `JSJitInfo`, and the `JSPropertySpec` /
  `JSFunctionSpec` tables. Supported: readonly attributes, writable `[CEReactions]`
  attributes (native getter, setter kept in boot JS, see below), operations with required
  `DOMString` / `Node?` arguments, `[Throws]` (DOMException), results `undefined`, `boolean`,
  `unsigned short/long`, `DOMString(?)`, `Node?/Element?`, `NodeList/HTMLCollection` (Arrays).
- `src/bindings/dom.rs`: the one implementation of the traits over blitz-dom +
  `jsdom::Shadow` (logical tree); the remaining jsdom.rs ops for these members call it too.
- `src/bindings/sm.rs`: the engine runtime.
  - Reflectors: one object per node of a DOM class (`JSCLASS_IS_DOMJSCLASS`):
    `ELEMENT_CLASS` (elements, fragments, shadow roots, the document) and `NODE_CLASS`
    (text, comments). Reserved slot 0 = node id as a Double (blitz ids are slotmap keys,
    version << 32 | index, so they do not fit Int32), slot 1 = PrivateValue(the realm's
    SmCtx). The prototype is whatever boot JS passes (`__sarko_b.reflect(id, proto)`), so the
    platform.js classes and custom element constructors (JS subclasses of HTMLElement) work
    unchanged.
  - `RealmDom` (a field of js_sm's SmCtx, in the tab arena): id -> reflector, chunked
    `Heap<*mut JSObject>` keyed by slot index and checked against the version, traced by the
    realm's extra-roots tracer. It replaces prelude.js's `wrappers` Map (same lifetime: a
    reflector lives as long as its realm) and fixes stale wrappers for reused node slots.
    Misses call prelude.js `wrap` (registered with `setMake`), which picks the class/prototype
    (custom element upgrade rules stay in platform.js `D.make`).
  - Ion calls the ops directly through `JSJitInfo` (DOM callbacks registered per runtime);
    the interpreter and baseline use `generic_getter` / `generic_method`, which brand-check
    `this` (class vs. protoID) and call the same op. `__id` is a native, non-enumerable getter
    on Node.prototype (undefined on non-reflectors) for boot JS.
  - Strings: arguments are ToString'd, linearized, rooted, then read in place when they are
    ASCII Latin-1 (no copy); results are created with `JS_NewStringCopyN` when ASCII.
  - Required runtime callbacks (SpiderMonkey calls them for DOM classes without null checks):
    `instanceClassIsError`, `extractExceptionInfo` (stubs), and the preserve-wrapper callbacks
    (an expando or a WeakMap key on a reflector; reflectors are always held, so they return
    true / false). A missing preserve-wrapper callback crashed every page in a minor GC.
- Boot: `jsdom::ensure_ctx` defines `__sarko_b` before prelude.js; prelude.js creates the
  document reflector, registers `wrap`, and calls `B.install()` after its classes are global.
- Hook points (bindings3): see "Hook points" below.
- Forced layout (`webstd::fresh`, used by getBoundingClientRect and the geometry ops) skips
  `resolve_at_frame_time` when the document has not changed since the last forced layout in
  the same script turn: key = (blitz-dom `change_gen`, sarko patch counting the changes that
  set `has_changes`; `js::turn()`, bumped on every outermost engine entry). It was 0.4 ms per
  call on the 4101-node fixture even with nothing to do.
- classList: [SameObject] (cached per element), contains/toggle read the class attribute
  without building token lists (2026-12-25: one-token calls are the hand-written JSNative
  `__sarko_b.tokens`, jsdom op 923 is free; style declarations are CSSStyleProperties objects
  with lazy accessors, perf-js.md round 7). Inline style: the parsed declarations of the last `style`
  text are cached per element (no reparse per read or one-property write); property names
  are converted to kebab-case once.

## Hook points (bindings3, 2026-12-15)
Custom element reactions and MutationObserver records come from JS (platform.js), but the
members they hook are native. The hook point keeps the unobserved path native end to end.
**Since 2026-12-27 the check is per change, not per realm** (numbers: perf-js.md round 8): the
natives stay on the prototypes and `hooks::needs(obj, kind, argument)` asks RealmDom's `Watch`
whether a reaction or record depends on this very change. `Watch` holds the observers' targets
with their record kinds (`B.watch(id, kinds, deep)`, from observe/disconnect; ids are per
document, so a mark is the union over all targets with that id), the elements whose
definition has observedAttributes (`B.reactive(id)`), and whether definitions exist; subtree
registrations are found by walking the ancestors, custom elements in a moved subtree by
`has_custom_below`. It may say yes too often (the JS chain checks exactly), never too rarely.
The two bullets below say where that replaced the realm-wide `observed` flag:
- IDL: every `[CEReactions]` member is a hook point: Node.textContent (setter),
  insertBefore, appendChild, removeChild (now native, `[Throws]`), Element.id and className
  (native setters), setAttribute, removeAttribute. The generator numbers them
  (generated `HOOK_NAMES`) and emits the check; writable attributes get native setters
  (`setter_info`, `prop_rw`, `generic_setter`).
- Native side (`bindings/hooks.rs`): RealmDom (SmCtx, tab arena) holds `watch`, `raw` and
  one JS hook function per hook point. A hook point's op first takes `raw`; unless set, if
  `needs` says so it calls the hook (`this` = reflector, the call's own arguments) and
  returns its result. A node argument of another document (FOREIGN) also goes to the hook,
  observed or not: the JS chain adopts (copies) it first. `B.raw(f, this, ...args)` is the
  hooks' way back into the native: it sets `raw` on `this`'s realm, the op takes it on entry
  (before any argument conversion can run page JS), and raw clears it afterwards in any case.
  After the operation the ops call `shadow::after_op` (slotchange), like jsdom ops do.
- JS side (platform.js "hook table"): one entry per hook point (plus Element.innerHTML, still
  boot JS): `fast` (the native; for boot JS members a wrapper that checks the flag), `chain`
  (custom element wrapper, then MutationObserver wrapper, over `base` = B.raw of the native,
  with adoption for insertBefore). `hooks.sync()` runs on customElements.define,
  MutationObserver.observe and disconnect and calls `B.observe(definitions exist, chains)`.
  Only the boot JS members (innerHTML) are still swapped on the prototype (only where it still
  holds the member the table put there; a page override stays). `hooks.register()` at the end of boot gives the natives the chains while
  unobserved too (adoption of other documents' nodes).
- References taken before a swap stay correct: media.js keeps the setAttribute native it took
  at boot; a page's captured `Node.prototype.appendChild` runs the hooks through the native's
  flag check.
- Semantics that changed with the native tree members (DOM Standard): pre-insertion validity
  steps 1-5 (HierarchyRequestError DOMException for text/comment parents, a document child,
  text into the document, inserting an ancestor; NotFoundError for a reference child of
  another parent; a reference child equal to the node means its next sibling; insertBefore
  needs 2 arguments, `undefined` is null), removeChild of a non-child throws NotFoundError,
  textContent on the document does nothing. Template elements keep sarko's old quirk
  (children go to the contents). The document's own child rules (step 6) are not checked.
- Removed: prelude.js JS appendChild/insertBefore/removeChild/textContent/id/className and the
  "put JS setters back" loop; platform.js wrapper chains on the prototypes.
- Hibernation: the flags and hook functions live in RealmDom (traced with the reflector
  table), the table and chains in the JS heap. `--jsrevive` checks it: the parent defines a
  custom element and observes a subtree on the jstest tab; the child process, after the
  cross-process revive, appends/sets attributes/id/textContent and must see the reactions and
  records, including a `<video>` setAttribute (media.js holds the fast native, so this goes
  through the native flag check).
- Measured (2026-12-15, owner's machine, release exes from the VM: master 7c5935a vs this
  branch; `bench --only dom --no-net`, 10 runs per exe interleaved, median and minimum per
  case in ms; the machine was shared with other agents' WPT/reftest runs, CPU 6-55%, single
  runs vary up to 5x, so only the cases far outside that spread mean anything):

  | case | master median | bindings3 median | master min | bindings3 min |
  |---|---|---|---|---|
  | set_attribute | 32.8 | 19.7 (1.66x) | 22.9 | 15.8 (1.45x) |
  | create_append | 24.9 | 17.6 (1.41x) | 20.4 | 16.5 (1.24x) |
  | set_attribute_observed (new) | 200.5 | 191.5 | 128 | 166 |
  | class_list | 53.6 | 54.7 | 39.1 | 37.9 |
  | style_write | 83.2 | 77.0 | 61.0 | 60.2 |
  | reflect_attr | 17.9 | 17.8 | 11.6 | 11.6 |
  | all other dom cases | | within noise (0.87-1.19x median, 0.95-1.12x min) | | |

  set_attribute and create_append (appendChild native, no CE/MO/media wrapper chain) gain;
  class_list and style_write spend their time in the JS DOMTokenList / declaration code and
  the attribute write itself, not in the wrappers. set_attribute_observed (new case: a
  MutationObserver on the tree, records taken per round, then disconnected) is the JS
  chain plus B.raw; its spread is too wide to call (median faster, minimum slower).
- WPT against expect/ (same exes): dom/ 8184/14238, 1172 new passes (pre-insertion validity,
  NotFoundError, textContent), 1 "regression" (events/shadow-relatedTarget TIMEOUT, also on
  master's exe); custom-elements/ 3507/4860, +26, 2 (reactions/Range insertNode and
  surroundContents, fail identically on master: stale baseline); shadow-dom/ 8844/9552, +15,
  3 (html-forms/test-003 TIMEOUT and ranges-and-selections/test-001, identical on master);
  html/dom/ 60591/65435, +17, 1 (render-blocking/script-inserted-stylesheet-link, flaky on
  both). Baselines not updated (lead: the new passes are real; `report.py update` on a quiet
  machine). Note: runs with SARKO_BOOT_JS_DIR time out iframe-heavy tests (boot JS from disk
  is compiled per realm, the stencil cache is skipped); judge iframe tests with built exes.
- Gates: `--jstest` 44/44, 0 JS errors (one run under load hibernated a still-loading tab and
  crashed in the panic: "tab is still loading", passes on rerun); `--jsrevive` PASS with
  SARKO_SM_AUDIT=1 (0 audit hits, hook point check 1 in parent and child); `--selftest` tabs
  identical; `--forms` 43/43; `--interaction` 0 failed.
- Found on the way: textContent/innerHTML drop the replaced children
  (remove_and_drop_all_children) while JS may still hold them (jQuery buildFragment). The
  native tree members treat such nodes as before (no-op, `Dom::dropped`) instead of throwing;
  the real fix is to detach instead of drop (ponytail note in dom.rs).
- Not done (step 3): per-element/subtree refinement (an observed realm still runs the JS
  chain for every node; the chains are cheap when the node has no custom element and no
  observer applies, but a native "this node can be affected" check would skip them).
  createElement, style and classList are not native yet: they reach the hook points through
  setAttribute / appendChild, so no JS wrapper runs while unobserved.

## Hibernation
Reflectors and RealmDom live in the tab arena (JS heap and SmCtx); slots hold a double and an
arena pointer. Classes, specs, JSJitInfo, DOM callbacks and preserve-wrapper callbacks are
statics in the exe image (no ASLR), stored in the runtime (arena) by pointer. `js::turn()` is a
process-global counter seeded from the clock (blitz-statics.md): a forced-layout key saved in
an arena cannot match a turn of another process. Checked: `--jsrevive` with
`SARKO_SM_AUDIT=1` (0 audit hits, child checks DOM natives after the cross-process revive),
`--selftest` pixel-identical tabs 0 and 2.

## Measurements M2 (2026-12-15, owner's machine, release exes cross-built on the VM)
`bench --only dom --no-net`, 3 runs per exe interleaved with the master exe (81a7e2a), median
ms per case; machine shared with other agents (single runs vary up to 2x). New cases:
reflect_attr (className + id), style_write / style_read (`el.style.transform`), rect
(getBoundingClientRect on a laid-out tree).

| case | master | bindings2 | speedup |
|---|---|---|---|
| tree_walk | 45 | 15 | 3.0x |
| tree_walk_back | 50 | 16 | 3.1x |
| parent_chain | 63 | 26 | 2.4x |
| child_nodes | 48 | 30 | 1.6x |
| node_type_name | 59 | 14 | 4.2x |
| get_attribute | 88 | 35 | 2.5x |
| has_attribute | 80 | 23 | 3.5x |
| set_attribute | 78 | 23 | 3.4x |
| text_content | 47 | 32 | 1.5x |
| create_append | 26 | 19 | 1.4x |
| query_selector | 91 | 1 | ~90x |
| class_list | 102 | 47 | 2.2x |
| reflect_attr | 46 | 13 | 3.5x |
| style_write | 111 | 59 | 1.9x |
| style_read | 26 | 11 | 2.4x |
| rect | 4126 | 6 | ~690x |

Where the time went (found while measuring): reading the reflector's slots through the
`JS_GetReservedSlot` FFI cost more than everything else per getter (tree walks went from
1.4x to 3x when slots are read inline); getAttribute lowercased into a String and atomized
the name per call (string_cache dynamic set); querySelector collected every match before
taking the first; forced layout resolved the whole tree per query.

Gates (same exes): `--jstest` 44/44 PASS, 0 JS errors; `--jsrevive` PASS with
`SARKO_SM_AUDIT=1`; `--selftest` tabs 0 and 2 identical (tab 1 HN differs by design);
`--forms` 49/49, `--dnd` 40/40, `--media` 21/21, `--iframes` 12/12 (master identical);
`--wpt dom/` 229/248 (master 229/248); full `--wpt` 7997/8360 (master 7997/8360, per-test
results identical apart from blob URL ports). dom/nodes and html/dom are not in this
branch's manifest (wpt-infra imports them).


## How to reproduce
```
node tools/webidl-gen/gen.mjs                    # after editing webidl/*.webidl (--check: stale?)
bench.exe --only dom --no-net                    # interleave with a master exe, take medians
browser.exe --selftest --jstest
SARKO_SM_AUDIT=1 browser.exe --selftest --jsrevive
browser.exe --selftest --wpt dom/
```

## Remaining / next
- 2026-12-15 (2f94792): HTML + ARIA reflection from a generated table (import-reflect.mjs ->
  webidl/html-reflect.json -> generated/reflect-data.js, runtime bindings/reflect.js; rerun the
  importer after a WPT import). WPT html/ +17916 subtests, 417 regressions NOT yet triaged and
  baselines NOT updated: img sizes parsing (358, `currentSrc` undefined on img refs), selection
  (12), document.images (11, named access + an extra img), script text (4, the reflected/child
  text getter), lazy-loading img/video (about 15), link URL setters (2). dom/ +143, 8 left:
  getElementsByTagName on an HTMLCollection allows indexed writes (arrays), case.html (1),
  insertion-removing-steps-iframe, 3 flaky event-listener-not-fully-active. Tokenlist
  reflections (relList, sandbox, htmlFor on output, sizes) are not generated yet.
- 2026-12-15 after merging master 6423b36 (editing, encoding, gpu-apis):
  - DOMImplementation documents: webstd/selection.js (editing) dresses the inert root as the
    Document and makes real DocumentTypes; it finds the root through documentElement, so
    platform.js inertDocument keeps its html element (my earlier "createDocument starts empty"
    broke it after the merge and was reverted, with the tree delegation it made redundant).
  - Cross-frame nodes (selection/deleteFromDocument appends a main-document node into an
    iframe document): prelude.js `idOf` never passes another realm's node id to an op (ids are
    per document and named unrelated nodes there), and appendChild/insertBefore adopt such a
    node by copying it in (copyIn: elements with namespace, prefix and attributes, text,
    comments, doctypes, fragments) and removing it there. ponytail: a copy (identity,
    listeners and expandos stay behind); upgrade path: a native adopt across both frames'
    blitz documents in frames/mod.rs. deleteFromDocument 60/60.
  - Event handler IDL attributes (prelude.js defineHandlers, wired by webstd/dom.js for the
    GlobalEventHandlers/WindowEventHandlers names on elements, document and window): the first
    non-null set adds one listener that runs the current handler, null removes it, so the
    handler runs in registration order and keeps its place. Objects with plain on<type>
    properties (XHR, MSE, ...) still run them after the listeners (invoke fallback). Content
    attributes (onclick="...") still run from the fallback after the listeners.
  - Live HTMLCollections (getElementsByTagName/NS/ClassName, document.images/forms/scripts/
    links/anchors/embeds/plugins, the latter [SameObject]): platform.js `collection(query)`
    recomputes on read when blitz-dom's `tree_gen` moved (op 920; vendor patch: a counter
    bumped by every DocumentMutator that touched anything, detached subtrees included, since
    change_gen counts only rendered changes). Own index accessors and non-enumerable named
    properties are synced on recompute; prototype getters cover indices below the largest
    length seen. No native proxy: a mozjs BaseProxyHandler is allocated with `new` outside the
    arena (invariant 2); a native exotic object needs a handler at a fixed address first.
    `children` is still a native snapshot Array. Known trade-off against the frozen snapshots
    (2 dom/collections subtests): a strict `delete c[0]` succeeds instead of throwing, and an
    index past the end can be defined as an expando; both need the exotic object.
- 2026-12-15 triage after merging master (55791d6): the "417 html regressions" were mostly a
  comparison against a stale pre-merge baseline (img sizes, document.images, script text,
  textfield selection are ERROR/0-pass in the current baseline). Fixed: cross-realm brand
  check (sm.rs `unwrap_this` unwraps cross-compartment wrappers, `in_realm_of` runs the native
  in the reflector's realm, `node_arg` accepts any sarko reflector and maps a foreign-document
  node to "not in this tree"); HTMLCollection results are frozen (no indexed writes) with named
  properties (id, then name for HTML elements); document.images/forms/... list HTML elements
  only; native `Element.prefix`; getElementsByTagName uses ASCII lowercase and skips prefixed
  elements on the type-selector fast path; replaceChildren queues one MutationRecord again.
  Lazy-loading img/video/iframe "regressions" fail identically on master (lead-vm exe) and on
  the pre-bindings2 exe (environment/timing: trickle pipes, 2 s step timeouts); left to the
  media/loading owner. Node-parentNode "Removed iframe" is flaky (iframe load timing).
  Still open: liveness of document.images & co (snapshots, not live collections).
  a/area URL setters now go through URL (area hostname/port passed only as expandos before).
  Result: dom/ 6961/11755 (0 regressions, +554); html/ 0 regressions in every chunk except
  ones that fail identically on master (lazy loading, autofocus under load, document.open
  timeouts). Baselines updated from per-directory runs (html/infrastructure not rerun: its
  utf-16 query-encoding tests exceed the 10 minute run limit and crash workers on master too).
- 2026-12-15 after the merge (c6106e5): parentElement no longer returns a fragment's backing
  element; createProcessingInstruction, webkitMatchesSelector (HTML/SVG elements),
  getElementsByTagNameNS, CharacterData substring/replace/insert/deleteData and a real
  StaticRange landed in platform.js. WPT dom/ 6406/11526 (+1297 subtests over the baseline);
  expect/dom.txt updated. Known fails newly reached: Range mutation methods are stubs
  (MutationObserver-characterData times out on Range.deleteContents/extractContents),
  document.doctype is null, no CDATASection. Flaky against the baseline:
  event-listener-not-fully-active-navigated (passed on the second run), scrollend after
  instant scroll (also fails on the pre-bindings2 exe).
- Not started yet (next, in this order): attribute reflection from generated IDL (HTML
  reflected attributes + ARIA, conformance.md cluster #2, about 15k html/dom subtests); the
  native custom element / MutationObserver reaction hook point, then native setters,
  createElement/appendChild, style and classList for 3x on every hot case.
- Below 3x: childNodes (1.6x; a new Array per call, `[SameObject]` live NodeList next),
  textContent (1.5x; the Rust String copy, then UTF-8 -> JS), create+append (1.4x;
  createElement and appendChild are still JS: custom element `created()`, the
  appendChild/insertBefore hook chain and op 16), style writes (1.9x; CSSStyleDeclaration is a
  JS Proxy over the style attribute; next: native named accessors on
  CSSStyleDeclaration.prototype and a native setProperty over the attribute, keeping the
  MutationObserver path), classList (2.2x; a native DOMTokenList needs the same hook path),
  getAttribute (2.5x; the result is copied into a Rust String before the JS string).
- Native setters for `[CEReactions]` members need a native hook point: today custom element
  reactions and MutationObserver records are produced by JS wrappers above the native
  methods/JS setters. Plan: a per-realm "observed" flag set by platform.js (registry or MO
  registrations non-empty); natives take the fast path when it is clear and call the JS
  wrapper path otherwise.
- Not yet bound: Document (createElement/createTextNode/getElementById), insertBefore /
  appendChild / removeChild, CharacterData data, innerHTML, isConnected, DOMRect +
  getBoundingClientRect (op 35 + JS DOMRect today, now cheap), URL, TextEncoder/Decoder.
  Each move deletes its prelude/platform code and jsdom op (ops 5, 6, 7, 11, 13, 21, 48 are
  still used internally by boot JS: event paths, contains loops, platform.js navigation).
- Generator: optional arguments/defaults, nullable DOMString arguments, unions,
  dictionaries, `[Reflect]`, `[LegacyNullToEmptyString]`, constants, native setters.
- `scripts/check.sh` should run `node tools/webidl-gen/gen.mjs --check` (lead: shared file).
- `new Node()` now throws Illegal constructor; `new Text(data)`, `new Comment(data)` and
  `new DocumentFragment()` return real nodes (they built broken objects before).
- document.textContent is null (spec); it used to return the document's text.

## M1 pilot (history)

The pilot (M1) kept JS reflectors (`__id` + the `wrappers` Map) with one engine-neutral native per member behind `SARKO_BINDINGS=gen`, and generated JS glue for conversions.

### Design decision: native functions under JS reflectors (pilot) vs native reflectors (M2)
The pilot keeps today's reflectors (plain JS objects of the platform.js classes with `__id`),
because custom elements subclass `HTMLElement` in JS (`D.make`, `upgrade`), MutationObserver,
custom-element reactions and media wrap prototype methods in JS, and all boot JS reads
`__id`. Native per-member functions under those reflectors remove the op number, the
`Arg` vector and the giant op match, and put WebIDL conversions in JIT-inlined JS. They do
not give the JIT a DOM fast path.

Next step for SpiderMonkey speed (M2): native reflector classes (`JSClass` with a reserved slot
for the node id, `JSJitInfo` getters/methods so Ion calls them without the generic native
path, Gecko/Servo style), with the HTMLElement constructor creating the reflector from
`new.target.prototype` for custom elements. That needs `__id` readers in boot JS moved to a
native `idOf`, and the wrapper Map replaced by a per-node reflector slot traced from the
document (master-plan 2.3 point 5). The generator's trait + table stay; only the per-engine
emitters change.

### Measurements (2026-12-14, owner's machine, release exes cross-built on the Linux VM)
`bench --only dom --no-net` (tests/bench/js/dom.html): each case runs 3 times in the page
(median), then 15 bench runs interleaved base/ops/gen, median per case; ms, lower is better.
The machine was loaded (other agents); single runs vary up to 2x, so only the 15-run
medians mean anything. SpiderMonkey. `base` = master exe (bb54ceb); `ops` = this branch,
SARKO_BINDINGS unset (old JS + op path, but the shared no-alloc tree code); `gen` = this
branch, SARKO_BINDINGS=gen.

| case | base | ops | gen | base/gen |
|---|---|---|---|---|
| tree_walk (firstChild/nextSibling, 205k steps) | 91 | 55 | 46 | 1.98x |
| tree_walk_back (lastChild/previousSibling) | 85 | 58 | 44 | 1.93x |
| parent_chain (parentNode, 360k) | 93 | 70 | 61 | 1.52x |
| child_nodes (length + index, 400 x 100 sections) | 57 | 55 | 59 | 0.97x |
| node_type_name (nodeType + nodeName, 120k) | 82 | 66 | 29 | 2.83x |
| get_attribute (300k) | 81 | 79 | 74 | 1.09x |
| has_attribute (300k) | 89 | 89 | 62 | 1.44x |
| set_attribute (80k) | 93 | 106 | 93 | 1.00x |
| text_content (not bound) | 48 | 44 | 43 | 1.12x |
| create_append (not bound) | 33 | 30 | 31 | 1.06x |
| query_selector (not bound) | 88 | 92 | 79 | 1.11x |
| class_list (JS over get/setAttribute) | 114 | 105 | 98 | 1.16x |

Reading:
- Tree walking gains come mostly from the shared implementation (ops already 1.4-1.6x
  faster than base: no copy of the parent's child list per sibling step); the bindings add
  10-25% on top.
- nodeName/hasAttribute gain most from the bindings because the old path made two native
  calls (tagName = op tag + op ns) or went through getAttribute in JS.
- get/setAttribute and childNodes barely move: the per-call op dispatch (op number, `Arg`
  vector, the match) was not the dominant cost. What remains per call is the generic
  JS->native call (no JIT fast path), JSString -> Rust String copies (name and value, each an
  arena allocation), ASCII-lowercasing + atomizing the name, the result String and the new
  JSString, and for setAttribute the three JS wrappers (custom elements, MutationObserver,
  media) above the native. These are the targets for M2 (below).
- Non-bound cases (text_content, create_append, query_selector) within noise.

Gates (same exe, SARKO_BINDINGS unset and =gen, SpiderMonkey): `--jstest` 44/44 PASS both;
`--jsrevive` PASS both (child now also checks parentNode/firstChild/nodeName/nodeType/
getAttribute after the cross-process revive); `--selftest` tab 0 and tab 2 pixel-identical
(tab 1 HN differs by design); `--wpt dom/` 174/193 both (dom/nodes is not vendored).

## Events as native bindings (planned 2026-12-24, not started)

Owner rule (web-standards.md "Spec discipline"): native implementations, JS only as thin
bindings. Event interfaces are still JS (`Event`/dispatch in src/prelude.js, subclasses in
webstd/events.js; 2026-12-24 added readonly prototype accessors there as a stopgap).

The generator cannot express them yet: every op takes `this` as a DOM node id. Needed, in order:
1. A non-node reflector class for events (reserved slot: arena pointer to the event record),
   traced and finalized with the realm; hibernation check: record in the tab arena, class static.
2. gen.mjs: `constructor(DOMString type, optional XInit init)`, `dictionary` with inheritance and
   defaults, `any`, `double`, `long`. JS subclassing (`class X extends CustomEvent`) must work
   (constructor honours new.target's prototype).
3. `Event` record natively, with dispatch writing target/currentTarget/eventPhase/relatedTarget
   into it (today prelude.js assigns JS properties).
4. Subclasses (UIEvent .. TouchEvent) from IDL; delete the `kinds` table in events.js.
Verify: uievents + dom/events WPT before/after, jstest, --jsrevive with a live event held across
hibernation, `bench --only dom`, per-tab arena size.
