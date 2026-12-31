# process2: removing the blockers to process mode as the default

Stream: `process2` (2026-12-15). Goal (tasks/sandbox.md section 4, master-plan M3 process row):
storage through the broker, GPU presentation, brokered features, then flip the default only if
every gate and bench budget holds. Owner files: `ipc/**`, `bin/browser_parts/proc_mode.rs`,
`bin/browser_parts/proc_selftest.rs`, `bin/sarko_content.rs`, `bin/bench_parts/proc.rs`.
Hook lines in shared files are listed at the end.

## 1. Storage through the broker (done)

Before: localStorage, IndexedDB and `document.cookie` ran in the content process against its
own `data_dir()` / tab folder and its own (empty) cookie jar. The broker's jar never saw
`document.cookie` writes, a sandboxed process cannot write the profile, and the broker of
process mode never loaded or saved `cookies.txt` (`web::frame` only ran in in-process
`tick_js`), so neither storage nor cookies persisted in process mode.

Now (`ipc/services.rs`, `web/store.rs`):
- `web/store.rs` is split into `serve(op, url, a, b)` (the old ops 300-309, one profile store)
  and `native`, which calls `serve` in-process or, in a content process, a remote hook
  (`store::set_remote`). The content process never initialises a profile, never sets an HTTP
  cache folder and never reads `cookies.txt` (`store::frame` is a no-op there).
- Wire: `Msg::Call {id, op, url, a, b, reply}` (tag 74) / `Msg::CallDone {id, Ok(bytes)|Err}`
  (tag 21). The broker answers calls on the process's pipe reader thread, in arrival order.
  Reads (get, keys, cookie get, quota-checked set) wait for the answer; remove, clear,
  `document.cookie = ...` and IndexedDB saves are fire-and-forget: the same pipe and in-order
  handling mean a later read still sees them. setItem waits because it must throw
  QuotaExceededError synchronously.
- The broker loop calls `web::frame(&app)` every iteration (loads `cookies.txt` once, sets the
  HTTP cache folder, flushes storage and the jar every 2 s) and `flush_profile()` at exit.
- `document.cookie` and HTTP share the broker's jar both ways (checked).
- sessionStorage stays in the tab's JS heap (per tab, hibernates with it): nothing to broker.

Security note: the broker trusts the URL a content process sends with a storage op. Without
site isolation a compromised content process can already fetch with any site's cookies, so an
origin check here adds nothing yet; with process grouping per site the broker should derive
the origin from the process's site lock instead.

localStorage is cached per origin in the content process (Chromium does the same): the first
access loads the whole area (`op::LS_LOAD`, one round trip), reads are local, writes update
the cache, are queued and sent in one pipe write per loop turn (before any reply, fetch or
synchronous call, so effects keep their order; the queue also flushes at 256 KB), and the
broker forwards each write to every other process that cached the origin (`Msg::LsChanged`).
Ordering argument: the broker registers a process as a watcher before it takes the snapshot
and answers under the pipe lock, so another process's write is either in the snapshot or its
`LsChanged` arrives after the answer (applying it twice is harmless). Conflicting writes
from two processes converge on the broker's order.

Latency per call (`tests/storage-bench.html`, 4000 calls, release, loaded desktop):

| | getItem | setItem | document.cookie get |
|---|---|---|---|
| in-process (`--probe file://.../storage-bench.html`, 2 runs) | 3.4 / 4.2 us | 3.7 / 5.2 us | 1.9 / 2.2 us (file: page, empty jar path) |
| process mode, every op a round trip (first version) | 72 us | 60 us | 74 us |
| + content-side cache | 4.1 us | 48 us | 83 us |
| + batched writes (final) | **3.9 us** | **7.3 us** | 150 us (round trip; see section 5) |

The round trip (page thread -> pipe -> broker reader thread -> pipe -> content reader thread
-> page thread) costs 60-150 us on this machine under load; that is why only reads that must
see the jar (cookies) and first loads still make one.

## 2. GPU presentation in process mode (done, first version)

Decision: content processes record **vello scenes** (no GPU device: `Renderer::recorder`),
write the scene's encoding into their frame section and the broker rasters it on its window
GPU renderer together with the chrome (`ipc/scene.rs`). Considered and rejected:
- GPU in each content process: 1.5-2 s device init and 30-100 MB per process, needs win32k
  (tasks/process-model.md "GPU decision").
- CPU raster in the content process, GPU only to present the pixels: keeps the slow part.
- anyrender command recording (anyrender::Scene) and replay: the same amount of serialisation
  work as vello's encoding, plus a second paint walk in the broker.
vello's `Encoding` is plain data (path/draw/transform/style streams plus late-bound
resources), so the broker rasters exactly what an in-process GPU frame would contain.
Resources: font-pack fonts are pinned at the same address in every process and go over as
(address, length), checked against the broker's own pack mapping; other blobs (web fonts,
decoded images, CSS filter images) go over once per process with their id and are dropped on
both sides after 300 unused frames. Decoding is bounds-checked (resource indices and ranges
must lie in the decoded streams) and never panics.

