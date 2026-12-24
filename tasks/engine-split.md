# Engine split: a versioned engine plus a shell that can change weekly

Status 2026-12-24: design only, nothing built. Owner goal: weekly releases that change only
the shell (window, chrome UI, settings, network glue, updater) must not invalidate hibernated
tab snapshots. Related: tasks/aslr.md ("months" and "Status"), tasks/process-model.md,
tasks/sandbox.md, tasks/snapshot-format.md, tasks/blitz-statics.md.

Claims are checked against the source named next to them. **Assumption** marks anything not
verified; section 8 lists them with the cheapest way to settle each.

## 0. Summary and recommendation

- A snapshot is a raw memory image. It stays valid only while the code image that wrote it is
  byte-identical (vtables, function pointers, SpiderMonkey heap format, JIT immediates). So
  "engine versioning" means: keep the exact bytes of every engine build that still owns a
  snapshot, and run old tabs in them.
- **The process-mode content process already is a separate engine.** `sarko_content` is its
  own exe, is the only binary that ever touches tab arenas in process mode
  (process-model.md "Engine / arena changes"), and the shell already finds it by path
  (`browser_parts/proc_mode.rs:20-26`, `ipc/tabs.rs` `Tabs::new(exe, ..)`). Everything the
  split needs beyond that is identity, a handshake, a store and a build-system cut.
- Recommended order:
  1. **Stage A (Windows, Linux, macOS): engine = a versioned host exe**
     (`engines/<id>/sarko_content`), shell = the existing broker. None of the hard problems in
     section 3 appear: the allocator, IAT hooks, linker map, TLS and `code_addr` stay exactly
     as today because the engine is still a whole exe.
  2. **Stage B (Windows first): engine = a DLL** (`sarko_engine.dll`) loaded by the content
     host *and* by the shell, for one copy on disk and shared code pages. Needs section 3 in
     full. Worth it only if the doubled disk and RAM of Stage A hurt (section 2.3).
  3. Linux and macOS keep Stage A permanently: a `.so`/`.dylib` loads at a random base in
     every process, which makes every revive a rebase (aslr.md approach F), unlike today's
     fixed non-PIE exe (`build.rs:6`). Android uses the reserved-address load of aslr.md
     approach D.
- The three prerequisites are shared by A and B and are most of the work: an engine identity
  that survives copying and re-linking (section 1), cutting `chrome`/`update`/`install`/
  `telemetry` out of the engine crate (section 2), and a versioned IPC dialect (section 4).

Top risks: (1) the engine crate is not cuttable cheaply (`App` embeds `chrome::Shell`);
(2) old-engine tabs need IPC and scene-format compatibility for N versions, forever;
(3) process mode is still opt-in, so most users get no benefit until it is the default.

## 1. Facts today

| Fact | Where |
|---|---|
| One exe ships; `sarko_content.exe` and `sarko-host.exe` are not packaged | scripts/release-alpha.sh:11 |
| The updater swaps one file: renames the running exe to `.old`, renames the download in | update.rs `swap_in`, :66-84 |
| `build_id` = hash(size, mtime) of `current_exe()`; written to every snapshot header and checked on open | arena.rs:585-598; arena_snapshot.rs:436, :524 |
| `build_id` also keys the on-disk script-stencil cache | js_sm/stencil.rs:115, :208, :213 |
| `code_addr` = address of `code_anchor`, a function compiled into whichever binary includes arena.rs | arena.rs:602-606; arena_snapshot.rs:437 |
| Snapshot header is `#[repr(C)]`: magic@0, version@8, slot@12, platform@16, page_size@20, build_id@24, code_addr@32 | arena.rs:62-70 |
| Rebase: exe range from `os::image()`, other modules from the recorded module table | arena_rebase.rs:108-137; arena_os/windows.rs:208, :221 |
| `arena.rs` is compiled twice: as `sarko::arena` and by `#[path]` into `blitz_arena::arena` | src/lib.rs:7; spikes/blitz-arena/src/lib.rs:25 |
| `#[global_allocator] static GLOBAL: arena::Router` is declared in every bin | bin/browser.rs:29, bin/sarko_content.rs:21, and 6 more bins plus main.rs |
| Process mode is opt-in (`SARKO_PROCESS=1`); blockers listed in process2.md section 5 | tasks/sandbox.md:193-199 |

Why a shell-only release breaks snapshots today: `browser.exe` is the only file; any release
changes its size and mtime, so `build_id` changes and `Hibernated::open` returns InvalidData
("written by a different build", arena_snapshot.rs:525). The tab reloads from the page-state
floor (aslr.md "Page state floor"). Even a bit-identical rebuild would fail, because mtime is
part of the id.

### 1.1 Engine identity (shared prerequisite, about 2 days)

Status 2026-12-24 (first slice done): on Windows `build_id()` is the image's PE TimeDateStamp
and SizeOfImage (`arena_os::image_stamp`), read from the mapped headers. A copied or
re-downloaded identical exe keeps its snapshots and stencil cache (test
`arena::tests::revive_in_copied_exe`: copy with a new mtime revives). Post-link patching
(embed-smlayout.py) and signing leave the stamp alone. Linux/macOS still use size+mtime
until an ELF/Mach-O build-id note is read. Header prefix frozen (offset asserts in arena.rs)
and `arena::peek_writer(path) -> Writer { version, platform, engine }` reads it for any
snapshot version (test `peek_writer_reads_prefix`); a refused snapshot now names both engine
ids. Open: the patched-block id and `/Brepro` (not needed while releases reuse the previous
engine file, 5.3; testing it changes rustflags and rebuilds everything).

- Replace `build_id()` (arena.rs:585) by an **engine id**: 8 bytes (header field width is
  fixed at `u64`, offset 24). It must be (a) the same for byte-identical engine files after a
  copy or re-download, (b) different for any other build.
