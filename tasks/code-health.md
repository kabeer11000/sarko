# Code health backlog

Rules live in CLAUDE.md ("Code health"). This file tracks known violations to fix when the
owning stream is not being edited.

## Files over 800 lines (split before growing)
Audit 2026-12-24: embed/mod.rs (553), src/arena.rs (757), bench.rs (709) and input.rs (now a
folder) were split and are off the list. No emojis, no attribution, no unwrap on I/O outside
probe/selftest/test code. Still over:
| File | Lines (2026-12-24) | Proposed split |
|---|---|---|
| spikes/blitz-arena/src/jsdom.rs | 1775 | state + scripts / timers + events / native op dispatcher / modules |
| spikes/blitz-arena/src/bin/browser.rs | 1963 (2026-12-27) | probe + selftest modes to bin/browser_modes/ / window loop / input glue |
| spikes/blitz-arena/src/platform.js | 1458 | interface tables (HTML/SVG classes) to platform/interfaces.js / element ops / document |
| src/arena.rs | 868 (2026-12-27) | Router + scopes / slot allocator / Arena |
| spikes/blitz-arena/src/engine.rs | 1794 (2026-12-27) | tabs + navigation / network glue / chrome UI / data_dir + profile |
| spikes/blitz-arena/src/js_sm/mod.rs | 1104 | runtime setup / native op glue / GC + trim |
| src/net.rs | 989 | client + TLS / cookies glue / streaming bodies / tests.rs |
| spikes/blitz-arena/src/frames/mod.rs | 959 | frame tree / messaging / navigation |
| spikes/blitz-arena/src/media/player.rs | 879 | decode thread / clock + sync / element state |
| spikes/blitz-arena/src/html/popover.js | 808 | popover / dialog |
| vendor/blitz-paint/src/render.rs | 2128 (2026-12-27) | canvas + layers / element paint / replaced content (image, svg) / text |
| vendor/blitz-paint/src/render/background.rs | 1122 (2026-12-27) | layers + painting / size, position and tiling math |
| vendor/blitz-dom/src/layout/inline/layout.rs | 1509 (2026-12-27) | measuring / line breaking with floats / placing boxes |
| src/layout.rs, src/style.rs, src/main.rs | 900-934 | legacy engine; split only if it is kept |

## Duplication
- embed/page.rs has its own HTML getter, icon lookup and find in page next to
  spikes/blitz-arena/src/doc_query.rs. Not merged: its find behaves differently for clients
  (wraps matches in `<mark>`).
- spikes/blitz-arena/tests/web/main.rs builds an `App` literal of its own that lacks newer fields
  (does not compile under `cargo check --tests`); fix it with embed stage 2 step 6.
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
