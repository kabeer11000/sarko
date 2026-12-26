# sarko master plan (updated 2026-12-14, evening)

Single source of truth for finishing fast. Where an older task file disagrees, this file wins
until the lead edits it. Stream details live in tasks/<stream>.md; the embedding track in
tasks/embedding-api-plan.md. Nothing was built or run for this plan; numbers are copied from
the task files named next to them.

Owner's goal: every site feature works with no shims; drag and drop; ~95% WPT per shipped
directory; stable; hardened; hardware accelerated; Windows and Linux; exceptional performance
and accuracy; multi-threaded renderer and compositor; devtools; **embeddable with the lightest
RAM/CPU footprint, with the host in control of a lot**; native APIs except algorithmic specs
(Streams); do not thrash the HDD.

Contents
1. Current state
2. Milestones M1..M6 (durations, streams, ownership, exit gates)
3. Embedding track (summary; details in tasks/embedding-api-plan.md)
4. Performance and efficiency rules per milestone
5. Next-agent queue (launch without re-planning)
6. Agent strategy and build capacity (with and without the VM)
7. Architecture decision: native APIs and WebIDL bindings
8. Feature inventory
9. WPT at scale
10. Risks and open questions
11. Sources

---------------------------------------------------------------------------------------------

## 1. Current state (master bb54ceb)

Landed today: snapshot format v4 (in-place re-hibernate 8-12x faster, release on a background
thread, kept snapshot handle; snapshot-perf.md), retained page layers P3 step 3 on by default
(`SARKO_LAYERS=0` = old path; perf-plan.md), fetch Response/Request/Headers per spec with real
header lists (fetch/ 644/847 on master), encoding label fix (encoding 3604/3729), arena.rs split
(731 lines + arena_snapshot/audit/release/shared/tests). The Windows exe cross-builds on the
Linux VM (cargo-xwin, lld-link; PE without DYNAMIC_BASE, image base 0x140000000, linker map
parses, all gates pass on the VM-built exe; agents-vm.md, build-vm.md).

Running agents: wpt-infra, bindings (generator + pilot + `bench --only dom`), dnd, linux-port
(Phase 0), streams (re-merging master; streams/ 688/688, fetch/ 722/859 on its branch; fetch.js
split out of platform.js), perf fork (render follow-ups).

Known breakages and debts that block the core promise:
- **mdn cross-process revive crashes** in the child (SpiderMonkey/ICU formatting; likely a
  process global reachable from the arena). Same-process is pixel-identical. Invariant 5
  hazard; queue item Q1.
- Retained layers cost +0.5-0.8 ms main-thread per frame on every page (wikipedia 7.23 ->
  8.94-9.73 ms main-thread, above the +15% budget); unchanged items still record and replay.
  Perf fork owns it (Q5).
- Child first paint after revive 30-45 ms (cold renderer caches), revive right after hibernate
  waits for background unmap (1-3 ms).
- Over 800 lines: jsdom.rs 1687, embed/mod.rs 1405, platform.js 1348, engine.rs 1141, input.rs 977.
- Stale worktrees with unmerged wip commits: agent/clicks (1), agent/media (1),
  agent/networking (3), agent/webcomponents (2); snapshot-perf worktree is merged. Lead
  triages (merge or drop) and deletes them.

Areas at a glance (details in section 8):
- Hibernation: v4 snapshots; example 8 MB, Wikipedia 36 MB; revive 0.2-0.6 ms idle, re-hibernate
  2-12 ms; warm process revive 3-8 ms. Open: decoded images in the arena (B9), saved last
  frame, cold revive, warm hibernation.
- JS: SpiderMonkey default (Octane ~29x QuickJS), JIT survives cross-process revive; per-tab
  memory high (5 tabs 1.0 GB vs 330 MB QuickJS, before the nursery cap; re-measure).
- DOM: one `__n(op)` dispatcher; WebIDL generator in progress. WPT whole manifest 5206/5917
  before fetch/streams growth.
- Render: vello/wgpu, render thread, retained layers, GPU filters; CPU fallback. No GPU in
  content processes.
- Interaction: no DnD (in progress), Selection API stub, no contenteditable, no IME.
- Process model: opt-in `SARKO_PROCESS=1`; sandbox AppContainer + win32k lockdown / Linux
  namespaces + Landlock + seccomp (tasks/sandbox.md); sarko-host not on it.
- Embedding: protocol v2 (embed-protocol.md); host CPU-rasters on its UI thread and GDI-blits
  into a child HWND; no text input in the host; no offscreen frames; no C client.
- Platforms: Windows; Linux Phase 0 in progress on the VM.

---------------------------------------------------------------------------------------------

## 2. Milestones

Durations are calendar estimates at the current throughput (5-6 agents with the VM, 3 without),
to re-estimate at each milestone exit. Every milestone ends with all earlier gates still green.
Shared files belong to the lead: engine.rs, jsdom.rs (dispatcher), input.rs, browser.rs,
src/net.rs, src/arena*.rs, Cargo.toml, .cargo/config.toml, rust-toolchain.toml, CLAUDE.md,
platform.js/prelude.js outside the section a stream owns. A stream that needs a change there
writes the exact hook lines into its report; the lead applies them (one commented line each).

### M1: foundations (now -> ~2026-12-24, 1.5 weeks)

