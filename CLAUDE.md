# CLAUDE.md -- instructions for AI agents working on sarko

sarko is a browser engine whose defining feature is **instant tab hibernation**: each tab's
entire state lives in one fixed-address memory arena that is written to disk and revived by
memory-mapping it back, possibly in a different process, in a few milliseconds.
Secondary goals: low memory, low CPU. Everything else is negotiable; this is not.

Read before changing anything non-trivial: `README` (overview), `tasks/roadmap.md` (stages and
status), `tasks/backlog.md` (everything open), `tasks/handoff.md` (current lead state),
`tasks/blitz-statics.md` (global-state hazards), `tasks/snapshot-format.md`. Each stream has its
own `tasks/<stream>.md`; read the one you touch.

## Layout
- `src/` -- root crate `sarko` (library): the arena (`arena.rs` + `arena_os/` per OS, shared by
  everything), network (`net.rs`) and `prelude.js`; its tests prove cross-process hibernation
  without a JS engine.
- `spikes/blitz-arena/src/js.rs` + `js_sm/` -- the JS engine: SpiderMonkey only
  (tasks/js-engine.md; QuickJS was removed 2026-12-15).
- `spikes/blitz-arena/` -- the current engine and apps: `engine.rs` (tabs as arenas),
  `jsdom.rs` + `platform.js` (DOM for JS), `render.rs` (GPU/CPU renderer, outside arenas),
  `input.rs`, `embed/` + `bin/sarko_host.rs` + `embed-js/` (embedding API for Panes),
  `bin/browser.rs` (tabbed browser), `bin/bench.rs`, `bin/corpus.rs`.
- `spikes/v8-arena`, `spikes/spidermonkey-arena`, `spikes/qjit` -- separate workspaces (excluded).
- `vendor/` -- patched third-party crates wired via `[patch.crates-io]` in the root
  `Cargo.toml`. Every change is marked `// sarko patch:` with the reason.

## The hibernation invariants (breaking these corrupts tabs silently)
1. All of a page's state is allocated inside its tab arena. Page work runs inside
   `Arena::enter(|| ...)`; the global allocator routes allocations by the thread's current arena.
2. Nothing inside an arena points outside it, except into the exe image and pinned regions (font
   pack at 0x0F00_0000_0000; page-thread stack at 0x0E00_0000_0000; statics arena slot 0, sealed
   after prewarm). Windows links with ASLR: the base holds for a boot, and a revive after it moved
   rebases image pointers (src/arena_rebase.rs, tasks/aslr.md). Never store image addresses in
   a form the rebase cannot see (unaligned in data, hashed, offset-encoded).
3. Snapshots happen only at quiescent points: no page code on any stack, all page threads parked.
4. OS/device resources (GPU objects, decoded-image caches, glyph caches, sockets, file mappings,
   threads, COM objects) live outside arenas and must be rebuildable after revive.
5. No lazy global initialised inside a tab arena; no process-global cache that captures arena
   memory; no process-global random seed or counter that arena data depends on unless it is
   pinned or saved with the snapshot.
6. Values copied out of an arena for use outside must be copied on the system heap
   (`arena::outside(|| ...)` / `outside_copy`), and arena strings must be dropped inside.

### Hazard checklist for every new dependency or global
Lazy statics (LazyLock/OnceLock/lazy_static/thread_local), process-global seeds and id counters,
OS handles/COM objects/file mappings stored in data structures, function pointers into system
DLLs, thread pools (worker allocations land on the system heap). Grep the crate for these before
adding it; record findings in `tasks/blitz-statics.md`.

### Proving it
- `Arena::audit()` lists pointers leaving an arena. Heap and named-file hits are real bugs; DLL
  hits can be stack garbage in struct padding.
- Same-process revive passing proves nothing about globals. Every engine feature needs a
  **cross-process** revive check (spawn the test exe as a child; see `arena::tests`,
  `src/e2e.rs`, `browser --selftest`).

## Gates before you say "done"
Run `scripts/check.sh` (or the individual commands it lists). Minimum:
- `cargo test -p sarko` -- all pass (arena, snapshot v3, cross-process e2e).
- `browser --selftest` -- cross-process session restore pixel-identical for example.com and
  Wikipedia (HN differs by design; see tasks).
