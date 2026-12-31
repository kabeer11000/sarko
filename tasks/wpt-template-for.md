# Plan: template-for (declarative partial updates)

Status 2026-12-31: steps 1 and 2 are written, not yet compiled or run. Code: `html_pi`
(blitz-html `html_sink.rs`), `shadow/template_for.rs`, check page
`tests/wpt/sarko-selftest/template-for.html`. PI targets follow the spec's tokenizer (ASCII
letter or `_`, then ASCII alphanumerics, `-`, `_`), not XML Name as step 1 says below, so lit's
`<?lit$123$>` stays a comment (lit-html.ts expects a comment there). Open: no patched page in
`--jstest` yet; `bench --quick` for innerHTML. Subtest counts come from
`C:/sarko-build/wpt-agent/out/base/htmlsem.json`, `domnodes.json`, `htmlinfra.json`; the "wins"
are estimates from reading the tests.

## The feature

Tests: `spikes/blitz-arena/tests/wpt/html/semantics/scripting-1/the-template-element/template-for/`
(plus 4 under `html/dom/partial-updates/tentative/`).

- The HTML parser makes `<?target data?>` a ProcessingInstruction (today: a comment).
- Markers: `<?marker name="x">` (insert here), `<?start name="x">` ... `<?end>` (replace range).
- `<template for="x">` found by the parser is not inserted. Its content goes to the first earlier
  marker with that name inside the template's parent. If the parent is the document's body during
  document parsing, the scope is the `<html>` element (so body can patch head).
- No match, empty `for`, or a template made by DOM APIs: an ordinary template.
- Without `<?end>`, the range runs to the end of the parent. Start/end nest by count; a name on
  `<?end>` is ignored. A malformed or duplicate pseudo-attribute means no name.
- `shadowrootmode` wins over `for` only when a shadow root is actually attached.
- Also tested: `stream*HTMLUnsafe()` writable streams, Sanitizer options, SVG/MathML parser
  context, patching while scripts run between chunks.

## Why it fails now

647 subtests in the template-for folder, 29 pass, 618 fail (414 are in
`template-for-multiple-cases.html`: 23 cases x 6 ways of parsing x 3 chunkings).

1. html5ever 0.40.1 sends `<?` to its bogus comment state (`tokenizer/mod.rs:940`), so there are
   no markers at all.
2. Nothing implements `<template for>`.
3. No `stream*HTMLUnsafe` (`webstd/shadow.js:123` says so).
4. `document.write` is not incremental (`src/prelude.js:799`: each write is parsed alone, or all
   are buffered after `open()`), and script-made documents have no `write`/`open`.
5. Documents are parsed completely before any script runs (`jsdom.rs` `collect_scripts`).
6. HTML serialization writes `<?t data>`; tests expect `<?t data?>` (`shadow/html.rs:309`,
   `vendor/blitz-dom/src/node/serialize.rs:388`).

## Steps, smallest first

### Step 1: processing instructions from the HTML parser (about 230 outside the folder)

- `vendor/blitz-html/src/html_sink.rs` `create_comment`: when not XML and the text is `?` + an
  XML Name (not `xml` or `xml-stylesheet`, any case) followed by white space, `?` or the end,
  call `create_pi_node`. Strip leading white space of the data and one trailing `?`.
- Serialize HTML PIs as `<?target data?>` in the two places above.
- Wins: `dom/nodes/processing-instruction-attributes.html` about 190,
  `...-clone-and-range.html` up to 34, parsing and serialization files about 6, and about 7
  in the template-for folder.
- No html5ever patch. The bogus comment also ends at the first `>`, so the text matches.
- Known gaps (mark with `// ponytail:`): a real comment `<!--?name ...-->` becomes a PI; so does
  `</?name>`; a PI cut off by EOF is kept (spec drops it; 1 subtest).
- lit-html writes `<?lit$123$>`. `$` is not a name character, so it should stay a comment, which
  lit needs. Confirm against lit's source and on a lit site (YouTube) before landing.
- Check: a blitz-html unit test over the case table in
  `html/syntax/parsing/processing-instruction-parsing.html`, including the lit string.

Alternative: patch html5ever with the real tokenizer states (vendor the whole crate; effort
medium, keeps a fork up to date; fixes only the three gaps). Recommendation: the sink version.

### Step 2: patching as a pass after parsing (about 370 in the folder)

New file, e.g. `spikes/blitz-arena/src/shadow/template_for.rs`, modelled on the declarative
shadow pass (`shadow/html.rs:90`). One walk in tree order:

- record each marker/start PI by name (parse the `name` pseudo-attribute);
- at a `template[for]`, take the first recorded marker still inside the scope, remove the old
  range, move the template contents there, drop the template and markers, and walk the moved
  nodes (they can hold markers and templates);
