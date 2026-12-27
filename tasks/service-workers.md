# Service workers and the Cache API

## Status (2026-12-28)
Cache API: on. Service workers: built, **off unless `SARKO_SW=1`** until the items under "Before
enabling" are closed. With it unset nothing is installed, routed or exposed.

## Cache API
`caches`, `CacheStorage`, `Cache` in secure pages and workers (web/cache.js, web/cache.rs, ops
370-377), per origin and top-level site under `<profile>/cachestorage/`. Caps: 100 MB per origin,
32 MB per body, 500 caches, 10000 entries; no cap across origins. Absent with SARKO_PROCESS=1.

## Service workers
- src/sw: mod.rs (lifecycle, clients, messages; ops 380-381), host.rs (hidden arenas), fetch.rs
  (routing, fetch events, script fetches), registry.rs (rules, persistence). JS: web/sw_client.js,
  sw_global.js, sw_ports.js. Hook points: `Fetcher` router in src/net.rs, a few lines in engine.rs,
  worker.rs (service flag, stored imports).
- One hidden arena per registration version, at most 4. Deviation from "hibernate when idle":
  they are dropped after 30 s idle and restarted from the stored script. A hibernated arena keeps
  its slot; dropping gives it back, and a tab that needs a slot takes one (`sw::free_one`).
- A fetch event has 5 s for a navigation and 30 s otherwise, then the network answers.
- Tabs and hosts exchange messages through queues; neither touches the other's arena. A
  hibernated tab's messages wait in the process. After a restart, registrations come from
  `<profile>/serviceworkers/registrations.json` (active versions only).

## Security review (self, not independent)
- Registration: secure origin, script and scope same-origin, no redirect, JavaScript MIME, path
  limited by the script's directory or Service-Worker-Allowed; origins are taken natively.
- Partitioned (cross-site) and sandboxed frames get no API and are not intercepted.
- Opaque responses never deliver a body: for no-cors requests the network is used, else an error.
- Worker responses: `sarko-*`, Set-Cookie and CR/LF headers dropped; a navigation keeps the URL
  asked for.
- Messages, ports and clients are checked to be of one origin. SW ops only from a host's worker.

## Before enabling
1. An independent security review, above all of how a request is attributed to a client: by the
   referrer header and (tab, URL), not by a client id on the request. A document with a
   `no-referrer` policy is not controlled for its sub-resources; two frames with one URL share a
   decision.
2. A synchronous infinite loop in a worker script blocks the main thread; the deadlines only bound
   asynchronous waiting. Same for any worker today.
3. No automated cross-process or tab-hibernation check of a controlled page. Verified by hand:
   registration and control survive a browser restart; a hanging navigation falls back.
4. Test on real sites that register workers (Google, YouTube).

## Missing
Module service workers, navigation preload, push/sync (absent on purpose), `Client.navigate` and
focus/visibility, worker clients in `clients`, streaming respondWith bodies, `updateViaCache`,
import byte comparison on update, `unregister()` inside a worker, updatefound inside the worker
before install, ports of another frame's realm, the API with SARKO_PROCESS=1.

## WPT (upstream wptserve, SARKO_SW=1)
| directory | before | after |
|---|---|---|
| service-workers/cache-storage | no API | 584/612 |
| service-workers/service-worker | 28/1622 | 496/1786 |
| service-workers, all | - | 1579/3244 |

Largest causes left: tests stopped by missing module workers, cross-origin hosts the harness
cannot reach (same-site cookies), tainted-canvas tests needing opaque bodies, and redirect,
referrer-policy and clients fidelity.

Reproduce: WPT checkout in `~/wpt` on the VM, `scripts/wpt/wptserve.sh`, a manifest of the
service-workers testharness URLs, then `SARKO_SW=1 SARKO_WPT_SERVER=http://127.0.0.1:8000
SARKO_WPT_MANIFEST=<file> browser --selftest --wpt service-workers --wpt-jobs 6`.

`cargo test -p blitz-arena --lib` does not compile for Linux (arena_rebase.rs, private imports);
the Windows test binary runs the `sw::registry` and `web::cache` tests.