- `browser --selftest --jstest` -- all PASS, no FAIL (44 checks today).
- Stream selftests when touched: `--media`, `--forms`, `--anim`, `--interaction`, `--process`,
  `--jsrevive`; `sarko-host --selftest`.
- For engine, render, JS or snapshot changes: `bench --quick` and compare with the last report
  (`bench --compare <old.json>`). See performance rules below.
- If a gate cannot run, say so explicitly with the reason. Never claim a pass you did not see.

## Performance rules
- sarko's claims are numbers; changes that touch hot paths must be measured, not assumed.
- Budgets (regressions beyond these need an explicit justification in the commit message):
  revive time +20%, hibernate time +20%, snapshot size +10%, per-tab arena size +10%,
  frame time +15%, idle CPU any increase, JS benchmark scores -5%.
- Measure with release builds only. Note machine load (other builds running skews numbers by
  10-30%); repeat and report medians.
- Keep benchmark suites split by concern (hibernation, memory, load/render, JS, idle CPU) and
  runnable individually so a change can be measured in under two minutes. New features add a
  bench case in the suite they affect.
- Report snapshot numbers on exFAT (E:, worst case: no sparse files) and NTFS when relevant.

## Code health
- **File size:** aim for files under 500 lines; anything over 800 lines must be split along
  responsibilities before adding more (one module per concern: e.g. allocator / snapshot /
  audit / win32 for the arena). Tests may live in a sibling `tests.rs`. Current offenders are
  tracked in `tasks/code-health.md`.
- **One source of truth:** never copy a module into a spike; include it with
  `#[path = "..."] mod x;` or depend on the crate. Never duplicate constants or op numbers;
  shared tables (e.g. JS native ops) live in one place.
- **Simplicity first:** the smallest change that is correct. No speculative abstraction, no
  config for values that never change. Mark deliberate shortcuts with `// ponytail:` naming the
  ceiling and the upgrade path.
- **Unsafe:** every `unsafe` block states the invariant it relies on in a comment unless it is
  a trivial FFI call. Raw pointers into arenas never outlive the arena's mapping.
- **Errors:** no `unwrap()` on I/O, network or user input in engine/app code; panics in
  `extern "C"` callbacks abort the process (wrap with `catch_unwind`, see `js.rs`).
- **Comments** explain why, not what. Keep module docs at the top of each file current.
- **No emojis** anywhere. **No AI attribution** in code, comments, docs or commits.
- Verify library APIs against the source in `~/.cargo/registry` or current docs (context7);
  do not guess signatures.

## Documentation (required)
- Every stream keeps `tasks/<stream>.md` current: what was done, measured numbers, decisions
  and why, how to reproduce, and what remains. Deferred work (e.g. several JS runtimes per
  process) gets its own section with blockers, code locations, patches and test plan, so it
  can be resumed without rediscovery. `tasks/backlog.md` links every stream.
- Patches and experiment inputs that matter live in tracked folders (not .verify/ or other
  ignored paths).

## Working style for agents
- File ownership matters when several agents run at once: edit only the files your task
  owns; for anything else, write the needed change in your task file. Re-read code right
  before editing; keep edits small and localised in shared files (`engine.rs`, `Cargo.toml`).
- Use the Edit tool for any edit containing backslashes (inline sed/python heredocs mangle
  escapes on this machine).
- Never send synthetic mouse/keyboard input to the desktop or touch the user's windows; the
  user works on this machine. Prefer headless modes (`--selftest`, `--probe`, offscreen
  renderer). Screenshots of our own windows are fine.
- The user may be running `target/release/browser.exe` (locked); the fresh binary is in
  `target/release/deps/browser-*.exe`. Do not close the user's window without being asked.
- The main tree at E:/Software/sarko stays on one branch: agents run scripts from it, and on
  Windows a branch switch cannot replace files other processes hold open (they end up
  delete-pending and inaccessible). Move branch refs with `git branch -f` / `update-ref`, never
  `git switch` there while agents are running.
- Git: only the lead commits. Conventional commit messages, one logical change per commit,
  no attribution trailers. Never push, rebase, reset or switch branches without an explicit
  request.

