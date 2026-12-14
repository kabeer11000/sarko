# Bindings: WebIDL-generated native DOM bindings (M1 pilot)

Stream `bindings`, branch `bindings`. Plan: master-plan.md 2.3 (migration step 1) and the M1
bindings row. Status: pilot behind `SARKO_BINDINGS=gen` (default off).

## What exists
- `spikes/blitz-arena/webidl/dom.webidl`: the members bound natively, lines copied from the DOM
  Standard IDL (Node: nodeType, nodeName, parentNode, childNodes, first/lastChild,
  previous/nextSibling; Element: getAttribute, setAttribute, removeAttribute, hasAttribute).
- `tools/webidl-gen/gen.mjs` (node, no dependencies): hand parser for the WebIDL subset in use
  (interfaces, readonly attributes, operations with required arguments, extended attributes
  ignored; anything else is an error). Writes, per .webidl file:
  - `spikes/blitz-arena/src/bindings/generated/<file>.rs`: an `<Iface>Impl` trait per interface
    (the spec contract, typed: `&str` arguments, `Option<Id>` for `Node?`, `Vec<Id>` for
    NodeList...), one engine-neutral native per member (`js::BindFn`: (host, args) -> Ret)
    and the table `TABLE` registered with `js::set_bindings`;
  - `.../generated/<file>.js`: per member the JS glue (brand check `this.__id`, WebIDL conversion,
    arity TypeError, native call, node ids mapped to wrappers by prelude.js `wrap`) and the
    installer `__sarko_bind(phase)` (WebIDL property attributes: enumerable + configurable).
  - Run by hand, output committed (no build script, no node on the build path):
    `node tools/webidl-gen/gen.mjs`; `--check` fails if the committed output is stale.
- `spikes/blitz-arena/src/bindings/mod.rs`: `register()` (table, once per process, also on
  revive via jsdom::install_host) and `install(ctx, phase)` (phase 1 after prelude.js, before
  platform.js/media.js wrap setAttribute etc.; phase 2 after platform.js, which redefines the
  sibling accessors).
- `spikes/blitz-arena/src/bindings/dom.rs`: the single implementation of the traits over
  blitz-dom + jsdom::Shadow (logical tree). jsdom.rs ops 5, 6, 7, 11, 13, 21, 48 now call it
  too, so `SARKO_BINDINGS` unset and `=gen` run the same DOM code; only the call path differs.
  Sibling/child navigation no longer copies the parent's child list per call.
- Engine (`js::JsBackend::define_bindings`): a global `__sarko_b` with one native function
  per table entry holding only its index (SpiderMonkey `NewFunctionWithReserved`, reserved
  slot 0) -> `js::bind_call(host, index, args)`. `__n` and the bindings share the
  argument/result conversion (js_sm `call_host`), which no longer allocates the argument
  vector. **SpiderMonkey only** (owner decision 2026-12-14: QuickJS is being dropped): the
  trait's default `define_bindings` returns false, so `SARKO_JS=quickjs` keeps the op path.

## Hibernation
Nothing new crosses the arena boundary: the binding functions are JS objects in the tab's
heap holding an int (index) and a native address in the exe image (no ASLR); wrappers stay in
prelude.js's `wrappers` Map (JS heap). The table is process-global, static, in the exe image
and registered before any context or revive in every process. A snapshot made with `gen` revives in a
process without `SARKO_BINDINGS` (the env only decides installation in new contexts).

## Design decision: native functions under JS reflectors (pilot) vs native reflectors (M2)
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

## Measurements (2026-12-14, owner's machine, release exes cross-built on the Linux VM)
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

## How to reproduce
```
node tools/webidl-gen/gen.mjs                    # after editing webidl/*.webidl
bench.exe --only dom --no-net                    # SARKO_BINDINGS unset vs =gen; SARKO_JS=quickjs
browser.exe --selftest --jstest                  # with SARKO_BINDINGS=gen (and unset)
                                                  # jsrevive's child checks DOM natives after revive
browser.exe --selftest --jsrevive
browser.exe --selftest --wpt dom/
```

## Remaining / next
- Roll out per master-plan 2.3 step 2: more Node/Element members (textContent, children,
  insertBefore/appendChild/removeChild need the custom-element and MutationObserver hooks
  moved into the native path or kept as JS wrappers above the native), Document, CharacterData.
  Each member that moves deletes its prelude/platform code and its jsdom op.
- M2 speed: native reflectors + `JSJitInfo` (above); strings: read Latin-1/two-byte chars
  in place (no String per argument), cache lowercase LocalName atoms for HTML names, return
  attribute values as JS strings without the Rust copy; move the custom-element /
  MutationObserver hooks for attributes into the native path (one call instead of three
  JS wrappers).
- `scripts/check.sh` should run `node tools/webidl-gen/gen.mjs --check` (lead: shared file).
- Generator: writable attributes, optional arguments/defaults, nullable DOMString arguments,
  unions, dictionaries, `[Reflect]`, `[LegacyNullToEmptyString]`, constants.
- childNodes returns a new Array per call (as before), not a live `[SameObject]` NodeList.
- setAttribute does not validate the name (InvalidCharacterError), as before.
- WPT dom/nodes is not vendored in tests/wpt (wpt-infra stream); the dom/ subset is abort +
  events only.
