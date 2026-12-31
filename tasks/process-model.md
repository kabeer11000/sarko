# Process per tab + sandbox (backlog P0, roadmap S2.2 / S2.5)

Since 2026-12-31 a process per tab is the default on Windows (tasks/process2.md section 12); this
file is older and describes how it came about.

Status 2026-12-28 (stage 1 of the switch-over): opt-in process per tab runs in the
normal window loop (Settings > Performance > "Process per tab", or `SARKO_PROCESS=1`; off by
default then). `State::Remote` (src/remote.rs) is a tab whose page runs in a content process; the `App`
methods (load, back/forward, input, paint, hibernate/wake, close, session) forward to it, so menus,
omnibox, bookmarks, internal pages (kept in-process), updates and crash loop are the same code.
The content process is `browser.exe --content` (release packages need no second binary;
`sarko_content` stays for the harness and bench). The separate proc_mode.rs loop is deleted.
Fixed on the way: a content process never became ready when the broker's stderr was a console or
missing (normal launch); kept engines were only found under the name `sarko_content`.

Measured (`browser --selftest --process`, shell part, offscreen GPU, GTX 1070, one tab looping):
loop turn with menu/address bar median 7-10 ms (max 10-18); tab switch 8-15 ms; wheel to painted
frame median 6-11 ms (max 7-13).

Update 2026-12-29 (tasks/process2.md section 6): find, zoom, devicePixelRatio, Stop, hard reload,
new windows, navigating a hung tab and asynchronous tab start are done; the list below is older.
Missing for remote tabs: find, zoom, view source, save page, DevTools/CDP, favicons, caret and
selection text in the context menu, a page cancelling `contextmenu`, the page HUD/panel numbers,
devicePixelRatio, hard reload (plain reload), Stop, BroadcastChannel across tabs, "Tabs kept in
memory at most". A looping page ignores reload/navigate until the watchdog ends the script (close
works). Starting or reviving a process is waited for on the window thread (up to 30 s if it hangs).
Before default on: those, plus memory and start-up measurements (tasks/todo.md).

Sandbox: tasks/sandbox.md (AppContainer + win32k lockdown on Windows, namespaces + Landlock +
seccomp on Linux; snapshots through broker-opened handles). Hibernate = the process writes its
snapshot and exits; revive = a pre-spawned spare maps it (3-5 ms map + wake, 11-44 ms with the
hand-over). sarko-host is not switched yet (section "Switch-over" below).

Code: content process `spikes/blitz-arena/src/ipc/content.rs`, protocol `ipc/mod.rs`, one process
`ipc/broker.rs`, broker tab table `ipc/tabs.rs`, Win32 + sandbox `ipc/win.rs`, shell glue
`src/remote.rs`.

## Architecture

```
broker (browser shell / sarko-host)                    content process (one per tab)
  ipc::broker::Content ---- pipe: Msg frames ---->        App with one Tab (slot 1)
   |  net.rs fetches  <---- pipe: Fetch / State ----       statics slot 0 (own prewarm)
   |  cookie jar, proxy                                    pinned font pack (own mapping)
   |  presents frames <---- section: w*h 0RGB ------       Renderer (CPU) outside arenas
   +-- job object per process (kill on close)              no network: Interceptor -> broker
```

- **One tab per process.** The content process composes the engine's `App` with exactly one
  `Tab`. Slot 0 is its own statics arena (prewarmed at start, same fingerprint in every
  process of the same exe), slot 1 is the tab. `App.chrome` is `None` (no chrome arena).
  The tab id is always 1, because arena data stores it (`TabNet`).
- **Hibernate = write + exit.** `Hibernate` -> `App::sleep` -> the reply `Hibernated` carries
  the snapshot path and the history (which lives outside the arena) -> `process::exit(0)`.
  A sleeping tab costs no process and no RAM, only the snapshot file.
- **Revive = new process maps the file.** The broker sends `Revive {path, history}` to a
  fresh process; it claims the slot from the file (`Hibernated::open`) and calls `App::wake`.
  Snapshots stay named `slot-<n>.snap` (what `App::snap_path` expects), but every tab has
  its own folder (`<data>/tab-<id>/`), which removes the per-slot name clash that blocked
  cross-process restore in sarko-host (tasks/embed.md "Missing" 6).
