# S1.1 findings: Blitz (Stylo + Taffy + Parley) in a sarko arena

Spike: spikes/blitz-arena (`cargo run -p blitz-arena`). A parent builds an HtmlDocument in an
arena, resolves style + layout, mutates, hibernates; a child process revives it, checks the
stored layout, then mutates again and re-resolves (fresh Stylo/Parley/Taffy work in a
process that never built the document) and compares with a reference computed in a third
process. Tool: `Arena::audit()` (src/arena.rs) lists every pointer leaving the arena by target.
Audit evidence strength: heap hits are checked against live heap block starts (candidates: integers below 4 GiB collide, see hazard 7; confirm by rebuilding in a second process); named
mapped files (strong); DLL hits can be stack garbage in struct padding (weak); anonymous
mappings and NLS tables are counted as noise.

## Result (2026-12-13)
- Revive 0.27-0.35 ms; stored layout intact; re-resolve after mutation in the child matches
  the reference exactly, once the two fixes below are in place.
- Arena for this small page: 0.5 MB.

## Hazards found, and the fix for each

| # | Hazard | How it showed | Fix |
|---|---|---|---|
| 1 | fontique system font source: DirectWrite COM objects + memory-mapped font files referenced from the arena | audit: `dwrite.dll`, `arial.ttf` mapped; child crash in windows-core interface | **Pinned font pack**: font bytes copied to a fixed address (0x0F00_0000_0000), identical in every process; `Collection { system_fonts: false }` + `register_fonts(Blob)` built inside the arena |
| 2 | foldhash (hashbrown default hasher) mixes a **process-global random seed** into every hash; arena hash maps hash differently in a new process, lookups silently miss | child text shaped to width 0 (font family lookup failed); A/B with/without fix | **Pinned hash seed**: vendor/foldhash patch `set_global_seed(u64)`, called at process start. Real engine: one secret seed per profile, recorded in the snapshot header |
| 3 | Lazy immutable singletons initialised inside an arena (stylo_traits `EMPTY_ARC_SLICE`, `EMPTY_CASCADE_DATA`, custom-properties `EMPTY`, `EMPTY_UA_CASCADE_DATA`, `IMPLICIT_SCOPE`, generic `FontFamily` statics, position `ALL`, `GLOBAL_STYLE_DATA`, blitz UA `SHEET`) | panic in arc_slice canary check when a second document is built after the first arena was discarded | **FIXED (S1.2a)**: `style::sarko_seal_statics(start, len)` (vendor/stylo) forces every one of them, plus this thread's leaked bloom filter and sharing cache, inside the statics arena (slot 0). Spike: `SPIKE_SEAL_ONLY` (seal + `UserAgentStylesheet::default_sheet()`, no throwaway document) passes everything; without the seal and without the prewarm document the "doc B after discarding arena A" step hangs |
| 4 | Mutable shared caches: stylo `UA_CASCADE_DATA_CACHE`, thread-local bloom filter / style-sharing cache / rule-tree free lists; **and refcounts of shared objects in slot 0** | tabs shared slot-0 UA cascade data and the UA sheet by refcount; a tab revived in another process holds references that process never counted, so dropping it freed shared objects (spike probe: UA sheet looks unique after dropping the revived doc, FAIL without seal) | **FIXED (S1.2a)**: (a) the seal freezes the UA cache: entries built during prewarm (slot 0) are shared, a miss builds a private entry in the tab's arena and is never published (`get`, not `entry`, so the frozen table never grows); (b) vendor/servo_arc and vendor/string_cache treat every Arc / atom entry in the sealed range (slot 0) as static: never refcounted, never freed, never `is_unique` (so `make_mut` copies). Bloom filter and sharing cache hold no tab pointers between traversals (fixed-size, cleared on drop) and are forced into slot 0; the rule tree and its free list are per document (in the tab arena). blitz `LAYOUT_CTX` is only used with `parallel-construct` (off) |
| 5 | Process-global ID counters (fontique FamilyId/SourceId, linebender Blob id, stylo anonymous-layer names) restart in a new process | collisions as soon as the child registers fonts / parses an anonymous `@layer` | **FIXED (S1.2a)**: `fontique::sarko_id_counters() -> [u64; 3]` / `sarko_restore_id_counters` and `style::sarko_id_counter()` / `sarko_restore_id_counter` (restore = max(current, saved)). The embedder saves them in the arena (spike: boxed `[u64; 4]` in user word 1) at hibernate and restores after revive. Spike child: counters after restore equal the parent's `[218, 344, 343, 6]` |
| 6 | 2 audit hits into KERNELBASE (`InitOnceComplete+0x860`, value `kb+0xb0000`) | audit only | **Closed: stack garbage, not fields.** Offsets are stable across runs, but so is everything (the build is deterministic, stack contents included), so stability proves nothing. A raw scan (`SPIKE_KB=1`) finds ~34 KERNELBASE words; all but these 2 are odd (`kb+0xb544b`, `kb+0xb5401`: return addresses) and most lie in free blocks; neighbours are exe return addresses (`0x14006620f`) and f32 values. With `SPIKE_SCRUB_STACK=1` (512 KiB of 0x5a written to the stack first) the 0x5a pattern appears in the same arena words next to these values: uninitialised bytes (padding / MaybeUninit) copied from the stack. Never read as pointers, so harmless across reboots. Audit DLL hits stay weak evidence |
| 7 | `e2e::page_state_survives_process_restart` failed at random (1/8 to 3/4 runs): 1-7 audit "heap" hits, e.g. offsets 267528/269768/455848 = `0x8bd0000` | audit only; never a revive failure | **Closed: audit false positive, no leak.** The words at the hit offsets hold the same values in every run, passing or failing, and in every process (the page build is deterministic); only the process heap layout varies. The exe is linked without ASLR / high-entropy VA, so the system heap sits below 4 GiB (seen at 0xe0000..0xa010000), where plain integers in page data (packed u32 pairs / bytecode, often 64 KiB-round like `0x8bd0000`, `0xe0000`, `0xa010000`) equal or sit within 64 bytes of a live heap block start whenever the heap happens to be there. A per-word heuristic cannot separate them (exact-block-start still matched `0x1d0000`, `0x112730`). Fix (src/e2e.rs): heap hits are confirmed differentially: a child process shifts its heap (4000 live blocks of mixed size), rebuilds the page in the same slot (`Arena::create_in`) and prints the words at the hit offsets; equal value = data, changed value = real pointer. A planted `Box` address in the arena is caught 2/2; 20/20 e2e runs and 20/20 full `cargo test -p sarko` runs pass on sarko-vm5. `Audit::samples` now keeps every heap hit past the 40-sample cap (dll hits used to crowd them out). Other audit users (spikes) still treat a raw heap hit as strong evidence: on this no-ASLR build it is only a candidate until confirmed the same way |