- recurse into shadow roots and template contents as separate scopes.

One walk keeps it linear (the complexity test has 8000 patches over 50000 nodes).

Call sites, always after the declarative shadow pass so `shadowrootmode` wins with no extra code:

| site | covers | body to html redirect |
|---|---|---|
| `jsdom.rs:458` `declarative_shadow` (page and frame load) | document parse | yes |
| `jsdom.rs` op 10 (about line 1571) | innerHTML, outerHTML, setHTMLUnsafe, insertAdjacentHTML, *HTMLUnsafe, createContextualFragment, template.innerHTML | no |
| `shadow/html.rs` op 911 (about line 433) | DOMParser, parseHTMLUnsafe | yes |

Gate for speed: op 10 runs the pass only if the string contains `<?` and `<template`; load only
if the document has a `template[for]`. Measure innerHTML in `bench --quick`.

Wins: multiple-cases 299 (innerHTML, template, parse, contextualFragment 276; iframe in one
chunk 23); html-setters 10; body-scope 8; unclosed-content 8; malformed-marker 7;
shadowrootmode-not-attached 7; foster-parenting 4; insert-adjacent 4; about 30 single-subtest
files (append, prepend, replace, title, style, eof, empty, shadow, scripts, case) and 2 copies
under partial-updates.

Not certain: the case "Unclosed element in template content with only start" expects
`<span>New content</span>` although the patch holds only "New" (up to 18 subtests). Check the
upstream spec and test before counting it.

Why not inside the parser (sink redirects the template contents to the marker): it is the exact
behaviour, but the observable difference only shows with scripts running mid-parse (step 5) and
SVG/MathML targets. It needs hooks in `append`, `pop` and `finish` plus per-parse state. Choose
it only if step 5 is ever wanted.

Invariants: no new globals, no new node data; the pass runs inside the arena. Cross-process
revive is unaffected, but add one patched page to the `--jstest` page so it is exercised.

### Step 3: stream*HTMLUnsafe, buffered (about 90)

- `webstd/shadow.js`: six methods returning a `WritableStream` that collects chunks and applies
  on `close()`. Insert without patching, then run the step 2 pass scoped to the target, so that
  markers already there are patched.
- Wins: multiple-cases stream 69, stream-head-scope 13, adopt-node 3, unclosed-content 2,
  foster-parenting 2, and about 5 others. It will also pass some `stream*HTML` tests outside
  this folder (not measured).
- Decision for the owner: content appears only at `close()`, which misleads a site that streams
  for progressive display. tasks/wpt.md has so far refused stubs of this kind. Recommendation:
  skip until step 4 exists, unless the number is needed now.

### Step 4: resumable parser (about 50 more; native parser work)

- Keep an html5ever parser per open document or stream in `Root`, fed by `document.write` and
  stream writes. Needs a new API in `vendor/blitz-html`, ops for feed/close, `document.open`
  and `write` rewritten in `src/prelude.js`, and the patch logic moved into the sink (chunks
  split templates, so the pass cannot run on a finished tree).
- Wins: multiple-cases iframe 2 and 4 chunks 46, chunked doc.write in `template-for-replace` 2
  (needs `write` on script-made documents), chunked PI parsing 1 to 2, and real progressive
  streaming for step 3.
- Real-site value: document.write correctness. Hibernation risk: parser state now lives across
  turns, so it must be allocated in the arena and needs a cross-process revive check.

### Not recommended (about 100 left)

| group | subtests | needs |
|---|---|---|
| pagehide, navigateerror, cross-document insertion | about 39 | step 4 plus reentrancy rules |
| SVG/MathML targets | about 19 | html5ever tree builder patch |
| Sanitizer options | about 14 | Sanitizer API |
| scripts between patches (gradual-append, move-*, mutation records) | about 13 | parser that pauses at `</script>` |
| scoped registry, customized built-ins, other | the rest | separate features |

## Totals

| after step | template-for folder (of 618 failing) | elsewhere |
|---|---|---|
| 1 | about 7 | about 230 |
| 2 | about 380 | about 230 |
| 3 | about 470 | more, not measured |
| 4 | about 520 | more, not measured |

Recommendation: do steps 1 and 2 (about 610 subtests in all, one new file and small edits, no new
dependency), then measure and decide on 3 and 4. This is a tentative spec that sites do not use
yet; step 1 is the only part touching real pages.

## Before starting

- `jsdom.rs`, `platform.js` and `webstd` files have uncommitted edits from other sessions;
  coordinate on file ownership.
- Run before and after at 1 job: the template-for folder, `dom/nodes`, `html/syntax`,
  `domparsing` (the `?>` change can move serialization expectations), `shadow-dom`.
- Gates: `--selftest`, `--jstest`, `--jsrevive`, `bench --quick`.
