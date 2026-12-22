# Site corpus: crash, blank, JS errors and cross-process revive on the top 500 (corpus stream)

Goal (master-plan 8.4, quality-gates nightly): load real sites at scale, find crashes, hangs,
blank renders and JS errors, and prove hibernation on them: every site is hibernated and
revived in a FRESH process, pixels compared, JS checked.

## How to run

```sh
cargo build -p blitz-arena --release --bin corpus
corpus spikes/blitz-arena/tests/corpus/tranco-top500.txt <out> --jobs 4      # Windows, max 4 parallel
corpus <list> <out> --shard 1/2 --jobs 4     # shards: run 1/2 here, 2/2 elsewhere (VM: Linux build)
corpus --summary <out1> <out2>               # merge shards into <out1>/summary.md + summary.json
corpus <list> <out> google.com wikipedia.org # selected sites
bench --compare old/summary.json new/summary.json    # rates diff between two runs
SARKO_CHECK_CORPUS=1 scripts/check.sh        # optional gate: top-30, fails above 2% crashes
```

Env: `CORPUS_SECS` (load cap, 20), `CORPUS_NOJS=1`, `CORPUS_SCROLL=<px>`,
`CORPUS_MAX_CRASH_PCT` (exit 1 above it), `SARKO_CORPUS_KEEP=1` (keep per-site data/snapshots).
Interrupted runs resume: sites already in `results.jsonl` are skipped. Outputs live under
`<out>`; per-site data folders `<out>/data/<name>` hold the snapshot and are deleted after the
site (snapshots are arena-sized, 20-300 MB). Keep `<out>` on E: (never C:).

## What each site goes through (src/bin/corpus.rs)

1. **Load child** (`--child-load`, fresh process, `SARKO_DATA=<out>/data/<name>`): load with
   JS on, painting like the browser loop (CPU renderer, 1100x800), until 500 ms quiet or the cap.
   Records document status, requests, load ms, JS error count (`[js error]` lines are grouped by
   the parent), arena MB, ink % and luma variance (blank = ink < 0.2% or variance < 1; a blank
   render is kept as half-size `<name>-blank.png`), writes `<name>.log` (network trace + both
   children's stderr). Then hibernates the tab (`App::sleep`, durable; retried for 10 s while
   requests are in flight, rendering right before each attempt: that render is the reference,
   kept full-size only in the scratch folder) and writes the session.
2. **Revive child** (`--child-revive`, another fresh process, same data folder):
   `restore_session`, render, compare with the reference (identical / differs + diff %; a
   mismatch keeps half-size `<name>-loaded.png` and `<name>-revived.png`), then JS: a
   statement, a DOM query and a `setTimeout` that must fire within 3 s.
3. The parent kills a child after cap + 45 s (load) or 60 s (revive): **hang**. A child that dies
   without its result line is a **crash**; its signature is the Rust panic message + location,
   or for hard faults js_sm's reporter line (`fatal <code> at <address> <MOZ_CRASH reason>`; no
   ASLR, so one bug faults at one address: look it up in corpus.map with scripts/perf/prof.py's
   map loader). A child that fails after printing its row keeps the row (`exit_problem`).
   Children end with TerminateProcess right after their result (see crash cluster 2).

Status per site: `ok` (document 2xx/3xx), `netfail` (document failed: DNS, TLS, 4xx/5xx; also
the hosts in the list with no page), `crash`, `hang`. Revive: `identical`, `differs`, `failed`
(revive error, the engine would reload), `crash`, `hang`, or not hibernated (`hib_error`, e.g.
"tab is still loading" when the page never went quiet).

## The list

`spikes/blitz-arena/tests/corpus/tranco-top500.txt`: Tranco list Q2ZV4 (2026-12-15), 500 sites
from the top 928 after dropping adult domains (keyword filter), infrastructure hosts with no
page (CDN, DNS, ad/analytics, telemetry, API, shorteners) and parked or random-looking hosts.
The header of the file has the counts. `tests/corpus-top30.txt` (layout-triage) is the quick list.

## Results (2026-12-15, Windows, 4 jobs, VM-built release exe of this branch)

Run: `corpus tests/corpus/tranco-top500.txt target-agents/corpus-data/out-500 --jobs 4`, 52 min
(other agents' builds on the machine; load times are not comparable to bench). Outputs (78 MB,
52 failure PNGs): target-agents/corpus-data/out-500/{results.jsonl,results.csv,summary.md,summary.json}.
The 33 revive mismatches of the first pass were rerun after the reference-render fix below.