## Decision for S1.2
Use upstream crates with a **thin patch set** via `[patch.crates-io]` (foldhash now; stylo,
stylo_traits, fontique, linebender_resource_handle next), not a fork. Each patch is small and
upstreamable in spirit ("make global state injectable"). Plus three sarko mechanisms:
pinned font pack, pinned hash seed, pinned statics region. All become invariant 1's
allow-list: arena may point into the exe image and into pinned regions only.

## Hazard classes to check for every new dependency
1. Lazy globals initialised on first use (LazyLock, OnceLock, lazy_static, thread_local).
2. Process-global random seeds or counters.
3. OS handles / COM objects / file mappings stored in data structures.
4. Function pointers into system DLLs.
5. Thread pools (allocations on worker threads go to the system heap).

## S1.2a: statics inventory (2026-12-13)
Grep of LazyLock / lazy_static / OnceLock / thread_local / static Atomic* / static mut over the
whole blitz-arena dependency tree (247 crates); tests, benches, build scripts and gecko-only
code ignored. Classes: **P** = forced into slot 0 by the seal, **R** = refcount sealed,
**C** = counter saved/restored, **ok** = no allocation or no arena pointer, **n/u** = not used
in our configuration.

| Crate | Item | Class |
|---|---|---|
| stylo | `EMPTY_CASCADE_DATA`, custom_properties_map `EMPTY`, `EMPTY_UA_CASCADE_DATA`, `IMPLICIT_SCOPE`, `FontFamily::generic` x6, `ScopedNameList::all` `ALL` (pref off in Blitz), `GLOBAL_STYLE_DATA` | P (+R) |
| stylo | thread-locals `BLOOM_KEY`, `SHARING_CACHE_KEY` (leaked on first use) | P (calling thread only) |
| stylo | `UA_CASCADE_DATA_CACHE` | P + frozen + R |
| stylo | `NEXT_ANONYMOUS_LAYER_NAME` | C |
| stylo | `STYLE_THREAD_POOL`, `STYLE_THREAD_JOIN_HANDLES` | outside arenas: forced in `prewarm`; workers enter the tab slot per element (tasks/parallel.md) |
| stylo | `DEFAULT_DISABLE_STYLE_SHARING_CACHE`, `DEFAULT_DUMP_STYLE_STATISTICS`, `thread_state::STATE`, rule_tree `LAST_STATS` (debug), static prefs (atomic arrays) | ok |
| stylo_traits | `EMPTY_ARC_SLICE` | P |
| servo_arc, selectors, stylo_dom, stylo_atoms, stylo_taffy, blitz-paint, parley, anyrender_vello_cpu | none | ok |
| blitz-dom | UA `SHEET` | P (forced by `default_sheet()`) + R |
| blitz-dom | `LAYOUT_CTX`, `INLINE_SCRATCH` thread-locals | n/u (`parallel-construct` off; layout ctx is per document) |
| blitz-dom | resolved_style `NAMES` OnceLock (Vec) | not forced: only touched by computed-style enumeration; force it if that API is used |
| blitz-dom | document `ID_GENERATOR`, net `REQUEST_ID_COUNTER` | ok (ids only route callbacks to the embedder, which uses its own tab ids; no in-flight requests at hibernate) |
| fontique | `FamilyId` / `SourceId` counters | C |
| linebender_resource_handle | Blob `ID_COUNTER` | C |
| anyrender | `ResourceId` / `PATTERN_ID_COUNTER` | ok (per-frame scene data, not stored in the arena) |
| vello_cpu | debug `COLOR_INDEX` | ok |
| taffy | debug `MODE_CHANGE_EVICTIONS` | ok |
| string_cache | per-arena tables (earlier patch) | R for slot-0 entries |
| parking_lot_core | `HASHTABLE`, `BACKEND` (allocated on first contended park; the table regrows when a new thread first parks) | fixed 2026-12-25: table created by engine::prewarm outside every arena and sized 4096 up front (vendor patch). It did crash Google Maps: a style worker regrew it inside a tab arena |
| rayon-core | `THE_REGISTRY` | n/u (no parallel style; vello_cpu `mt` feature off) |
| memchr, fearless_simd, pxfm | CPU-feature fn pointers / levels into the exe | ok |
| harfrust, read-fonts, skrifa, vello_common, usvg | OnceLock *fields* inside per-font / per-tree objects | ok (live in the owning arena) |
| image | decoder hook registries | ok (never registered) |
| std | stdout/stderr buffers, thread handles | ok if first used outside a tab arena (nothing in an arena points to them) |
| reqwest / hyper / h2 / tokio / rustls (net.rs, 2026-12) | tokio runtime thread + thread-locals, reqwest blocking client, hyper connection pool, rustls session cache, `SETTINGS` client slot, cache `DIR` | ok: created lazily on network threads that never enter an arena; pages only receive copied `Response` bytes; callers in page code wrap fetches in `arena::outside` (worker.rs). Do not call `net::fetch*` inside `Arena::enter`. |