| stream | owns | work | exit |
|---|---|---|---|
| merge (lead) | branches, gates | merge streams (688/688, fetch.js split), snapshot-perf and retained layers (done today), wpt-infra/bindings/dnd/linux-port as they finish; triage stale branches | master holds all M1 work; stale worktrees deleted |
| wpt-infra (running) | webstd/wpt.rs -> webstd/wpt/**, tests/wpt/**, scripts/wpt/**, tasks/conformance.md, new webstd/testdriver.rs | upstream `wpt serve` on the VM (tunnel to Windows) or local Python without the VM; `SARKO_HOST_RULES` + `SARKO_EXTRA_CA` (net.rs lines via lead); testdriver (click, send_keys, actions, bless, set_permission) over App methods; reftest mode (CPU renderer, fuzzy); upstream MANIFEST.json for selected dirs; expectations files; sharding on the VM | .py tests of fetch/ and xhr/ run; one reftest dir (css/css-flexbox) produces numbers; expectations gate "no subtest regresses" in check.sh; per-dir table in conformance.md |
| bindings (running) | tools/webidl-gen/**, spikes/blitz-arena/webidl/**, src/bindings/**, js_sm class registration, js_quickjs.rs + csrc/shim.c class registration, bench_parts/dom.rs | section 7.3 step 1: generator, Node/Element/events pilot behind `SARKO_BINDINGS=gen`, `bench --only dom` | dom microbench both settings and both engines recorded; jstest + jsrevive green on both settings; `webidl-gen --check` in check.sh |
| dnd (running) | src/dnd/**, webstd/dnd.js; hook lines in input.rs and browser.rs via lead | HTML DnD processing model, DataTransfer/items/files, drop effects, drag image; OS drop target/source (OLE) in the broker; DnD routed through `api::policy` hooks once E1 exists (default: allow, files from the OS) | new `--selftest --dnd` incl. file drop from a fake source and cross-process revive mid-drag-page; html/editing/dnd >= 80% with testdriver |
| perf fork (running) | render*.rs, vendor/vello, vendor/blitz-paint, vendor/anyrender* | layers follow-ups: hash recorded commands (no replay for unchanged items), pooled views, skip composite when unchanged | main-thread frame within +15% of layers-off on every bench render page; scroll frames gpu ms kept |
| linux-port (running) | src/arena_os_*.rs (or src/arena/os/**), platform seams it creates, scripts/linux-vm/**, Linux sections of .cargo/config.toml (lead reviews), cfg gates in window-only files (listed in its report) | platform-ports.md Phase -1 remainder + Phase 0 | Phase 0 exit gates (platform-ports.md A): `cargo test -p sarko`, `--selftest`, `--jstest`, `--jsrevive` (QuickJS) on Linux; Windows gates unchanged |
| planning | tasks/master-plan.md, tasks/embedding-api-plan.md | E0 (this) | lead approves |

M1 exit gates: check.sh; `--jstest` on SM and QuickJS; `--jsrevive`; `--process`; `--media`;
`--anim`; `--interaction`; `--forms`; `--iframes`; `--dnd`; `sarko-host --selftest`; WPT
expectations: no subtest regression, streams/ 688/688, fetch/ >= 720, data-urls 154/154,
encoding >= 3604/3729; Linux Phase 0 gates; bench --quick compared (layers overhead fixed or
justified); **no known cross-process revive crash on the bench sites (mdn fixed, Q1)**.

### M2: native DOM, interaction depth, embedding API (3-5 weeks)

| stream | owns | work | exit |
|---|---|---|---|
| bindings | src/bindings/**, generator; deletes jsdom.rs DOM arms and prelude/platform sections as interfaces move (lead approves each) | section 7.3 step 2: Node, Element, Document, CharacterData, reflected attributes, DOMTokenList, CSSStyleDeclaration, DOMRect + layout queries, URL, TextEncoder/Decoder; flip `SARKO_BINDINGS` default | dom/nodes, html/dom reflection >= 90%; encoding >= 95%; url >= 98%; dom microbench >= 3x M1 baseline (target); boot JS per tab smaller |
| cssom | webstd/cssom/** (Rust), vendor/blitz-dom cssom patches | getComputedStyle on resolved style incl. non-rendered, sheets/rules, matchMedia live, cssom-view | cssom >= 85%, cssom-view >= 80% |
| editing | new src/editing/** (lead first splits input.rs into pointer / keyboard+editing / focus) | Selection + Range over Blitz selection, contenteditable basics, execCommand subset, clipboard events + async Clipboard (policy hook), keyboard scroll of overflow boxes, select popup, IME (TSF) first pass | selection >= 80%, clipboard-apis >= 80%, uievents >= 85%, pointerevents >= 80% |
| observers | webstd/dom.js observer parts, new webstd/perf.js, event-loop rendering steps (hook in engine.rs via lead) | IO/RO timing in rendering steps, rAF on the frame clock, PerformanceObserver, user/resource/navigation timing, hr-time | those dirs >= 90% |
| embed-core | src/api/**, embed/**, bin/sarko_host.rs, embed-js/** | embedding E1 + E2 (embedding-api-plan.md 7) | E1/E2 exit gates |
| perf | render*.rs, vendor render crates | A3 event-driven loop, B9 decoded images out of arenas (shared image store), P4.1 NV12 video texture, saved last frame per tab | idle wakeups 0 with all tabs hibernated; snapshot size down on image-heavy pages; video frames do not dirty the page; first frame after revive < 16 ms |
| linux | Linux files as in M1, js_sm/os/elf.rs | Phase 1 (SpiderMonkey on Linux) | `--jstest`, `--jsrevive` (SM) on Linux; WPT runs on the Linux build next to wptserve |

M2 exit gates: M1 gates; per-dir targets above; first css reftest baselines (flexbox, display,
box, backgrounds); embed E1/E2 gates; Linux Phase 1 gates; bench within budgets.

### M3: process model default, security, workers, storage, footprint (4 weeks)

| stream | owns | work | exit |
|---|---|---|---|
| process | ipc/**, bin/browser_parts/proc_mode.rs, bin/sarko_content.rs | GPU raster in the broker from scene encodings, brokered features (auth, pickers, downloads, clipboard, DnD), grouping per site, process mode default | `--process` with GPU; process mode default |
| embed-proc | embed/**, client-c/** | embedding E3 (host on process per view, lifecycle/storage/download groups, C ABI + Rust client) | E3 gates |
| sandbox | ipc/win.rs, ipc/linux_sandbox.rs, content-exe link flags (lead) | `.reloc`-less content exe + AppContainer, win32k lockdown, seccomp/namespaces/landlock, snapshot keyed MAC (if approved) | sandbox probe all denied; revive in AppContainer |
| websec | src/net/policy/** + hook lines in net.rs | CORS, ORB, CSP, mixed content, HSTS, Referrer-Policy, PSL + partitioned cookies, COOP/COEP, timer coarsening; every block decision goes through the network policy group | cors, CSP core, mixed-content, referrer-policy >= 85%; cookies >= 80% |
| workers | web/worker.rs, web/worker.js, web/thread.rs | workers on their own threads (tab slot, parked at freeze), module workers, SharedWorker, native structured clone | workers >= 85%, webmessaging >= 90%; cross-process revive with a running worker |
| storage | web/store.rs, web/idb.js, web/idb/** | native IndexedDB backend, partitioning, quotas, StorageManager; clear-by-origin for the embed storage group | IndexedDB >= 90%, webstorage >= 95% |
| lifecycle + template | src/lifecycle/**, src/tmpl.rs, multitasking.md | tab states, throttling, freeze, warm hibernation, keep-alive, budget manager, settings.toml (= api::Settings); tab template snapshots (section 7.4) | `--lifecycle` selftest; idle CPU and per-tab RAM targets; new-tab ms down |

M3 exit: M2 gates; process mode default with GPU; sandbox probe; footprint targets met or
justified; sarko-host in process mode.

### M4: media, graphics APIs, devtools, Linux desktop (4-6 weeks)

media (zero-copy P4.2, MSE typed-array append + WebM + eviction, WebAudio, WebCodecs);
gpu-apis (WebGPU on wgpu, WebGL2 subset, canvas 2D on GPU, OffscreenCanvas); devtools (CDP
subset in the broker, also tunnelled through sarko-host = E4); linux-desktop (Phases 2-4:
process + sandbox, X11/Wayland window + GPU, VA-API/PipeWire); embed E4 (shared textures).
Exit: mediasource >= 90%, media-elements >= 80%, webaudio >= 70%, WebGPU CTS subset, html/canvas
>= 85%, Playwright connectOverCDP smoke, `--media`/`--process` on Linux.

### M5: breadth to 95% and hardening (6-8 weeks)

Streams by remaining WPT gap (section 9.1): service workers + Cache API, Navigation API + bfcache,
accessibility (accesskit -> UIA, AT-SPI), web component gaps, CSS layout gaps found by reftests,
getUserMedia/WebRTC, permissions/notifications; fuzzing nightly on the VM; 24 h soak; test262
subsets; embed E5 (Linux presenters, Panes branch).
Exit: every curated directory >= 95% or an owner-approved exception; fuzzers clean 72 h; soak
without crash; footprint and frame targets held.

### M6: beta (2 weeks)

backlog.md "decent engine" definition met on the top-30 corpus on Windows and Linux; Panes hosts
sarko tabs through protocol v3; alpha releases only on owner request.

---------------------------------------------------------------------------------------------

## 3. Embedding track (summary)

Full plan: **tasks/embedding-api-plan.md**. Key decisions:
- The engine never loads into a foreign process (no-ASLR exe + arena allocator). In-process
  API (`src/api/`) only for Rust programs built with sarko's link rules (browser, sarko-host,
  content process); everyone else drives sarko-host through a client: JS (exists), C ABI
  client (`sarko_client.h`, JSON control + typed frames/input), Rust client.
- browser.rs becomes a client of `src/api/` like sarko-host: one engine API, the duplicated
  render/hit-test/click code in embed/mod.rs goes, and the host gets real text input.
- Host control through policy groups: navigation, network, permissions, downloads, dialogs,
  lifecycle/hibernation, input/clipboard/DnD, content settings, process model. Each hook is
  declarative (rules in the engine, zero per-call cost), sync (Rust embedders) or async (only
  when the host subscribes; timeout + default).
- Rendering targets per view: child window, shared memory with damage, shared GPU texture,
  headless. Host-driven frame pacing optional.
- Protocol v3 = v2 + capability negotiation + shared-memory side channels; protocol.rs is the
  one schema; d.ts and C header checked against it.
- Phases: E0 plan (M1, done), E1 API unification + send_input + stable snapshot keys (M2), E2
  shm frames + GPU raster in host + first policy groups + isolated world (M2), E3 host on
  process per view + lifecycle/storage/downloads + C/Rust clients (M3), E4 shared textures +
  CDP (M4), E5 Linux presenters + Panes (M5).

**Policy-hook rule (merge gate from M1 on):** every new engine feature that makes a decision a
host could want (permission, prompt, network, file, device, OS integration, lifecycle) calls
`api::policy` with a default and has a selftest case where a host override changes the
outcome. Until E1 lands `src/api/`, such features keep the decision in one function and name
it in their task file so E1 can route it.

---------------------------------------------------------------------------------------------

## 4. Performance and efficiency rules

Budgets (CLAUDE.md, apply to every merge): revive +20%, hibernate +20%, snapshot size +10%,
per-tab arena +10%, frame time +15%, idle CPU no increase, JS scores -5%. Release builds,
medians, machine load reported; exFAT E: and NTFS C: for snapshot numbers.

Global targets (GTX 1070 machine): main-thread frame < 6.9 ms on every bench render page,
scroll-only frames < 3 ms; idle CPU < 1 ms/s with 20 tabs (19 hibernated), < 5 ms/s with 20
live idle tabs; live tab <= 15 MB private (SM, fixture mix); empty content process <= 7 MB;
broker + GPU <= 100 MB; revive in-process < 1 ms, warm cross-process < 5 ms, first frame after
revive < 16 ms; Octane never -5%; Speedometer 3 tracked from M1.

Native vs JS (section 7): hot paths and byte movers native (DOM, attributes, CSSOM, layout
queries, URL, encoding, canvas, media, crypto, storage backends, workers); promise/callback
orchestration in boot JS as spec steps (Streams, fetch/XHR state machines, event dispatch,
IndexedDB request objects). Every move from JS to native reports before/after.

Per milestone, what must be measured and must not regress:

| M | new measurement | must hold or improve |
|---|---|---|
| M1 | `bench --only dom` both engines and both bindings settings; Speedometer 3 baseline; WPT wall time per shard; SM per-tab memory re-measured (owner's 5-tab session) | layers main-thread overhead within +15%; snapshot/revive numbers of snapshot-perf.md; build of the VM exe stays reproducible |
| M2 | dom microbench (>= 3x target), boot JS ms per tab, embed frame delivery ms and bytes per mode, input-to-frame latency, idle wakeups | Octane, frame times, per-tab arena (+10%), snapshot size (images out of arena should cut it) |
| M3 | process-mode footprint (broker, per content process, spare), tab creation ms with templates, idle CPU with lifecycle | all M2 numbers in process mode as well as in-process |
| M4 | video: decoder ms, main-thread ms per frame, dropped frames, copies per frame; WebGL/WebGPU call overhead | idle CPU with media paused = 0 wakeups; per-tab RAM |
| M5 | soak memory growth, fuzz exec/s | everything above on Windows and Linux |

Efficiency rules for the work itself: one source of truth (generated bindings delete hand
code in the same commit; protocol.rs is the only schema); lazy init of every subsystem; no new
thread per request/task (use the existing pools); measure before optimising.

---------------------------------------------------------------------------------------------

## 5. Next-agent queue

Launch in this order as a slot frees (section 6 for slot counts). Each agent reads CLAUDE.md,
tasks/agents-vm.md, this file and the inputs listed; works in E:/Software/sarko-wt/<name> on
branch `<name>`; reports per agents-vm.md "Report". Running now: wpt-infra, bindings, dnd,
linux-port, streams, perf fork.

| # | agent | launch when | owns | inputs | work | exit |
|---|---|---|---|---|---|---|
| Q1 | sm-revive | first free slot | js_sm/**, new tests for the case; blitz-statics.md findings written into tasks/js-engine.md for the lead | snapshot-perf.md "Open" (mdn crash repro: `bench --quick --only hib --sites mdn`), blitz-statics.md, js-engine.md | find the process global (ICU/fmt state) reachable from the arena after revive; fix by pinning, saving with the snapshot or re-initialising outside the arena; add the hazard to the audit | mdn child revive passes 10/10; `--jsrevive`, `--jstest` both engines; bench hib child column for all sites |
| Q2 | embed-core | when dnd or streams finishes | src/api/** (new), embed/**, bin/sarko_host.rs, embed-js/**; hook edits in engine.rs/input.rs/browser.rs listed for the lead | embedding-api-plan.md (E1, E2), embed.md "Engine changes needed", embed-protocol.md | E1 then E2 | E1/E2 gates (embedding-api-plan.md 7); sarko-host text input via send_input; restore after host restart |
| Q3 | editing | when dnd merges (input.rs split by the lead first) | src/editing/**, webstd/selection.js | section 8.1 rows Selection/contenteditable/clipboard/IME, interaction.md | M2 editing row | M2 editing exit |
| Q4 | observers | when streams merges (JS-heavy, light builds) | webstd/dom.js observer parts, webstd/perf.js; event-loop hook lines for the lead | animations.md (rAF), multitasking.md (throttling), WPT dirs | M2 observers row | M2 observers exit |
| Q5 | perf-2 (continuation of the perf fork) | when the perf fork reports | as perf fork | perf-plan.md (A3, B9, P4.1, saved last frame) | M2 perf row; then GPU raster hook for embed E2 | M2 perf exit |
| Q6 | bindings-2 (continuation) | when the bindings pilot merges and is faster | as bindings + approved deletions | dom bench numbers, WPT expectations | M2 bindings row | M2 bindings exit |
| Q7 | cssom | after Q6 lands Element + CSSStyleDeclaration bindings | webstd/cssom/**, vendor/blitz-dom cssom patches | animations.md (getComputedStyle), web-standards.md | M2 cssom row | M2 cssom exit |
| Q8 | linux-p1 (continuation of linux-port) | when Phase 0 merges; VM required | Linux files, js_sm/os/elf.rs | platform-ports.md Phase 1 | Phase 1 | Phase 1 gates |
| Q9 | wpt-triage | when wpt-infra merges with expectations | per directory: the JS/Rust files of that API (one directory family per agent, JS-only preferred) | conformance.md table | raise the lowest-scoring shipped dirs (html/webappapis, dom/nodes, FileAPI, xhr) | dir >= 90% with no regressions elsewhere |
| Q10 | process | M3 start (after Q2 E1 so the host and broker share `src/api/`) | ipc/**, proc_mode.rs, sarko_content.rs | process-model.md | M3 process row | M3 process exit |
| Q11 | websec | M3 start or when a slot is free and wpt-infra (W tests) works | src/net/policy/** | section 8.5, networking.md | M3 websec row | M3 websec exit |
| Q12 | lifecycle + template | after Q10 has process mode default | src/lifecycle/**, src/tmpl.rs | multitasking.md, section 7.4 | M3 lifecycle row | M3 lifecycle exit |
| Q0 | drop-quickjs | when bindings and linux-port land (owner decision 2026-12-14) | src/js_quickjs.rs, csrc/shim.c QuickJS parts, js.rs, SARKO_JS switch, web/worker.rs engine, root e2e tests, Cargo features | handoff.md drop-QuickJS note | delete QuickJS; workers, root-crate JS tests and anything else still on QuickJS move to SpiderMonkey or go | all gates SpiderMonkey-only; boot and arena size not worse |
| Q13 | crate-split | after bindings lands (overlaps jsdom.rs) | spikes/blitz-arena -> crates: engine core, render (render*.rs), media, js bridge (jsdom/js_sm/bindings), webstd JS + Rust, embed; Cargo workspace | code-health.md, build times in handoff.md | split so a change in one area recompiles and relinks less; no behaviour change; also takes the >800-line files apart | incremental release rebuild after a media or render edit measurably faster (record before/after on the VM); all gates |

Then M3 workers, storage, sandbox, embed-proc (E3), and the M4 rows in order.

---------------------------------------------------------------------------------------------

## 6. Agent strategy and build capacity

- **With the VM** (billed, temporary): at most 6 writers (lead + 5 agents, the perf fork
  counts). Builds and checks go to the VM (`scripts/linux-vm/run.sh`, agents-vm.md); at most 3
  concurrent builds there. The Windows exe is cross-built there and fetched with its map.
  Local machine: test runs only (GPU, media, sandbox gates one at a time), no local cargo
  builds by agents.
- **Without the VM**: at most 3 build-heavy writers locally including the lead, each with its
  own `CARGO_TARGET_DIR=target-agents/<stream>` and `CARGO_BUILD_JOBS=4`; JS-only agents
  (streams, observers, wpt-triage) iterate with `SARKO_BOOT_JS_DIR` against the lead's binary
  and do not count. Linux work pauses. WPT `.py` tests run against `wpt serve` under local
  Python (3.9 installed; wpt compatibility unverified) one directory at a time with the disk
  cache off; full and sharded runs wait for the VM.
- **Windows-only agents** (need GPU, Media Foundation, OLE, TSF, AppContainer): perf, media,
  dnd OS side, editing IME, sandbox, embed frames/textures. They still build on the VM.
- **Merge flow**: agents commit in their worktree on `<stream>`; the lead merges master into
  it, runs gates (VM for build + headless gates, local for GPU/media/sandbox), merges to
  master, pushes master + integration. Backup before usage limits (.verify/snapshot-all.sh).
- **Gates per merge**: check.sh; the stream's selftests; WPT expectations of touched dirs (no
  subtest regression); cross-process revive for anything touching engine state; bench for hot
  paths; policy-hook rule (section 3).
- **Lost VM**: nothing authoritative there; rerun lost work from pushed commits.
- Exploration-only subagents run on Haiku (owner rule).

---------------------------------------------------------------------------------------------

## 7. Architecture decision: native APIs and WebIDL bindings

### 7.1 The rule

"Native" means two different things here and the plan separates them:
- **Native bindings**: the JS-visible object is an engine-level native class (SpiderMonkey
  `JSClass` + property/function specs; QuickJS `JSClassDef` + function list) generated from
  WebIDL, whose methods call Rust directly. No `__n`, no op number, no `Arg` vector, no JS
  wrapper `Map`.
- **Native implementation**: the algorithm runs in Rust (spec-step code, Ladybird as the
  reference per web-standards.md "Spec discipline").

Decision per family, judged on four costs: call frequency (calls per frame on real pages),
data volume (bytes per call; typed arrays must not be copied through strings), GC pressure
(objects created per call) and the hibernation invariants (where state lives, what must be
rebuilt).

Rule of thumb that falls out: **anything a page calls in a hot loop or that moves bytes gets
native bindings and a native implementation; anything whose spec is mostly promise and
callback orchestration over JS values stays in boot JS, written as spec steps, with
WebIDL-generated JS glue for brand checks and argument conversion.** The reason for the second
half is concrete: a JS-to-JS call is inlined by SpiderMonkey's JIT, a Rust-to-JS callback is a
full engine re-entry, so moving a callback-heavy algorithm (event listener invocation, stream
pull/write, promise reactions) to Rust makes it slower, not faster.

### 7.2 Per family

| family | bindings | implementation | reasons |
|---|---|---|---|
| DOM core, tree mutation (Node, Element, Document, CharacterData, DocumentFragment, ShadowRoot, childNodes/children live lists) | native, with SM JIT fast paths (`JSJitInfo` getters/methods, as Gecko and Servo do) | Rust over blitz-dom | Highest call frequency (thousands per frame in frameworks: YouTube/Polymer, React reconciliation). Today 1 op + string copies + id->wrapper Map per call. Reflector stores the node id in a reserved slot; reflectors live in the GC heap in the arena, so hibernation is unchanged. |
| attributes (get/set/remove/has/toggleAttribute, Attr, NamedNodeMap, classList/DOMTokenList, dataset, HTML reflected attributes) | native; reflected IDL attributes generated from `[Reflect]` | Rust | Very hot (className/id/href/src/hidden reflect on every render). Generating `[Reflect]` gives hundreds of HTMLxxxElement accessors from data, replacing hand-written JS. |
| style / CSSOM (element.style, CSSStyleDeclaration, getComputedStyle, CSSStyleSheet/CSSRule, insertRule, adoptedStyleSheets, matchMedia) | native | Rust on Stylo declaration blocks and blitz-dom cssom.rs | Animation libraries write `el.style.transform` every frame; string-to-declaration parsing must not round-trip through JS. getComputedStyle must return a live object backed by resolved style (today: inline only per animations.md). |
| events and dispatch (Event subclasses, EventTarget, dispatchEvent) | generated JS glue (brand checks, init dicts) | **dispatch loop and listener lists stay in JS** (webstd/events.js); event path (incl. shadow retargeting) native, one call | Listener invocation is JS->JS (JIT-inlined); in Rust each listener would be an engine re-entry. Event objects are short-lived nursery objects; fine in JS. Native input enters through one call per event, as today. |
| layout queries (getBoundingClientRect, getClientRects, offset*/client*/scroll*, elementFromPoint/elementsFromPoint, IntersectionObserver/ResizeObserver geometry) | native, fast path | Rust: flush style/layout only if dirty, then read Taffy boxes | Called in scroll/resize handlers and by virtual lists; correctness (forced-layout semantics) and speed both need native. DOMRect returned as a native object; no `Ret::List`. |
| fetch / XHR | generated JS glue | network native (net.rs in broker, as now); Request/Response/Body/XHR state machines in JS (spec steps, webstd/fetch.js) | Low call frequency; logic is promise/stream orchestration. Bytes cross as ArrayBuffer (already one copy from the network buffer into the arena; that copy is required by invariant 6 in reverse). |
| Headers | generated JS glue | JS (webstd/headers.js, landed 114d108) | Small, rarely hot; spec is list manipulation. Revisit only if a profile shows it. |
| Streams (Readable/Writable/Transform, byte streams, BYOB, pipeTo, tee) | generated JS glue | JS (webstd/streams.js) | Algorithmic, promise-heavy, owner's explicit exception. Firefox also implements Streams in DOM code, not natively in the engine. Byte streams operate on typed arrays without copies. |
| URL, URLSearchParams | native | Rust (url crate, ops 54/55 today) | Parsing is heavy and hit by every router and fetch; URLSearchParams can stay JS over the native parser. |
| TextEncoder / TextDecoder | native | Rust, encoding_rs, reading/writing typed array memory in place (`encodeInto`) | Large data volume; all WHATWG encodings for free (fixes the encoding WPT failures listed in web-standards.md). |
| timers | existing op is fine; move to native bindings with the rest | Rust scheduling (clamping, nesting level, background throttling per multitasking.md); callbacks stay in the JS heap | Callbacks must stay JS values in the arena for hibernation. |
| requestAnimationFrame | native | driven by the compositor's frame clock (vsync), not a 16 ms timer (animations.md) | Frame alignment is the point. |
| canvas 2D | native, typed-array args zero-copy (getImageData/putImageData) | Rust: commands recorded natively, rastered on the GPU (vello) outside the arena; the bitmap is read back into the arena only at freeze | Hot (games, charts: thousands of calls per frame). Today rastered on the CPU each tick with the bitmap in the arena. |
| WebGL 1/2, WebGPU | native, typed arrays zero-copy | Rust on wgpu (gpu-apis.md): per-tab object table outside the arena, descriptions inside, command stream to the render thread | Extremely hot; WebGL call overhead decides game frame rates. |
| media: HTMLMediaElement, MSE, EME | native | Rust (MF on Windows, FFmpeg/VA-API on Linux) | appendBuffer must take a typed array without the latin-1 string (media.js). Element state stays saved in the arena as today. |
| WebAudio | native | Rust audio graph on a real-time thread outside arenas; graph description in the arena; AudioWorklet = JS on a worklet thread, parked at snapshot | Real-time constraint; nodes are created per sound in games. |
| WebRTC, getUserMedia | native | Rust (capture: MF/WASAPI, PipeWire on Linux) | Data volume; device handles outside arenas. Library choice open (section 10 Q6). |
| storage: localStorage | native (exists) | Rust | Synchronous API, hot on startup. |
| storage: IndexedDB | generated JS glue for the request/transaction objects | backend native (Rust, per-origin store in the profile, incremental writes, real indexes) | API is event/promise orchestration; the cost is the backend (today a whole-database JSON write per commit). |
| workers | native (Worker, MessagePort, structured clone) | each dedicated worker gets its own thread and JS context, allocating in its tab's slot (per-slot lock exists), parked at quiescent points for hibernation | Today workers run on the page thread: no parallelism. |
| crypto | native | Rust (ring / RustCrypto): getRandomValues into the typed array, full SubtleCrypto | Data volume; constant-time code must not be JS. Also an attestation signal (envcheck: `crypto.subtle` missing). |

