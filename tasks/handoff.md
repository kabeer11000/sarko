# Lead handoff (resume point)

Last updated 2026-12-13 ~24:00 (+05:00). If the lead session ends, resume from here.

## How work is organised
- Main tree E:/Software/sarko stays on `master` (never switch branches there). Each stream has a
  worktree E:/Software/sarko-wt/<stream> on branch `agent/<stream>`; agents never run git, the
  lead commits, merges master into the agent branch (in its worktree), gates, then merges into
  master and pushes `master` + `integration` (integration = master, used by VM gate builds).
- Backup: `bash .verify/snapshot-all.sh` (wip-commits every dirty worktree on its branch and
  pushes all branches). Remote: github.com/kabeer11000/sarko.
- Gates on a VM: `bash scripts/vm-build.sh <stream> '& .\scripts\vm-gates.ps1'` (GATE lines).
  Build VMs sarko-vm1..5 shut down 2026-12-14 01:00 (+05:00); afterwards build locally per
  CLAUDE.md (own CARGO_TARGET_DIR, 4 jobs; E: is a slow HDD).
- User preview: target/release/browser.exe (+ browser.map for SpiderMonkey builds, must come
  from the same build). Close the user's window only via PID of target/release/browser.exe,
  copy, relaunch.

## Mode since 2026-12-14 01:10
VMs are off. The user asked to stop the parallel agents (HDD thrash) and have the lead do the
streams' work serially with one local build queue: CARGO_TARGET_DIR=target-agents/lead,
CARGO_BUILD_JOBS=4, MSVC toolchain (rust-toolchain.toml). Agent worktrees keep their wip
branches (backed up); resume a stream by reading its worktree diff vs master and its task file.

## State of master (after 2e58a01)
Also merged since: SpiderMonkey default (jsengine), process per tab (opt-in SARKO_PROCESS=1),
CSS animations/transitions/WAAPI (animations).

## Earlier state of master (0bdd9ab)
Merged: arena + snapshot v3, Blitz in arenas, GPU renderer, embedding v2, interaction, render
memory, web components (modules, custom elements, shadow DOM, MutationObserver), media
(video/audio/MSE, default on), process per tab code (ipc, not yet used by browser.rs),
networking (reqwest HTTP/2, cache, streaming + binary bodies), web APIs (canvas, storage,
IndexedDB, WebSocket/SSE, workers, Intl), first-load gate, CSS effects (filters,
backdrop-filter), forms/navigation/logins, e2e audit fix, multitasking plan
(tasks/multitasking.md). Default engine on master is still QuickJS (GNU toolchain).

## Pending merges
- agent/jsengine (2c74a0e): SpiderMonkey default (MSVC toolchain via rust-toolchain.toml),
  watchdog, arena user words 0..7 map (4 = SM world), conform.js environment layer. Merge
  into master once its gates pass (selftest, jstest 13, jsrevive, sarko-host). After that,
  every worktree needs MSVC (local machine has VS 2022 Build Tools; VMs 2-5 were being
  installed via .verify/vm-msvc.ps1).

## Running streams (task files in tasks/)
| stream | task | notes |
|---|---|---|
| jsengine | SM default, BotGuard env (YouTube PO token), SM memory | js-engine.md |
| webcomponents | GitHub repo page "Unable to load page", YouTube feed/watch memory, shadow events | web-components.md |
| media | video flashing, paint order, IntersectionObserver, idle wakeups | media.md |
| process | browser.rs switch-over to process per tab, grouping policy | process-model.md |
| networking | first-load network speed: streamed HTML, priorities, preconnect, bfcache | networking.md |
| layout | top-30 corpus vs Edge, z-index/stacking (panes header), Google shadows | layout-corpus.md |
| webstd | event loop, DOM APIs, WPT harness, DDG window.parent + chunk loading, oee.procheck.io | web-standards.md |
| renderperf | frame timing, scroll, effects caching | render-perf.md |
| animations | CSS transitions/animations/WAAPI, panes entrance animations | animations.md |
| clicks | sidebars/menus on Wikipedia/YouTube/GitHub, label/details/dialog | clicks.md |
| chromeui | browser UI polish, diagnostics/console panel | chrome-ui.md |
| text | DPI awareness (root cause of blur at 125%), glyph quality, reflows | text-rendering.md |
| iframes | scripted iframes, realms, cross-origin, hibernation | iframes.md |

Bench baseline: .verify/bench/master-fe7f899/report.json (vm4, release, QuickJS).
Open user reports: GitHub repo page error, YouTube feed/video, video flashing, z-index on
panes.kabeers.network, clicks not opening sidebars, blurry text (DPI), DDG errors.