## S1.2a: patches ([patch.crates-io] in the root Cargo.toml, every change marked `sarko patch`)
- vendor/stylo: `sarko_seal_statics`, frozen UA cache (`CascadeDataCache::frozen`), forcing
  helpers in bloom.rs / sharing/mod.rs / stylist.rs, anonymous-layer counter at module level +
  `sarko_id_counter` / `sarko_restore_id_counter`.
- vendor/servo_arc: `sarko_seal_range`; `is_static` / `is_unique` / `clone` honour it.
- vendor/string_cache: `sarko_seal_range`; atom `clone` / `drop` skip sealed entries.
- vendor/fontique: counters at module level, `sarko_id_counters` / `sarko_restore_id_counters`
  (covers the Blob counter too). Because these counters grow with every document, nothing may
  order by id: `register_fonts` used to return families in HashMap (id) order, which made
  fallback lists depend on document history; it now returns scan order (tasks/wpt-css2.md 3).
- vendor/linebender_resource_handle: `sarko_id_counter` / `sarko_restore_id_counter`.

Verification (spike, `cargo build -p blitz-arena --release`, `target/release/blitz-arena.exe`):
all 18 checks pass (discard arena then build in another; two tabs + hibernate one + restyle the
other + discard + revive; cross-process revive, restyle, drop the revived doc, fresh docs).
`SPIKE_NO_SEAL=1`: the refcount probe fails. `SPIKE_SEAL_ONLY=1`: passes (tabs then build their
own UA cascade data: arena 0.43 MB instead of 0.38 MB). Neither: hangs at "doc B". Browser
selftest: same results with and without the patches (tab 0 and tab 2 identical in-process and
cross-process; tab 1 / Hacker News "still identical: false" in both builds, so pre-existing and
unrelated).