Not in this version: retained layers (render_layers.rs) and GPU CSS filters (render_fx.rs)
run only for in-process documents; a recorded frame is one scene with filters done on the CPU
(blitz-paint effects). A scene larger than the section (33 MB at 4K) switches that process to
CPU pixels for good (logged; ponytail, upgrade: big blobs over the pipe in pieces). The
broker without a GPU (`SARKO_RENDER=cpu`, no adapter) keeps the pixel path.

Broker side in the browser (`proc_mode.rs`): with a GPU, the window gets the same
`Renderer::new` surface as in-process mode; per presented frame the chrome documents are
painted through it and the active tab's last scene is appended under them
(`Renderer::paint_scene`, a clip + `vello::Scene::append`). `Tabs::gpu` makes `request_frame`
send `Render {scene: true}`; `Frame {scene: n}` means the section holds n bytes of encoding.
The broker's DPI handling is unchanged (process mode still lays out at device pixels).

Checks (`browser --selftest --process`, release): the broker's GPU raster of a content
process's scene against that process's own CPU raster: 0.00% (Windows, GTX 1070 Vulkan) and
0.00-0.03% (Linux VM, llvmpipe) of pixels differ by more than 48 in a channel. Render ->
decoded scene: example.com 1.2 ms, Wikipedia 2.3-2.6 ms (Windows); 0.5 / 0.8 ms (Linux).

Frame time while scrolling (`bench --only proc`, 30 wheel frames of 40 px, GPU offscreen
without readback; the desktop was heavily loaded by other agents' builds and tests, so runs
vary 2-3x; four runs, medians in ms):

| page | in-process (runs) | process (runs) |
|---|---|---|
| example.com | 1.04, 2.32, 2.91, 2.09 (median 2.2) | 4.93, 1.00, 1.86 (median 1.9; 4th run: spare process timed out under load) |
| Wikipedia | 5.51, 2.17, 6.77, 3.12 (median 4.3) | 5.56, 6.37, 7.82, 5.82 (median 6.1) |

Wikipedia is about 40% slower per scroll frame in process mode, over the +15% budget: the
in-process renderer scrolls retained layers (render_layers.rs), a content process re-records
and the broker re-rasters the whole viewport each frame (section 5, item 2). Small pages are
equal within noise.

## 3. Brokered features

| feature | status | how |
|---|---|---|
| storage (localStorage, IndexedDB, cookies) | done | section 1 |
| clipboard | done | `input::set_clipboard_remote`: copy, cut, paste and `navigator.clipboard.writeText` use the broker's clipboard (`op::CLIP_SET/GET`) |
| file pickers | done | the content process's `api::policy` asks the broker (`op::PICK`), the broker shows the dialog; the process reads the chosen files through the broker in 16 MB pieces (`op::FILE_STAT/READ`), only paths the user picked in that process |
| downloads | done | document and download fetches run through `net::fetch_or_download` in the broker with the shell's download rules; the file is saved there, the content process gets `DOWNLOADED<path>` and keeps its page (`forms::note_download`) |
| HTTP auth prompt | done | the broker fetched, so the 401 challenge is its own: `Tabs::auth_challenges` matches it to the tab, the address bar prompts as in-process, `Tabs::answer_auth` stores the credentials and reloads |
| drag and drop from other apps | done before (dnd2) | `OsDrag` / `DragOp` |
| IME | not a process-mode gap | the in-process shell has no IME either (minifb); composition text would arrive as `Text` |
| media playback | **not brokered** | see section 5 |

## 4. Default flip: not done

Process mode stays opt-in (`SARKO_PROCESS=1`). Every check that exists for it passes
(`--process` on Windows and Linux, the sandbox probe on both), but the conditions of the brief
are not met:
- media playback does not work in a sandboxed content process (section 5, item 1): flipping
  would break every `<video>`/`<audio>` page;
- scroll frame time on a large page is about +40% (budget +15%) until content frames keep
  retained layers (section 5, item 2);
- the bench numbers of this session come from a heavily loaded desktop (hibernate times
  varied from 12 ms to 15.5 s between runs); revive/hibernate budgets cannot be judged from them. The
  sandbox stream's quiet-machine numbers (tasks/sandbox.md) stand: warm revive 3.7-4.4 ms,
  re-hibernate 5-10 ms.
What the flip itself is, once those are done: `content_exe()` in proc_mode.rs returns the
content binary unless `SARKO_PROCESS=0` (one condition), and the settings page gets the
switch.

Per-tab cost in process mode (bench, Wikipedia): content process 61-64 MB private / 83-85 MB
working set vs 48-50 MB arena in-process (the arena is not all of a tab's in-process memory;
the process adds about 7 MB fixed cost, tasks/process-model.md). Idle CPU, content process +
broker loop: 12.5 ms/s vs 24.8 ms/s in-process for the same page (one run).

## 5. Remaining blockers