| metric | value |
|---|---|
| load ok (document 2xx/3xx, no crash/hang) | 366/500 (73.2%) |
| network failure (document: DNS/TLS/4xx/5xx; includes hosts with no page) | 122/500 (24.4%) |
| **crash** (load or revive process died) | **4/500 (0.8%)** |
| hang (child killed) | 8/500 (1.6%) |
| load hit the 20 s cap (never quiet) | 208/500 (41.6%) |
| blank render (of load ok) | 46/366 (12.6%) |
| sites with JS errors (of load ok) | 166/366 (45.4%) |
| hibernated (of load ok; the rest never had a moment with nothing in flight) | 203/366 (55.5%) |
| **revive pixel-identical** (of hibernated, fresh process) | **318/320 (99.4%)** |
| revive failed / crash / hang | 0/320 |
| JS runs after revive (statement + DOM query + timer) | 320/320 (100%) |

Linux (VM, native build, `--limit 10` smoke): 10/10 load ok, 0 crashes, 5/5 revive identical,
JS 5/5. A full Linux shard (`--shard 2/2`) was not run: long runs must not hold a VM build slot
(tasks/agents-vm.md); the nightly gate should run it on the VM outside run.sh.

Before the fixes of this stream (pass 1, same list, base engine + corpus tool v1): 13 crashes
(2.6%), 12 of them the import.meta abort; 13 "hangs", most of them the exit-path deadlock.

### Crash and hang clusters (all filed in tasks/backlog.md "Site corpus")

| # | sites | signature | status |
|---|---|---|---|
| 1 | 12 (pass 1) | `MOZ_RELEASE_ASSERT(ptr)` in `ModuleObject::script()` via `js_sm::meta_hook`: `import.meta` first used after its module evaluated (chatgpt, paypal, stripe, wps, ...) | **fixed** (js_sm/mod.rs: create import.meta at compile) |
| 2 | 53+11 children (pass 2, after the result) | AV writing arena memory when the child dropped its App after hibernating / ran the CRT exit with fetches in flight; then js_sm's crash reporter deadlocks in `Backtrace::force_capture`, process never ends | harness ends children with TerminateProcess; engine bug filed |
| 3 | 3 | `panic: invalid SlotMap key used @ vendor/blitz-dom/src/layout/mod.rs:215` (`LayoutPassState::node_from_id` with a stale taffy NodeId; 163.com, britannica.com, zoho.com) | filed (layout) |
| 4 | 1 | `panic: ... TryReserveError (58 MB) @ image-0.25.10/src/metadata/cicp.rs:1186` (time.com: CICP colour conversion of a large image fails to allocate) | filed (images) |
| 5 | 8 | hang: child alive after cap + 45 s (mts.ru, ibm.com, claude.ai, temu.com, optimizely.com, 2gis.com, fiverr.com, poki.com); the 10 s script watchdog did not end it | filed |

### Top JS error clusters (sites per normalised message, of 366 loaded)

| sites | message | likely gap |
|---|---|---|
| 19 | `TypeError: O.document.open is not a function` | `document.open()` on an iframe document |
| 14 | `can't access property "search", b is undefined` | `location`-like object missing in some context (nytimes, forbes, wsj) |
| 10 | `Minified React error #...` | follow-on of other gaps (hydration) |
| 9 | `script terminated: ran longer than 10000 ms` | slow JS / missing API loops (linkedin, github, bing) |
| 8 | `SyntaxError: unexpected token: ':'` | script fetched as wrong type (JSONP/ad responses) |
| 6 | `can't access property "insertRule", a is null` | `<style>.sheet` null for script-created styles (google.*) |
| 6 | `p.close is not a function` | `document.close()` |
| 5 | `ReferenceError: interstitialChallenge is not defined` | bot challenge pages (reuters, etsy) |
| 5 | `can't access property "enumerable", l is undefined` | property descriptor of a missing DOM accessor |
| 4 | `document.URL is undefined`, `d.createAttribute is not a function`, `can't redefine non-configurable property Symbol.toStringTag`, `XMLHttpRequestEventTarget is not defined` (3) | missing DOM surface |

### Revive mismatches

The first pass showed 33 "differs": the hibernate retry ran page JS after the reference render
(NOAA's banner collapsed in between; Berkeley's hero video showed a decoded frame at load and its
poster after revive). The reference is now the render taken right before the successful
hibernate. Rerun: 2 remain (slack.com 25%, verisign.com 55%: filed). Video elements are expected
to show the poster after revive until media state is restored (media stream).

## Gate wiring

- check.sh: `SARKO_CHECK_CORPUS=1 scripts/check.sh` runs tests/corpus-top30.txt (4 jobs, ~5
  min, network) and fails above `SARKO_CHECK_CORPUS_MAX_CRASH_PCT` (2). Last run: 0/30 crashes,
  0 hangs, 17/18 revive identical.
- Nightly (quality-gates.md): the top-500 command above, Windows exe locally and the Linux build
  on the VM with `--shard`, merged by `corpus --summary`, diffed with `bench --compare`.
- Disk: per-site scratch folders are deleted after each site, PNGs are half-size and only for
  failures, and the parent stops starting sites below 20 GB free (E: is shared).