### 7.3 WebIDL-generated bindings: assessment

What the references do:
- **Servo**: `components/script_bindings/codegen/CodegenRust.py` (Python, Mozilla's WebIDL.py
  parser) generates Rust glue on SpiderMonkey through mozjs: a `FooMethods` trait per
  interface, one method per operation overload, getter/setter pairs for attributes, with
  JSJitInfo so Ion can call DOM getters without the generic native-call path.
- **Ladybird**: the LibWeb bindings generator (now Python, `Meta/Generators/libweb_bindings/`,
  IDL list in `Libraries/LibWeb/idl_files.cmake`) generates C++ for LibJS, and since 2026 can
  emit bindings for interfaces implemented in Rust (`[ImplementedIn=Rust]`, PR 12672;
  TextEncoder moved to Rust). It records unimplemented members as unobservable (PR 11575).
- **Gecko**: dom/bindings/Codegen.py, same design family as Servo.

Decision: **yes, replace the hand-written prelude/platform bindings with WebIDL codegen**, for
SpiderMonkey first and QuickJS second (QuickJS stays a gated fallback, section 10 Q3).

Design:
1. IDL source: the spec .webidl files from webref (`@webref/idl`), vendored into
   `spikes/blitz-arena/webidl/` (tracked; refresh script), plus a small `sarko.webidl` for
   extended attributes we need (`[ImplementedIn=JS]` for families that stay in boot JS).
