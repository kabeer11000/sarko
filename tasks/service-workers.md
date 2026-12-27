# Service workers and the Cache API

## Done (2026-12-28): Cache API
`caches`, `CacheStorage`, `Cache` in pages and dedicated/shared workers of secure contexts
(web/cache.js, web/cache.rs, ops 370-379). `navigator.serviceWorker` stays absent.

- Stored in `<profile>/cachestorage/<storage key>/`, partitioned by top-level site; the key is
  taken natively. Opaque origins get SecurityError. Cleared with browsing data.
- Caps: 100 MB per origin, 32 MB per body, 64 KB of metadata per entry, 500 caches, 10000
  entries per cache. No cap across origins, no eviction.
- Hibernation: a Cache object is a number; `--selftest --jsrevive` checks it across processes.
- Absent in content processes (SARKO_PROCESS=1): they have no profile. Needs broker ops.
- Shortcuts: file I/O on the tab's thread; not counted by `storage.estimate()`; a deleted cache
  stays readable until 16 more are deleted or space is needed.

WPT service-workers/cache-storage: 439/473 (no API before); 439/460 without the
`.serviceworker.html` variants. Left: other hosts, popups, storage buckets, navigation flags.
service-workers/service-worker: 28/1622.

Reproduce: WPT service-workers checkout in `~/wpt` on the VM, `scripts/wpt/wptserve.sh`, a
manifest of the testharness URLs, then `SARKO_WPT_SERVER=http://127.0.0.1:8000
SARKO_WPT_MANIFEST=<file> browser --selftest --wpt service-workers/cache-storage`.

## Not started: service workers
Nothing is exposed until navigation interception works: sites change behaviour on
`'serviceWorker' in navigator`.

Proposed shape (needs the owner's or lead's agreement before building):
- One instance per registration in a hidden arena of its own (a blank document at the script's
  origin plus the worker), owned by App and shared by all tabs. Never hibernated: it is dropped
  when idle and booted again from the stored script, which the spec allows.
- Registrations (scope, script, imports, state) in the profile, outside arenas, keyed by storage
  key. HTTPS or localhost only; scope limited by the script's path or Service-Worker-Allowed.
- Client and worker talk through outside queues, as BroadcastChannel does between tabs.
  MessagePort transfer across arenas does not exist yet and comes first: most WPT tests and
  `clients` need it.
- Interception points in engine.rs: document loads (load_mode), Blitz sub-resources
  (start_queued), scripts and preloads, fetch/XHR (pump_network); frames likewise.
- Content processes: the broker has to own the service worker arena.

A per-tab instance (like SharedWorker) is cheaper but cannot intercept a top-level navigation
before its document exists, and gives each tab its own globals.

## Note
`cargo test -p blitz-arena --lib` does not compile for Linux (arena_rebase.rs uses private
`data_refs`/`functions`); older than this work. The Windows test binary runs.
