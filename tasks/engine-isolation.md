# Engine isolation: chrome as just another embedder

Owner's ask (2026-12-30): an engine isolated like Chromium's, portable and embeddable, with the
browser chrome using the public API like any embedder, so another browser can be built on it.
Read-only review of the code, nothing measured. Complements tasks/engine-split.md.

## Today
The chrome is its own struct but drives `engine::App`, whose fields are all public, not
`api::Engine`. Rough text counts (selftests excluded): chrome 150 raw field accesses and 84 other
internal modules; browser.rs 79; sarko_host.rs and embed/ 62. The gate in check.sh only rejects
`.tabs`, `.root()`, `.arena()`, `State::` in chrome/.

## Phase 1 "Seal": done 2026-12-31

- One constructor, `App::new(files, statics_fp, dir, w, h)` (src/api/host.rs); browser, API,
  content process, bench and corpus use it.
- The chrome and bin/browser.rs set App values through methods (src/api/host.rs).
- Telemetry is a hook (src/stats.rs); only the browser installs a sink.
- `CHROME_H` is in chrome/; `Insets` default to zero and whoever has a toolbar sets them.
  `ipc::content::main` takes the toolbar height from its binary.
- Behaviour: one intended change for embedders (sarko-host, canvas host): no 84 px phantom
  toolbar, so page `screenY` and the dnd/inspect offsets no longer add it.
- Gate (scripts/check.sh): no field writes; no `crate::chrome` or `crate::telemetry` in engine
  code; raw reads are counted and may only go down.

| In chrome/ and bin/browser.rs (selftest files excluded) | Before | After |
|---|---|---|
| Lines writing App fields (chrome) | 73 | 0 |
| Lines writing App fields (browser.rs) | 51 | 0 |
| Tab state in browser.rs (`tabs`, `root()`, `arena()`, `State::`) | 56 | 56 |
| `app.renderer` in browser.rs | 29 | 25 |
| `app.renderer` in chrome/ | 11 | 11 |

Left, not gated: the raw reads above (most `tabs` uses are in browser.rs's inline selftest, so
moving that out is the cheap next step); reads of other fields (`active`, `w`, `h`, `dir`);
writes in browser_parts/ selftests, sarko_host.rs and embed/; App fields are still `pub`.
## Blockers to a library
- One crate holds engine, chrome, updater, installer, telemetry and selftests.
- Path patches, `/MAP`, `--wrap`, `-no-pie` and delay-load flags do not reach an outside crate.
- The engine assumes it is the exe (linker map via current_exe, GetModuleHandleW(NULL)): ship a
  statically linked Rust crate plus sarko-host for other languages, not a DLL.
- One engine per process: allocator, hash seed, pinned page thread, global policy and waker.

## Phases (each compiles, passes gates, can be released)
1. Seal: one `App::new`; methods instead of chrome_dirty/status/w/h/overrides/idle_after;
   telemetry as a hook; CHROME_H moves to chrome (default inset 0); extend the gate to
   bin/browser.rs and app.renderer with a shrinking allowlist. 600-1000 lines, low risk.
2. Split crates: sarko-engine, sarko-browser, a build-helper crate for link flags, an `internals`
   feature for selftests/bench, an example outside the workspace. Medium-high risk (linker map,
   IAT hooks, release script; run cross-process revive and the moved-exe test).
3. Window target in the engine: surface, render thread, pacing, scroll, present. 1500-2500
   lines, high risk; keep the old loop behind a switch for one release.
4. Process per tab by default (process2.md section 9). Independent of 2 and 3.
5. Portability: one platform module, Linux then macOS; media and DevTools optional.

Skip: C ABI, DLL, plugin layer.

## Speed (unmeasured guesses)
Phases 1, 2 and 5 change nothing the user feels. Likely causes of slowness, likeliest first:
page JS shares the chrome's thread; any chrome hover rebuilds bar and popups
(chrome/mod.rs:435-494); hibernation and GC run on that thread; input drains one button change
per turn (ui_window.rs:284-292). Phase 4 fixes the first (3001 ms vs 3 ms loop turn in
process2.md section 8, about +94 MB for five tabs). Measure hover-to-present and
click-to-present on the owner's laptop before changing the chrome.
