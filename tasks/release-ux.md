# release-ux: what an everyday user of the release sees

Owner report (2026-12-23): "I download a huge zip every time, not just the browser. Opening
browser.exe removes my logged-in sessions, opens a cmd window, and has ~10 seconds of 'Not
Responding' lag before it opens." Plus (lead): readable logs, telemetry, Linux/macOS-neutral code.

Branch `release-ux`, worktree C:/sarko-wt/release-ux. One gated commit per step.

## 1. No console window (75ec90f6)
- `browser.exe` and `sarko_content.exe`: `#![cfg_attr(all(windows, not(debug_assertions)),
  windows_subsystem = "windows")]` (PE subsystem 2 verified).
- `common::attach_console()` (cfg(windows); no-op elsewhere) at the top of main: only when
  stdout or stderr is missing does it `AttachConsole(ATTACH_PARENT_PROCESS)` and point the
  missing handles at `CONOUT$`. Redirects (`> f 2>&1`, pipes of check.sh, release-alpha.sh and
  selftest parents) are inherited handles and stay untouched.
- Verified: jstest through `> file 2>&1` (104 PASS); a PowerShell parent with null std handles
  receives the selftest output in its console buffer (scratch script attach.ps1).
- icacls (process mode AppContainer grant) runs with CREATE_NO_WINDOW; content processes were
  already CREATE_NO_WINDOW.

## 1b. Logging (src/logging)
- One logger behind the `log` facade: `log::warn!(target: "net", ...)`. Lines:
  `HH:MM:SS.mmm LEVEL area: message` (local time on Windows; UTC elsewhere, ponytail).
- Areas (`logging::AREAS`): anim boot crash devtools dnd dom editing embed gpu hibernate host
  image input js media net page-console page-error probe process prof render session startup telemetry
  update. Other crates' targets (wgpu_core, simplecss, ...) log errors only unless SARKO_LOG
  names them (simplecss "@media not supported" was the first line in a release log).
- SARKO_LOG: comma list of `level` or `area=level` (error warn info debug trace off).
  Release default `warn,startup=info,session=info,update=info,telemetry=info,page-console=off`;
  test modes (--selftest, --probe, --headless, bench, corpus, sarko-host) default to `info`.
- Sinks: stderr if the process has one (terminal, redirect, selftest parent pipe); the browser
  (not in test modes) also writes `<profile>/logs/sarko-YYYY-MM-DD.log`, rolled at 5 MB into
  `.1` .. `.4`, files older than 7 days deleted at start. Content processes: stderr only.
- Every message goes through `tidy`: data: URLs -> `[data:image/png 12.3 KB]`, base64 runs
  (>= 100 chars, digits or mixed case) -> `[base64 4.1 KB]`, URLs > 100 chars ->
  `scheme://host/path... (N chars)`, 300 chars max. Identical consecutive lines collapse into
  `(repeated N times)`.
- Page console (`jsdom::log`) is area `page-console`, off in release. Uncaught errors and unhandled
  rejections (pages, frames, workers) are `page-error` then: on by default, one line each (stack after
  ` | `), 60 a minute at most, never in telemetry (they may hold page text). With `page-console` on they
  appear there as `error: ...`. Boot scripts report with level 3 (`js::UNCAUGHT`), so a page that
  replaces `console.error` cannot hide them.
  Env-gated traces (SARKO_LOG_FETCH, SARKO_MEDIA_LOG, SARKO_FRAME_TRACE, ...) log at info:
  in a release window add `SARKO_LOG=info` (or `render=info`, ...) to see them.
- Crashes: the panic hook and the SEH filter write `panic at file:line (thread): msg` and a
  symbol-only backtrace (`logging::short_backtrace`, no paths) to the log; crash.log keeps one
  line per crash (`<unix time> panic <file:line>` / `exception <code> at <module>+<offset>` /
  `gpu startup`) for telemetry. SpiderMonkey's reporter (js_sm/world.rs) uses `logging::crash_line`
  (try_lock, falls back to stderr).
- Every fatal fault ends in logging/fault.rs, whichever handler sees it (page thread, SpiderMonkey's
  filter, the browser's). Places are `browser.exe+0x..`, `jit+0x..` (a tab's JIT pool), `arena+0x..`.
  The log also gets a `CRASH exception` line: read, write or execute, and the state, protection
  and region of the address. `exception out-of-memory at arena|system`: a failed allocation; the
  log line has its size, how full the slot was and the system error.
  Check: `browser --selftest --faults`.
- `browser --log-summary [days]` (default 1): errors and warnings grouped by area and message
  template (the telemetry signature), counts (repeats included), first/last time, then the 10
  slowest "N ms" timings. Works while another sarko holds the profile. Menu: "Copy diagnostics"
  puts the 3-day summary on the clipboard.