1. **Media playback** (the main one). `media/player.rs` runs Media Foundation (it fetches the
   URL itself), D3D11 decode and WASAPI output on a thread of the content process. Under the
   AppContainer + win32k lockdown none of that works (no network, no device access), so media
   elements in process mode do not play. Design (not built): the player is already a service
   behind `Player::spawn(Src)`, `Cmd`s and a `Shared` state, all outside arenas:
   - content side: `Player` becomes a proxy: spawn -> `Call {op: MEDIA_OPEN}` with the URL
     (or MSE), `Cmd`s -> fire-and-forget calls, `Shared` filled from a `MediaState` push
     (ready, duration, pos, playing, w, h, serial) the broker sends when it changes;
   - broker side: one real `Player` per (process, element id), owned by `Served`, dropped
     with the process; MF fetches with the broker's network;
   - video frames never cross processes: the recorded scene draws a media frame as a stand-in
     image blob (`media:<id>` key, as `gpu::mirror_blob` does for WebGPU canvases) and the
     broker substitutes the decoded frame when it rasters (`scene::Rx`); on the pixel path
     the frame is copied into the section like any image;
   - MSE: `Feed` bytes go over in `Call`s (16 MB pieces, as file reads).
   Test: `--process` plays tests/media/*.mp4 in a content process and checks `currentTime`
   advances and the broker's raster shows the frame.
2. **Retained layers and GPU CSS filters** for content frames: a recorded frame is one scene
   (filters on the CPU through blitz-paint). Scrolling a long page re-records the whole
   viewport each frame instead of moving layers. Upgrade: record `render_layers::LayerFrame`
   items (each its own scene) and their offsets, cache layer scenes in the broker by id.
3. ~~document.cookie reads are a round trip~~ done 2026-12-24: the content process caches
   document.cookie per document URL; the jar has a generation counter (net::cookie_generation)
   and the broker sends `Msg::CookiesChanged` (tag 24) to processes whose Hello lists
   `cookies-changed`, before the answer that changed it (a page sees its own Set-Cookie). 1 s
   TTL for expiry. storage-bench: 110.7 us per read before, 12.5-24 us after (loaded machine;
   4000 reads reached the broker 8 times). Chromium's shared-memory counter would avoid even
   the message; not needed so far.
4. ~~bfcache in process mode~~ done 2026-12-24: a content process gets each kept page's
   file from the broker (`op::SNAP_FILE`: created in the tab folder already deleted, sent with
   `Child::send_file`) and revives from that handle; back/forward in a content process now
   goes through `App::go` (it used a copy that skipped the bfcache). Gate: `--process`
   "bfcache" checks (pageshow persisted after back; no files left).
5. **sarko-host** is not on process mode (embed-proc stream, M3 E3).
6. Scenes larger than the frame section (33 MB at 4K) put that process back on CPU pixels.
7. IME: none in either mode (minifb shell); not a process-mode gap.

## Gates (this branch, release exes built on the VM, run on the Windows desktop unless noted)

| gate | result |
|---|---|
| `SARKO_PROCESS=1 browser --selftest --process` (Windows) | PROCESS SELFTEST PASS, 19 checks (hibernate/revive/session pixel-identical, clipboard x2, file pick, download, HTTP auth, storage x5, GPU scene x2) |
| same on Linux (VM, `--profile fast`, llvmpipe) | PROCESS SELFTEST PASS, 19 checks |
| `SARKO_PROBE=1 sarko_content --selftest` Windows | SELFTEST PASS; probe unchanged: home, Documents, TCP, DNS, process start, HKCU write denied; temp writable (exFAT) |
| same on Linux (VM) | SELFTEST PASS; probe: everything denied (namespaces user+pid+net+ipc, Landlock ABI 8, seccomp); `strace` no longer shows the refused `mkdir` of page storage |
| `browser --selftest` | pass (session restore pixel-identical in the child) |
| `--jstest` | all PASS, js errors 0 |
| `--jsrevive` | JSREVIVE PASS |
| `--forms` | 43 passed, 0 failed |
| `--interaction` | 0 failed |
| `--media` | 16/16 on the second run; first runs 14/16 and 15/16, master's exe also 15/16 on this loaded desktop (flaky "loadedmetadata + canplay", "poster" timing) |
| `sarko-host --selftest` | 0 failures |
| unit tests (VM) | `cargo test -p sarko` 27 passed; `blitz-arena --lib ipc` 2 passed (codec, scene round trip + garbage) |
| `bench --quick --no-c` before/after | no systematic in-process change; both runs vary 2-30x on hibernate and load numbers (loaded desktop), see section 2 for the proc suite |

## Shared-file hook lines (for the lead)

- `src/net.rs`: `DOWNLOADED` is `pub`; new `fetch_or_download(&mut RequestInfo, &dyn
  Interceptor)` (5 lines).
- `web/store.rs` (storage stream): `native` split into `serve` + remote hook (`set_remote`,
  `is_remote`, `replies`), `ls_snapshot`, `Area`/`set`/`origin_of`/`LS_QUOTA` public; `frame`
  is a no-op in a content process. `web/mod.rs`: `pub mod store`.
- `render.rs` (render stream): `Backend::Scene` (recorder), `Renderer::recorder`, `scene()`,
  `paint_scene()`; match arms for it (+54 lines, file now 750 lines: split before adding more).
- `forms/nav.rs` + `forms/mod.rs`: `save_download`, `note_download`, `downloads_dir`,
  `pick_files` (shared by the dialog path and the broker), `set_picked_file_reader`.
- `input/clipboard.rs` + `input/mod.rs`: `set_clipboard_remote`.
- `bin/browser.rs`: `proc_selftest` module line, `selftest(exe, &dir, &files)`.
- `bin/bench.rs`: `proc` suite (module, call, markdown, usage line).
New files: `ipc/scene.rs` (542 lines, 40 of them tests), `ipc/services.rs`,
`bin/browser_parts/proc_selftest.rs`, `bin/bench_parts/proc.rs`, `tests/storage-bench.html`.

## How to reproduce

    SARKO_PROCESS=1 browser.exe --selftest --process        # Windows; SARKO_DATA on E:
    SARKO_PROCESS=1 target/fast/browser --selftest --process # Linux VM
    browser.exe --selftest --probe file:///.../tests/storage-bench.html   (PROBE_EVAL=document.title)
    bench.exe --quick --no-c --only proc

## 6. Toward the default, 2026-12-29 (not committed; default stays single-process)

The complaint: page script runs on the chrome's thread. Process mode fixes that; this pass
closed the gaps found in the window-loop path. All paths below are in spikes/blitz-arena/src.

### Closed
| gap (as found) | fix |
|---|---|
| navigating / reloading a tab stuck in a script waited for the 10 s watchdog | ipc/content.rs reader sets `js::LEAVING` on Navigate, Go, Stop, hard reload; js_sm/watchdog.rs ends a script older than 500 ms; cleared when the next document arrives |
| a new tab with no started spare held the window loop until the process was ready (up to 30 s) | ipc/tabs.rs: `Resize` and `Open` queue in the pipe; only revive waits for `Ready` |
| find in page searched nothing | `Msg::Page` FIND / `Msg::Found` (chrome/find.rs) |
| zoom did nothing | `Msg::Page` ZOOM, synced per process in remote.rs `remote_tick` |
| target=_blank and window.open opened a second tab inside the content process (never shown) | ipc/services.rs `Picker::new_window` -> `Msg::NewWindow`, foreground tab; URLs a process may open are filtered (tabs.rs `may_open`) |
| pages saw devicePixelRatio 1 (1x images and canvas on a scaled display) | `Msg::Page` SCALE; content records at device scale and sends the scene in CSS px |
| Stop did nothing; Ctrl+Shift+R was a plain reload | `Msg::Page` STOP / RELOAD_HARD |

New wire tags (append-only): 25 `Page`, 75 `Found`, 76 `NewWindow`. A kept older engine ignores
25 and never sends 75 or 76.

### Measured (release, Windows, GTX 1070, offscreen GPU, one run each, shared desktop)
`browser --selftest --process --compare` (bin/browser_parts/proc_compare.rs), same window-loop
calls in both modes:

| | in-process | process per tab |
|---|---|---|
| longest loop turn while a page spins 3 s | 3001 ms | 4-5 ms |
| navigate a tab in an endless loop -> new page painted | 10.0 s | 0.55-0.58 s |
| new tab call holds the loop (median / max) | 0.1 / 0.1 ms | 8.4 / 9.1 ms (starting the next spare) |
| new tab painted, local page (median / max) | 20 / 25 ms | 31 / 47 ms |
| scroll frame, Wikipedia (median / p90) | 3.2-4.6 / 4.4-6.7 ms | 3.1-3.8 / 3.9-4.6 ms |
| memory, one Wikipedia tab | 44-46 MB arena | 60 MB private, 89 MB working set, + 34-37 MB in the broker |
| 150% scale, page pixels differing between the modes | - | 0.00% |

The broker growth is for the first Wikipedia tab after an in-process run in the same process, and
the in-process process-wide growth varied 74-122 MB, so only the arena and content-process numbers
are per-tab figures. The +40% process scroll time of section 2 did not reproduce with this
harness (offscreen, no readback, no window thread); confirm with `bench --only proc` on a quiet
machine before relying on it.

### Still open, by user impact (verified in code)
1. Media: media/mod.rs `Player::spawn` runs inside the sandboxed process, which has no network or
   devices. Design in section 5 item 1. Blocks the default. Stopgap to decide: a tab that creates a
   player reloads in the broker process (media works, that tab loses isolation).
2. DevTools / CDP: devtools/cdp.rs refuses `State::Remote`.
3. Save page and view source do nothing (chrome/source.rs `document_html`, chrome/html.rs).
4. Context menu has no Copy / Search selection / Paste for page text (chrome/commands.rs
   `page_menu` reads the arena); a page cannot cancel `contextmenu` (input/pointer.rs).
5. "Tabs kept in memory at most" counts only local tabs (chrome/settings.rs
   `enforce_live_limit`); a fix must account for hibernation finishing later.
6. `<link rel=icon>` ignored (chrome/favicon.rs falls back to /favicon.ico); page numbers in the
   panel; BroadcastChannel across tabs.
7. Retained layers and GPU CSS filters for content frames (section 5 item 2).
8. Revive still waits on the window thread (milliseconds with a ready spare, 30 s worst case).
9. window.open / _blank: no `window.opener`; a POST form to a new window loses its body.
10. Not a process-mode gap, found on the way: with no script on the page, a target=_blank link
    navigates the same tab in both modes (forms.js handles `_blank`; no JS context, no handler).
11. Not done: sarko-host switch-over, `bench` compare, Linux run of this pass.

### Gates, 2026-12-29
`--selftest --process` PASS (42 checks), `--process --compare` PASS, `--selftest` (restore
pixel-identical), `--jstest`, `--forms` 46/0, `--interaction` 0 failed, `sarko-host --selftest`
0 failures, `cargo test -p sarko` 54 passed, `blitz-arena --lib ipc` 3 passed (before the SCALE
change, which adds no codec). Not run: `--media`, `--anim`, `--jsrevive`, bench.

## 7. Media proxy, and more of section 6 (2026-12-29, not committed; default stays single-process)

Paths under spikes/blitz-arena/src.

### Design (changed from section 5 item 1)
Section 5 proposed a stand-in image whose pixels the broker substitutes when it rasters. Built
instead: the scene is cut at each video and handed to the broker's retained-layer compositor, so
the render thread draws new video frames alone (zero-copy textures, no re-raster, also while the
tab process is busy).
- media/proxy.rs: the content process forwards the media native ops (`Msg::Media`, tag 77; replies
  are `CallDone`) to the broker, which runs the same `execute` code on the same player table. The
  content keeps a player entry with no thread. MSE bytes go over in 16 MB pieces. The broker checks
  ownership per process, allows http/https/host-less file URLs, caps 64 players per process and
  drops them when the process's pipe closes.
- render_layers.rs `video_parts` / `remote_frame`, ipc/scene.rs "SCV1" (bounds-checked),
  render/remote.rs: base run, video items, the run above (controls, text over the video).
- A tab with audible players is not auto-hibernated.
- media/player.rs: Media Foundation and the MTA now start once per process and stay. Shutting
  them down with the last player crashed the broker (read of unloaded memory under
  Windows.Networking.Connectivity.dll) after closing a tab that played an http:// video. This
  is shared code, so it applies to single-process mode too.

### Also closed (section 6 items 3 and 4)
`Msg::Page` CONTEXT / SOURCE, answered by `Msg::PageData` (tag 78): the context menu gets the
selection and whether the focus takes text; view source and save page run when the document
arrives. Paste already worked (Ctrl+V is forwarded). Documents over 20 MB are cut.

### Measured (release, Windows GTX 1070, headless, 1080p30 H.264 + AAC, 10 s, shared desktop)
`MEDIA_BENCH=<mp4> SARKO_PROCESS=1 browser --selftest --process` (add `MEDIA_BENCH_LOCAL=1` for
the in-process baseline). Each composite includes a readback, which the window does not do.

| | in-process | process per tab |
|---|---|---|
| composite median / p95 | 3.4 / 5.9 ms | 4.9 / 5.9 ms |
| browser process CPU | 616 ms/s | 620 ms/s |
| tab process CPU | - | 27 ms/s |
| scenes sent by the tab | - | 4.5 /s |

One run each; CPU varied 570-920 ms/s between runs on this machine. Not measured: the Intel UHD
laptop, real YouTube, the windowed present path, battery or GPU load.

### Proof
`--selftest --process` checks (bin/browser_parts/proc_media.rs): progressive MP4 over HTTP,
playback advances, broker composites frames with no new scene, controls above the video, pause
and seek, close releases the player, audio, MSE append/EOS/play/seek past buffered, hibernate and
revive with MSE data, poster; then save page, view source, context-menu selection.

### Remaining
- Media: the CPU renderer (`SARKO_RENDER=cpu`) and pixel-path frames show no video in process
  mode; a rotated video fills its bounding box; MSE bytes held by the broker have no byte cap
  (player count only); DRM/EME not looked at; sarko-host and Linux/macOS not tried (media is
  Windows-only there anyway).
- DevTools (section 6 item 2): not done. devtools/cdp.rs drives a local `App` tab; it needs the
  CDP messages forwarded to a `Cdp` inside the content process, with its events sent back.
- Section 6 items 5-11 unchanged.

### Gates for section 7
Passed: `--selftest --process` (63 checks), `--selftest --media` 22/0, `--selftest` (restore
pixel-identical), `--jstest`, `--forms` 46/0, `--interaction` (exit 0), `--anim` 33/0,
`sarko-host --selftest` (exit 0), `cargo test -p sarko` 54 passed, `blitz-arena --release --lib --
ipc media` 14 passed. Not run: `--jsrevive`, `--process --compare`, bench, Linux.
Seen once under load, then passed: "stuck: hibernating the looping tab does not block the shell"
(2.5 s).


## 8. Parity pass, 2026-12-29 (not committed; default stays single-process)

Paths under spikes/blitz-arena/src.

### Closed
- **window.open / window.opener across tab processes.** One popup table, in the broker
  (popups/mod.rs). A content process turns every table operation into a broker call (ops
  1040-1048, `popups::serve`, acting for the tab the process shows, never one it names); opening
  is `Msg::OpenWindow` (tag 79, carries a POST body; the broker runs the same `forms::open_tab`);
  postMessage reaches the receiver as `Msg::Popup` (tag 26), reviving it if asleep, and waits in
  the process while the document loads. The session file keeps the windows.
- **DevTools** (devtools/remote.rs). Server, sessions, targets and lifecycle stay in the broker;
  Runtime, DOM, CSS, screenshot, emulation and response bodies are forwarded (`Msg::Cdp`, tag 27)
  to a server-less `Devtools` in the content process; console and network events come back
  (`Msg::CdpOut`, tag 80). F12 front end tabs stay in the broker. Input goes the normal way.
- **Live-tab limit** counts process tabs (not one playing media). **Page-declared favicons**
  (`PageData` ICON from the process). **Context menu paste** already worked; now checked.

Limits: a revived process has no isolated worlds, bindings or object handles from before, and its
console events resume at the next Runtime.enable. Headless (`--headless`) with SARKO_PROCESS=1
polls every 10 ms (no window to wake). As with storage, the broker believes the origin a content
process claims for a postMessage (no site isolation yet).

### Proof (release, Windows)
`--selftest --popups` 21/0 in both modes (includes a new POST-to-new-window check);
`--selftest --cdp` 67/0 in both modes; `--selftest --process` PASS with new checks in
bin/browser_parts/proc_parity.rs (icon, paste from the menu, limit of 2 of 4 tabs).
Also: `--selftest`, `--jstest`, `--forms` 46/0, `--interaction` 0 failed, `--media` 22/0,
`--jsrevive`, `--anim` 33/0, `sarko-host --selftest` (exit 0), `cargo test -p sarko` 54,
`blitz-arena --lib ipc` 3. Not run: bench suites, Linux.

### Measured: one process vs a process per tab (GTX 1070, shared desktop)

| | one process | process per tab | how |
|---|---|---|---|
| processes, 5 local pages | 1 | 7 (broker, 5, spare) | scripts/perf/proc-measure.py, median of 3 |
| private commit | 378 MB | 472 MB (+25%) | |
| private working set | 171 MB | 308 MB (+80%) | |
| working set, summed (counts shared pages again) | 259 MB | 602 MB | |
| idle CPU, 5 tabs | 1.6 ms/s | 3.1 ms/s | runs 0.0-4.7, noise level |
| new tab painted, local page (median / max) | 16-18 / 20-21 ms | 27-29 / 36-38 ms | `--selftest --process --compare`, 2 runs |
| new tab call holds the window loop | 0.1 ms | 7.1 ms | |
| scroll frame, Wikipedia (median / p90) | 2.6 / 3.3 ms | 2.6 / 3.1 ms | |
| page busy 3 s: longest loop turn | 3001 ms | 3 ms | |
| leave a tab stuck in a loop | 10.0 s | 0.58 s | |
| start, warm: first frame shown / page | 73 / 194 ms | 396 / 680 ms | scripts/startup-measure.py, 3 runs, 5-tab session |
| start, cold: shown / page | 318 / 1733 ms | 615 / 2380 ms | |
| close and start again: shown / old gone | 640 / 660 ms | 2089 / 1787 ms | |
| first run, empty profile: page | 250 ms | 2568 ms | |

The +40% scroll time of section 2 does not reproduce. Start was measured on a copy of
browser.exe in a folder of its own.

Start-up: `remote::install` runs before the first frame. Warm, `SARKO_LOG=startup=debug` splits it
as sandbox grant (icacls) 52-58 ms, engine id and spare process 264-272 ms (1.56 s on a new
folder's first run).

**Found on the way:** `ipc::os::grant_app_container` grants `(OI)(CI)RX` on the exe's folder, so
Windows rewrites the ACL of everything in it: 5 s on every start from the build folder (15 GB),
and a portable exe in Downloads would hand every file there to the container's read access.
Fix before default: grant the exe and its linker map only, and only when missing.

### Can it be the default?

Not yet. Features are close enough and the hang behaviour is far better; scroll is equal. What
stands against it, in order:
1. Start-up shows the window about 0.3 s later warm (1.4 s on relaunch, 2.3 s on a first run).
   Likely cheap to fix: show the first frame before `remote::install`, start the spare on a
   thread.
2. The folder ACL grant above.
3. Memory: +94 MB private, +137 MB private working set for 5 tabs; against the project's second
   goal, the owner's call.
4. Exit takes 1.1 s longer (every process writes its snapshot).

Still differs: a page cannot cancel `contextmenu`; no BroadcastChannel across tabs; page HUD and
panel numbers; retained layers and GPU CSS filters for content frames; no video with the CPU
renderer; revive waits on the window thread; sarko-host is not on process mode; Linux not run
for this pass.

## 9. Folder grant and start-up, 2026-12-29 (not committed; replaces 8's start numbers)

### Sandbox grant (tasks/sandbox.md 2, item 6)
Per file (exe, smlayout, map), only when missing, the old folder-wide ACE removed; Landlock
narrowed to the exe file. Proof: `sarko_content --selftest` (17 PASS).

### Start-up
- The first content process starts and reaches `Ready` on its own thread (`Tabs::start_spare`);
  with `Tabs::defer` (the shell) tabs that need it wait in `pump`, so the window frame comes
  first and the window thread never sits through process init.
- The decoder probe (`media::installed_mask`, ~300 ms of Media Foundation) is read from
  `<profile>/codecs`, written by each run's probe; the first run still waits, off the window
  thread.
- The log line `first frame` (startup-measure's `page`) now waits for the page's pixels; before,
  process mode could log a frame without them, so its old `page` numbers were too low.

startup-measure.py, 3 runs, 5-tab session, release, copy of browser.exe in its own folder,
GTX 1070, screen scale 150%, ms (shown / page):

| | before, process | after, process | one process |
|---|---|---|---|
| warm | 396 / 680 | 78 / 309 | 75 / 129 |
| cold | 615 / 2380 | 76 / 339 | 77 / 156 |
| close and start again (shown / page) | 2089 / 2377 | 180 / 410 | 95 / 147 |
| old process gone | 1787 | 197 | 107 |
| first run, empty profile: page | 2568 | 254 | 101 |
| warm at SARKO_SCALE=1 | - | 71 / 166 | 69 / 115 |

The drop in the old process's exit time (1787 to 197) was not traced to a change.

Left:
- **Page at 150%: 180 ms behind.** A tab is hibernated at dpr 1.5 (GPU); until the GPU is up
  the broker takes pixel frames, which the content process paints at dpr 1 (`ipc/content.rs`
  Render), so the revived page is laid out again (~140 ms for a 1500-row table), then again
  at 1.5. Fix: pixel frames at device size, `paint_remote` blitting them 1:1.
- At scale 1 the ~50 ms left is the revive and first raster in another process.
- Relaunch: the new process waits for the profile lock while the old one writes snapshots
  (~100 ms durable write for the one live tab, the rest as single-process).
- Kept older engines (after an update) still start on the window thread (`restore_session`).

### Can it be the default?
Window-up time, the ACL problem and most of the start cost are gone. Against it: the 150%
first-page gap above, memory (section 8), and the "still differs" list. Owner's call.


## 10. Process-mode bug pass, 2026-12-31 (not committed; default stays single-process)

Fixed: a response over 40 MB killed the content process in a reload loop (`ipc::recv_broker`);
CDP init scripts and bindings did not reach content processes (`devtools/inject.rs` `sync`);
a page's open `fetch()` counted as loading, so polling pages never finished or slept
(`ipc/content.rs`); auto-sleep took process tabs that were playing audio (`engine.rs`).

Open, blocks the default: no WebGL or WebGPU in a content process (both false; true in one
process); YouTube watch page flashes blank in process mode (live smoke: process 5/5 FAIL, some
ending blank; one process 2/2 PASS; skipping the paint while `hold_paint` did not help);
`gnar` needs WebGL. Start-up was not re-measured (section 9 numbers stand).

Real window, GTX 1070, shared desktop, one process / process per tab:
wheel to present 6.9-9.1 / 7.5-9.2 ms; tab switch 11.9-12.8 / 7.8-9.8 ms; hibernate
2.2-2.7 / 8.3-10.7 ms; revive call 5-6 / 26-32 ms; private memory 1 tab 387 / 339 MB, 5 tabs
772 / 740 MB; private working set 180 / 206 and 458 / 555 MB.

## 11. White flashes with a video, 2026-12-31 (not committed)

Cause: `remote.rs` `remote_paint` filled the page region white before `paint_remote` added the
compositor's page. The page layer then overlapped a layer, so `LayerList` marked every video
frame `overlay` and `render_gpu.rs` sent the whole frame through vello, with the composite bound
as an image (`override_image`), instead of copying the composite straight to the window. That
path intermittently drew the page white. The fill now happens only when there is no compositor
page. In-process pages never had the fill.

Proof: `--selftest --process` "media: the video page's composite is not drawn over another
layer" fails with the fill restored. Live YouTube in process mode: 4 of 4 runs flashed before,
3 of 3 passed after (one run each of `youtube,youtube,youtube`).

Not explained: why vello's image path drops the composite for a few frames (not an overflow, not
a missing item texture: both were logged; image atlas pressure is a guess). The same path is
still used when something overlaps a video page (load bar, menu, popup), in both modes; it may
be the single-process YouTube flash of quality-gates.md "Live smoke".

The live smoke now has `youtube-process` beside `youtube`, and a run in process mode reports the
telemetry event `session: process per tab`.

## 12. The default on Windows, 2026-12-31

`chrome/settings.rs` `PROCESS_TABS`: a process per tab unless the renderer is the CPU one, the run
is headless, or `SARKO_PROCESS=0`. The preference is now `tab-processes`: every save had written
the old `process-tabs` as "off", so it says nothing about what the user wanted. Linux stays on one
process until its content process is tested; macOS has no sandbox.

- **fetch() streams.** The broker sends the body as it arrives (`Msg::FetchPart`, tag 28) to pages
  that asked for it (`Msg::Stream`, tag 82); an abort ends the download. Before, a page saw nothing
  until the whole body was there. Check: `--process` "a slow body arrives in pieces".
- **Input waited behind downloads.** The content loop took one message per turn, so a burst of
  finished requests delayed clicks and evaluations by a turn each. It now takes all that wait.
- **A full ring stalled the page.** Bulk GL bytes wait at most 20 ms for room, once; then they go
  through the pipe until there was room again (`Ring.stuck`). Uploads of 1 MB and more wait up to
  5 s instead: the pipe is slower than the wait.
- Live check: `gnar` and `youtube` run in the default mode, `gnar-one` and `youtube-one` in one
  process.
- **caches.** The broker runs the Cache API's file work (`web/cache.rs` `serve`, `Msg::Cache`, tag
  83); bodies over 16 MB go in several messages. ponytail: every match copies the entry list over the
  pipe; keep it in the content process with a revision if a site's lists grow.
- **A page slept on its own request.** A fetch() or script asked for in a timer went out with the
  next wake-up. `next_js_due` (engine.rs) is now due at once while something is not asked for yet.
- **One input event per turn.** Taking every waiting message made a click and the Ctrl+V after it
  share a turn, and the paste was lost. The loop stops after one pointer, key or text event.
- **A canvas vanished for a frame after a resize** (gnar). The page's scene named the new size before
  the broker had drawn it. The page now waits for the first frame of a new size; replaced images
  stay for three more scenes (gpu/compose.rs `retire`). gnar: 0 of 7 runs flash, 2 of 2 before.
- **Canvases died after the renderer was replaced** (driver reset, a second renderer). wgpu
  compares devices by an id that every instance counts from the start, so the compositor's cached
  pipeline of the old device passed for the new one. `gpu/device.rs` `is_renderer` compares the
  instance too. Check: `--process`, three "webgl:" lines after the GPU checks.
- **Frosted glass was drawn on the CPU** (`backdrop-filter`, `filter`): 73% of the tab process's time
  while panes scrolled (25-54 fps). The filter regions now go over as a scene and a list of
  operations (`ipc/scene.rs` `encode_filters`) and the broker's GPU runs them once
  (`render_fx.rs` `ensure`): 60 fps. Checks: `--process` "gpu: tab 2" (`tests/gpu/filters.html`).
- **Scrolling cost a core** (2027-01-01, fixed): the tab process was asked for its next frame as soon
  as the last had arrived, not when it was shown. A scroll recorded 14,526 frames for 457 on screen.
  A taken frame now holds the next one until it is painted (`Tabs::painted`). Plain text: tab 830
  -> 87 ms/s, window process 245 -> 104; one process: 170-220. Check: `--process` "a changing page
  makes a frame per painted one".
- **Retained layers across the pipe** (`ipc/scene/layers.rs`): the page goes over as items, each only
  when it changed. ponytail: a changed item is sent and rastered whole; send its dirty rows
  (`Draw::Rows`) if a page needs it (panes: one full-size item changes every frame).
- **The first tab of a new profile waited 310-385 ms** for the decoder probe. It now starts without
  VP9, AV1 and Opus while the probe runs (`media::installed_mask`): 10-26 ms.
- **"Loading" ended with the last script**, not at the load event as in one process, so the tab
  looked busy for longer (bing 864 -> 342 ms).
- **Every wheel and mouse move ran the page's handlers** (icon-kitchen: 37 fps, late 66%). The tab
  process merges them to about one per frame (`ipc/content.rs` `input_due`): 58 fps, late 0.7%.
- **Closing a tab and start-up waited for the disk** to delete tab folders. It now happens on a
  thread (`ipc/tabs.rs` `close`); `restore_session` sweeps what a crash or an exit left.
- Still missing in a content process: WebGPU, video as a WebGL texture, video with the CPU renderer.
- Open: gnar is ready in 18.0 s against 14.4 s in one process (medians of 3, live). A DevTools
  evaluate sent right after Page.navigate from the new-tab page is never answered.
