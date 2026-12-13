# Code health backlog

Rules live in CLAUDE.md ("Code health"). This file tracks known violations to fix when the
owning stream is not being edited.

## Files over 800 lines (split before growing)
| File | Lines (2026-12-13) | Proposed split |
|---|---|---|
| spikes/blitz-arena/src/embed/mod.rs | 1403 | protocol dispatch / view lifecycle / capture / net control |
| spikes/blitz-arena/src/jsdom.rs | 1392 | state + scripts / timers + events / native DOM ops / modules |
| src/arena.rs | 1360 | alloc.rs (allocator + Router) / slots.rs / snapshot.rs (v3) / audit.rs / win32.rs / tests.rs |
| spikes/blitz-arena/src/engine.rs | 1008 | tabs + navigation / network glue / session / chrome UI |
| spikes/blitz-arena/src/bin/bench.rs | 772 (was 985) | done in part (renderperf): memory, load, render, firstload suites in bin/bench_parts/; hibernation + JS + report left |
| spikes/blitz-arena/src/input.rs | 906 | pointer / keyboard + editing / focus |
| src/layout.rs, src/style.rs, src/main.rs | 900-934 | legacy engine; split only if it is kept |

## Duplication
- spikes/spidermonkey-arena/src/arena.rs (919 lines) is a copy of the V8 spike's modified arena
  (cross-thread allocation entry points + reservation holes). src/arena.rs v3 now handles holes;
  add the cross-thread entry points to src/arena.rs and switch the spike to a #[path] include.
- Chrome UI HTML/CSS is a format string in engine.rs; move to a file (include_str!).
- Pixel conversion (`blend_white`) and render setup appear in several bins; keep one copy in
  the library.

## Missing checks
- No rustfmt/clippy baseline yet: adopt rustfmt with the repo's 120-column style in one
  dedicated commit when no agent is editing, then add `cargo fmt --check` to scripts/check.sh.
- Bench results are not yet compared automatically in check.sh (manual `--compare`).
