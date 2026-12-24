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
### Result (2026-12-25): safe, not yet faster
All gates pass with it on. Big restyles are slower: Lit 156 -> 201 ms, React 151 -> 201 ms, the
same at 2 threads (NewsSite-Next 53 -> 36 ms). Allocating outside the arena gave Lit 55 ms, so
the cost is every worker going through the slot's one spin lock. Opt in with
`SARKO_PARALLEL_STYLE=1`. Next: per-worker block caches, flushed before the traversal returns.

Gates: browser --selftest (cross-process restore of Wikipedia), --jstest, --jsrevive, --cache,
--sleep, the arena audit in jsrevive, repeated hibernate/revive under load.

### Next steps, in order (not started)
- Layout: blitz-dom has `parallel-construct` (box construction); taffy's solve is
  single-threaded. Measure construction share first; it needs the same treatment as above.
- Event loop: one page thread per visible tab group, so a busy background tab cannot stall the
  visible one. Arenas are already per tab; the shared pieces are the renderer, the fetcher and
  the engine's `App`. Process-per-tab (`SARKO_PROCESS=1`) already isolates this at a memory
  cost: measure that cost before writing a threaded loop.
- Off-thread: image decode at paint, stylesheet parsing, HTML preload scan.
