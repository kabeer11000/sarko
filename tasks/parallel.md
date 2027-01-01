## Parallelism (stream plan, started 2026-12-25)

Owner ask: use the machine's cores (16 threads here), and keep hibernation working.

### Today
- Own threads: SpiderMonkey helpers (3, JIT and GC), image decode, network, GPU render side.
- One page thread for all tabs: JavaScript, style, layout, paint. Hidden tabs are throttled
  (no animation frames, timers at most 1 Hz).

### Measured upside of parallel style
`SARKO_STYLE_STATS=1`, Speedometer child, 2 iterations, sequential -> parallel traversal time:
Lit-Complex 169 -> 55 ms, React-Complex 164 -> 53 ms, NewsSite-Next 53 -> 25 ms,
Perf-Dashboard 6 -> 6 ms (small traversals stay on one thread).

### Design (step 1: parallel style)
Hazards of worker threads with a tab arena, and the answer to each:
1. rayon allocates on the calling thread (its injector queue grows in blocks): the whole
   traversal runs outside the arena, so rayon's and crossbeam's global state never points in.
2. Style data must live in the tab's arena: each element's work (`process_preorder`) re-enters
   the slot the traversal started in (`arena::with_slot`; the slot allocator already locks).
3. The pool is a lazy static: forced at startup, outside every arena.
4. Per-worker lazy state (bloom filter, sharing cache, parking_lot thread data) must not be
   created while an element's work has an arena current: created in the pool's thread start.
5. Workers hold no arena pointers between traversals (sharing cache is cleared, bloom zeroed),
   so snapshots stay at quiescent points.
### Result (2026-12-25): on by default
First attempt was slower than one thread (Lit 156 -> 201 ms): every worker took the slot's one
spin lock per block. Fixed with a per-thread block cache (src/arena_shared.rs), batched under the
lock and flushed on every participating thread before the traversal returns. Traversal time over
2 Speedometer iterations, page thread -> pool: Lit 170 -> 62 ms, React 168 -> 58, NewsSite-Next
55 -> 27, Perf-Dashboard 6.0 -> 6.5. Wikipedia tab in the selftest: 39.3 -> 40.1 MB arena.
Off switch: `SARKO_PARALLEL_STYLE=0`.

The Speedometer score does not move (3.58 off, 3.54 on; Lit, React, NewsSite-Next, jQuery): the
big restyles fall mostly between the timed steps. Suite wall time does (Lit 1.31 -> 0.58 s).

It also exposed an old bug: the background snapshot writer recorded a file length without the
module list, so a later in-place save could leave the footer short of the end ("corrupt footer",
tab reloads from its URL). Fixed in src/arena_snapshot.rs.

Crash on Google Maps (fixed, 61f4196d): sequential traversals (iframes, other side documents,
busy pool) also went through the block cache, and only parallel ones flush it, so the page thread
kept blocks across a reset. Only the parallel path enters the cache now, and unmapping an arena
with cached blocks is a hard assert. After the fix: Maps 6/6, selftest 10/10, all selftest modes,
top-30 corpus 0 crashes / 0 hangs, JS after revive 26/26.

Gates: browser --selftest (cross-process restore of Wikipedia), --jstest, --jsrevive, --cache,
--sleep, the arena audit in jsrevive, repeated hibernate/revive under load.

### Next steps, in order (not started)
- Layout: blitz-dom has `parallel-construct` (box construction); taffy's solve is
  single-threaded. Measure construction share first; it needs the same treatment as above.
- Event loop: one page thread per visible tab group, so a busy background tab cannot stall the
  visible one. Arenas are already per tab; the shared pieces are the renderer, the fetcher and
  the engine's `App`. Process-per-tab (`SARKO_PROCESS=1`) already isolates this at a memory
  cost: measure that cost before writing a threaded loop.
- Off-thread: image decode at paint, HTML preload scan.

### Style sheets side by side (2027-01-01)
Sheets that are waiting together (2 or more, 32 KB in all) are parsed on the style pool, each job
inside the tab's arena, while the page thread waits: `App::parse_sheets` (engine.rs),
`sarko_run_parallel` (vendor/blitz-dom stylo/traversal.rs). Sheets with `@import` or nested deeper
than 32 stay on the page thread (`sheets.rs`: request starts, and 512 KB worker stacks).

`SARKO_PARALLEL_STYLE=0` -> on, medians of 6 alternating loads, no latency, warm spare (the switch also
turns parallel restyles off, so not all of it is the parsing):

| site | first paint, ms | load, ms |
|---|---|---|
| github | 166 -> 126 | 721 -> 677 |
| guardian | 361 -> 354 | 1007 -> 851 |
| mdn | 111 -> 102 | 249 -> 221 |
| wikipedia | 104 -> 101 | 212 -> 208 |

The build before, same settings, github: first paint 155-158, load 699-722.

What is left of github between first paint and load (sampled, ms): style 154 (one whole restyle of ~85
when late sheets arrive; over half of style and layout is forced by scripts), scripts 90, layout 71,
network handling 61, module compilation 44, css 34, paint 30.