## S1.2a: browser integration (engine.rs `prewarm`, `sleep`, `wake`)
1. At the end of `prewarm`, still inside `statics.enter(..)`, after the throwaway document:
   `style::sarko_seal_statics(arena::BASE, arena::SLOT_SIZE);` (slot 0; add `stylo = "0.25"`
   to the dependencies, already done in spikes/blitz-arena/Cargo.toml). Call it on the thread
   that runs all style work. After the seal nothing may allocate in slot 0 again.
2. Before `hibernate`: write `fontique::sarko_id_counters()` and `style::sarko_id_counter()`
   into the arena (e.g. a `[u64; 4]` allocated in the arena, pointer in `arena::user_word(slot, 1)`).
3. After `revive` (same or new process): `fontique::sarko_restore_id_counters(..)` and
   `style::sarko_restore_id_counter(..)` with the saved values. Spike helpers:
   `save_counters` / `restore_counters` in spikes/blitz-arena/src/main.rs.
4. Keep `StyleThreading::Sequential` and `parallel-construct` off.

## 2026-12-14 additions (hazard check)
- `arena::QUIESCE` (OnceLock<fn()>, src/arena.rs, 2026-12-23): fn pointer into the exe image, set
  by js_sm::world at process setup (outside arenas) to `world::drain`. Safe.
- `blitz_dom::SARKO_IMAGE_DECODER` (OnceLock<fn>): a fn pointer into the exe image (no ASLR), set
  in `engine::prewarm` before any arena is entered. Safe.
- `blitz_html::SARKO_SCRIPTING` (AtomicBool): process-wide parser flag, no arena data. Safe.
- `imagecodec` (WIC): COM factory, stream, decoder and converter are created and released within
  one decode, outside arenas; pixels are copied into the caller's arena. No cached COM objects.
- `blitz_dom::Document::sarko_image_events` / `sarko_image_ok`: document fields (in the arena,
  hibernate with it). Pending image requests are not in flight across a hibernate (quiescent).
- `resvg` 0.51 / `tiny-skia` 0.12 (filtered SVG images rasterized in vendor/blitz-dom): scanned,
  no lazy statics, global caches or thread pools; rendering allocates in the caller's context.

- `web::messaging::CHANNELS` (Mutex<Vec>, 2026-12-26): open BroadcastChannels of every tab (tab key,
  id, storage key and name). Strings are copied inside `arena::outside`; tabs that close or hibernate are
  swept, a revive registers again. `--iframes` checks that no entry points into an arena. Safe.

## 2026-12-14: lazy caches inside arena objects filled by outside code (mdn revive crash)
New hazard class, not a static: an object that lives in a tab arena carries a lazy cache
(`OnceLock<Box<..>>`, `OnceCell`, `RefCell<Option<..>>`) that is first filled by code running
outside the arena, i.e. painting (`arena::outside` in render.rs). The allocation lands on the
system heap, the arena keeps a pointer to it; same-process revive works (the heap block is
still there), a revive in another process dangles.
- Found: usvg 0.51 `Group::bounding_boxes` / `Path::bounding_boxes` (every bounding-box getter
  allocates a `Box<..BoundingBoxes>` on first use). anyrender_svg asks for
  `layer_bounding_box()` when it pushes a layer for a group with opacity, clip, mask or blend
  mode. mdn has such a group in a CSS background SVG; the child crashed in
  `Group::layer_bounding_box` reading 0xfe443e0 (parent heap). The earlier "ICU / fmt"
  attribution came from export-only symbol names (no PDB): resolved against the linker map,
  the stack is paint -> background image -> anyrender_svg -> usvg.
