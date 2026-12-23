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
  image input js media net page-console probe process prof render session startup telemetry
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
- Page console (`jsdom::log`, also uncaught page errors) is area `page-console`, off in release.
  Env-gated traces (SARKO_LOG_FETCH, SARKO_MEDIA_LOG, SARKO_FRAME_TRACE, ...) log at info:
  in a release window add `SARKO_LOG=info` (or `render=info`, ...) to see them.
- Crashes: the panic hook and the SEH filter write `panic at file:line (thread): msg` and a
  symbol-only backtrace (`logging::short_backtrace`, no paths) to the log; crash.log keeps one
  line per crash (`<unix time> panic <file:line>` / `exception <code> at <addr>` / `gpu startup`)
  for telemetry. SpiderMonkey's reporter (js_sm/world.rs) uses `logging::crash_line` (try_lock,
  falls back to stderr).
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