2. Generator: a Rust tool `tools/webidl-gen` (weedle2 parser), its own workspace member,
   **run by hand, output committed** under `spikes/blitz-arena/src/bindings/gen/`. No build
   script: the HDD pays nothing on a normal build, the generated diff is reviewable, and a
   check (`webidl-gen --check`, part of scripts/check.sh) fails if the committed output is
   stale.
3. Output per interface: (a) SM: static `JSClass`, `JSPropertySpec`/`JSFunctionSpec` arrays
   with `JSJitInfo` for getters and pure methods; (b) QuickJS: `JSClassDef` +
   `JSCFunctionListEntry` table; (c) a Rust trait (`NodeImpl`, `ElementImpl`...) the
   hand-written spec-step code implements once for both engines; (d) for `[ImplementedIn=JS]`
   interfaces, JS glue (conversions, brand checks, `@@toStringTag`, enumerability) wrapping
   the boot JS implementation, which replaces most of conform.js.
4. Conversions follow the WebIDL ES binding rules (DOMString, USVString, unions, sequences,
   dictionaries, callbacks, `[LegacyNullToEmptyString]`, `[Clamp]`, typed arrays by pointer +
   length without copying).
5. Reflectors: one native object per DOM node, created lazily, holding the node id in a
   reserved slot. The node -> reflector link lives in the node's arena data and is traced by a
   GC root hook (SM extra-roots tracer / QuickJS mark function) over the document's live
   nodes. Detached nodes keep their reflector only while JS holds it (Servo's model).
6. Hibernation: generated static class tables live in the exe image (allowed by invariant 2,
   no ASLR). QuickJS-ng `JS_NewClassID(rt, &id)` writes a process static; register classes in
   a fixed order per runtime so the static equals every runtime's id (invariant 5 hazard,
   record in blitz-statics.md). Reflector reserved slots hold ids, never Rust pointers.