- Source of the id, best first:
  1. A constant in a patched block, like `EMBEDDED` in js_sm/statics.rs:105. The release
     script already patches that block after linking (scripts/embed-smlayout.py); extend it to
     also write `hash(image bytes with the block zeroed)`. Authenticode signing happens after
     (embed-smlayout.py docstring: "Sign the exe after this step"), so the id must be read
     from the block, never recomputed from the signed file.
  2. Dev builds with no patched block: PE TimeDateStamp + SizeOfImage (already read by
     `statics::os::image_key`, statics/windows.rs:67), plus `/Brepro` so the stamp is a hash.
- Freeze a **header prefix**: magic, version, slot, platform, page_size, build_id (first 32
  bytes) never change layout, in any arena version. Then the shell can call
  `peek_engine(path) -> (version, engine_id)` on any snapshot written by any era without
  loading that era's code. Today `read_info_from` (arena_snapshot.rs:511-526) checks version
  and build together, so an old snapshot reports only "different build".
- Keep the stencil cache keyed by the engine id (stencil.rs:115, :208 already call
  `arena::build_id()`; no change besides the new meaning).

## 2. What lives where

### 2.1 Engine: everything a tab arena can point into

A tab arena holds pointers into: Blitz/Stylo/Taffy/Parley code and rodata (vtables,
`&'static` data), Rust std items that the engine's types reference, SpiderMonkey and its glue,
the JS bindings, and the allocator code itself (arena.rs `Router` is called through the
global-allocator shim; function pointers like `QUIESCE`, arena.rs:495, live in process
statics, not arenas). Concretely, in `spikes/blitz-arena/src/lib.rs`:

| Module(s) | Side | Reason |
|---|---|---|
| `arena` (src/arena*.rs), `net` types, `common`, `engine` (App, Tab, Root), `jsdom`, `js`, `js_sm`, `webstd`, `web`, `bindings`, `html`, `forms`, `editing`, `frames`, `shadow`, `anim`, `dnd`, `devtools`, `gpu`, `media`, `session`, `bfcache`, `loading`, `caret`, `input`, `imagecodec`, `stencil`, `jsrevive`, `framelog`, `logging`, `prof`, `boot`, `render` (recorder side), `ipc::content`, `ipc::scene` (encoder) | **Engine** | Reachable from page state or from code that runs inside arenas |
| `chrome` (4991 lines), `install`, `update`, `telemetry`, `embed` (window host), `ipc::broker`, `ipc::tabs`, `ipc::services` (broker half), `bin/browser.rs` and `browser_parts`, `vsync`, `render` (GPU presenter, scene decoder), `net` client (reqwest/rustls) | **Shell** | Never referenced by a snapshot (invariant 4: OS resources outside arenas) |
| `api` (Engine, canvas host), `embed`, `sarko_host` | **Static embedders** | Link the engine rlib directly; see 2.4 |

`render.rs` is split by role: the content side records vello scenes without a device
(`Renderer::recorder`, ipc/scene.rs header), the broker side owns wgpu. Both are in one file
today; the cut is per `impl`, not per file (**Assumption**: render.rs, render_gpu.rs and
siblings separate cleanly; count `wgpu`/`GpuDevice` references on the content path before
estimating).

### 2.2 Concrete coupling points that block the cut

The engine crate cannot be built without the shell today:

1. `App.shell: crate::chrome::Shell` (engine.rs:267) and `App.chrome: Option<Arena>`,
   `chrome_buf`, `chrome_dirty` (engine.rs:247-249): the chrome is an HTML document in a
   *non-hibernated* arena rendered by the engine (chrome/mod.rs:267 `render_chrome`).
2. Navigation hooks into chrome: `chrome::pages::intercept` / `pages::html` / `pages::error_page`
   (engine.rs:342, :369, :470), `chrome::settings::search_url` (engine.rs:186, :195).
3. Page-side calls out: `chrome::panel::log` from jsdom.rs:196 (console panel),
   `chrome::downloads::{begin,progress,end}` from forms/nav.rs:494-499,
   `chrome::panel::process_memory` from embed/mod.rs:198, `chrome::win::wake_window` from
   ipc/broker.rs:100, `chrome::panel::console_of` from revive_probe.rs:69.
4. `update::version()` / `TAG` used by engine.rs, telemetry.rs, install.rs (user agent and
   about page); `telemetry` called from session.rs.
5. `embed::hooks` is called from engine.rs and jsdom.rs (preload, console capture): this is an
   existing precedent for "engine calls out through hooks that do nothing until enabled"
   (embed/hooks.rs header). Use the same pattern for 2-4: a `ShellHooks` trait object set once
   at start, stored in a process static (system heap, never in an arena).
6. `net.rs` is `#[path]`-included (lib.rs:80) and pulls reqwest, rustls, webpki-roots. The
   engine only needs `Request`/`Response`/`Interceptor`; the content process already runs
   with an `Interceptor` that answers every fetch (ipc/content.rs:~190,
   process-model.md "Network through the broker"). Gate the client behind a cargo feature so
   the engine build has no reqwest: smaller image, fewer statics to audit, and a network
   change no longer changes the engine id.
7. The shell calls 40+ distinct `App` methods and fields directly (browser.rs: `app.tabs` 29,
   `app.w` 24, `app.content_dirty` 22, `app.renderer` 17, ...). That is the in-process mode;
   process mode already replaced it with `Tabs` + `Msg` and rebuilds a mirror `App` only for
   the chrome document (proc_mode.rs `mirror`). The in-process browser loop therefore cannot
   survive the split and is replaced by process mode (section 6, phase 6).

Cheapest cut: a cargo feature `shell` in blitz-arena enabled only by the shell binaries,
with the engine build compiled without it. Items 1-4 become `#[cfg(feature = "shell")]` plus
the hook trait. A true two-crate split (`sarko-engine`, `sarko-shell`) is cleaner but moves
files; defer it until the feature cut works. Gate: `cargo check -p blitz-arena --no-default-
features` for the engine build and the existing full build must both pass.

### 2.3 Cost of two copies (Stage A)

