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
   the parent), arena MB, ink % and luma variance (blank = ink < 0.2% or variance < 1), writes
   `<name>.png`, `<name>.log` (network trace + both children's stderr). Then hibernates the tab
   (`App::sleep`, durable) and writes the session.
2. **Revive child** (`--child-revive`, another fresh process, same data folder):
   `restore_session`, render, compare with `<name>.png` (identical / differs + diff %; a
   differing render is saved as `<name>-revived.png`), then JS: a statement, a DOM query and a
   `setTimeout` that must fire within 3 s.
3. The parent kills a child after cap + 45 s (load) or 60 s (revive): **hang**. A child that dies
   without its result line is a **crash**; its signature is the Rust panic message + location,
   or (hard faults) `fatal <code>` + the first named backtrace frames printed by the child's
   unhandled-exception filter (Windows error dialogs are off in children: SetErrorMode).

Status per site: `ok` (document 2xx/3xx), `netfail` (document failed: DNS, TLS, 4xx/5xx; also
the hosts in the list with no page), `crash`, `hang`. Revive: `identical`, `differs`, `failed`
(revive error, the engine would reload), `crash`, `hang`, or not hibernated (`hib_error`, e.g.
"tab is still loading" when the page never went quiet).

## The list

`spikes/blitz-arena/tests/corpus/tranco-top500.txt`: Tranco list Q2ZV4 (2026-12-15), 500 sites
from the top 928 after dropping adult domains (keyword filter), infrastructure hosts with no
page (CDN, DNS, ad/analytics, telemetry, API, shorteners) and parked or random-looking hosts.
The header of the file has the counts. `tests/corpus-top30.txt` (layout-triage) is the quick list.

## Results

(filled from the runs below)