- **Network through the broker.** The content process installs a `net::Interceptor` whose
  `before()` sends `Fetch` and blocks the Fetcher worker until `FetchDone`; it answers with
  `Verdict::Respond`, so `net.rs` never touches the network or the file system in the
  content process. The broker runs `net::fetch_with`, so its cookie jar, proxy and user agent
  apply to every tab. `file:` URLs are refused unless the broker allows them for that
  process (`Spawn::allow_file`). No engine change was needed for this.
- **Pixels through shared memory.** The broker creates one pagefile section per process
  (w * h * 4 bytes, inheritable handle). `Render` -> the content process paints with its own
  `Renderer` (CPU), copies the frame into the section, replies `Frame`. The request/response
  order is the synchronisation: no locks, no double buffer yet.
- **Input from the broker.** Pointer, wheel, key and text events in window coordinates,
  mapped 1:1 onto App's input.rs API in the content process; it follows link navigations
  itself and reports `State` (url, title, history, hover link, cursor).
- **Crash isolation.** Each process is in its own job object (kill on job close, die on
  unhandled exception, one active process, 2 GiB memory cap) and has the WER dialog off. A
  fault closes its pipe; the broker sees `exited (0xc0000005)` and keeps serving the others.
  If the broker dies, closing the jobs kills every content process.

## IPC message list (src/ipc/mod.rs)

Frame: `[u32 len][u8 tag][payload]`, little endian, strings/blobs `[u32 len][bytes]`, lists
`[u32 count][items]`, max 40 MiB. Decoding a content message never panics; any malformed
frame ends that process's connection.