Stage A ships the shell (which still contains an engine, to render the chrome document and run
the GPU presenter) plus the content engine exe: two copies of the engine code on disk and no
shared code pages between `browser.exe` and `sarko_content.exe` (separate files). aslr.md
estimates about 90 MB of disk per kept build; with compression see 4.2. This duplication is
the only reason to do Stage B.

### 2.4 Static embedders keep working

`bench`, `corpus`, `sarko-host`, the canvas host (`api/canvas`) and all selftests link the
`blitz_arena` rlib exactly as today. The rlib stays the single source of truth (CLAUDE.md "one
source of truth"); the engine exe and DLL are thin wrappers over it. The canvas host cannot
move behind a C ABI: its API exposes `vello::wgpu` types (api/canvas/mod.rs: "the wgpu sarko
renders with: a host must use this one"). It is a static-link API by construction; mark it
so in its docs.

## 3. Hard problems (Stage B, the DLL) and how Stage A avoids them

For each: today's mechanism, what breaks in a DLL, proposed fix. Stage A column: unchanged.

### 3.1 Global allocator across the boundary

- Today: each binary declares `#[global_allocator] static GLOBAL: arena::Router`
  (bin/browser.rs:29 etc.); `Router::alloc` routes by the thread's `CURRENT` slot
  (arena.rs:436-441, :470) and frees/reallocs by address (`slot_of`).
- In a split: a `cdylib` has its own std and its own `#[global_allocator]`; the shell exe has
  another. Rust allocations of one are not valid for the other's `dealloc`.
- Fix: put `#[global_allocator]` in the cdylib crate only (engine side). The shell keeps
  `System` (or its own allocator). Boundary rule, enforced by the API shape (section 4): **no
  allocation crosses.** Inputs are borrowed `(ptr, len)`; results are copied into a buffer the
  caller provides, or returned as an engine-owned handle freed by an exported
  `sarko_free(handle)`. No `String`, `Vec`, `Box` or `Arc` in any exported signature.
- Arena memory must never reach shell `free`: the CRT `free` is shared (ucrtbase) but an arena
  pointer is not a heap pointer. Same rule, same enforcement.
- The `Router` fallback for threads with no current slot is `System`, i.e. the process heap
  shared by both modules; that is harmless as long as the rule above holds.
- Add a debug-only check: exported functions assert `arena::current_slot().is_none()` on
  entry and exit (the shell must never be inside an arena).

### 3.2 SpiderMonkey process statics and the linker map

- Today: `js_sm/statics.rs` finds SpiderMonkey's writable data by parsing the exe's `/MAP`
  (statics/windows.rs `parse_map`), caches the layout in `<exe>.smlayout` or an embedded block
  (statics.rs:105-120), and reads the PE headers of `GetModuleHandleW(NULL)`
  (statics/windows.rs:7, :50, :67, :170).
- In a DLL: `GetModuleHandleW(NULL)` is the shell exe. `section(".data")`, `image_base`,
  `image_key` and `tls_block` would read the wrong image. `map_path()` (statics.rs:65) derives
  the map from `current_exe()`.
- Fix:
  1. One helper `engine_module() -> HMODULE` = `GetModuleHandleExW(FROM_ADDRESS, &anchor)`
     where `anchor` is a function in the engine (the same `code_anchor` idea). Replace every
     `GetModuleHandleW(null)` in js_sm/statics/windows.rs and js_sm/hooks/windows.rs:233 by it.
     Stage A: `engine_module()` returns the exe; no behaviour change.
  2. Link the cdylib with `/MAP`. `.cargo/config.toml` sets `-C link-arg=/MAP` for the whole
     target, so it applies to the DLL; build.rs must name the map (`cargo:rustc-cdylib-link-
     arg=/MAP:<path>`) and the lookup derives the path from `GetModuleFileNameW(engine_module)`
     instead of `current_exe()`.
  3. The embedded layout block (`EMBEDDED`, 2 KB) lives in the DLL; `embed-smlayout.py` runs on
     the DLL. Its `--write-smlayout` trigger is an exe flag handled in `common::early`
     (common.rs:370); a DLL has no argv, so export `sarko_engine_write_layout()` and run it from
     a 20-line host (`rundll32`-style or the content host with `--write-smlayout`).
  4. SpiderMonkey's thread-locals are located through the module's `_tls_index`
     (statics/windows.rs:170-179: TEB `gs:[0x58]` + index). The DLL has its own `_tls_index`;
     the map lookup already finds a symbol of that name. **Assumption**: implicit TLS of a
     DLL loaded with `LoadLibrary` is allocated for threads that existed before the load (true
     for Vista and later per Microsoft documentation, to be confirmed on this exact toolchain by
     the Phase 5 spike: engine DLL loaded after the shell's threads exist, then
     `tls_block` on a pre-existing thread).
- The `SM3` cache magic (statics.rs:94) keys on image stamp and size of *the image
  that contains the code*, so it works unchanged once `image_key` reads the DLL.
- Anchor check (world.rs:72-77): the symbol is a SpiderMonkey function; it is inside the DLL,
  consistent with the DLL's map.

### 3.3 IAT hooks

- Today: `patch_iat` (hooks/windows.rs:228-264) walks the import descriptors of
  `GetModuleHandleW(NULL)` and replaces `malloc`, `calloc`, `realloc`, `free`, `_msize`,
  `_aligned_*`, `VirtualAlloc`, `VirtualFree`, `exit` with hooks. Rust std, mozjs and zlib
  inside the exe all call through that IAT, so SpiderMonkey allocations land in arenas.
- In a DLL: the objects (mozjs, jsglue, Rust std of the DLL) are in the DLL's import table.
  Patch that table: same function, `base = engine_module()`. The shell exe's imports are not
  touched, which is what we want (shell code must never allocate in an arena).
- `h_exit` (hooks/windows.rs:54-63) exists so that when `main` returns, no static destructors
  run on a hibernated tab's world. In a DLL, static destructors run at `DLL_PROCESS_DETACH`,
  which the hook on the *engine's* `exit` import does not intercept. Fix: the engine exports
  `sarko_engine_exit(code)` (flush, then `TerminateProcess`), and the host/shell calls it
  instead of returning from `main`; never `FreeLibrary` the engine. **Assumption**: static
  destructors of a DLL run on `ExitProcess` (they do for MSVC CRT DLLs; confirm with a test
  that leaves SpiderMonkey initialised and returns from main).
- The DLL's CRT: Rust links the dynamic UCRT, so `malloc` in the shell and in the DLL is the
  same ucrtbase function; the IAT patch is what separates them. **Assumption**: mozjs's
  prebuilt library uses `/MD` (the world audit already counts ucrtbase pointers, aslr.md
  "Reboot survival"); if it used `/MT` the hooks would not catch it today either.
- Linux: `--wrap` is applied to the final link (build.rs:6-10) and covers objects inside it. For a
  `.so`, pass the same flags with `cargo:rustc-cdylib-link-arg`. Stage A: unchanged.

### 3.4 Identity: `build_id` and `code_addr`

- `code_addr` is already correct for a DLL: `code_anchor` is compiled into whichever binary
  includes arena.rs, so in the DLL it is a DLL address (arena.rs:602-606). Because the same
  file is also `#[path]`-included into the shell (if the shell links the rlib statically),
  the shell must **not** call into its own copy for anything snapshot-related; the DLL is the
  only owner of arenas in that process. Enforce by naming: the shell crate depends on a
  `sarko-engine-api` crate (types and C declarations), not on `blitz_arena`.
- `os::image()` (arena_os/windows.rs:208-211) and `Classifier.exe` (windows.rs:544) use
  `GetModuleHandleW(NULL)`. Change both to `engine_module()` so `moves()` (arena_rebase.rs:112)
  compares the DLL range. The module table already lists every loaded module including the
  DLL, so a DLL that moved but has the same stamp and size is also rebased through the table;
  the `code_addr` delta then covers the same range twice. Fix: skip a table entry whose
  base equals the old `code_addr` image. Gate: `SARKO_CHILD_EXE` forced-move run
  (aslr.md) must report the same pointer count as today.
- `build_id`: section 1.1. For a DLL the id is the DLL file's identity, not the process's.
- `pin_image` (ipc/win.rs:581) maps the exe with `DONT_RESOLVE_DLL_REFERENCES` so all content
  processes of one broker get one base. For a DLL the same call works unchanged (it is the
  documented use of that flag); Windows loads a DLL section at one base per boot while any
  process maps it. Call it for the current engine's DLL, and for each older one a process of
  that engine uses.

### 3.5 Thread-locals and the page thread

- Engine thread-locals (13 `thread_local!` sites; arena.rs:436 `CURRENT`, js_sm/mod.rs:58,
  :639) live in the DLL's own TLS; fine. Shell threads never enter arenas.
- The page thread must run on the pinned stack `PAGE_STACK = 0x0E00_0000_0000`
  (common.rs:298-366): SpiderMonkey stores an absolute native stack limit in each JSContext.
  Today the process's main thread switches `rsp` and the TEB bounds. In a shell the main
  thread is the window thread and must keep its own stack. Fix: the engine creates one
  **engine thread** (a normal `CreateThread`, then `on_page_thread` inside it, which works
  from any thread because it only edits the calling thread's TEB), and every exported call
  becomes "post closure, wait for result". In process mode the content process still runs the
  engine on its main thread, as `sarko_content.rs:34` does today, so the host exe needs no
  engine thread.
- Cost: one thread hop per call (**Assumption**: 10-50 us; measure). Calls are coarse
  (per input event, per frame, per pump), never per DOM operation.

### 3.6 Panics and unwinding

- A panic unwinding out of an `extern "C"` function aborts the process (Rust 1.81+ for
  `extern "C"`; CLAUDE.md "Code health": panics in `extern "C"` callbacks abort). Every export
  is `extern "C"` and starts with `catch_unwind`, returning a status code; the panic message
  is stored in a thread-local engine string readable through `sarko_last_error()`.
- Callbacks into the shell (fetch, wake, hooks) are also `extern "C"` function pointers in a
  table; a panic in shell code aborts. The shell wraps them in `catch_unwind` too.
- The crash reporter (`world.rs` `install_crash_reporter`, `gMozCrashReason`) is installed by
  `process()`; it is per process and works from the DLL because it is an SEH filter, not a
  Rust hook. **Assumption**: `logging::crash_line` can find the module list from either image.

### 3.7 Statics arena (slot 0) and the font pack

- Slot 0 is created by `engine::prewarm` (engine.rs:1382-1432) *inside the engine*, at
  `arena::BASE`, in every process. Stylo/Parley/Vello lazy statics are Rust statics in the
  engine image whose contents point into slot 0. That is the same relationship as today
  between exe `.data` and slot 0; moving both into the DLL keeps it. `statics_fp` (the font
  pack fingerprint, common.rs) already refuses a snapshot whose slot 0 would differ.
- The font pack maps system font files at `PACK_BASE = 0x0F00_0000_0000` (common.rs:13) and
  is engine-owned. The shell also needs the pack to decode scenes by font address
  (`Tabs.pack`, ipc/tabs.rs): it maps its own, deterministic from the same files. A font
  update changes `statics_fp`; engines kept for old snapshots then also need their old pack
  (aslr.md "Months": keep a copy per kept engine, or reload). Decision: reload; do not keep
  fonts. The page-state floor already covers it.
- Per-process cost: prewarm is 15 ms per content process (process-model.md measurements) and
  does not change.

### 3.8 cdylib vs dylib vs C ABI

| Option | Verdict |
|---|---|
| Rust `dylib` (unstable Rust ABI, one std shared) | Rejected: the shell would have to be built by the identical compiler, features and std; defeats independent versioning |
| `cdylib` exposing a flat C ABI | **Chosen.** Stable across compiler versions; no Rust types cross |
| `cdylib` exposing a Rust-ABI trait object table | Rejected: layout is not guaranteed across rustc versions |
| Keep the engine an exe and talk IPC | Stage A; the same interface as a message set, no ABI at all |

C ABI shape (section 4.1) is deliberately the same set of operations as `ipc::Msg`, so Stage
A and Stage B implement one interface twice (pipe versus function pointers) and the shell
has one `EngineClient` trait with two backends.

### 3.9 Link and build specifics (Stage B)

- `spikes/blitz-arena/Cargo.toml` has no `[lib]` table (rlib). Add a new workspace member
  `spikes/engine-dll` (crate-type `cdylib`, depends on `blitz-arena`), holding only
  `#[global_allocator]`, the C exports and `build.rs` link args. Binaries keep linking the rlib.
  The root workspace members are listed in Cargo.toml `members` (needs a line).
- `build.rs` today passes `/DELAYLOAD` per `sarko_content` bin (build.rs:20-26); a DLL needs
  `cargo:rustc-cdylib-link-arg=/DELAYLOAD:...` and `delayimp.lib` for the same list, so the
  win32k lockdown still works when the content host loads the DLL (the host itself must not
  import user32).
- The icon resource and `sarko_dxc` embedding (build.rs:36-66) are shell concerns; D3D12's
  `dxcompiler.dll` is written by `render.rs Gpu::dxc_file` from bytes embedded in the exe,
  so the GPU presenter stays in the shell.
- `scripts/release-alpha.sh` builds one bin; it becomes: build engine (or reuse, section 5.3),
  build shell, embed layout in the engine, package both.

## 4. Interface between shell and engine

### 4.1 The minimal API: what a newer shell must be able to do to an older engine

The existing surfaces are already the right size:

- `ipc::Msg` (ipc/mod.rs:34-130): Open, Navigate, Revive, pointer/key/text/wheel input,
  Resize, Go, Render, Hibernate, FetchDone, CallDone, LsChanged, Visible, Crash (tests);
  engine to shell: Ready, State, Dirty, OpenTab, Fetch, Call, Frame, Hibernated, Revived,
  Error. This is the per-tab contract a thin shell needs, and it is already exercised by
  `browser --selftest --process` and `sarko_content --selftest`.
- `api::Engine` (api/mod.rs:37) and `embed::protocol` (protocol.rs, v3, JSON, `MIN_PROTOCOL
  = 1`, hello with `features`) are the in-process and embedder contracts. They already carry
  a version and an additive `FEATURES` list (protocol.rs:9-18).

Proposal: define the engine interface as **the content-process dialect** (`Msg`), because it is
already (a) tab-granular, (b) free of Rust types, (c) sandbox-ready, and (d) the one an old
engine process will speak. The Stage B C ABI is then one function plus a callback:

```
sarko_engine_abi_version() -> u32                       // frozen forever
sarko_engine_info(out: *mut EngineInfo)                 // engine_id, ipc_proto, features (UTF-8, ptr+len)
sarko_engine_start(host: *const HostTable) -> *mut Eng  // fetch, wake, log, clipboard, file picks, storage calls
sarko_engine_send(eng, msg: *const u8, len)             // an encoded `Msg`, shell to engine
sarko_engine_recv(eng, buf: *mut u8, cap, &mut len)     // an encoded `Msg`, engine to shell; non-blocking
sarko_engine_frame(eng, tab, out: *mut FrameView)       // borrowed pixels or scene bytes, valid until next call
sarko_engine_exit(code)
sarko_free(handle)
```

`FrameView` replaces the shared-memory section of process mode: a pointer into engine memory
that is valid until the next call (no copy: the engine paints into a system-heap buffer
outside every arena, which is invariant 4 already). This keeps the shell to eight symbols.

### 4.2 Version negotiation

Status 2026-12-24 (phase 2, first slice): the content process sends `Hello { proto, engine,
features }` (tag 63) before `Ready`; `ipc::IPC_PROTO = 1`, `ipc::FEATURES` empty. The broker
records the dialect in `Content::proto` (0 when absent) and logs the engine id. Unknown tags
now decode to `Msg::Unknown` and are ignored on both sides instead of ending the process, so
a newer peer can add messages. Gate: `--selftest --process` checks Hello per tab; ipc unit
test covers Hello and an unknown tag. Not done: `HelloAck` and dialect choice (needed when a
second dialect exists), the `MIN_IPC` refusal, the manifest `min_shell`.

Add to the protocol, in this order:

1. **Frozen ABI/IPC preamble.** First frame engine to shell is `Hello { ipc_proto: u32,
   engine_id: u64, features: Vec<String> }` (new tag 63, unused today: tags used are 1-22,
   64-74 per process-model.md). The shell sends `HelloAck { ipc_proto: u32 }` choosing
   `min(shell max, engine proto)`. Today a mismatch cannot be detected: `Ready` has no
   version, and an unknown tag is `Err(bad())` which ends the connection
   (ipc/mod.rs:312, :339). So until Hello exists, the shell has no safe way to talk to an
   engine it did not build; Hello must ship **in the same release as the first engine
   that can be kept**, and old engines without Hello are treated as `ipc_proto = 0`
   (the dialect of the current build: the shell keeps that decoder).
2. **Feature flags, additive only.** A new message the old engine does not know is sent only
   when `features` contains it; otherwise the shell uses the fallback or disables the UI.
3. **Rules** (CLAUDE.md already says "never duplicate op numbers"; add "never reuse or
   renumber"): tags and op numbers (storage 300-309, clipboard, picks: `ipc::op`) are
   append-only; field changes of an existing tag are forbidden (add a new tag).
4. **Mismatch behaviour:** shell older than `min_shell` in the engine manifest: that engine
   is not selected (tabs reload from the floor); engine `ipc_proto` older than the shell's
   `MIN_IPC`: same. Both conditions are logged with the tab id.

### 4.3 Other contracts that cross the boundary and are versioned elsewhere

| Contract | Today | Needed |
|---|---|---|
| Scene encoding (content to broker GPU) | magic `SCN2` (ipc/scene.rs:19); the content process is untrusted and decode never panics | Shell keeps decoders for every `SCNn` an engine in the store can emit; **fallback**: `Render{scene:false}` returns CPU pixels, which every engine supports. Policy: when the shell drops an old scene decoder, those engines render CPU-only |
| Vello/wgpu in the shell | The shell's vello version must decode the scene encoding of the engine's vello | Pin through the `SCNn` number; bump it when the vello encoding changes, as `SCN2` did |
| `Revive`/`Hibernated` `history`, `hist` | plain strings and integers | Unchanged; they are shell-owned data |
| Snapshot file | engine-private | The shell only passes the open handle and reads the 32-byte header prefix (1.1) |
| Storage / cookies / localStorage | Brokered: live outside arenas (process2.md) | Shell-owned formats must stay readable by itself; engines only issue ops |
| Session file | `session.txt` / `session-proc.txt` with snapshot path, history, page state | Add engine id per tab (from the header peek, not stored twice) |
| Fonts, `statics_fp` | See 3.7 | A font change makes old snapshots reload via the floor |

## 5. Keeping old engines

Status 2026-12-24 (phase 4, first slice, process mode): `ipc/engines.rs` keeps every content
binary a broker runs (plus its .map) in `<tabs data>/engines/<engine id>/` (hard link, else a
copy, on a helper thread at `Tabs::new`), newest `KEEP = 3` by when each was last current.
`Tabs::revive` peeks the snapshot's writer (`arena::peek_writer`); when that is not the current
engine and the store has it, the tab revives in a process started from the kept binary
(AppContainer granted on its folder). Gate: `--selftest --process` "kept engine": hibernate
with an older build (this build restamped), restore under the current one: revived in the
kept engine in 3.6 ms map+wake, 399 ms with a cold process start (a cold restore of the
current engine is ~340 ms), pixel-identical. Spares: `restore_session` starts one process
per older engine its asleep tabs need (`old_spares`); a switch 1.5 s after restore then
revives in 4.0 ms with the hand-over (2 runs), the same as the current engine's warm path.
Not done: the release pipeline shipping sarko_content.exe
(5.3), compression of cold engines (xz, 8.1), the age cap, Linux/macOS ids.


### 5.1 Store layout

```
<data>/engines/<engine_id>/sarko_content(.exe)      Stage A
<data>/engines/<engine_id>/sarko_engine.dll         Stage B
<data>/engines/<engine_id>/smlayout                 (embedded; this file only for dev builds)
<data>/engines/<engine_id>/manifest.json            { engine_id, ipc_proto, min_shell, tag, sha256, size, last_used }
<data>/engines/<engine_id>.zst or .br               cold copy, see 5.2
```

- Not under the exe folder: the exe folder may be read-only (statics.rs `cache_paths` already
  falls back to the data folder for that reason) and per-user installs live in the profile
  (`install.rs`).
- AppContainer: the content exe's folder needs the container's read+execute grant
  (`grant_app_container`, ipc/win.rs:595; called for one folder in proc_mode.rs:~62). Grant it once on
  `<data>/engines` (inheritable `(OI)(CI)RX`), so every engine added later is readable
  without a per-engine icacls run. exFAT (E:) has no ACLs (process-model.md "Risks").

### 5.2 Compression and garbage collection

- The current engine is kept uncompressed (it is the one that runs). Any engine that is no
  longer newest is compressed to `.br`/`.zst` once it stops being used for an hour, and
  decompressed to a temp file plus atomic rename on demand: the first revive of an old tab
  pays decompression. brotli and flate2 are already dependencies (Cargo.toml of blitz-arena).
  **Assumption**: about 3:1 on a PE with SpiderMonkey (not measured; measure on
  `target/release/deps/sarko_content.exe` before choosing the codec). Decompress cost on the
  critical path is then 200-500 ms for a 90 MB image (**Assumption**, order of magnitude); so
  the revive path is "old tab: show the last frame already kept for wake, decompress in
  background, then revive".
- Retention: keep the newest N engines (default 3) plus any engine referenced by a snapshot,
  a session entry or a live process. N is a setting; 3 covers a month of weekly *engine*
  releases (shell-only releases do not create engines).
- GC, on shell start and after each update: scan every `*.snap` header (32-byte prefix, a
  few hundred files at most) and the session file; set of referenced engine ids; delete
  engines that are not referenced, not among the newest N, and not in use. On Windows a DLL or exe
  that is mapped cannot be deleted: skip it and retry next start (same pattern as
  `update::cleanup` of `.old`, update.rs:58-63).
- When a tab navigates for real (not reload from the floor), it is opened in the current
  engine and its old snapshot is deleted, so references drain. Idle old-engine tabs that nobody
  reopens are the only thing that pins an engine; a setting "drop snapshots older than D days"
  (default 90) bounds disk use. Both policy values are product choices: ask the owner.

### 5.3 Updater and release pipeline

- `update.rs` downloads `sarko-windows-x64.exe.gz` and swaps the exe in place (update.rs:111-134).
  Split the release assets: `shell-<tag>` (swap as today) and `engine-<id>` (new file, never
  swapped, written to `engines/<id>/`), plus an `engines.json` index per release:
  `{ engine_id, ipc_proto, min_shell, sha256, size, url }`.
- The shell update check compares its own tag as today (`is_newer`, update.rs:38-40) and the
  engine index separately. An engine download is background, SHA-256 verified like the exe
  (update.rs `download`), and activates for **new** tabs after the shell restarts (or at once,
  since new tabs only need a new spare process).
- Release script: compute `engine_inputs_hash` = hash(blitz-arena engine crate sources, vendor/,
  Cargo.lock, rust-toolchain.toml, mozjs version, build flags). If it equals the previous
  release's, **reuse the previous engine file byte for byte** and publish only the shell.
  Do not rely on a rebuild being bit-identical: PE timestamps, embedded paths and codegen-unit
  ordering vary, and one changed byte means a new engine id. This is what makes shell-only
  weekly releases actually keep snapshots valid.

### 5.4 Reviving a tab whose engine is not the newest

Stage A path (everything already exists but the lookup):

1. Session restore reads each tab's snapshot header prefix: `engine_id`. Tabs whose engine is
   the current one behave as today (spare process).
2. Others: the shell asks `Tabs::spawn` for `engines/<id>/sarko_content` (spawn takes an `exe`
   path already; `Tabs.exe` becomes per-engine) with `Spawn{..}` unchanged, waits for `Hello`,
   sends `Revive{file, history, hist}`. Cold spawn is 60-90 ms (process-model.md), with no
   spare: acceptable for the long tail; pre-spawn a spare for an old engine when the user
   hovers/activates that tab (the chrome knows before the click).
3. The old engine renders with its own raster path: scene dialect per 4.3 or CPU pixels.
4. A tab in an old engine is marked in the chrome (small badge) only for debugging; users must
   not notice (aslr.md goal).
5. Migration: on the first real navigation the shell sends `Open{url}` to a current-engine
   process, carries the history, drops the old snapshot. Between migrations an old engine stays
   alive only as long as its tabs are alive; hibernating it writes a new snapshot with the
   *old* id (header preserved), so it stays revivable by the same engine.
6. Security: an old engine has old vulnerabilities. Process mode with the sandbox
   (AppContainer plus win32k lockdown) is the mitigation; an old engine may therefore be
   started **only** sandboxed, never in the shell process. Stage B's in-shell DLL is for the
   current engine only. Add a hard cap by age: engines older than the retention policy are
   deleted even if referenced; their tabs reload from the floor. Ask the owner for that age.

### 5.5 IPC compatibility burden (what this commits us to)

- The shell must carry, for each kept engine, a decoder for its `ipc_proto`, scene
  dialect and service op set. With rule 4.2.3 (append-only) the shell supports a *range*
  `[MIN_IPC, CUR_IPC]`, so N kept engines cost one codec path per protocol break, not per engine.
- New shell features that need an engine change (a new message) are unavailable for tabs in
  old engines; the chrome must grey them out. The decision point per feature: gate on
  `features`, never on engine id.
- Test matrix: current shell against each kept engine, in CI: the process selftest plus
  `sarko_content --selftest` run with each of the last N engines (published artifacts, not
  rebuilt). See phase 4.

## 6. Phased plan

Estimates are focused-engineer days including gates; the reviewer-visible gate for every phase
is `scripts/check.sh` plus the bench numbers noted. Each phase leaves the tree compiling and
behaviour unchanged for users unless noted.

| # | Step | Days | Gate / measure |
|---|---|---|---|
| 1 | Engine identity (1.1): patched id block, `/Brepro`, header-prefix freeze, `peek_engine`, stencil key | 2 | `cargo test -p sarko` (new test: copy the exe, touch mtime, old snapshot still opens); aging: snapshot refused only when bytes differ. No bench change expected |
| 2 | Version handshake: `Hello`/`HelloAck` (tag 63), `ipc_proto`, features; shell tolerates engines without Hello (proto 0) | 2 | `--selftest --process`; unit tests for decode of unknown tags (ipc/mod.rs:413 already tests garbage); revive time unchanged |
| 3 | Engine crate cut: `shell` feature, `ShellHooks` trait for items 1-4 of 2.2, `net` client feature, engine build `--no-default-features` | 6-8 | Both builds pass; engine image size and engine id stable under a chrome-only edit (new test script: edit a chrome file, rebuild, compare ids); `bench --quick` frame/JS no regression (budgets in CLAUDE.md) |
| 4 | Engine store and Stage A runtime: `engines/<id>/`, per-engine `Tabs` spawn, per-engine spare, grant on `engines/`, session restore uses header prefix | 5 | New aging gate: build engine E1 + shell S1, hibernate 3 tabs; install shell S2 (same engine bytes, new shell); all three revive with zero reloads, `rebase` stats 0. Then engine E2: tabs revive in E1 host; bench `--only hib` child revive within +10% (budget: revive +20%) |
| 5 | Updater and release: split assets, `engines.json`, engine reuse by input hash, retention and GC, compression of cold engines | 5 | Test: update shell only (engine file untouched, id equal); update engine (old kept, GC after last snapshot goes); dry run of `release-alpha.sh --dry-run`; disk numbers recorded |
| 6 | Make process mode the default (prerequisite for any user benefit): media playback and the remaining blockers in process2.md section 5 | 10+ (owner's other stream) | process2.md gates; `bench --only proc` columns vs in-process |
| 7 | IPC compatibility CI: run the current shell's process selftest against each kept engine artifact; golden scene frames for each `SCNn` | 3 | New check in scripts/check.sh and release-alpha.sh |
| 8 | **Stage B spike** (Windows): cdylib with `engine_module()`, patched IAT, DLL map, TLS probe, `JS_Init` and a cross-process revive in the DLL, loaded after other threads exist | 4-5 | Spike gates `--selftest --jsrevive` with the engine behind the DLL; forced move (`SARKO_CHILD_EXE` equivalent) and DLL-moved runs match today's pointer counts |
| 9 | Stage B product: C ABI (4.1), engine thread, shell loads current DLL, content host stub loads the DLL by id, `/DELAYLOAD`, release packaging | 8-12 | All stream selftests through the DLL; table below |
| 10 | Android `.so` with reserved address (aslr.md D); Linux/macOS stay Stage A | n/a | Out of scope until those ports ship |

Total for the useful part (phases 1-5 and 7, Stage A): about 23-25 days of engineering, ordered
so that phases 1-2 ship alone and are invisible to users. Phase 6 is owned elsewhere and is the
long pole. Stage B adds about 12-17 days on top and should wait for measured evidence that the
doubled disk and RAM (2.3) matter.

### 6.1 What to measure (revive must stay within +10-20%)

All with release builds, medians of 5+, machine load noted, on E: (exFAT) and NTFS
(CLAUDE.md "Performance rules"):

| Metric | Baseline (today) | Budget |
|---|---|---|
| Warm revive (spare process, `bench --only hib` child) | 3.0-3.9 ms E:, 7.9-8.4 ms C: (process-model.md) | +10% |
| Cold revive spawn to Ready | 60-91 ms | +20% |
| Revive with engine decompression | n/a | background; user-visible <= last-frame display |
| Revive of an old-engine tab, first | n/a | cold spawn + map; report separately |
| Hibernate time, snapshot size, per-tab arena size | per bench report | +20%, +10%, +10% |
| Idle CPU, frame time, JS scores | per bench report | no increase, +15%, -5% |
| Engine image size, shell image size, total disk with N=3 | measure at phase 4 | report |
| Stage B: DLL load time in a cold content process, and engine-thread hop | measure at phase 8 | cold spawn +20% total |
| Stage B: shell + 1 content process working set vs Stage A | measure at phase 9 | not worse |

Same-boot revive does no rebase; the first revive after a reboot or after an engine's image
moved still pays the aslr.md path (F, with G in the background). Stage B must keep
`pin_image` so that content processes and the shell see one DLL base.

## 7. Risks

1. **Engine cut cost (phase 3).** `App` mixes engine and chrome state and 40+ call sites in
   browser.rs poke its fields. The cut is clean only for process mode; in-process mode must
   be retired or kept as a legacy fully-static build. Mitigation: the `shell` feature first,
   no file moves; measure engine-id stability under a chrome-only edit as the acceptance test.
2. **Compatibility debt.** Every protocol, scene and op decision now lasts N releases. The
   append-only rule plus the CI matrix (phase 7) is the control; if it is skipped, the first
   incompatible change silently turns "kept engines" into reloads.
3. **Opt-in process mode.** Without phase 6 most users never benefit: the in-process browser
   still writes snapshots with its own exe's id. Phases 1-5 should be validated on the opt-in
   path, then flipped when process mode is the default.
4. **Reproducibility.** If a shell-only release changes the engine bytes, the whole feature
   does nothing. Reusing the previous engine artifact (5.3) removes the dependency on
   bit-identical rebuilds; do not skip it.
5. **Old engines are old code.** Sandbox-only, age cap, and no in-shell load of an old DLL
   (5.4.6). Needs an owner decision on the maximum age.
6. **Stage B specifics.** TLS in a late-loaded DLL, static destructors at process exit, double
   rebase of the DLL range (3.4), engine-thread latency, `/DELAYLOAD` under win32k lockdown
   (a DLL pulling user32 at load kills the content process, as `vsync.rs` once did,
   handoff.md 2026-12-16). Mitigation: phase 8 is a spike with its own gates before any
   product work.
7. **Disk.** About 90 MB per uncompressed kept build (aslr.md "Months"); N=3 plus the shell's
   own engine copy is several hundred MB uncompressed. Compression (5.2) and the age cap are
   the controls; the real ratio is unmeasured.
8. **Cross-OS divergence.** Stage B is Windows-only by design (Linux/macOS libraries load at
   random bases). The `EngineClient` trait with an IPC backend keeps one shell code path for all
   OSes.

## 8. Assumptions to verify

| # | Assumption | How to settle |
|---|---|---|
| a | Implicit TLS of a late-loaded DLL is allocated for already-running threads, so `tls_block` works | Phase 8 spike (3.2.4) |
| b | DLL static destructors run on `ExitProcess` and are prevented by `sarko_engine_exit` | Phase 8 test (3.3) |
| c | mozjs prebuilt library uses the dynamic CRT, so the DLL's IAT carries `malloc` | `dumpbin /imports` on the existing exe; confirm `malloc` is listed (hooks already assert it, world.rs:164) |
| d | render.rs separates recorder and presenter by `impl` | Grep `GpuDevice`/`wgpu` uses on the content path (phase 3 sizing) |
| e | Brotli ratio about 3:1 on the engine image | Compress `deps/sarko_content.exe` |
| f | Engine-thread hop is 10-50 us | Phase 8 microbench |
| g | `logging::crash_line` works with the engine in a DLL | Phase 8 crash test (null write in a content host) |
| h | A cold spawn plus DLL load stays within +20% of today's 60-90 ms | Phase 8 |
| i | Engine decompression of a kept 90 MB image costs 200-500 ms | Phase 5 measurement |
| j | `/Brepro` is accepted by the linker flags in .cargo/config.toml together with `/MAP` | Phase 1 |

## 8.1 Measured (2026-12-24)

- (c) confirmed: `dumpbin /imports sarko_content.exe` lists malloc/free from
  api-ms-win-crt-heap, plus MSVCP140/VCRUNTIME140(_1).
- (e) engine image compression, release `sarko_content.exe` 86 MB: zlib-9 34.0 MB (2.53x,
  decompress 0.36 s), xz-6 24.2 MB (3.55x, compress 35 s, decompress 1.7 s). Choice: xz for
  cold kept engines (download and disk), decompressed in the background at the first revive
  that needs it; the newest engine stays uncompressed.
- Sizes: browser.exe 93 MB, sarko_content.exe 90 MB (2.3: the second copy until Stage B).

## 9. Decisions (owner delegated them, 2026-12-24: "figure out best choices")

Defaults taken, revisit with measurements: (1) Stage A first, Stage B only on evidence;
(2) keep the newest 3 engines, cap snapshot/engine age at 90 days; (3) keep the in-process
browser as the legacy path until process mode is the default; (4) the second engine copy on
disk is accepted until Stage B. The original questions:



1. Stage A first, Stage B only on evidence (recommended), or go to the DLL directly?
2. Retention: newest N engines (3?) and maximum snapshot or engine age (90 days?).
3. Retire the in-process browser loop once process mode is the default, or keep it as a
   static legacy build that writes snapshots under its own engine id?
4. Is a second copy of the engine on disk (shell plus content exe, section 2.3) acceptable
   until Stage B?