7. A side benefit: native classes shrink the boot JS evaluated in every tab, which cuts tab
   creation time and per-tab heap (both are footprint numbers).

Cost of the per-call op dispatch today: **not measured.** M1 adds `bench --only dom`
(microbenchmarks: 1M getAttribute, appendChild/removeChild churn, childNodes iteration,
getBoundingClientRect after a style write, classList.toggle) and Speedometer 3 as the
real-world score, run on SM and QuickJS. Every migration step reports before/after.

Migration path (tree compiles and gates stay green at every step):
1. M1: generator + `bindings/` runtime support + one pilot slice (Node tree accessors,
   Element get/setAttribute, DOMTokenList) behind `SARKO_BINDINGS=gen` (default off). Both
   paths live. Gates: jstest, `--jsrevive`, WPT dom/nodes on both settings, dom microbench.
2. M2: flip the default when the pilot is faster and WPT-equal; then move Node, Element,
   Document, CharacterData, HTMLElement + reflected attributes, CSSStyleDeclaration, DOMRect,
   layout queries, URL, TextEncoder/Decoder. Each interface that moves deletes its prelude/
   platform code and its jsdom ops in the same commit (one source of truth). jsdom.rs is
   split (state/scripts, timers/events, DOM ops, modules) as ops leave it.
3. M3: canvas 2D, media, crypto, workers, IndexedDB backend; boot JS families get generated
   JS glue.
4. QuickJS parity per step is generated from the same IDL; a step may land SM-only with
   QuickJS on the old path while the trait impl is shared.
Budgets per step: WPT never lower per directory, snapshot size +10%, per-tab arena +10%,
Octane -5% (CLAUDE.md), dom microbench must improve.

### 7.4 Tab template snapshots (sarko-specific)

New tabs currently boot every JS context and evaluate all boot scripts. With hibernation we
can do what V8 startup snapshots do, more completely: build one "blank tab" arena at first
start (statics, document, JS world with all boot JS evaluated), hibernate it as a template,
and create each new tab by mapping the template copy-on-write (3-8 ms measured for revive)
then navigating. Pages share the template's clean pages until written. Plan: M3 stream
`template`, gated by a cross-process test and the footprint bench (tab creation ms, private
MB per tab).

---------------------------------------------------------------------------------------------

## 8. Feature inventory

Status: done / partial / missing, judged from code and task files. Priority: P0 blocks common
sites or the core promise; P1 visible gap; P2 polish; P3 later or niche. Proof: the suite that
must pass (WPT dir, test262 subset, or own selftest). "+rt" = needs the runner upgrades in
section 9 (wptserve, testdriver, reftests).

### 8.1 Site compatibility

