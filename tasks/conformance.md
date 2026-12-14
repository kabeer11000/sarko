# Conformance push (test262 + WPT), started 2026-12-14

Goal: Firefox-level web compatibility, spec by spec (Ladybird LibWeb as the behaviour
reference, Firefox/Chrome to break ties), so sites and attestation scripts (BotGuard) see a
standards-correct environment. Policy: tasks/web-standards.md "Spec discipline".

## Strategy: keep the HDD quiet
- Builds run on the Linux VM (tasks/agents-vm.md); tests run locally on the fetched exe.
- Most Web API code is boot JS embedded with `boot_js!` (spikes/blitz-arena/src/lib.rs).
  `SARKO_BOOT_JS_DIR=<checkout>/spikes/blitz-arena/src` makes a built binary read those files
  from a source folder instead, so JS-only work iterates with zero builds:
  `SARKO_BOOT_JS_DIR=E:/Software/sarko-wt/<stream>/spikes/blitz-arena/src
   <exe> --selftest --wpt fetch/api/`
  A file missing from the folder falls back to the embedded copy.

## Areas and owners
| area | files | WPT dirs |
|------|-------|----------|
| Fetch, Headers, Request, Response, Body, XHR | platform.js (fetch part; to move into webstd/fetch.js) | fetch/api, xhr |
| Streams | new webstd/streams.js | streams |
| DOM core, events | webstd/dom.js, webstd/events.js, prelude.js | dom |
| URL, encoding | webstd/dom.js (URL), webstd/encoding.js | url, encoding |
| HTML APIs | platform.js, forms.js, web.js | html |

## WPT runner (wpt-infra stream)

### Running
```
browser --selftest --wpt [filter] [--wpt-jobs N] [--wpt-shard i/n]
```
Run from a worktree root (tests resolve to `spikes/blitz-arena/tests/wpt` under the cwd).
In Git Bash set `MSYS_NO_PATHCONV=1` when a filter starts with `/`.
- `filter`: comma-separated; a part ending in `/` is a directory prefix (`dom/nodes/,url/`),
  anything else matches anywhere in the test URL (`Headers`).
- `--wpt-jobs N`: N worker processes (`--wpt-child`), fed one test at a time over stdin. Most
  wall time is harness timeouts (10 s each), not CPU: 12-14 jobs on the 8-core desktop is fine.
- A worker that crashes or produces no result 15 s after the page limit (20 s, 70 s for
  `timeout=long`) is killed and replaced; the test is recorded as CRASH / TIMEOUT and the run
  goes on. Each worker gets its own data folder (`<SARKO_DATA>/wpt<k>`).
- `--wpt-shard i/n` (1-based) keeps the directories whose FNV hash falls in shard i
  (a directory never splits), for runs spread over machines or processes.
- Output: one line per test, then a per-directory table and `WPT TOTAL pass/total`.
  `SARKO_WPT_OUT=<file>` writes a wptreport-style JSON (`results[]` with `test`, `status`,
  `message`, `subtests[]`, `duration`).
- Runner self-check: `SARKO_WPT_MANIFEST=sarko-selftest.txt browser --selftest --wpt`
  (expected 1/2: a never-finishing harness is cut off, the next test still runs).
- Code: spikes/blitz-arena/src/webstd/wpt/ (mod.rs supervisor and report, child.rs worker,
  serve.rs static server). Results come from tests/wpt/sarko-testharnessreport.js (served as
  /resources/testharnessreport.js), which writes JSON into `<pre id=__wpt>`.

### Reports and the regression gate
`scripts/wpt/report.py` reads one or more run JSONs (shards merge):
- `report.py table run.json [--depth N]`: markdown table per directory, most failing first.
- `report.py update run.json`: writes `tests/wpt/expect/<top dir>.txt`, the baseline. Only
  non-PASS subtests are listed per test (Gecko metadata style).
- `report.py compare run.json`: lists regressions (a subtest failing that the baseline does
  not list, or a harness status that was OK and is not) and exits 1. New passes are counted;
  commit the updated baseline with the change that made them pass.

Gate for a stream: `SARKO_WPT_OUT=run.json browser --selftest --wpt <its dirs> --wpt-jobs 8`
then `report.py compare run.json` shows 0 regressions. A few tests are timing-dependent
(scroll, animation frame, timers); rerun a single regressed test before believing it.

