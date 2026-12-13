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
  iterators, `console.error(err)` prints stacks, `queueMicrotask` immune to Promise polyfills.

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
- Constructable stylesheets / `adoptedStyleSheets` are not offered (the `CSSStyleSheet`
  constructor throws), so Lit and GitHub fall back to `<style>` elements that get scoped.
- Declarative shadow DOM (`<template shadowrootmode>`) is attached at parse time (lit.dev
  is server-rendered this way).
- YouTube runs Shady DOM (`ShadyDOM={force:true,noPatch:true}`), i.e. its components render
  into light DOM with ShadyCSS class scoping, so YouTube does not depend on the above.

## Per-site results

Probe: `browser --selftest --probe <url>` (25 s, 1100x800). "words" = text outside
script/style/noscript/template (the old metric was always 0: it read the Document node).
Baseline = binary from 15:10 before this work (words not measurable with it).

RESULTS_TABLE

## Remaining gaps
GAPS