| item | status | P | proof |
|---|---|---|---|
| HTML drag and drop (draggable, dragstart..drop, DataTransfer, effectAllowed/dropEffect, drag image) | in progress (dnd stream) | P0 | html/editing/dnd (+rt testdriver actions), new `--selftest --dnd` |
| Pointer-driven drag (pointer events, capture, touch-action, `user-select: none` during drag) | partial (pointer capture landed; no touch-action) | P0 | pointerevents (+rt), uievents |
| Drag from OS into page (files, text) and from page to OS | missing | P1 | `--dnd` (OLE IDropTarget/IDropSource on Windows; XDND/wl_data_device on Linux) |
| Selection API (getSelection, Range, Selection, selectionchange) | partial (Blitz drag selection; JS API is a stub) | P0 | selection, dom/ranges |
| Clipboard (async Clipboard API, copy/cut/paste events, DataTransfer) | partial (Win32 text, shell-side; brokered clipboard missing in process mode) | P1 | clipboard-apis (+rt) |
| contenteditable, execCommand, beforeinput/input, InputEvent.getTargetRanges | missing | P1 | editing, input-events |
| Forms (all controls, validation, select popup, date/color pickers, form-associated CE) | partial (42/42 own; no select widget) | P0 | html/semantics/forms, `--forms` |
| Focus and keyboard (tabindex order, autofocus, focus-visible, accesskey, keyboard scrolling of overflow boxes) | partial | P0 | html/interaction/focus, uievents, `--interaction` |
| IME (composition events, TSF on Windows, IBus/Fcitx via text-input on Linux) | missing | P1 | uievents/keyboard composition tests (+rt), manual |
| Scrolling: smooth (`scroll-behavior`), programmatic | partial (scroll()/scrollTo landed 75bb054; no smooth) | P1 | cssom-view |
| position: sticky | partial (parsed, not verified sticky) | P0 | css/css-position reftests (+rt) |
| scroll-snap | missing | P2 | css/css-scroll-snap |
| overscroll-behavior, scrollbars, scrollbar-gutter | missing (scrollbars feature off) | P2 | css/css-overscroll-behavior, css/css-scrollbars |
| IntersectionObserver / ResizeObserver | partial (webstd/dom.js, real geometry; timing not per spec) | P0 | intersection-observer, resize-observer |
| PerformanceObserver, performance timeline, user timing, resource timing, navigation timing | missing | P1 | performance-timeline, user-timing, hr-time, resource-timing, navigation-timing |
| MutationObserver (parser and internal mutations, coalescing) | partial | P0 | dom/nodes MutationObserver-* |
| CSS features Stylo parses but Blitz/Taffy may not lay out or paint (multicol, writing modes, tables details, sticky, container queries, `:has()` invalidation, subgrid) | partial, per spec unknown | P1 | css-* reftests (+rt), see 5.1 |
| Fonts (@font-face edge cases, font-display, unicode-range, variable fonts, per-script fallback, Linux font set) | partial | P1 | css/css-fonts |
| Images (AVIF/HEIF/JXL via WIC landed; srcset/sizes, lazy loading, decode(), image-set, color management) | partial | P1 | html/semantics/embedded-content/the-img-element |
| SVG (inline SVG with filters, `filter: url(#)`, SMIL, text, markers, patterns) | partial (SVGGeometryElement, filtered SVG images via resvg) | P1 | svg |
| iframes (scripts, realms, postMessage, sandbox, srcdoc, lazy, cross-origin isolation, out-of-process) | partial (`--iframes` 7/7; in-process only) | P0 | html/browsers/windows, html/webappapis/messaging, html/semantics/embedded-content/the-iframe-element (+rt multi-origin) |
| Popups (window.open with features, opener, noopener, COOP) | partial (opener stub) | P1 | html/browsers/the-window-object (+rt) |
| Auth (Basic/Digest done; WebAuthn/passkeys, FedCM) | partial | P2 (WebAuthn P2, FedCM P3) | own forms-live, webauthn (+rt virtual authenticator) |
| Cookies (SameSite, PSL, partitioned/CHIPS, storage partitioning by top-level site) | partial (jar + SameSite; no PSL, no partitioning) | P1 | cookies (+rt), storage-access-api |
| Service workers, Cache API, offline, push | missing | P1 | service-workers (+rt) |
| Notifications | missing (embed hook only) | P2 | notifications (+rt) |
| Permissions API | missing (embed bootstrap decision only) | P2 | permissions |
| Web components (shadow style scoping, retargeting, slotchange, customized built-ins, form-associated) | partial (web-components.md gaps 4-5) | P0 | shadow-dom, custom-elements, css/css-scoping |
| History, navigation API, bfcache | partial (history done; Navigation API, bfcache missing) | P1 | html/browsers/history, navigation-api |
| Event loop semantics (microtask checkpoints, task sources, rendering steps) | partial | P0 | html/webappapis/scripting/event-loops |
| WebAssembly, SharedArrayBuffer/Atomics (COOP/COEP) | not evaluated on SM | P1 | wasm/jsapi, test262 Atomics, html/cross-origin-embedder-policy (+rt) |
| Accessibility tree (accesskit in blitz-dom; UIA on Windows, AT-SPI on Linux) | missing (not wired) | P1 | accname, wai-aria (+rt testdriver get_computed_role) |
| Printing / PDF | missing | P3 | print reftests |

### 8.2 Media

| item | status | P | proof |
|---|---|---|---|
| Video pipeline as a compositor layer (no page repaint per frame, B8) | missing | P0 | `--media`, bench video case |
| Hardware decode Windows (MF D3D11) | done | - | `--media` |
| Hardware decode Linux (VA-API via FFmpeg) | missing | P1 | `--media` on Linux |
| Zero-copy: NV12 texture + WGSL conversion (P4.1), then D3D11 shared handle -> Vulkan/D3D12 import (P4.2); dmabuf -> Vulkan on Linux | missing | P0 (P4.1), P1 (P4.2) | bench video: decoder ms, main-thread ms per frame, dropped frames |
| MSE: eviction (B7), WebM in MSE, seeking non-linear, `changeType`, typed-array append | partial | P0 | mediasource (static files) |
| Media elements WPT | not run | P1 | html/semantics/embedded-content/media-elements |
| EME: ClearKey | missing | P2 | encrypted-media (clearkey) |
| EME: Widevine/PlayReady | out of scope (licensing) | P3 | - |
| WebAudio | missing | P1 | webaudio |
| WebCodecs | missing | P2 | webcodecs |
| getUserMedia, MediaRecorder, screen capture | missing | P2 | mediacapture-streams (+rt fake devices), mediacapture-record |
| WebRTC | missing | P2 | webrtc (+rt) |
| playbackRate audio time-stretch, Picture-in-Picture, Media Session | missing | P2-P3 | media-elements, mediasession |

### 8.3 Graphics

| item | status | P | proof |
|---|---|---|---|
| GPU raster (vello/wgpu), CPU fallback | done | - | `--selftest`, bench render |
| Render thread (encode, submit, vsync off main) | done | - | bench render |
| Compositor: segments + cache (P3 step 2), retained layers (step 3: scroll as transform, video/canvas textures, transform/opacity animations off main thread) | partial (step 1 opt-in) | P0 | bench render (scroll, panes, glass), `--anim`, `--selftest` pixels |
| Threaded/async scrolling (compositor applies scroll between main-thread frames, APZ-style, Blitz stays the source of truth after commit) | missing | P1 | bench render with a busy main thread (timers fixture) |
| Damage tracking / partial raster on CPU path | partial | P2 | bench render cpu |
| GPU raster in process mode (content records scene, broker/GPU process rasters) | missing | P0 | `--process`, bench mem |
| Pipeline cache on disk (A6), event-driven loop (A3), present mode/latency | missing | P1 | bench startup, idle CPU |
| Decoded images outside arenas, shared image store, GPU upload once (B9) | missing | P0 | bench hib (snapshot size), `--selftest` |
| Canvas 2D on GPU, OffscreenCanvas | missing | P1 | html/canvas/element (+rt reftests), html/canvas/offscreen |
| WebGPU | missing | P1 | webgpu CTS subset (Linux VM via lavapipe, Windows locally) |
| WebGL 1/2 | missing | P1 | webgl conformance subset |
| HDR, color management (wide gamut images) | missing | P3 | css/css-color reftests |

### 8.4 Stability

| item | status | P | proof |
|---|---|---|---|
| Crash log + message box, GPU crash fallback | done | - | - |
| Content-process crash containment, sad-tab reload | done (process mode) | - | `--process` |
| Minidumps / symbolized crash reports (local only, no telemetry) | missing | P1 | crash test switch `SARKO_CRASH_TEST` |
| Hang watchdog: JS (done: 10 s SM), render thread, network, content process heartbeat | partial | P1 | selftests with injected hangs |
| Fuzzing: HTML/CSS/JS (cargo-fuzz on the VM), snapshot `read_info`, IPC frame decoding, embed protocol | missing | P1 | fuzz targets run nightly on the VM, corpus in tests/fuzz |
| Memory limits per tab (job object 2 GiB exists), arena exhaustion handling (verge) | partial | P1 | bench mem stress |
| Long-run soak (24 h corpus browse, hibernate/revive loops) | missing | P1 | `corpus --soak` on the VM |

### 8.5 Security hardening