### Importing tests
`scripts/wpt/import.sh [upstream commit]` (from a worktree root, needs the VM): sparse-clones
upstream on the VM (~/wpt), builds the upstream MANIFEST.json (`wpt manifest`), runs
`scripts/wpt/select.py`, and copies back only the selected tests plus the files they reference
(transitively; support files over 2 MB skipped). It rewrites tests/wpt except `expect/`,
`.gitattributes` (byte-exact storage) and `sarko-*` (ours). Upstream commit in
tests/wpt/UPSTREAM; today 924ba05a0e31 (2026-12-14). Directories: `DIRS` in select.py.
To add a directory: add it to DIRS, rerun import.sh with the same commit, run it, `update`.

Selection (select.py): testharness tests whose window variant runs off a plain static
server: no worker/sharedworker/serviceworker/shadowrealm variants, no xhtml/svg, no
`.https.`/`.h2.`/`.www.`/`.sub.` names, no testdriver, no `.headers` file, no `.py` reference
or `{{` template in the test itself. Left-out counts per directory and reason:
tests/wpt/skipped.txt. Totals at 924ba05a: 7242 static test URLs run, 6797 left out
(2181 worker variants, 1838 testdriver, 1009 https/h2/www/sub names, 839 `.headers`,
723 Python handlers, 207 xhtml/svg).

### wptserve mode (works for one host today)
`scripts/wpt/wptserve.sh` starts upstream `wpt serve` on the VM (our report script swapped
in) and tunnels port 8000 to localhost; then
`SARKO_WPT_SERVER=http://127.0.0.1:8000 browser --selftest --wpt [filter]` runs
tests/wpt/MANIFEST-server.txt (1892 tests that need Python handlers, `.headers` or `.sub.`
on one plain-http host) against it. First result: xhr/ 256/796 subtests (209 files).
Tests that address `web-platform.test`, `www1.` etc. (cross-origin) fail until the net.rs
change below; https tests need the CA too.

Needed in src/net.rs (lead; a few lines, not done by this stream):
1. Host rules: in `client()`, before `b.build()`:
   ```rust
   // WPT: SARKO_HOST_RULES="web-platform.test,www.web-platform.test=127.0.0.1" (name list = ip).
   if let Ok(rules) = std::env::var("SARKO_HOST_RULES") {
       for rule in rules.split(';') {
           let Some((names, ip)) = rule.split_once('=') else { continue };
           let Ok(ip) = ip.trim().parse::<std::net::IpAddr>() else { continue };
           for n in names.split(',') { b = b.resolve(n.trim(), std::net::SocketAddr::new(ip, 0)); }
       }
   }
   ```
   reqwest 0.13 `ClientBuilder::resolve` keeps the URL's port when the override port is 0
   (checked in the registry source). Names to map (wpt config): `web-platform.test`,
   `not-web-platform.test` and their `www.`, `www1.`, `www2.`, `xn--n8j6ds53lwwkrqhv28a.`,
   `xn--lve-6lad.` subdomains (12 names). The tunnel then forwards 8000, 8001 (http),
   8443, 8444 (https), 8002 (h2 off) the same way.
2. Extra CA: in `tls_config()`, after building `roots`, add the certificates from the PEM file
   in `SARKO_EXTRA_CA` (wpt's `tools/certs/cacert.pem`) with `roots.add(..)`; parse with
   rustls-pki-types' `CertificateDer::pem_slice_iter` (check the vendored version has the
   `PemObject` trait, else add rustls-pemfile).
3. No disk cache for WPT runs: `cacheable()` returns false when `SARKO_NO_DISK_CACHE` is set.
   (Static runs currently write the HTTP cache into each worker's data folder.)
With 1+2 the runner can also take `.https.` and `.www.` tests: select.py would move them
from "left out" into MANIFEST-server.txt (and `SARKO_WPT_SERVER` would point at
`http://web-platform.test:8000`).

### Not done yet (next steps, in payoff order)
- testdriver.js (1838 tests left out): vendor `resources/testdriver-vendor.js` mapping
  `test_driver.click/send_keys/action_sequence/bless/set_permission` to engine ops backed by
  input.rs `App` methods (never OS input). Biggest single unlock: editing 444,
  html 782 (dnd, focus, user activation), pointerevents 246, shadow-dom 178, dom 110.
- Worker variants (2181 left out): run `.any.worker.html` once dedicated workers are
  complete (workers stream); the static server would need the worker wrapper
  (`x.any.worker.js` = importScripts testharness + test).
- https (WebCryptoAPI 168 `.https.` tests need a secure context), multi-host: net.rs above.
- Reftests (`--wpt-reftest`, CPU renderer, fuzzy matching): not started.
- test262 runner: not started.

## Baselines

### Older (2026-12-14, SpiderMonkey, commit c6a27b4, curated 153-file manifest)
- WPT fetch/ (48 files): 361/847. streams/ (25 files): 17/629.

BASELINE_PLACEHOLDER