| tag | direction | message | reply |
|---|---|---|---|
| 1 | B->C | `Open {url, dir}` new tab; `dir` = the tab folder, used only by the in-process bfcache now (storage is brokered, tasks/process2.md) | `State` |
| 2 | B->C | `Navigate {url}` | `State` |
| 3 | B->C | `Revive {file, history, hist}` (`file`: snapshot handle from `Child::send_file`, read-write) | `Revived {us}` / `Error` |
| 10..14 | B->C | `PointerMove/Down/Up {x, y, button, mods}`, `PointerLeave`, `Wheel {x, y, dy}` (window coordinates, mods = ctrl 1, shift 2, alt 4) | `State` / `Dirty` / `OpenTab` |
| 15, 16 | B->C | `KeyDown/KeyUp {key, code, mods}` (DOM names; unhandled scrolling keys scroll) | - |
| 17 | B->C | `Text {text, mods}` (an unhandled " " scrolls) | - |
| 18 | B->C | `Resize {w, h}` (within the section's capacity) | `Dirty` |
| 19 | B->C | `Go {delta}` (-1 back, 1 forward, 0 reload) | `State` |
| 6 | B->C | `Render {scene}` (`scene`: record a vello scene for the broker's GPU, ipc/scene.rs) | `Frame {w, h, us, scene}` (section: pixels, or `scene` bytes of encoded scene) |
| 7 | B->C | `Hibernate {durable, file}` (`file`: an empty file from the broker) | `Hibernated {history, hist, bytes, us, in_place}` + exit (`in_place`: rewritten into the `Revive` file instead), or `Error` ("still loading") |
| 8 | B->C | `FetchDone {id, Ok(url, status, content_type, body) / Err}` (`Err(DOWNLOADED<path>)`: the broker saved a download) | - |
| 21 | B->C | `CallDone {id, Ok(bytes) / Err}` | - |
| 22 | B->C | `LsChanged {origin, op, key, value}`: another process wrote localStorage of a cached origin | - |
| 74 | C->B | `Call {id, op, url, a, b, reply}`: storage ops 300-309, clipboard, file picks, LS_LOAD (`ipc::op`) | `CallDone` when `reply` |
| 9 | B->C | `Crash` (selftest only) | process faults |
| 64 | C->B | `Ready {backend, fonts, init_us, probe}` | - |
| 65 | C->B | `State {url, title, loading, history, hist, hover, cursor}` (on change) | - |
| 71 | C->B | `Dirty` (once until the next `Render`) | `Render` when visible |
| 72 | C->B | `OpenTab {url}` (Ctrl+click, middle click) | - |
| 66 | C->B | `Fetch {id, url, method, kind, headers, body}` | `FetchDone` |
| 67..70 | C->B | `Frame`, `Hibernated`, `Revived`, `Error {text}` | - |

Process start: `sarko_content --content <pipe-in> <pipe-out> <section> <w> <h> <seed> <section bytes>`; the
three handles are the only ones inherited (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`), plus a
duplicate of the broker's stderr as stdout/stderr. The seed is the profile's hash seed (the
content process never reads the profile folder).

## Measurements

All numbers come from `sarko_content --selftest` on a `--profile fast` build (release opt
level, 256 codegen units, incremental). No `--release` build was made: from scratch it takes
over an hour on this HDD while other agents compile. The machine was loaded by several
parallel cargo builds throughout, so single samples spike 10-50x (seen: 1.5 s revive maps,
15 s cold starts). The figures are from the clean runs (2 runs x 5 samples per volume).
Restricted sandbox unless noted; frame 1100 x 706.

| | E: exFAT (exe + data) | C: NTFS (exe + data in LocalLow) |
|---|---|---|
| content process init (fonts, statics prewarm, renderer) | 15 ms | 14 ms |
| fresh tab: spawn -> Ready | 72-93 ms | 49-58 ms |
| fresh tab: spawn -> first frame (about:blitz, no network), median per run | 148 / 213 ms | 96 / 82 ms |
| hibernate Wikipedia (24-32 MB snapshot, then process exit) | 47-80 ms | 18-56 ms |
| cold revive: spawn -> Ready | 80-91 ms | 60-63 ms |
| cold revive: map + wake in the new process | 1.9-2.6 ms | 1.3 ms |
| warm revive (pre-spawned process): Revive -> live, round trip, median per run | **3.0 / 3.9 ms** | **8.4 / 7.9 ms** |
| warm revive -> first frame (incl. CPU paint 35-95 ms), median per run | 99 / 104 ms | 53 / 68 ms |

- 2026-12-15 (revive-fast): with SpiderMonkey the default engine, every revive into a new
  process had grown to 330-500 ms: the first JS entry parsed the 80 MB linker map
  (js_sm/statics.rs). Now cached per exe build and done at process start (tasks/js-engine.md).
  Release build, E:, loaded machine: `--selftest --process` revive (map + wake) 449-493 ->
  2.9-10 ms, until live 11-35 ms; `sarko_content --selftest` warm revive to live 3.9-6.7 ms
  (was 322-411), to first frame 33-56 ms; cold revive total 92 ms (was 1089).
- The target "revive into a new process < 20 ms end to end, excluding page work" is met only
  with a pre-spawned spare process (3-8 ms). A cold spawn costs 60-90 ms before the process
  can map anything: about 15 ms is our init (statics prewarm, font pack, renderer), the rest
  is process creation, image load and DLL init of a 40 MB exe.
- The first frame after a revive is page work: a full-viewport vello_cpu raster, 35-95 ms for
  Wikipedia, the same cost as after an in-process revive.
- Memory, three tabs (example.com, Wikipedia, HN), per process: working set 98 / 124-135 / 101
  MB, private 79 / 103-117 / 82 MB; broker 28 MB. Hibernating Wikipedia frees its whole
  process: content working sets 323-334 MB -> 199-207 MB (-123 to -135 MB); the snapshot is
  24-36 MB on disk. A sleeping tab costs 0 RAM.
- Per-process overhead, split (2026-12-14, restricted sandbox; same numbers in 3 runs):

  | | working set | private |
  |---|---|---|
  | empty content process (initialised: statics, fonts, renderer; no page) | 23-27 MB | **7.3 MB** |
  | + example.com loaded, not painted | 26 MB | 9.3 MB |
  | + painted, glyph atlas off (content-process default now) | 35 MB | **13.3 MB** |
  | + painted, glyph atlas on (`SARKO_GLYPH_CACHE=1`, earlier default) | 100 MB | 79 MB |
  | Wikipedia loaded / painted (atlas off) | 49 / 63 MB | 28 / **37 MB** |
  | Hacker News loaded / painted (atlas off) | 31 / 40 MB | 11 / **17 MB** |

  The fixed cost of a process is about 7 MB private; the rest of the working set is shared,
  file-backed pages (exe, DLLs, font pack). The earlier 79 MB "per-process overhead" was
  vello_cpu's glyph atlas (65 MB per process), now off in content processes; paint times
  stayed within noise (8-18 ms vs 6-14 ms) and the frames stay deterministic per setting
  (Wikipedia's ink differs slightly between atlas on and off). SpiderMonkey per-process init is
  not in these numbers: QuickJS is still the engine on this branch; re-measure when the
  SpiderMonkey default lands.
- Pixels: the cold revive and 5 warm revives in fresh processes match the original process's
  frame (Wikipedia, JS on). The comparison has to wait for the page to settle: painting
  resolves styles, which starts more fetches (CSS background icons), so the first frame after
  load is not final (`settle()` in the harness).
- Crash isolation: a fault inside tab 2's process (null write) ends it with 0xc0000005; the
  broker reports it and tab 0 still renders identically.
- GPU inside a content process (`SARKO_RENDER=gpu`): works (Vulkan, GTX 1070) unsandboxed,
  under the restricted token + job (UI limits do not affect an offscreen device) and in an
  AppContainer, but init takes 1.5-2 s per process (19 s once under load) instead of 15 ms.

## Sandbox findings (2026-12-14; superseded by tasks/sandbox.md)

The AppContainer relocation and the low-integrity write problems below are solved there
(token swap on the suspended process; broker-opened snapshot handles). Kept for the history.

Probe (`SARKO_PROBE=1`) from inside the content process:

| | none | restricted (low IL, deny-only, job) | limited (+ restricting SIDs) | AppContainer (+ job) |
|---|---|---|---|---|
| starts | yes | yes | **no: 0xc0000142 (DLL init failed)** | yes |
| font pack (49 files from C:\Windows\Fonts) | yes | yes | - | yes |
| write user profile | allowed | denied | - | denied |
| list Documents | allowed | **allowed** | - | denied |
| write %TEMP% | allowed | denied | - | allowed (its own AC\Temp) |
| TCP connect | allowed | **allowed** | - | denied |
| exe at its linked base | yes | yes | - | **no: relocated** |
| snapshot write / revive | yes | yes (data in LocalLow or on exFAT) | - | write yes, **revive no** |
| full selftest | pass | pass (E: and C:) | fails at spawn | fails at first revive |

- **restricted** is the level that works today. The process cannot write anything of the
  user's (except its LocalLow folder), cannot touch other windows, the clipboard or the
  desktop (job UI limits), cannot start processes, and dies with the broker. It can still read
  the user's files and open sockets. It never does either (all its requests go to the broker),
  but an exploit could.
- Low integrity on NTFS: a low-labelled data folder under `AppData\Local` still gave "access
  denied" for writes, and even for reading the exe's metadata. The same layout under
  `AppData\LocalLow` works (bisected: dropping the low IL fixes it; dropping the deny-only
  groups does not). Not root-caused. Snapshots and the content exe must live below LocalLow,
  or the files must be passed as handles (below). On exFAT (E:) there are no labels or ACLs,
  so nothing is enforced there.
- **limited** (restricting SIDs Everyone, Users, RESTRICTED, logon) dies in DLL
  initialisation before main: the second access check refuses objects that user32/gdi32
  initialisation needs. Chrome solves this by starting with a less restricted token and
  lowering it after initialisation. Read protection without AppContainer needs that.
- **AppContainer** runs a tab (fonts readable, no network, no Documents) once the exe folder
  grants the container SID read+execute (the selftest runs icacls). But Windows relocates the
  exe inside an AppContainer (base 0x18ea2fd0000 or 0xcb0000 instead of 0x140000000), even
  with `FORCE_RELOCATE_IMAGES_ALWAYS_OFF` (kept in the spawn code) and with bottom-up and
  high-entropy ASLR off (tried, removed). Snapshots hold code pointers, so revive is refused
  ("different build"). Next step: link the content exe without a `.reloc` section
  (`-Wl,--disable-reloc-section` or `strip -R .reloc`), so the loader must use the linked base
  or fail. That needs a `.cargo/config.toml` change (lead's file) and a full rebuild.
- Job limits in use: 1 active process, kill on job close, die on unhandled exception, 2 GiB
  per process, all UI restrictions. The restricted token also gets the user as default owner
  (an elevated broker's default owner, Administrators, is deny-only in it).

## GPU decision

The content process renders on the CPU (vello_cpu) into the shared section. The GPU renderer
belongs in the broker (or a separate GPU process), not in content processes:
- a D3D/Vulkan device per tab costs 30-100 MB and 100+ ms of pipeline creation per process
  start (render.rs `trace` numbers), which defeats a 20 ms revive and 0-RAM sleeping tabs;
- AppContainer and win32k lockdown (the next hardening step) remove GPU access from the
  content process anyway (Chrome's model).
Next step: the content process encodes the Vello scene (`vello::Scene` encoding is plain data;
render.rs already paints through the `Outside` painter with every cache outside the arena) and
ships it over a section; the broker's `Renderer` rasterises it on the GPU and presents it to
the view's child HWND. Glyph and image caches then live in the broker (keyed by the pinned font
pack offsets, which are identical in every process), so decoded images must also be shared,
e.g. sections the content process fills and the broker maps.

## Switch-over

### Browser shell (done, 2026-12-14)

Historical: proc_mode.rs is gone since 2026-12-28 (see the status at the top); the shell UI and
packaging gaps below are closed.

`browser.rs` checks for `sarko_content.exe` beside itself; with it (and without
`SARKO_PROCESS=0`) the window loop in `browser_parts/proc_mode.rs` runs instead of the
in-process one:
1. **Tab table** (`ipc::tabs::Tabs`): one `RemoteTab` per tab with url, title, history, loading,
   hover link, cursor, the live `Content` or a snapshot path, and the last frame. The chrome is
   still the engine's chrome document: `mirror()` rebuilds `App::tabs` from `Tabs` (state
   `Blank`, hibernated tabs titled "zz ...", busy = loading), so chrome code is unchanged.
   Missing compared with in-process mode: the grey "sleep" style of hibernated tabs (only the
   "zz" prefix).
2. **Spare process**: `Tabs` keeps one content process started and initialised; new tabs and
   revives take it and start the next one. Cost: one idle process (23 MB working set, 7 MB
   private, below).
3. **Frames**: the content process sends `Dirty`; the shell sends `Render` for the visible tab
   only (one in flight), copies `Frame` pixels out of the section and composes them under the
   chrome (CPU, minifb). `Resize` changes the view; sections are sized at spawn for the virtual
   screen (at least 3840 x 2160), so resizing never needs a new section (commit charge 33 MB
   per process, untouched pages cost no RAM). The GPU renderer is not used in process mode yet
   (below).
4. **Input**: `PointerMove/Down/Up/Leave`, `Wheel`, `KeyDown/KeyUp` (DOM key + code), `Text`, all
   mapping 1:1 onto App's input.rs methods in the content process; the shell's fallback
   scrolling keys (arrows, page keys, Home/End, Space) run there when the page does not take the
   key. Back/forward/reload = `Go {delta}`. Hover link and cursor come back in `State`. Ctrl+click
   and middle click on links: `OpenTab` (the shell opens a background tab).
5. **Snapshots**: per-tab folders `<tabs>/tabs/<id>/` (`slot-1.snap` in each), the session in
   `<tabs>/session-proc.txt` (tab id, snapshot path, history). `<tabs>` is the profile folder
   (the broker opens every snapshot file, 2026-12-15). Exit hibernates every live tab durably; start restores all tabs asleep and
   revives the active one.
6. Idle background tabs hibernate after `SARKO_IDLE_SECS` (90 s): their processes exit.
7. Crashed tab: the pipe closes, the tab is titled "crashed: ..." and reloads when activated;
   the browser keeps running.

Brokered since process2 (tasks/process2.md): storage, clipboard, file pickers, downloads,
the HTTP auth prompt, GPU presentation. Not done in process mode: media playback (section 5
of process2.md), the bfcache (writes into the tab folder), retained layers and GPU CSS filters
for content frames.

### GPU / rasterising

With a GPU in the broker (default), content processes record vello scenes and the broker
rasters them with the chrome (tasks/process2.md section 2). Without one, frames are
CPU-rastered in the content process and copied (1100 x 706 x 4 bytes = 3.1 MB per frame,
about 1 ms) into the broker.

### sarko-host (not started)

Same `Tabs` table keyed by view id; `win::present` takes the frame; each embedding feature
needs a message pair (execute JS, insert CSS, find, preload + IPC bridge, page events);
request interception and downloads move into the broker's `Fetch` handler (`netctl.rs`
already runs there by construction).

### Process grouping (designed, not implemented)

The lead's direction (2026-12-14): tabs of the same site (eTLD+1) share one content process;
cross-site tabs get separate processes; above N processes or under memory pressure,
cross-site sharing is allowed (embedder setting). Hibernating a tab of a shared process
writes and unmaps that tab's arena only; the process exits when its last live tab sleeps.
What it needs:
- content process: `App` with several tabs (slots 1..n); messages carry a tab id (today one
  process = one tab, id 1). The arena side is ready (slots per process, per-arena atoms and
  counters); the JS side is ready for SpiderMonkey (49 KB of process state swapped per tab).
- tab ids are stored in arena data (`TabNet`), so a tab revived into a process that already
  has a tab with the same id needs a remap: give every tab a profile-unique id (the folder
  id) instead of the fixed 1.
- a snapshot names its slot, so a tab can only revive into a process whose slot of that
  number is free; the broker picks a process with that slot free (or a fresh one).
- policy in `Tabs`: site key from the URL (public-suffix list needed for eTLD+1), process
  limit, and the memory numbers below for the pressure decision.
The per-process cost measured below (7 MB private when empty, with the glyph atlas off)
makes one process per tab cheaper than expected, so grouping is mostly about the
working set of shared pages, process count and start-up, not private memory.

### Shared statics image (considered)

Today every content process prewarms its statics (slot 0) at start: about 15 ms of the init
and a few MB private. A pinned statics image file mapped read-only (copy-on-write) by every
process would share those pages; it needs the exe's lazy-static cells that point into slot 0
restored too (they live in the exe's .data, which is per process), which is the
`world::save/adopt` problem of tasks/v8-arena.md. Measure first: with the glyph atlas off an
empty process is 7 MB private in total, so the gain is at most a few MB per process.

## Engine / arena changes

Done (2026-12-14):
- net.rs: `RequestInfo.body` (the request body); the content process forwards it in `Fetch`,
  so page `fetch()` POSTs keep their body through the broker.
- arena.rs: `Arena::hibernate_to(File, durable)`, `Hibernated::revive_from(File)` (claims the
  snapshot's slot, for a fresh process) and `Hibernated::revive_file(self, File)`; the path
  versions wrap them. Test `arena::tests::handles_round_trip`.

Done (2026-12-15, sandbox stream): `App::sleep_to(i, Some(File))` / `App::adopt(i, arena)`,
`Arena::hibernate_kept` + `Hibernated::revive_from_rw` (in-place rewrite without a path);
`Hibernate`/`Revive` carry a handle (Windows `DuplicateHandle`, Linux `SCM_RIGHTS`).

Still needed:
- jsdom.rs: expose the next timer due time (`JsState::next_due()`) so an idle JS tab sleeps
  exactly instead of polling every 50 ms.
- arena.rs: `build_id()` hashes the exe's size and mtime; that is fine for one exe, but the
  browser and the content process will be different binaries after S2.1: snapshots are only
  revivable by the exe that wrote them, so the content binary must be the one exe that ever
  touches tab arenas.
- common.rs (pack::map): the content process opens `C:\Windows\Fonts` itself. Under the
  `limited` token / AppContainer that still works (Windows grants read to Users and ALL
  APPLICATION PACKAGES), but a broker-provided section per font file would remove the last
  file reads.
- Statics prewarm per process: see measurements; the real fix is a pinned, sealed statics
  image (slot 0 + the exe's lazy-static cells) mapped instead of rebuilt (like the V8
  `world::save/adopt` in tasks/v8-arena.md), or simply the spare process.

## Risks

- exFAT (E:) has no security: low integrity and AppContainer give no file write protection
  for anything on E:, and the snapshot folder there is writable by every process. Profiles and
  snapshots must live on NTFS for the sandbox to mean anything.
- Per-process memory: each content process carries its own statics, font pack mapping (shared
  pages) and allocator state; numbers above. Many live tabs cost more than in one process.
- Synchronous fetch round trips: every sub-resource is a pipe round trip (cheap, < 0.1 ms) but
  holds a Fetcher thread per request in the content process while waiting.
- JIT engines (V8, SpiderMonkey) already require one engine per process (tasks/v8-arena.md),
  so this model is also their prerequisite.

## Running

    cargo build -p blitz-arena --profile fast --bin sarko_content
    sarko_content.exe --selftest [--sandbox none|restricted|appcontainer] [--data DIR]
        default sandbox: appcontainer (Linux: every level but none = namespaces + Landlock +
        seccomp). Default data: %TEMP%\sarko-content-selftest. Needs network (example.com,
        Wikipedia, HN). Exit code 0 = all checks passed.
    SARKO_PROBE=1       report what the sandboxed process can still do (tasks/sandbox.md)
    SARKO_RENDER=gpu    GPU renderer inside the content process
    SARKO_DUMP=d        write every frame the harness receives as raw 0RGB to d
    cargo test -p blitz-arena --profile fast --lib ipc    (codec round trip and garbage input)

Code size: ipc/win.rs 594 lines (a third is FFI declarations) and sarko_content.rs 522
(content process + harness). Both are over the 500-line aim and under 800; move the harness
into its own module when it grows.

## Default-readiness pass, 2026-12-26 (still opt-in)

Historical: proc_mode.rs is gone since 2026-12-28 (see the status at the top); the shell UI and
packaging gaps below are closed.

Gap list against the in-process shell, by user impact:

| gap | state |
|---|---|
| Shell UI: menus, context menu, omnibox suggestions and address-bar caret/selection, find, zoom, scrollbar drag, tab drag/pin/reopen, settings/history/bookmarks/downloads pages, bookmarks bar, loading bar, stop button | **open**: `proc_mode.rs` is its own small loop, `App::command`/`shell_key` act on `App::tabs`, which is only a mirror here |
| Media playback | **open** (tasks/process2.md section 5 item 1) |
| DevTools / CDP (`--remote-debugging-port`, F12) | **open**: silently ignored |
| Retained layers / GPU CSS filters (Wikipedia scroll about +40%) | **open** (process2.md section 2) |
| Packaging: `release-alpha.sh` does not ship `sarko_content.exe` | **open** |
| Shell waited up to 30 s on a busy tab (idle sleep, Ctrl+H, Ctrl+Shift+H, exit) | done: `Tabs::begin_hibernate`, `pump` finishes it; exit hibernates all tabs in parallel, 15 s without progress gives up (that tab reloads) |
| Broker crash lost the session (written only at exit) | done: `Tabs::write_session` every 5 s when changed |
| Monitor DPI scale ignored (1x chrome and pages) | done with a GPU: the broker scales chrome and scenes; pages see devicePixelRatio 1; CPU fallback unchanged |
| Hibernated tab style ("zz" text prefix) | done: `Shell::asleep`, same moon and dimming |
| Ctrl+R, F6, Alt+D, Ctrl+1..9, Ctrl+PgUp/Dn, mouse back/forward, middle-click close, paste in the address bar, startup "restore" setting | done |
| HTTP auth prompt | already brokered before this pass |

Proof of isolation (`browser --selftest --process`, `stuck` checks): with one tab in an endless
loop (re-entered after each watchdog kill), another tab scrolled and painted 30/30 frames
(median 3.4 ms, max 5.0 ms) while the looping tab answered no `Render`; asking it to hibernate
returned in 0.36 ms; closing it ended its process. In-process, the same page holds the shared
thread until the 10 s script watchdog fires.

Gates (release, Windows, GTX 1070): `--selftest --process` PASS, `sarko_content --selftest`
PASS, `--selftest`, `--jstest`, `--forms` 44/0, `--interaction` 0 failed. Not run: `--media`,
`--anim`, `sarko-host`, `cargo test -p sarko` (no code they cover changed except
`chrome/html.rs` reading an empty set), bench. The window loop changes (DPI, keys, mouse) have
no automated check: only a 15 s off-screen smoke run.

Memory per content process (working set / private), `sarko_content --selftest`: empty 21-33 /
9.5 MB; example.com 54 / 35 MB; Wikipedia 89 / 66 MB; Hacker News 60 / 37 MB; broker 23 MB
working set. In-process was not re-measured (last bench: Wikipedia arena 48-50 MB). Cold
content-process start is now about 290 ms (was 60 ms in December's table); the spare hides it,
two quick new tabs do not.