| item | status | P | proof |
|---|---|---|---|
| Sandbox per tab process (Windows: AppContainer token swapped into the suspended process, job, win32k lockdown, mitigations, no child processes; snapshots through broker handles; tasks/sandbox.md) | done (process mode opt-in) | P0 | `--process`, `SARKO_PROBE=1` sandbox probe |
| Sandbox Linux (seccomp-bpf, user/pid/net namespaces, landlock) | done (tasks/sandbox.md) | P0 (with Linux) | probe on Linux |
| Site isolation (process per site; cross-origin iframes out of process) | missing | P1 (site per process), P2 (OOPIF) | html/browsers/origin, own `--iframes` |
| Same-origin enforcement in JS (storage, cookies, frames: done for frames) | partial | P0 | html/browsers/origin (+rt) |
| CORS for fetch/XHR (done, tasks/networking.md), CORB/ORB (missing) | partial | P0 | fetch/api/cors, cors, fetch/orb (+rt) |
| CSP (script-src, nonces, hashes, frame-ancestors), X-Frame-Options | missing | P1 | content-security-policy (+rt), x-frame-options |
| Mixed content blocking/upgrading | missing | P1 | mixed-content (+rt) |
| HSTS (preload list + header), certificate errors UI, revocation | missing | P1 | own net tests |
| Spectre: process isolation, COOP/COEP, timer coarsening (100 us, 5 us when cross-origin isolated) | missing | P1 | hr-time, html/cross-origin-opener-policy (+rt) |
| Untrusted input parsing: snapshots (keyed MAC), IPC (no panics, exists), images/fonts/media decoders out of the content process or sandboxed | partial | P1 | fuzz targets |
| Referrer-Policy (header, meta, per element) | partial | P1 | referrer-policy (+rt) |

### 8.6 DevTools

| item | status | P | proof |
|---|---|---|---|
| Remote protocol: CDP subset over WebSocket (Runtime.evaluate/console, DOM.getDocument/querySelector, CSS computed style, Network events, Page.navigate/captureScreenshot, Input.dispatch*, Target for tabs) | done (tasks/devtools.md) | P1 | own CDP selftest; Puppeteer/Playwright `connectOverCDP` smoke script |
| Console (exists in F12 panel), element inspector, network panel, performance profiler (SARKO_JS_SAMPLE + frame stats as a trace) | partial (console) | P1 | chrome selftest |
| Front end: Chrome DevTools frontend in any Chromium via CDP first; a native inspector panel in sarko's chrome later | missing | P2 | manual |

Decision: CDP subset first. One protocol serves the embedder (Panes), automation, the owner's
debugging, and later a WebDriver BiDi bridge for wptrunner if we ever want it.

### 8.7 Memory and CPU footprint

| item | status | P | proof |
|---|---|---|---|
| Idle CPU ~0 (event-driven loop A3; tabs with no due timer never wake) | partial (60 Hz idle loop) | P0 | bench idle CPU |
| Background throttling, freeze, warm hibernation, budget manager (multitasking.md) | partial (idle hibernate after 90 s in process mode) | P0 | bench mem, new `--lifecycle` selftest |
| Per-tab RAM on SM (nursery, GC tuning, JIT tiers for background tabs) | partial | P0 | bench mem on SM, owner's 5-tab session |
| Lazy init (GPU device in background, Intl/IDB lazy, boot JS shrink via bindings, tab templates) | partial | P1 | bench startup, tab creation ms |
| One settings file (profile `settings.toml`) replacing scattered env vars for policy knobs, = `api::Settings`, exposed through the embed API (embedding-api-plan.md) | missing | P1 | selftest reads/writes settings |
| Fetcher thread per request -> async pool | missing | P2 | bench mem threads count |

### 8.8 Linux and Windows parity

| item | status | P | proof |
|---|---|---|---|
| Phase -1 seams on Windows (arena split, platform module, toolchain file) | missing | P0 | Windows gates unchanged |
| Phase 0: Linux headless, QuickJS, CPU renderer, arena + cross-process revive | missing | P0 | `cargo test -p sarko` on Linux, `--selftest` |
| Phase 1: SpiderMonkey on Linux (--wrap hooks, GNU map, TLS) | missing | P0 | `--jsrevive` on Linux |
| Phase 2-5: process+sandbox, window+GPU, media, embedding on Linux | missing | P1 | stream selftests on Linux |
| Every gate and WPT run reported per OS | missing | P1 | check.sh per OS |

---------------------------------------------------------------------------------------------

## 9. WPT at scale

### 9.1 Directories, server needs, today, milestone, target

"Today" is measured only where a task file or the coordinator gives it; otherwise "not run".
Server column: S = static files suffice (today's runner); W = needs wptserve (Python handlers
`*.py`, `.sub.` substitution, `*.headers` files, multiple hosts/ports, https, WebSocket
handlers); T = needs testdriver.js (synthetic input, permissions, etc.); R = reftests.

| directory | server | today | milestone | target |
|---|---|---|---|---|
| fetch/api | S+W (cors, redirect, inspect-headers .py) | fetch/ 644/847 master, 722/859 streams branch | M1 | 95% (800+) |
| fetch/data-urls | S | 154/154 | M1 | keep 100% |
| fetch/ (cors, orb, metadata, range, stale-while-revalidate, private-network-access) | W | not run | M3 | 95% |
| xhr | W (nearly all .py) | not run | M1 baseline, M3 | 95% |
| streams | S | 688/688 (streams branch) | M1 | 95% |
| url | S | in 5206/5917 aggregate, per-dir not recorded | M1 | 98% |
| encoding | S (+W for a few legacy decode .py) | 3604/3729 | M2 (encoding_rs) | 95% |
| dom (events, abort, nodes, ranges, traversal, collections, lists) | S (+W .sub few) | events/abort in aggregate; nodes/ranges not run | M1-M2 | 95% |
| html/webappapis (timers, scripting/event-loops, microtask, structured-clone, atob) | S/W | timers in aggregate | M2 | 95% |
| html/dom (reflection, documents, elements) | S | not run | M2 | 95% |
| html/semantics (forms, scripting-1, embedded-content/the-img-element, the-iframe-element, interactive-elements) | S/W/T | not run | M2-M3 | 90% M3, 95% M5 |
| html/semantics/embedded-content/media-elements | S/W | not run | M4 | 95% |
| html/browsers (windows, history, origin, the-window-object, browsing-the-web) | W (multi-origin) | not run | M3-M5 | 95% |
| html/editing/dnd | T | not run | M1 | 80% M1, 95% M5 |
| html/canvas | S+R | not run | M4 | 90% |
| uievents, pointerevents | T | not run | M2 | 95% |
| selection, editing, input-events | T | not run | M2-M5 | 80% M2, 95% M5 |
| clipboard-apis | T | not run | M2 | 95% |
| webstorage | W (.sub, multi-origin for events) | not run | M3 | 95% |
| IndexedDB | S/W | not run | M3 | 95% |
| workers, webmessaging, html/infrastructure/safe-passing-of-structured-data | W | not run | M3 | 95% |
| websockets | W (pywebsocket `_wsh.py` handlers) | not run | M3 | 95% |
| eventsource | W | not run | M3 | 95% |
| FileAPI | S/W | not run | M2 | 95% |
| intersection-observer, resize-observer | S (+R some) | not run | M2 | 95% |
| performance-timeline, hr-time, user-timing, resource-timing, navigation-timing | S/W | not run (APIs mostly missing) | M2-M3 | 95% |
| web-animations | S (+R) | not run | M2 | 90% M2, 95% M5 |
| cssom, cssom-view | S (+R some) | not run | M2 | 95% |
| css/css-* where Stylo/Blitz implement (flexbox, grid, box, display, position, overflow, backgrounds, color, values, variables, cascade, selectors, fonts, text, transforms, transitions, animations, masking, filter-effects, contain, sizing, align, inline, tables, writing-modes) | S+R | not run | M2 first dirs, M5 all | 80% M3, 95% M5 (layout dirs like tables/writing-modes may need owner-approved exceptions) |
| svg | S+R | not run | M4-M5 | 90% |
| shadow-dom, custom-elements, css/css-scoping | S/T | not run | M2-M5 | 95% |
| service-workers | W (https, scope) | not run (missing) | M5 | 90% |
| content-security-policy, mixed-content, referrer-policy, cors, cookies, html/cross-origin-* | W | not run (missing) | M3 | 85% M3, 95% M5 |
| mediasource | S | not run | M4 | 95% |
| webaudio | S | not run (missing) | M4 | 70% M4, 90% M5 |
| webcodecs | S | not run (missing) | M4-M5 | 85% |
| webgpu (CTS), webgl (Khronos conformance) | separate suites | not run (missing) | M4 | CTS subset 90% |
| accname, wai-aria | T | not run | M5 | 90% |
| wasm/jsapi | S | not run | M3 | 95% |

