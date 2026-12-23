# Workspace stream (Google Workspace / everyday apps, 2026-12-23)

Branch `workspace`, worktree C:/sarko-wt/workspace. Stopped by owner order after step 1 (WIP,
not gated). No sign-in attempts were made; no session data exists.

## 1. Table DOM APIs and insertAdjacent* (merged 2026-12-24, gated)

Findings: `insertAdjacentElement` and `insertAdjacentText` did not exist at all; prelude.js had a
loose `insertAdjacentHTML` (case-sensitive positions, no errors, always parsed in a div context,
so `<tr>` markup next to a row was dropped). HTMLTableElement / HTMLTableSectionElement /
HTMLTableRowElement had none of their members (insertRow, rows, tBodies, createTHead, cells,
rowIndex, cellIndex, ...); there was no HTMLTableSectionElement interface. platform.js reflected
td colSpan/rowSpan as plain longs (no clamping), which shadowed the correct generated reflection.

Change:
- New boot script `spikes/blitz-arena/src/html/tree.js` (after html/popover.js): all table members
  per HTML 4.9 (live [SameObject] collections through platform.js `collection`, op 920 tree counter),
  insert-adjacent per DOM, insertAdjacentHTML per HTML (position checks, NoModificationAllowedError,
  context element of the right name/namespace, body for html/non-elements, one fragment insert).
  Built on native insertBefore/removeChild/element-sibling members, so MutationObserver and custom
  element hooks still fire.
- platform.js exports `collection` on `__sarko_webstd`; td colSpan/rowSpan refl removed (reflect.js
  clamped version wins). prelude.js insertAdjacentHTML removed.
- jstest: new check "table DOM (rows, sections, cells) and insertAdjacentElement/Text/HTML" (tests/js.html).
  Not run yet.

WPT (release, base = master d7639cd7):
- html/semantics/tabular-data: 13/162 -> 154/161.
- dom/nodes: 6421 -> 6447, 0 regressions. insertAdjacentElement 0/6 -> 5/6, insertAdjacentText 0/6 -> 6/6,
  insert-adjacent 1/14 -> 12/14.
- Regression GONE on master 2026-12-24 (span-limits shim: both rowspan subtests ok, ~4.7 s each;
  colspan 1001 fails as on base). Gates: selftest 3/3, jstest 106/0, forms 44/0, interaction 0
  failed, jsrevive PASS. Earlier note: processing-model-1/span-limits.html "rowspan of 65535 must be treated as 65534"
  now times out (base passes in 10 s). Bisected to tree.js (empty override via SARKO_BOOT_JS_DIR
  passes, 5/6). Reproduced outside the harness with a shim page (test 4 never finishes in 60 s,
  1 JS error not yet read). A two-table repro without the float:left table and the first two colspan
  tables runs at base speed, so the trigger needs the full page. Next: read the JS error
  (`browser --selftest --probe file:///.../sl.html`, shim = the WPT file with test()/assert_equals
  stubs), then PROBE_PROF the hang. Suspect: something per row/cell in the tbody/tr wrapper class
  change (HTMLTableSectionElement prototype) or a layout path hit by it.
- Remaining fails: tableRows caption with a different owner document; document HierarchyRequestError
  for insertAdjacentElement beforebegin on documentElement (native insertBefore does not validate
  document children); insert-adjacent "invalid caller object" (element whose parent is the document).

Gates not run (--selftest, --jstest, --jsrevive, --interaction, --forms, --chrome).

## Not started
2 missing-API sweep, 3 performance profiling vs Edge, 4 Google sign-in (0 of 3 attempts used),
5 Instagram typing through the bin/browser.rs key path.