## Building without blocking other agents
- Current mode (since 2026-12-14): the build VMs are off and parallel agents are paused to spare
  the HDD; the lead works through the streams serially with one build queue
  (`CARGO_TARGET_DIR=E:/Software/sarko/target-agents/lead`). When agents run again, the rules
  below apply.
- Several agents build at once; a shared `target/` serialises everyone on Cargo's lock. Each
  agent uses its own folder: `export CARGO_TARGET_DIR=E:/Software/sarko/target-agents/<stream>`
  and limits jobs: `export CARGO_BUILD_JOBS=4`.
- Type errors: `cargo check` (seconds), not a full build. Build only to run something, and
  batch: make a set of related edits, check once, then build and test once. Never rebuild
  to re-verify a one-line change; never build in a loop while waiting for something.
- Functional tests: `--profile fast` (incremental, binaries in `<target>/fast/`).
  Benchmark numbers: `--release` only (incremental builds skew performance).
- The shared tree must compile at all times: other agents and the user's preview build from
  it. Land work in compiling steps; stub or `#[cfg(any())]` unfinished parts; never leave a
  broken edit in place while you go off to build or test.
- Never kill processes by image name (`taskkill /IM cargo.exe`, `pkill`): it kills other
  agents' builds and the user's programs. Kill only a PID you started yourself.
- Run builds and tests in the foreground (timeouts up to 10 minutes; rerun to continue, the
  incremental state is kept). Do not start a build in the background and wait for a
  notification: background notifications do not reliably wake agents, which then sit idle.
- Cleanup: when a stream's agent has finished and its work is committed, the lead deletes
  `target-agents/<stream>` (and spike `target/` folders nothing else needs). Agents do not
  delete shared folders themselves.
- Do not use lld on Windows until its /MAP output is verified against js_sm/statics (the
  statics layout parses the linker map).

## Shared registries (one place each)
- Arena header user words (`src/arena.rs`, 8 words): 0 atom table, 1 ID counters, 2 forms,
  3 web APIs, 4 SpiderMonkey world, 5 WebGPU/WebGL (src/gpu), 6 snapshot stamp (session.rs), 7 free. Claim a word there, never reuse one.
- JS native op numbers: the dispatcher in `jsdom.rs` (media 200-299, dnd 800-819, observers 820-839, encoding 840-849, editing 850-899,
  shadow-dom 900-919, bindings 920-959, gpu-apis 960-1099, cssom 1100-1119, devtools 1120-1139, fonts 1140-1149, compression 1150-1159,
  animations 1160-1169, input 1170-1179, html-semantics 1180-1199, fullscreen 1200-1209, recaptcha 1210-1219, webcrypto 1220-1229, session 1230-1239, xpath 1240-1249, webaudio 1250-1269); never duplicate.

## Releases
- Alpha channel: GitHub prereleases tagged `alpha-YYYYMMDD-N`, made by
  `scripts/release-alpha.sh` (builds, embeds the statics layout, gates the packaged exe, zips it). **Only when the owner explicitly
  asks for a release.** `--dry-run` packages without publishing. A release never pauses other
  work: it builds a pushed commit in its own worktree and target dir, in the background.

## Commands
```
cargo test -p sarko                                         # root crate tests
cargo build -p blitz-arena --release --bin browser          # browser
target/release/browser.exe [--fresh] [url...]               # run (GPU; SARKO_RENDER=cpu|legacy,
                                                            #  SARKO_PROCESS=1, SARKO_SCALE=1.5)
target/release/browser.exe --selftest [--jstest|--probe <url>]
cargo build -p blitz-arena --release --bin sarko-host       # embedding host
target/release/sarko-host.exe --selftest
node spikes/blitz-arena/embed-js/test.mjs                   # embedding client (also bun)
cargo build -p blitz-arena --release --bin bench && target/release/bench.exe --quick
scripts/check.sh                                            # all gates
```
Environment: Windows 11, Rust 1.99.1 x86_64-pc-windows-msvc (rust-toolchain.toml; SpiderMonkey's
prebuilt mozjs is an MSVC library) with VS 2022 Build Tools; clang 23; E: is exFAT (no sparse files, no symlinks); `SARKO_DATA` overrides
the data folder. MSVC bins land in `target/<profile>/deps/<name>.exe` (no hash) with a linker map
next to them that the SpiderMonkey backend reads at startup.