- Fix: vendor/blitz-dom `SvgImageData::from_data` (every SVG tree: CSS/`<img>` images and
  inline `<svg>`) forces all Group/Path bounding boxes right after parsing, inside the
  document's arena (`sarko_force_bounding_boxes`). Nothing else in usvg 0.51 is lazy (grep
  OnceLock/OnceCell/RefCell over its src: only these two structs; text fontdb `LazyLock` is
  per `Options`, dropped after parsing).
- Checked for the same pattern in paint-side code: blitz-paint mutates
  `computed_grid_info` (borrow only, no allocation stored); `paint_children` /
  `sc_contribution_cache` are written by the paint-tree pass during layout (inside the arena).
- Regression: `browser --selftest --jsrevive` adds an SVG background and an inline SVG with an
  opacity group to tab 0, paints in the parent before hibernating and paints again in the
  child.
- Rule for new dependencies: grep types reachable from page data for lazily filled fields and
  check whether any reader runs outside the arena (paint, render thread, embedder queries).

## 2026-12-14: CRT-filled words inside the SpiderMonkey world (RTTI name cache)
- MSVC `type_info::name()` stores the undecorated name, allocated by vcruntime's own malloc
  (system heap, bypasses the IAT hooks), in the `spare` word of the RTTI type descriptor
  (`??_R0...`, a .data symbol of whichever object uses `typeid`). ICU's `UnifiedCache` keys hash
  `typeid(T).name()`. The SpiderMonkey world (js_sm/statics.rs) used to include libmozjs_sys's
  descriptors, so a tab's saved world carried heap pointers into the child (Intl crash after a
  cross-process revive). Fix: `??_R0` symbols are excluded from the world (process-wide cache
  of immutable strings, valid in every world of the process).
- Check: `SARKO_SM_AUDIT=1` audits every saved world at freeze for pointers into private memory
  outside arenas (js-engine.md); `--jsrevive` fails on any hit.

