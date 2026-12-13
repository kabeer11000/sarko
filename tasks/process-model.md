# Process per tab + sandbox (backlog P0, roadmap S2.2 / S2.5)

Status 2026-12-13: prototype working: 3 tabs as 3 sandboxed processes, hibernate = process
exit, revive into a new process pixel-identical, crash isolation (selftest passes with the
`restricted` sandbox on E: and C:). The content-process binary is `sarko_content`
(`spikes/blitz-arena/src/bin/sarko_content.rs`); the IPC and the sandbox are in
`spikes/blitz-arena/src/ipc/`. No engine, browser or host file was changed (the only shared
edit is `pub mod ipc;` in `src/lib.rs`).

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
- **Input from the broker.** `Click {x, y}` and `Scroll {dy}` in view coordinates; the content
  process follows link navigations itself and reports `State`.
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
| 1 | B->C | `Open {url, dir}` new tab, snapshots go to `dir` | `State` |
| 2 | B->C | `Navigate {url}` | `State` |
| 3 | B->C | `Revive {path, history, hist}` | `Revived {us}` / `Error` |
| 4 | B->C | `Click {x, y}` | `State` if it navigates |
| 5 | B->C | `Scroll {dy}` | - |
| 6 | B->C | `Render` | `Frame {w, h, us}` (pixels in the section) |
| 7 | B->C | `Hibernate` | `Hibernated {path, history, hist, bytes, us}` + exit, or `Error` ("still loading") |
| 8 | B->C | `FetchDone {id, Ok(url, status, content_type, body) / Err}` | - |
| 9 | B->C | `Crash` (selftest only) | process faults |
| 64 | C->B | `Ready {backend, fonts, init_us, probe}` | - |
| 65 | C->B | `State {url, title, loading}` (on change) | - |
| 66 | C->B | `Fetch {id, url, method, kind, headers, body}` | `FetchDone` |
| 67..70 | C->B | `Frame`, `Hibernated`, `Revived`, `Error {text}` | - |

Process start: `sarko_content --content <pipe-in> <pipe-out> <section> <w> <h> <seed>`; the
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
- Per-process overhead is high: example.com (arena about 6 MB) costs a 98 MB working set
  (statics, touched font pack pages, renderer buffers, CRT). Font pages are file-backed and
  shared between processes. The private part (79 MB) is the real per-tab cost and the next
  thing to cut (renderer buffers and statics).
- Pixels: the cold revive and 5 warm revives in fresh processes match the original process's
  frame (Wikipedia, JS on). The comparison has to wait for the page to settle: painting
  resolves styles, which starts more fetches (CSS background icons), so the first frame after
  load is not final (`settle()` in the harness).
- Crash isolation: a fault inside tab 2's process (null write) ends it with 0xc0000005; the
  broker reports it and tab 0 still renders identically.
- GPU inside a content process (`SARKO_RENDER=gpu`): works (Vulkan, GTX 1070) unsandboxed,
  under the restricted token + job (UI limits do not affect an offscreen device) and in an
  AppContainer, but init takes 1.5-2 s per process (19 s once under load) instead of 15 ms.

## Sandbox findings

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

## What the browser shell and sarko-host need to switch over

Both keep their UI and protocol; what changes is where `App` runs.
1. Replace the in-process `App` with a table `view/tab id -> ipc::broker::Content` plus the
   broker-side tab record (url, title, history, snapshot path, `Asleep` flag). Hibernate =
   send `Hibernate`, keep the returned path/history, drop the `Content`. Revive = take a spare
   process, send `Revive`.
2. Keep one pre-spawned spare content process (prewarm is the bulk of startup, below), refill
   it after use.
3. Presentation: `win::present(hwnd, w, h, pixels)` (sarko-host) / minifb `update_with_buffer`
   (browser) take `Content::frame()` after `Frame`. Resizes need a `Resize {w, h}` message and
   a new section (not implemented: sections are fixed at spawn).
4. Input: map the shell's mouse/keys to `Click`/`Scroll`; keys, text input, hover and cursor
   messages still need adding (same shape as embed/protocol.rs `on_input`).
5. sarko-host embedding features that run in-process today must move to the broker or gain
   messages: page hooks (execute JS, insert CSS, find, preload, IPC bridge: one request/reply
   message each), request interception (already broker-side by construction: the broker's
   `Fetch` handler is the natural place for `netctl.rs`), downloads (broker), memory stats
   (`win::Child::memory`).
6. Session restore: the session file lists `tab folder + history`; any process can revive any
   tab, no slot bookkeeping.

## Engine / arena changes needed (not made; owners listed)

- net.rs: `RequestInfo` lacks the request body, so a page `fetch()` POST loses its body when
  answered through the broker (`BrokerNet::before`). Add `body: Option<Vec<u8>>` to
  `RequestInfo` (or pass it to `before`).
- jsdom.rs: expose the next timer due time (`JsState::next_due()`) so an idle JS tab sleeps
  exactly instead of polling every 50 ms.
- arena.rs: `hibernate_to(File)` / `revive_from(File)` taking handles instead of paths, so
  the broker can open the snapshot file and the content process needs no file system access
  at all (required for the `limited` token and for AppContainer on NTFS without ACL edits).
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
- `restricted` still allows reading the user's files (low integrity blocks writes only) and
  opening sockets; `limited` blocks reads of the profile but also needs handle-based snapshot
  I/O; AppContainer blocks both but needs ACL grants for the exe folder.
- Per-process memory: each content process carries its own statics, font pack mapping (shared
  pages) and allocator state; numbers above. Many live tabs cost more than in one process.
- Synchronous fetch round trips: every sub-resource is a pipe round trip (cheap, < 0.1 ms) but
  holds a Fetcher thread per request in the content process while waiting.
- JIT engines (V8, SpiderMonkey) already require one engine per process (tasks/v8-arena.md),
  so this model is also their prerequisite.

## Running

    cargo build -p blitz-arena --profile fast --bin sarko_content
    sarko_content.exe --selftest [--sandbox none|restricted|limited|appcontainer] [--data DIR]
        default sandbox: restricted. Default data: %TEMP% (none), LocalLow (restricted,
        limited), the AppContainer's AC folder (appcontainer). Needs network (example.com,
        Wikipedia, HN). Exit code 0 = all checks passed.
    SARKO_PROBE=1       report what the sandboxed process can still do
    SARKO_PROBE_DIR=d   also try a write + rename in d and print the OS errors
    SARKO_RENDER=gpu    GPU renderer inside the content process
    SARKO_DUMP=d        write every frame the harness receives as raw 0RGB to d
    cargo test -p blitz-arena --profile fast --lib ipc    (codec round trip and garbage input)

Code size: ipc/win.rs 594 lines (a third is FFI declarations) and sarko_content.rs 522
(content process + harness). Both are over the 500-line aim and under 800; move the harness
into its own module when it grows.
