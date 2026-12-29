# Blood Browser: what is worth porting

Source read: Blood Browser at 39f1214 (MIT, copyright Context.dev; keep the notice on anything
copied). Read only; nothing was built or run, so every speed or pass-rate number of theirs is
unverified. It is written in the Blood language, so anything taken is a rewrite of the design.
Their sarko-relevant paths below are relative to their repo root; ours to `spikes/blitz-arena/`.

For scale: their published WPT is 71.0% testharness and 66.6% reftests; our last full run noted
in tasks/handoff.md is 92.8% and 77.5% (different selections, so only a rough comparison). Their
web engine, layout, JS and process model are not the source of value. Automation, extraction and
test method are.

## Candidates, ranked by value over effort

### 1. CDP: run init scripts and bindings, and stop answering success for them
- Theirs: `pkg/app/cdp_commands.blood:187` (addScriptToEvaluateOnNewDocument),
  `cdp_runtime.blood:393` (addBinding); unknown methods answer -32601 (`cdp_json.blood:49`).
- Ours: `src/devtools/domains.rs:346` returns `{"identifier":"1"}` and drops the script;
  `Runtime.addBinding` falls into `_ => json!({})` at the end of `handle`. Known in
  tasks/devtools.md "Remaining".
- Gain: Playwright `addInitScript`/`exposeFunction` and Puppeteer
  `evaluateOnNewDocument`/`exposeFunction` start working. Today they fail silently.
- Effort: small (store per tab, run before page scripts, one event back). Store the script
  outside the tab arena, or inside it through the normal enter path, so revive stays correct.
- Risk: low. Keep `{}` for harmless `*.enable` probes; return an error only for methods with an
  effect we do not perform (the DevTools front end relies on the leniency).

### 2. Headless: do not rasterise frames nobody reads
- Theirs: idea "do less" (`docs/ARCHITECTURE.md`): paint only for output that shows it.
- Ours: `src/devtools/cdp.rs:226-229` `run_headless` calls `App::render_content` on every dirty
  frame with a CPU renderer into a buffer that is thrown away; `Page.captureScreenshot` paints on
  its own. (This gap is from reading our code; their design only suggested looking.)
- Gain: CPU per page in headless scraping and automation, most on animated pages. Not measured.
- Effort: small. Resolve style and layout, run the frame steps, skip the paint.
- Risk: `render_content`/`render_tab` also feeds the first-paint gate, `anim_frames` and image
  decode budget; those must keep advancing. Measure first: `--headless` on an animated page,
  CPU ms/s with and without the paint.

### 3. Test method: upstream Playwright and Puppeteer suites with Chrome as the control
- Theirs: `tests/suites/` (`run`, `matrix.py`, `pins`, `history.py`), `docs/CONFORMANCE.md`
  "Browser control". The score is "IDs Chrome passed that we also pass", stored as bit masks so
  the next run shows what was lost.
- Ours: `tools/cdp-smoke/smoke.mjs` and `src/devtools/selftest.rs` only.
- Gain: turns "CDP subset" into a measured list of missing behaviour; ranks Fetch interception,
  cookies, accessibility tree, screenshot clip/jpeg by real failures. Their claimed 97-99% on
  Playwright/Puppeteer is unverified.
- Effort: medium. Write our own small runner around the upstream suites (run on the Linux VM);
  do not execute their scripts.
- Risk: low to the engine. Third-party test programs: disposable VM, no credentials.

### 4. Extraction: page to text, Markdown, links, main content
- Theirs: `pkg/extract/` (about 6,100 lines with tests): `main_content.blood` (82 lines: skip
  nav/aside/footer and cookie/sidebar class names, score blocks by prose length, link share and
  text per element, fall back to the whole page), `markdown.blood` (one non-recursive walk over
  DOM plus computed styles, no paint), `read.blood` (text, links).
- Ours: nothing for Markdown or links; `src/webstd/inner_text.rs` already does rendered text from
  computed styles.
- Gain: a headless scraping feature we lack; no paint needed. Expose as `Sarko.getMarkdown` over
  CDP and an embed call.
- Effort: medium: about 80 lines for the main-content score plus a few hundred for a basic GFM
  walk (headings, lists, links, code, simple tables). Full parity (footnotes, math, complex
  tables) is much more and not needed at first.
- Risk: low; read-only walk. Build output on the system heap (`arena::outside_copy`).
  Only worth it if scraping is a product goal (owner decision).

### 5. WPT regression guard and culprit finder
- Theirs: `tests/lab/guard.mjs`, `guard.txt`, `culprit.mjs`: the baseline is the list of files
  that always pass; a failure is retried twice with little else running, must pass in Chrome and
  in a base build to count; culprit then bisects merges.
- Ours: expect files under `tests/wpt/`; flaky reruns and base-exe comparison are done by hand
  (tasks/wpt.md notes stale baselines and load flakes).
- Gain: less lead time per WPT round and fewer false regressions. Helps the 95% goal indirectly.
- Effort: small to medium (retry at 1 job plus base-exe comparison in our runner; skip culprit
  until needed).
- Risk: retries can hide a real intermittent bug; list what only passed on retry.

### 6. CDP browser contexts and cookie methods
- Theirs: `pkg/app/cdp_target.blood:480`, `cdp_storage.blood`, `cdp_cookies.blood` (front
  process owns each context's cookies and storage).
- Ours: `Target.createBrowserContext` returns an error (`domains.rs:248`); no
  `Network.getCookies/setCookies`. Playwright `newContext` and Puppeteer
  `createBrowserContext` therefore fail, which is how most scraping scripts start.
- Gain: large for automation compatibility.
- Effort: large: cookie jar, storage and cache must be keyed by context. Cookie methods alone
  (over the net.rs jar) are small and worth doing with item 1.
- Risk: medium; touches profile storage and could leak between contexts if a store is missed.

## Looked at, not worth taking
- Prebuilt blank window (`pkg/engine/web/window_seed.blood`, warm worker pool, fork launcher):
  the same idea is already written up as tab template snapshots in tasks/boot-fast.md "Deferred";
  their heap copy does not work with slot-bound arenas, and fork is Linux-only.
- Preload scan: we have it (`src/loading.rs`).
- Their CSS rule-index splice (`pkg/css/splice.blood`): we use Stylo, and targeted stylesheet
  invalidation is already done (tasks/perf-load.md item 11).
- Own JS engine, raster, fonts, TLS, image codecs: ours are faster or more mature choices.
- `u32` index arenas for DOM: our per-tab memory arena serves hibernation; theirs never frees
  removed nodes (`docs/CDP.md` "Long-lived pages").
- One page per process as the model: covered by tasks/process-model.md.
- Page checkpoint/restore CDP extension (`Blood.checkpoint`): our snapshots already give the
  mechanism; add a CDP method only if someone asks.
- MCP server, built-in agent, WebDriver/BiDi: product surface, not engine value. Revisit
  WebDriver only for wptrunner or Selenium support.
- Their benchmark tables: small local pages, and the real-page recordings are not in the repo.
  One rule is worth copying into `bench`: time a page only if its output matches the reference.