- Unchanged on purpose: selftest output (stdout), `DevTools listening on ws://...` (tools parse
  that exact stderr line), bench/corpus CLI output. corpus parses `page-console: error:` and
  `CRASH code` anywhere in a line now and runs children with `SARKO_LOG=info,page-console=info`.
- Platform: the profile folder is `SARKO_DATA`, else %LOCALAPPDATA% / ~/Library/Application
  Support / $XDG_DATA_HOME or ~/.local/share, + sarko-blitz (engine::data_dir).
- Tests: logging/tidy.rs (tidy, signature), logging/summary.rs (grouping, repeats, timings),
  logging/mod.rs (filter spec). Run standalone without the engine build:
  `rustc --edition 2024 --test spikes/blitz-arena/src/logging/tidy.rs` (summary: a 5-line
  harness including tidy.rs and summary.rs by #[path] with a stub `now_local`).

## 2. Startup: no "Not Responding"
Measured with the release exe, a 7-tab profile (newtab, example.com, Wikipedia, HN, GitHub,
MDN active, rust-lang; created by the browser itself: scratch mkprofile.ps1), the window
off-screen (SARKO_WINDOW_POS). "cold" = first start of a new build on the profile (no
dxc-* folder, the snapshots are from another build so tabs reload from URLs: the owner's
case after every new zip); "warm" = the next start. Probe: startup.ps1 polls the window with
WM_NULL (SendMessageTimeout 100 ms) from process start; the new build also logs phases
(`SARKO_LOG=startup=debug`).

| | window answers | longest unanswered | first frame | GPU renderer |
|---|---|---|---|---|
| before, cold | 1980-2084 ms | 1569-1639 ms | ~1490 ms | blocks UI (1.1 s) |
| before, warm | 511-978 ms | 0-166 ms | | |
| after, cold (new exe) | 1083 ms | 126 ms | 406 ms | ready 1.1-1.5 s, off-thread |
| after, cold (profile only) | 188 ms | 124 ms | 108 ms | ready 1.1 s |
| after, warm | 186 ms | 0 ms | 98-106 ms | ready 0.9 s |
| after, same-build snapshots (6 hibernated) | 185 ms | 0 ms | 98-100 ms (restore 1.1 ms) | ready 0.9 s |

Phase breakdown before (cold): profile 34 ms, font pack 38, prewarm 306 (first start of a new
exe; 29 ms on the next), window 315, renderer 1437 (DXC extraction + D3D12 adapter/device +
vello pipelines, compiled with DXC on every start: ~0.9 s even warm), session restore 1473,
first frame 1486. Session restore itself is 1-36 ms (background tabs were already lazy:
hibernated or Blank until shown; the active one loads/revives).

Changes:
- The GPU window renderer opens on a helper thread (`Renderer::open_window_async`,
  render/device.rs `PendingGpu`); the browser paints with the CPU renderer from the first
  frame and swaps when `poll` returns it (the loop polls at 16 ms while pending). On failure
  the CPU renderer stays (ponytail: no offscreen-GPU+readback fallback on that path).
- vendor/minifb `sarko_forget_buffer`: WM_PAINT blitted a pointer into the CPU frame, which
  the swap frees.
- GPU crash guard bug: the gpu-starting marker was removed only after 3 s of *presented*
  frames; the event-driven loop stops presenting when idle, so a start that went idle, or a
  quick open and close, left the marker and the next start disabled the GPU for that build
  ("previous run ended during GPU start-up"). Now: cleared 3 s after start once the GPU
  renderer runs (checked every loop turn), on a clean exit, and when there is no GPU.
- Log lines: `startup: first frame N ms (cold|warm)` (process creation time to the first
  present, `common::since_process_start_ms`), `startup: GPU renderer ready at N ms`,
  `session: restored N tabs (M hibernated) in X ms`; phases at debug. cold = first start of
  this exe on the profile (`<profile>/last-build`).
- Not changed: prewarm (300 ms only on a new exe's first start, before the window exists,
  so no hang); orphan cleanup, cookie/history loads, network start and SM init are each a few
  ms (inside "app" 14 ms and "session" 5-36 ms).
- bench --quick --only boot (new): frames boot 364 ms median (first 488), simple 0 docs; this
  change does not touch the per-document boot path.

## 3. Update UI (2026-12-25)

Owner report: updates seemed not to work (they did, but checked once per start and showed
almost nothing). update.rs now keeps a `Status` (idle, checking, up to date, downloading %,
ready, failed), checks 20 s after start, then every 4 h and on "Check for updates". The setting
"Automatic updates" stops only the timed checks. Settings > About shows version, status and the
button; a ready update adds an "Update" pill to the toolbar and a menu entry. "Restart to
update" saves the session, starts the exe with `--restarted` (waits up to 30 s for the profile
lock, restores the session whatever the startup setting) and exits. Development builds say they
do not update.

Not verified: a real download and restart with a release build (needs SARKO_RELEASE_TAG set to
an old tag, SARKO_PORTABLE=1, a scratch SARKO_DATA).