### 9.2 Runner upgrades (wpt-infra stream, M1)

Our runner stays the executor (in-process, headless, tabs reused, no WebDriver): it is faster
than wptrunner + a WebDriver bridge and needs no Python on Windows. What changes:
1. **Upstream manifest**: run `wpt manifest` on the VM, ship the relevant part as
   tests/wpt/MANIFEST.json (or a filtered text export). Selection by directory, not by
   hand-picked files; the curated list becomes a list of directories.
2. **Expectations**: `tests/wpt/expect/<dir>.txt` with per-subtest PASS/FAIL baselines (like
   Gecko's metadata .ini files). The gate is "no subtest regresses", not a total count; new
   passes update the file in the same commit.
3. **Real wptserve**: run upstream `./wpt serve` on the Linux VM (Python, already there).
   - Phase A (M1, Windows binary): SSH tunnel the VM's ports (8000, 8001, 8443, 8444, 9000,
     9443 etc. per wpt's config) to localhost; the browser maps `web-platform.test`,
     `www.web-platform.test`, `www1`, `www2`, `xn--...` hosts to 127.0.0.1 through a new
     host-resolver rule (`SARKO_HOST_RULES`, like Chromium's --host-resolver-rules) and trusts
     wpt's test CA (`SARKO_EXTRA_CA=<pem>`), both in src/net.rs (lead). HTTP disk cache off
     for WPT runs (`SARKO_NO_DISK_CACHE=1`), so test files never touch the local HDD.
   - Phase B (after Linux Phase 0/1): the Linux build runs on the VM next to wptserve.
   - No VM: `wpt serve` under local Python (3.9 installed; compatibility unverified), one
     directory at a time, same host rules and CA switches.
   - A minimal Rust wptserve subset was considered and rejected: the handlers are Python
     (`*.py`, pipes, `.sub.` substitution, pywebsocket handlers); reimplementing them is
     unbounded work, while the real server is free.
4. **testdriver.js**: vendor implementation backed by engine calls: `test_driver.click`,
   `send_keys`, `action_sequence` (pointer/key/wheel), `set_permission`, `bless`, clipboard
   permissions, `get_computed_role/label` later. Implemented inside the engine through
   input.rs `App` methods (never OS input; CLAUDE.md rule).
5. **Reftests**: `--wpt-reftest`: load test and reference at 800x600 with the CPU renderer
   (deterministic), wait for `reftest-wait` removal and fonts loaded, compare pixels honouring
   `<meta name=fuzzy>` (maxDifference, totalPixels); `==` and `!=` refs from the manifest;
   chains resolved. Failing pairs write PNGs (test, ref, diff) only on the VM. GPU reftest
   mode later (Windows local, opt-in).
6. **Sharding**: `--wpt-chunk k/n` with directory hashing (a directory never splits, as
   wptrunner's dir_hash), one headless browser process per shard, a supervisor restarting a
   shard after a crash or timeout (CRASH/TIMEOUT recorded, run continues), per-test timeout
   10 s (`timeout=long` 60 s). On the 8 vCPU VM: 6 shards.
7. **Reports**: wptreport-compatible JSON per run plus a per-directory markdown table in
   tasks/conformance.md; `--compare` like bench.
8. **test262**: same runner shape (`--test262 <dir>`) on the VM, curated to builtins touched
   by conform.js, Intl, Atomics/SAB, host hooks; both engines.

Rules for the local machine: during development an agent runs only the directory it is
fixing (`--wpt <dir>`), against the tunnelled server, with the disk cache off. Full and
sharded runs happen only on the VM. When the VM is down, full runs wait.

---------------------------------------------------------------------------------------------

## 10. Risks and open questions

Risks
1. **Bindings migration touches every hot path.** Mitigation: `SARKO_BINDINGS` switch, both
   paths live until the default flips, per-interface commits, WPT expectations as the gate.
2. **SpiderMonkey per-tab memory** can defeat the footprint goal. Re-measure in M1; tab
   templates (7.4), GC/nursery tuning, interpreter-only background tabs are the levers;
   QuickJS for background tabs is the fallback.
3. **Process globals in SpiderMonkey/ICU** (mdn revive crash) may not be the last; every new
   SM feature (Intl, wasm, workers) needs a cross-process revive case.
4. **Embedding API breadth vs speed**: policy groups could stall feature work. Mitigation: a
   feature only needs one routed decision function and one override test; protocol exposure
   can follow in the embed stream.
5. **Linux address space and noexec mounts** (platform-ports.md 1.1) can disable hibernation;
   the startup check must degrade to "no hibernation", not crash.
6. **wgpu on the VM has no GPU**: Linux GPU gates rely on lavapipe (assumption, unchecked).
7. **Async scrolling** adds a second source of truth for scroll between commits (perf-plan);
   needs tests before it lands.
8. **WPT 95% in layout dirs** (tables, writing modes, multicol) needs Blitz/Taffy work in
   vendor/; slow, may need owner-approved exceptions.
9. **VM dependency**: the plan's speed assumes the VM; without it throughput drops to ~3
   build-heavy writers and Linux pauses.

Open questions for the owner
1. **lld rule**: the VM-built exe (lld-link, no DYNAMIC_BASE, base 0x140000000) passed all
   gates. Recommendation: lift the lld ban in CLAUDE.md for the cross-built Windows target
   only (local MSVC builds keep link.exe). Lead edits CLAUDE.md after approval.
2. **License**: undecided (README); affects WebRTC/FFmpeg choices.
3. **QuickJS parity**: keep generating QuickJS bindings from the same IDL but gate only SM on
   new APIs (recommended), or freeze QuickJS at M2?
4. **Embedding clients**: C ABI client as JSON control + typed frames/input (recommended), or
   a fully typed C API (hundreds of symbols to version)?
5. **settings.toml = api::Settings** exposed through the protocol, replacing policy env vars:
   approve?
6. **WebRTC library**: libwebrtc vs a Rust stack (str0m/webrtc-rs); spike in M4.
7. **EME**: ClearKey only; confirm DRM sites are out of scope.
8. **DevTools front end**: Chrome DevTools frontend over CDP first (recommended).
9. **Local target dir on the C: SSD** (20-40 GB) for the no-VM mode.
10. **Linux reference distro and font bundle** (VM is Ubuntu 24.04; platform-ports.md option B).
11. **Snapshot trust**: keyed MAC per profile in M3, or keep header-only? Embedders may want
    to supply the key (embedding-api-plan.md lifecycle row).

---------------------------------------------------------------------------------------------

## 11. Sources

Repository at bb54ceb: CLAUDE.md, tasks/*.md (agents-vm, backlog, roadmap, platform-ports,
perf-plan, snapshot-perf, conformance, embed, embed-protocol, electron-plan, multitasking,
process-model, handoff), streams.md on the streams branch, embed/*.rs, bin/sarko_host.rs,
embed-js/sarko.d.ts, src/net.rs (Interceptor). Section 7 and 9 external sources:
Servo WebIDL codegen (doc.servo.org/script/dom/bindings), Ladybird bindings generator and
`[ImplementedIn=Rust]` (LadybirdBrowser/ladybird PRs 12672, 12678, 11575), wptrunner
command-line arguments (web-platform-tests.org/running-tests/command-line-arguments.html).