## 2026-12-15: reload-cache globals (all outside arenas, rebuildable, nothing in an arena points in)
- src/net/cache.rs: `HOT` (memory layer: Mutex<BTreeMap> of Arc<Entry>), `TAB_MODES`,
  `REVALIDATING`, counters. Mutated only under `arena::outside`; arenas receive copies
  (`Entry::response` clones in the caller's context).
- spikes/blitz-arena/src/imagecodec.rs `DECODED`: decoded pixels keyed by encoded-bytes hash
  (fixed-key SipHash, not seeded per process: keys never enter an arena anyway). Hits are
  copied into the arena.
- spikes/blitz-arena/src/bfcache.rs `CACHE` (thread_local, const-empty Vecs): Hibernated
  handles and released Arenas, main thread only, built under `arena::outside`.
- vendor/blitz-dom `SARKO_IMAGE_CACHE`: OnceLock of two fn pointers into the exe image, set at
  start-up outside arenas (same pattern as `SARKO_IMAGE_DECODER`).

## 2026-12-15: DOM bindings (bindings2 stream, tasks/bindings.md)
- `bindings/sm.rs`: JSClass, JSJitInfo, JSPropertySpec/JSFunctionSpec tables, DOM callbacks
  and preserve-wrapper callbacks are immutable statics in the exe image; each tab runtime
  stores pointers to them (`SetDOMCallbacks`, `SetPreserveWrapperCallbacks` at runtime
  creation). Valid in every process of the same exe (no ASLR).
- Reflector slots hold the node id (Double) and a pointer to the realm's SmCtx (arena).
  The id -> reflector table (`RealmDom`) is inside SmCtx, in the arena, traced as roots.
- `js::TURN` (js.rs): a process-global counter of outermost engine entries, seeded from the
  clock. Arena data depends on it only as a cache key (blitz-dom `forced_layout_key`, sarko
  patch): after a revive in another process the seed differs, so the key cannot match and
  the first forced layout resolves. Hazard accepted, recorded here.
- blitz-dom patch: `BaseDocument::change_gen` (counter, in the document, arena) and
  `forced_layout_key`.

## 2026-12-15: boot-fast globals (outside arenas; arenas get copies; tasks/boot-fast.md)
- js_sm/world.rs `SELF_HOSTED`: self-hosted code XDR from the first world's
  `InitSelfHostedCode` writer (system heap, Mutex<Option<Box<[u8]>>>). Each new world copies it
  into its own arena before passing it as the (borrowed) cache.
- js_sm/stencil.rs `CACHE`: script XDR by name + fixed-key SipHash of the source (system heap,
  64 MB cap). Decoding copies into the arena (borrowBuffer off); nothing keeps a pointer to it.
- `JS::SetProcessBuildIdOp(xdr_build_id)`: a SpiderMonkey static set once before the pristine
  statics are captured, so every world carries the same exe-image function pointer.
- boot.rs `STATS`/`SUBS`/`PRINT`, `cache_on` MODE: fixed-size profile counters and flags, no heap.

## 2026-12-15: WebGPU (gpu-apis stream, tasks/gpu-apis.md)
- gpu/table.rs `GPU` (OnceLock of wgpu Instance + Adapter) and `TABLES` (Mutex<Vec<Table>>:
  devices, queues, every wgpu object by id, per arena slot), `GEN` (counter, combined with the
  pid so a revived arena's table generation never names a table of the new process). All
  touched only under `arena::outside`; wgpu's own statics, threads and DLL loads happen there.
- The arena holds only plain data (`GpuState`, user word 5): creating calls (op + JSON
  descriptor) by id and, between freeze and first use, buffer/texture contents. Freeze reads
  contents back and drops the table (GPU memory freed); the first GPU op after a revive in any
  process rebuilds it. Mapped ranges handed to JS are copies (an external ArrayBuffer over
  mapped memory would be a pointer out of the arena).
- Hazard accepted: a closed tab's table lives until its slot is used again (no close hook;
  `rebuild` drops the slot's previous table).
- WebGL (gpu/gl/out.rs) `OUTS` (Mutex<Vec<GlOut>>: device, wgpu objects and caches per slot and
  context, keyed by an epoch from table.rs `next_epoch`). Touched only under `arena::outside`;
  dropped at freeze and on tab close. naga's GLSL frontend keeps no globals (a `Frontend` per
  parse). The arena holds only plain GL state (`gl::Ctx` under GpuState).
- WebGL across processes (gpu/gl/remote.rs), all on the system heap: `REMOTE` (OnceLock, the pipe
  call, set before any page), `PENDING` (calls not sent yet, flushed before a freeze), `OWNERS`
  (broker: mirror contexts by content pid, dropped when the process ends).

## 2026-12-15: encoding_rs (encoding stream, tasks/encoding.md)
- encoding_rs 0.8.44 (already linked by mozjs/encoding_c): no lazy statics, thread-locals,
  seeds or counters (grepped `static|lazy|thread_local|OnceLock|Atomic` in src/lib.rs: only
  the const label/encoding tables). An `&'static Encoding` points into the exe image (no ASLR).
- `JsState.text` (arena): the document's encoding and the streaming TextDecoder states
  (`encoding_rs::Decoder`: plain data plus an `&'static Encoding`), keyed by an id counter in
  the same struct. Ids are per tab, so revive in another process keeps them valid.

## 2026-12-15: CSSOM natives (cssom stream, tasks/cssom.md)
- blitz-dom `resolved_style_property_names()` is a process-wide `OnceLock<Vec<&'static str>>`
  (names point into the exe image). Op 1101 initialises it inside `arena::outside`, so its Vec
  is on the system heap and never captured by a tab arena; a fresh process builds it again.
- `BaseDocument::sarko_pending_sheets` and `JsState.css_wait` are plain arena data (request
  ids, node ids); a tab is not hibernated while they are non-empty (fetches pending, `busy()`).

## 2026-12-15: CDP server (devtools stream, tasks/devtools.md)
- No new dependency (std TcpListener, ring SHA-1, base64, serde_json already linked).
- Threads: `cdp-accept` (blocks on accept) and one `cdp-conn` per connection (blocks on read),
  spawned from the main thread outside every arena; they allocate on the system heap and
  never touch arena memory. Sockets live in `Devtools` (main thread, system heap).
- Globals in src/devtools/mod.rs: `ENABLED` (AtomicBool), `TX` (the server channel sender +
  wake fn), queues `OUT` / `LOGS` / `NET`: all const-initialised `Mutex<..>` on the system
  heap, filled from `arena::outside` (op 1120 copies the page's string out first) or from
  request worker threads (the Network tap). `IN_CONSOLE` is a const thread_local Cell<bool>.
- Page side: page.js keeps RemoteObject handles and node ids in the page's JS heap (arena),
  so they are hibernated with the page and stay valid after revive in another process.
  Execution context ids, session ids and loader ids are per process (main thread state, not
  saved): a client reconnecting to a new process gets new ones, as with a new Chrome.
- `__sarko_cdp_n` (the native handle, non-enumerable) is defined in every context so page.js
  can be installed lazily in pages that were created in a process without a server.
- Screenshot renderer: `Devtools.shot`, an offscreen CPU `Renderer` (outside arenas, like the
  window's), swapped into `App.renderer` for one `render_tab` and swapped back.

## 2026-12-15: frame log (quality-gates stream, src/framelog.rs)
- `PRESENTS`, `LONG` (8192 x `AtomicU64` rings + `AtomicUsize` cursor) and `KILLED`
  (`AtomicU64`): const-initialised, no allocation, no lazy state; written from the render
  thread (presents), the browser loop (long turns) and the SpiderMonkey watchdog interrupt.
  Process diagnostics only: no arena data depends on them, nothing is saved with a snapshot.
- `devtools::cdp::Devtools::gesture` (Input.synthesizeScrollGesture): main-thread state of the
  CDP server (system heap, outside arenas), like the rest of Devtools.

## 2026-12-22: selector cache (sp-query stream, vendor/blitz-dom query_selector.rs)
- `blitz_dom::SARKO_ALLOCATING_NEAR` (OnceLock<fn(*const ()) -> bool>): a fn pointer into the
  exe image (no ASLR), set once in `engine::prewarm` before the statics arena is created
  (outside every arena; same pattern as `SARKO_IMAGE_DECODER`). Not lazily initialised
  inside an arena; no arena data depends on it.
- `BaseDocument::selector_cache` (Mutex<HashMap<Box<str>, SelectorList>>): per document, in
  the tab arena, not process-global. Only parses made while allocating in the document's own
  arena are stored (the hook above), so embedder queries from outside the arena (favicon,
  frames, embed page.rs) never put system-heap selectors into it. The HashMap's RandomState
  keys live in the map itself (hibernated with it). Proof: `browser --selftest --jsrevive`
  runs cached queries before hibernation (the audit's heap count does not grow), and the child
  re-runs them after a cross-process revive with the same answers. The jstest tab shows a few
  heap-looking words in every build; clearing the cache removed exactly one, which sits in the
  unused 4th word of a 32-byte `Component::AttributeInNoNamespace` (enum padding with stack
  garbage, never read; the same pattern appears in stylesheet selectors without the cache).
- `Node::child_index_hint` (AtomicU32): plain per-node data, a verified hint; nothing global.
- Lazy images (tab-economy R4, d1a22736): `blitz_dom::SARKO_IMAGE_{DECODER,PIXELS,PRIME,CACHE}`
  (OnceLock of fn pointers into the exe), set once by `imagecodec::install()` from `engine::prewarm`,
  outside every arena; arena data never holds them. `imagecodec.rs` `PIXELS`/`DECODED` (Mutex,
  system heap, outside arenas): decoded-pixel caches keyed by content hash, 256 MB cap, swept after
  5 s unused; rebuilt on demand after revive (invariant 4). Arena keeps only encoded bytes + key.
- Subgrid (3bd3459c): `vendor/taffy/src/compute/grid/subgrid.rs` `CURRENT` thread_local
  `Cell<*const ()>` with a const initializer (no lazy allocation). Set only while a parent grid lays
  out its children (guard resets it), so it is null at every quiescent snapshot point; it never
  points out of an arena at hibernation.
- Logging (release-ux, src/logging): `log` crate facade (`LOGGER` static, `MAX_LOG_LEVEL_FILTER`
  atomic) set once at process start outside arenas. `logging::STATE` (Mutex<Option<State>>: filter,
  open log file handle, last line, telemetry signature counts) and `SIGS_ON` (AtomicBool) are process
  globals on the system heap: every log call formats and stores under `arena::outside`, the message
  is formatted before the lock is taken (no deadlock from a logging Display impl). No arena data
  references any of it; the file handle is rebuilt by the next process (invariant 4).

- UI thread (`offthread.rs`, `bin/browser_parts/ui_window.rs`, `dnd::os::VIA_WINDOW_THREAD`):
  process statics with numbers, rectangles, a wake closure and a fn pointer, all on the system
  heap. Nothing points into an arena and no arena data depends on them; the window thread never
  enters one. `offthread::page` copies plain numbers out of the tab (stack array inside `enter`). `offthread::FORCED` (2026-12-28) is a flag between window and engine thread. The same for `VIEW`, `KEYS`, `SKIP`, `DRAG`, `DRAGGING`, `STALL` and `REPORTED` there (key and scrollbar scrolling): numbers on the system heap, never pushed to from inside a tab arena.

## 2026-12-26: swinging heap hits on a cold YouTube home load (release, ASLR, `--probe`)

Method (temporary instrumentation, not kept): per heap hit, the neighbouring arena words, the
live system-heap block it points into, and backtraces of the arena and system allocations (arena
backtraces are of the magazine refill for small blocks, so approximate).

Counts: 107-132 and 7-9 in runs of the same binary; 70 to 30,673 once backtraces were captured
inside the allocator. In every run one value accounts for nearly all of them, and which value
depends on what last ran on the page thread's stack. So the swing is stale stack bytes copied
into unused bytes of values built on the stack, not the number of real references.

False positives (never read as a pointer):
- Page thread's TLS block (1744-byte heap block, self pointer at -8): in Stylo style structs.
- `selectors::Component` padding: the same value every 32 bytes, up to 30k copies.
- `Root` + 0x2bc0 / 0x2c10: payloads of `None` in `js.editing` (`painted_focus`, `log`). The
  values were the Fetcher's Arc, a date string, the environment block.
- Parsed transform / transition / animation values: heap pointers next to return addresses
  (judged by neighbours and by the value changing between runs, not field by field).
- A hit inside SpiderMonkey JIT code: the aligned word straddles two instructions.

Unproven:
- Arena offset 0x400000 (first word of that 1 MiB boundary), every run that was inspected: points
  to a 136-byte block, not allocated through Rust's global allocator, that itself holds
  `base+0x400000`, `base+0x400020`, `base+2 GiB` and a FILETIME-like word. Looks like a real
  two-way link; owner and whether it is ever read after revive are unknown. Next step: break on
  the write of that word, or hook HeapAlloc (IAT) for size 136.
- Other low-count hits were not all traced.

Also: the "mapped" hits on system font files (about 250) are presumably the pinned font pack
(common.rs); their addresses were not checked against its range.

Reading the audit: a raw heap count is not comparable between runs or builds. Count distinct
values, and treat one value repeated across unrelated types as stack residue.

## wgpu-hal shader disk cache (2026-12-27)
`sarko_cache::DIR` (OnceLock<PathBuf>, vendor/wgpu-hal/src/dx12) is set once from `Gpu::dxc`
inside `arena::outside`, so it never captures arena memory. Cache reads and writes keep no state.

## vendor/vello dash memo (2026-12-27)
`dashed_cached` (vendor/vello/src/scene.rs) is a thread_local lazy static holding dashed paths.
Safe only because GPU vello scenes are built by renderer code, outside tab arenas. Encoding a
`vello::Scene` inside `Arena::enter` would break invariant 5.

## popups and DevTools across processes (2026-12-29)
`popups::REMOTE` (OnceLock hook, set at content start, outside arenas), `popups::WINDOWS` and
`devtools::PAGES` (system-heap queues, const-initialised). Calls made from page code build their
strings under `arena::outside`; nothing keeps arena memory.

## engine stats hook (2026-12-31)
`stats::SINK` (OnceLock of two exe function pointers, set by the browser before the engine
starts, outside arenas). Nothing allocated, nothing arena data depends on.

## WebGL statics (2026-12-31)
gpu/gl/remote.rs and the content process hold the shared ring, the acknowledgement counters and the
broker's worker on the system heap; none is saved, all are made again on the first GL call after a
revive. `Contexts::batches` is arena memory that script writes through an ArrayBuffer; it is
drained at freeze and revives at the same address.

wgpu object ids are unique per `wgpu::Instance` only, and `==` compares ids: a static that keeps a
device, pipeline or layout must be keyed by the instance too (gpu/compose.rs `blit`).

## 2026-12-31: Web Audio (src/webstd/webaudio)
- Graphs live in the tab's JsState: plain Rust collections, no statics, hashes or handles.
- symphonia (decodeAudioData) builds codec registries and Huffman tables lazily: it runs only
  inside `arena::outside`, and its result is copied into the arena.
- `output::STREAMS` (WASAPI clients) is a process global outside arenas, keyed by the graph's
  address; nothing in an arena points to it and entries are reopened on demand.
