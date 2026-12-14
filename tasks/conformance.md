# Conformance push (test262 + WPT), started 2026-12-14

Goal: Firefox-level web compatibility, spec by spec (Ladybird LibWeb as the behaviour
reference, Firefox/Chrome to break ties), so sites and attestation scripts (BotGuard) see a
standards-correct environment. Policy: tasks/web-standards.md "Spec discipline".

## Strategy: keep the HDD quiet
- One build queue (the lead, `target-agents/lead`). Agents never run release builds.
- Most Web API code is boot JS embedded with `boot_js!` (spikes/blitz-arena/src/lib.rs).
  `SARKO_BOOT_JS_DIR=<checkout>/spikes/blitz-arena/src` makes a built binary read those files
  from a source folder instead, so JS-only work iterates with zero builds:
  `SARKO_BOOT_JS_DIR=E:/Software/sarko-wt/<stream>/spikes/blitz-arena/src
   target-agents/lead/release/deps/browser.exe --selftest --wpt fetch/api`
  A file missing from the folder falls back to the embedded copy.
- Agents work in git worktrees (source only, no target dir), one spec area each, two or three
  at a time. Rust changes they need are written up in their task file; the lead applies them,
  builds once, and runs the gates. The lead merges agent branches.

## Areas and owners
| area | files | WPT dirs |
|------|-------|----------|
| Fetch, Headers, Request, Response, Body, XHR | platform.js (fetch part; to move into webstd/fetch.js) | fetch/api, xhr |
| Streams | new webstd/streams.js | streams |
| DOM core, events | webstd/dom.js, webstd/events.js, prelude.js | dom |
| URL, encoding | webstd/dom.js (URL), webstd/encoding.js | url, encoding |
| HTML APIs | platform.js, forms.js, web.js | html (curated) |

## WPT
- Runner: `browser --selftest --wpt [filter]`, manifest tests/wpt/MANIFEST.txt, files fetched
  by tests/wpt/fetch.sh (static server only: tests that need wptserve handlers are skipped).
- Fetch and streams tests were added to the manifest on 2026-12-14 (not yet run).

## test262
SpiderMonkey is Firefox's engine and passes test262 at Firefox's level; the value of running it
here is catching our embedding (realm setup, host hooks, conform.js changes to builtins, ICU
data). Plan: a `--test262 <dir>` runner over a curated subset (built-ins touched by conform.js,
Intl, Atomics/SharedArrayBuffer, host-defined behaviour), both engines.

## Baselines (2026-12-14, SpiderMonkey, commit c6a27b4)
- WPT fetch/ (48 files): 361/847. Weakest: Headers (guards, ordering, set-cookie,
  normalization), Response (error/redirect/clone/stream-disturbed), data: URL processing
  (24/73), base64 (34/81).
- WPT streams/ (25 files): 17/629: no ReadableStream / WritableStream / TransformStream.
  Owner: streams agent (webstd/streams.js, worktree E:/Software/sarko-wt/streams).
- Branch `streams` (2026-12-14, both engines): streams/ 688/688, fetch/ 605/859 (fetch bodies
  are ReadableStreams). Needs the Rust lines in tasks/streams.md.
