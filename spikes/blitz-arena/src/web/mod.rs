//! Web platform breadth: storage (localStorage, IndexedDB, document.cookie), canvas 2D,
//! WebSocket / EventSource, Web Workers, messages between realms (messaging.rs). JS side:
//! net.js (sockets, EventSource, IndexedDB) and webstd/messaging.js (ports, BroadcastChannel,
//! Worker) in every realm, workers included; web.js (pages, after platform.js), worker.js, and
//! lazily evaluated modules (canvas.js, idb.js); native ops 300..=399.
//!
//! State split (see tasks/web-apis.md):
//! - Per-tab state (`WebState`: canvases and their bitmaps, worker contexts, message queues,
//!   pending worker fetches, EventSource records) lives in the tab arena, reachable through
//!   arena user word 3, so it hibernates with the page.
//! - OS resources (sockets, network threads, profile files) live outside arenas. Threads post
//!   `Event`s into a process queue keyed by (arena slot, epoch); `tick` delivers them inside
//!   the arena. The epoch is renewed on every revive, so nothing from a previous life of the
//!   tab (or another process) is ever delivered to it.

mod cache;
pub use cache::{forget as forget_cache_files, serve as serve_cache, set_remote as set_cache_remote};
mod canvas;
pub(crate) use canvas::{canvas_2d, source_tainted as canvas_tainted};
mod canvas_blit;
mod canvas_text;
mod messaging;
pub(crate) use messaging::channels_outside;
mod socket;
pub mod store;
mod wire;
mod worker;
pub(crate) use messaging::{send, Realm};
pub(crate) use worker::{spawn_service, started as started_worker, calling as calling_worker, calling_client, same_blob, ctx_of as worker_ctx, js_string, own as worker_own};

use crate::arena;
use crate::engine::{App, Root};
use crate::js::{self, Arg, Ret};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Arena user word holding `*mut WebState` (0: atoms, 1: id counters).
const WORD: usize = 3;

/// Native op table: the single source of truth, handed to web.js as `OP`.
pub const OPS: &[(&str, i32)] = &[
    ("lsGet", 300),
    ("lsSet", 301),
    ("lsRemove", 302),
    ("lsClear", 303),
    ("lsKeys", 304),
    ("cookieGet", 305),
    ("cookieSet", 306),
    ("idbLoad", 307),
    ("idbSave", 308),
    ("idbNames", 309),
    ("module", 310),
    ("idbLock", 311),
    ("idbRev", 312),
    ("idbUnlock", 313),
    ("blobPut", 350),
    ("blobDrop", 351),
    ("realmOrigin", 352),
    ("canvasCmds", 320),
    ("canvasRead", 321),
    ("canvasPut", 322),
    ("canvasUrl", 323),
    ("measureText", 324),
    ("canvasReset", 325),
    ("pointInPath", 326),
    ("canvasColor", 327),
    ("wsOpen", 330),
    ("wsSend", 331),
    ("wsClose", 332),
    ("sseOpen", 333),
    ("sseClose", 334),
    ("workerNew", 340),
    ("workerPost", 341),
    ("workerEnd", 342),
    ("workerUp", 343),
    ("workerImport", 344),
    ("workerTimer", 345),
    ("workerFetch", 346),
    ("sharedNew", 347),
    ("fetchSync", 348),
    ("portPair", 353),
    ("portPost", 354),
    ("portQueue", 355),
    ("portClose", 356),
    ("bcOpen", 357),
    ("bcPost", 358),
    ("bcClose", 359),
    ("msgBytes", 360),
    ("swClient", 380),
    ("swWorker", 381),
    ("cacheAvail", 370),
    ("cacheOpen", 371),
    ("cacheFind", 372),
    ("cacheNames", 373),
    ("cacheDelete", 374),
    ("cacheList", 375),
    ("cacheBody", 376),
    ("cacheWrite", 377),
];

#[cfg(test)]
fn op(name: &str) -> i32 {
    OPS.iter().find(|(n, _)| *n == name).map_or(-1, |(_, v)| *v)
}

/// One life of a tab: its arena slot and the epoch, renewed on every revive.
pub(crate) type Key = (usize, u64);

/// An event's payload: text, bytes that reach JS as an ArrayBuffer, or a BroadcastChannel
/// message (origin, data, bytes).
pub(crate) enum Data {
    Text(String),
    Bytes(Vec<u8>),
    Mail(String, String, Vec<u8>),
}

impl Data {
    fn none() -> Data {
        Data::Text(String::new())
    }
}

/// A message from a network thread for one tab.
pub(crate) struct Event {
    key: Key,
    /// Socket / stream / fetch id the event belongs to.
    id: u32,
    /// "ws:open", "ws:msg", "ws:bin", "ws:close", "ws:error", "sse:...", "fetch", "bc".
    kind: &'static str,
    data: Data,
}

static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());
static EPOCH: AtomicU64 = AtomicU64::new(1);
/// Ids of sockets/streams/fetches; only compared together with the epoch-carrying key.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Queue the event and wake the event loop. From connection threads, or from inside a tab's
/// arena: then the caller makes `data` under `arena::outside`, as the queue outlives the tab.
pub(crate) fn post(key: Key, id: u32, kind: &'static str, data: Data) {
    arena::outside(|| {
        if let Ok(mut q) = EVENTS.lock() {
            q.push(Event { key, id, kind, data });
        }
    });
    crate::net::wake();
}

pub(crate) fn next_id() -> u32 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed) as u32
}

/// Per-tab state, allocated in the tab arena.
pub struct WebState {
    slot: usize,
    epoch: u64,
    pub(crate) canvases: HashMap<u64, canvas::Canvas>,
    pub(crate) text: Option<canvas_text::Text>,
    pub(crate) workers: Vec<worker::Worker>,
    /// Messages between the tab's realms, in order (messaging.rs); `parked`: the ones `deliver`
    /// passed over in this round, `reading`: the binary part of the one its receiver handles.
    mail: VecDeque<messaging::Msg>,
    parked: VecDeque<messaging::Msg>,
    reading: Option<(Realm, Vec<u8>)>,
    /// Ends of channels across realms, by id.
    ports: HashMap<u32, messaging::Port>,
    /// Open BroadcastChannels in creation order: (id, realm, storage key and name).
    channels: Vec<(u32, Realm, String)>,
    pub(crate) fetches: Vec<worker::Fetch>,
    pub(crate) sockets: Vec<u32>,
    /// createImageBitmap calls whose pixels have not come yet (gpu/bitmap.rs).
    pub(crate) decoding: Vec<u32>,
    pub(crate) streams: Vec<socket::Stream>,
    /// Object URLs (URL.createObjectURL of a Blob): URL -> (type, bytes), so the network
    /// side can answer `<img src=blob:>`, fetch() and XHR (web.js).
    blobs: HashMap<String, Blob>,
    /// The realm that created each live Worker / WebSocket / EventSource. The tab has one web
    /// state; their events go to that realm (`to_owner`).
    pub(crate) owners: Vec<Owner>,
    /// Database write locks held by the tab's realms (store.rs).
    locks: Vec<store::Held>,
    /// Canvas bitmap bytes when the last GC was asked for (or the lowest since): see `tick`.
    gc_mark: usize,
}

/// An object URL's bytes. Those a worker made go with it (File API: the URL's lifetime is its
/// creating global's); a document's stay for the tab.
struct Blob {
    ty: String,
    bytes: Vec<u8>,
    worker: u32,
}

/// Who opened socket, stream or worker `id`.
pub(crate) struct Owner {
    id: u32,
    realm: Realm,
}

/// Canvas bitmap growth that asks for a GC: bitmaps live outside the JS heap, so the GC does
/// not see them, and detached canvases are only freed once their reflectors are collected.
const CANVAS_GC_BYTES: usize = 64 << 20;
const NODE_GC_BYTES: usize = 256 << 20;

impl WebState {
    pub(crate) fn key(&self) -> Key {
        (self.slot, self.epoch)
    }
}

fn root<'a>(p: *mut Root) -> &'a mut Root {
    // SAFETY: p is the live root of the arena we are running in (engine contract).
    unsafe { &mut *p }
}

/// The tab's web state if it ever used a web API.
pub(crate) fn peek<'a>(p: *mut Root) -> Option<&'a mut WebState> {
    let slot = arena::slot_of(p as usize)?;
    let cell = *arena::user_word(slot, WORD);
    // SAFETY: the word is zero in a fresh arena and only ever set to a WebState allocated in
    // this arena by `state`; it is saved and revived with the arena.
    (cell != 0).then(|| unsafe { &mut *(cell as *mut WebState) })
}

/// The tab's web state, created on first use (inside the tab arena).
pub(crate) fn state<'a>(p: *mut Root) -> &'a mut WebState {
    if let Some(s) = peek(p) {
        return s;
    }
    let slot = arena::slot_of(p as usize).expect("roots live in arenas");
    let s = arena::with_slot(slot, || {
        Box::into_raw(Box::new(WebState {
            slot,
            epoch: EPOCH.fetch_add(1, Ordering::Relaxed),
            canvases: HashMap::new(),
            text: None,
            workers: Vec::new(),
            mail: VecDeque::new(),
            parked: VecDeque::new(),
            reading: None,
            ports: HashMap::new(),
            channels: Vec::new(),
            fetches: Vec::new(),
            sockets: Vec::new(),
            decoding: Vec::new(),
            streams: Vec::new(),
            blobs: HashMap::new(),
            owners: Vec::new(),
            locks: Vec::new(),
            gc_mark: 0,
        }))
    });
    *arena::user_word(slot, WORD) = s as usize;
    // SAFETY: just allocated, lives as long as the arena.
    unsafe { &mut *s }
}

/// The page's document URL.
pub(crate) fn page_url(p: *mut Root) -> String {
    root(p).doc.url().to_string()
}

pub(crate) fn resolve(p: *mut Root, url: &str) -> String {
    root(p).doc.url().join(url).map(|u| u.to_string()).unwrap_or_else(|_| url.to_string())
}

/// Record that `id` (worker, socket, stream) belongs to the calling realm: a document or a
/// worker, taken from the running context (JS cannot name another one). `p` is its host.
pub(crate) fn own(p: *mut Root, id: u32) {
    let realm = messaging::here(p);
    state(p).owners.push(Owner { id, realm });
}

/// Whether the calling realm opened `id`. Every op that takes an id from script asks this: ids
/// are small numbers in writable places, and a frame must not reach another realm's sockets.
pub(crate) fn owns(p: *mut Root, id: u32) -> bool {
    let me = messaging::here(p);
    peek(p).is_some_and(|s| s.owners.iter().any(|o| o.id == id && o.realm == me))
}

/// Forget `id` (closed, ended).
pub(crate) fn disown(p: *mut Root, id: u32) {
    if let Some(s) = peek(p) {
        s.owners.retain(|o| o.id != id);
    }
}

/// The context and document of the realm that owns `id`; None if it is gone (a frame that was
/// removed, an ended worker).
fn owner_ctx(top: *mut Root, id: u32) -> Option<(*mut js::Context, *mut Root)> {
    let realm = peek(top)?.owners.iter().find(|o| o.id == id)?.realm;
    let host = match realm {
        Realm::Doc(host) => host as *mut Root,
        Realm::Worker(w) => return worker::at(top, w).filter(|(ctx, _)| !ctx.is_null()),
    };
    // A removed frame's Root stays readable until `realm_gone`, but its page is dead.
    if crate::frames::find(top, root(host).frame.id) != Some(host) || !root(host).js.has_ctx() {
        return None;
    }
    Some((root(host).js.ctx as *mut js::Context, host))
}

/// Deliver `kind\npayload` to `__sarko_web(id, s)` (net.js) in the realm that owns `id`
/// (`top` = the tab's top document).
pub(crate) fn to_owner(top: *mut Root, id: u32, kind: &str, payload: &str) {
    if let Some((ctx, host)) = owner_ctx(top, id) {
        js::call(ctx, "__sarko_web", id as f64, Some(&format!("{kind}\n{payload}")));
        root(host).js.dirty = true;
    }
}

/// A document of the tab is about to be freed (frames `Grave`): end what it and its workers
/// opened, and those workers.
pub(crate) fn realm_gone(p: *mut Root) {
    let Some(s) = peek(p) else { return };
    worker::document_gone(p); // shared workers other documents still use move to one of them
    let ids: Vec<u32> = s.owners.iter().filter(|o| o.realm == Realm::Doc(p as usize)).map(|o| o.id).collect();
    end_all(p, &ids);
    messaging::realm_gone(p, Realm::Doc(p as usize));
    store::release(p, |l| l.host == p as usize);
}

/// End the sockets, streams and workers `ids`, without events.
fn end_all(p: *mut Root, ids: &[u32]) {
    for &id in ids {
        socket::abandon(p, id);
        worker::end(p, id);
        disown(p, id);
    }
}

/// The calling realm, for the log: kinds only, no URL (a frame's or worker's can hold tokens).
fn realm_name(p: *mut Root) -> String {
    let doc = if root(p).frame.id == 0 { "page" } else { "frame" };
    if worker::calling(p) != 0 { format!("worker of the {doc}") } else { doc.into() }
}

/// The bytes of a JS "binary string" (one char per byte).
pub(crate) fn unlatin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

// ---------------------------------------------------------------------------------------
// Hooks (engine.rs / jsdom.rs call sites are listed in tasks/web-apis.md).

/// A service worker script with the message port bridge both sides use.
macro_rules! concat_sw {
    ($file:literal) => {
        &format!("{}\n{}", boot_js!("web/sw_ports.js"), boot_js!($file))
    };
}
pub(crate) use concat_sw;

/// jsdom::ensure_ctx, right after the boot line: keep the native dispatcher for web.js
/// (prelude.js and platform.js delete theirs).
pub fn capture(ctx: *mut js::Context) {
    js::eval(ctx, "globalThis.__sarko_web_native = globalThis.__n;", "sarko:web-boot");
}

/// jsdom::ensure_ctx, after platform.js.
pub fn install(ctx: *mut js::Context) {
    let ops: Vec<String> = OPS.iter().map(|(n, v)| format!("{n}:{v}")).collect();
    // navigator.serviceWorker (SARKO_SW=1): evaluated first, web.js calls it.
    if crate::sw::enabled() {
        js::eval(ctx, concat_sw!("web/sw_client.js"), "sarko:sw-client");
    }
    let src = format!(
        "(function (N, OP, C, NET, MSG) {{\n{}\n}})(globalThis.__sarko_web_native, {{{}}}, (function () {{ {} }})(), function (N, OP, C, ENV) {{ {} }}, function (N, OP, C, ENV) {{ {} }});\ndelete globalThis.__sarko_web_native;",
        boot_js!("web.js"),
        ops.join(","),
        boot_js!("web/clone.js"),
        boot_js!("web/net.js"),
        boot_js!("webstd/messaging.js")
    );
    js::eval(ctx, &src, "sarko:web");
}

/// App::tick_js, once per loop iteration before the tabs run: profile files, cookie jar,
/// connections of tabs that closed or navigated away.
pub fn frame(app: &App) {
    store::frame(&app.dir);
    let live: Vec<Key> = app.tabs.iter().filter_map(|t| peek(t.root()? as *const Root as *mut Root)).map(|s| s.key()).collect();
    socket::sweep(&live);
    messaging::sweep(&live);
    // Their undelivered events would stay queued for good.
    if let Ok(mut q) = EVENTS.lock() {
        q.retain(|e| live.contains(&e.key));
    }
}

/// Wall-clock ms at which the tab's sockets and workers next need `tick`; None: only an event
/// from their threads can (`post` wakes the loop).
pub fn next_due(p: *mut Root) -> Option<f64> {
    let s = peek(p)?;
    let now = crate::jsdom::now_ms();
    let key = s.key();
    if messaging::due(p) || EVENTS.lock().is_ok_and(|q| q.iter().any(|e| e.key == key)) {
        return Some(now);
    }
    // An embedder that installed no waker (Fetcher::set_waker) has to poll.
    let waiting = !(s.sockets.is_empty() && s.streams.is_empty() && s.fetches.is_empty());
    let poll = (waiting && !crate::net::has_waker()).then_some(now + 50.0);
    crate::caret::earliest(worker::next_due(p, now), poll)
}

/// App::save_session: write pending storage and cookies now.
pub fn flush_profile() {
    store::flush();
    cache::flush();
}

/// Take the tab's queued events that `want` picks. They stay on the system heap.
fn events(key: Key, want: impl Fn(&Event) -> bool) -> Vec<Event> {
    arena::outside(|| {
        let Ok(mut q) = EVENTS.lock() else { return Vec::new() };
        let of_tab = |e: &Event| e.key == key && want(e);
        if !q.iter().any(of_tab) {
            return Vec::new();
        }
        let (mine, rest): (Vec<Event>, Vec<Event>) = q.drain(..).partition(of_tab);
        *q = rest;
        mine
    })
}

/// App::tick_js, per live tab inside its arena: network events, worker messages and
/// timers, canvas rasterization.
pub fn tick(p: *mut Root) {
    reap(p);
    let Some(s) = peek(p) else { return };
    let mine = events(s.key(), |_| true);
    for e in mine {
        match (&e.data, e.kind) {
            (Data::Text(t), "fetch") => worker::fetch_done(p, e.id, t),
            (Data::Text(t), kind) => to_owner(p, e.id, kind, t),
            (Data::Mail(origin, data, bytes), _) => messaging::from_tab(p, e.id, origin, data, bytes),
            (Data::Bytes(b), _) => {
                if let Some((ctx, host)) = owner_ctx(p, e.id) {
                    js::call_bytes(ctx, "__sarko_web_bytes", e.id as f64, b);
                    root(host).js.dirty = true;
                }
            }
        }
        if e.kind == "ws:close" {
            socket::closed(p, e.id);
        } else if e.kind == "img" {
            s.decoding.retain(|&id| id != e.id);
            disown(p, e.id);
        }
        arena::outside(|| drop(e)); // made on the system heap
    }
    worker::tick(p);
    if canvas::raster_dirty(p) {
        root(p).js.dirty = true;
    }
}

/// Drop the nodes whose weak reflectors died (bindings/sm.rs `weak`), collecting first when
/// memory outside the JS heap, which the GC does not see, grew a lot.
fn reap(p: *mut Root) {
    if !root(p).js.has_ctx() {
        return;
    }
    let ctx = root(p).js.ctx as *mut js::Context;
    let mut collect = false;
    if let Some(s) = peek(p) {
        // Scratch canvases (drawn, read, dropped) hold MBs each.
        let bytes: usize = s.canvases.values().map(canvas::bytes).sum();
        s.gc_mark = s.gc_mark.min(bytes);
        if bytes > s.gc_mark + CANVAS_GC_BYTES {
            s.gc_mark = bytes;
            collect = true;
        }
    }
    // Detached nodes: the slot's top grew (it stands still while freed nodes are reused).
    if let Some(slot) = arena::current_slot() {
        let top = arena::stats::used(slot);
        // The first step is twice as high: a big page that just loaded (YouTube: 300 MB) is
        // live data, and collecting it cost 60-90 ms in the middle of every load.
        if top > root(p).js.gc_top.max(NODE_GC_BYTES) + NODE_GC_BYTES {
            root(p).js.gc_top = top;
            collect = true;
        }
    }
    if collect {
        crate::js::collect_garbage(ctx);
    }
    for id in crate::js::take_dead_nodes(ctx) {
        canvas::drop_canvas(p, id as u64);
        let n = blitz_dom::NodeId::from_u64(id as u64);
        // Still detached, and no reflector anywhere in it (made since it died, or in a tree
        // that was not grouped).
        let held = |doc: &blitz_dom::BaseDocument| {
            let mut stack = vec![n];
            while let Some(x) = stack.pop() {
                if crate::js::has_reflector(ctx, crate::jsdom::to_js(x)) {
                    return true;
                }
                stack.extend(doc.get_node(x).into_iter().flat_map(|x| x.children.iter().copied()));
            }
            false
        };
        if root(p).doc.get_node(n).is_some_and(|n| n.parent.is_none()) && !held(&root(p).doc) {
            root(p).doc.mutate().remove_and_drop_node(n);
        }
    }
}

/// Canvas 2D bitmaps the tab holds: (count, bytes) (diagnostics: browser --probe).
pub fn canvas_stats(p: *mut Root) -> (usize, usize) {
    peek(p).map_or((0, 0), |s| (s.canvases.len(), s.canvases.values().map(canvas::bytes).sum()))
}

/// The (type, bytes) behind object URL `url`, copied out of the tab arena. None once revoked.
pub(crate) fn blob(p: *mut Root, url: &str) -> Option<(String, Vec<u8>)> {
    let url = url.split('#').next().unwrap_or(url);
    let b = peek(p)?.blobs.get(url)?;
    Some(arena::outside(|| (b.ty.as_str().to_owned(), b.bytes.as_slice().to_vec())))
}

/// fetch() / XHR `fid` of `p`'s realm for object URL `url`: answered from the tab's own bytes.
pub(crate) fn fetch_blob(p: *mut Root, fid: u32, url: &str) {
    let Some((ct, bytes)) = blob(p, url) else { return crate::jsdom::fetch_end(p, fid, Some("network error")) };
    let headers = [("content-type".to_string(), ct.clone()), ("content-length".to_string(), bytes.len().to_string())];
    crate::jsdom::fetch_head(p, fid, 200, &ct, url, &headers);
    crate::jsdom::fetch_chunk(p, fid, &bytes);
    crate::jsdom::fetch_end(p, fid, None);
}

/// Whether an IndexedDB write transaction of the tab is running: it must not hibernate now
/// (another tab may write that database meanwhile, and this one's write would be lost).
pub fn writing(p: *mut Root) -> bool {
    peek(p).is_some_and(|s| s.locks.iter().any(store::Held::live))
}

/// Whether a createImageBitmap has not been answered: its bytes would be lost.
pub fn decoding(p: *mut Root) -> bool {
    peek(p).is_some_and(|s| !s.decoding.is_empty())
}

/// App::sleep, before hibernating: finish canvas rasters, close sockets with 1001 (close
/// events fire now), stop EventSource threads (restarted on revive).
pub fn on_freeze(p: *mut Root) {
    crate::gpu::on_freeze(p); // gpu-apis: read GPU contents back, drop GPU objects
    let Some(s) = peek(p) else { return };
    canvas::raster_dirty(p);
    canvas::on_freeze(p);
    let ran_script = socket::freeze(p);
    // Other tabs' BroadcastChannel messages not delivered yet wait with the tab.
    for e in events(s.key(), |e| matches!(e.data, Data::Mail(..))) {
        if let Data::Mail(origin, data, bytes) = &e.data {
            messaging::from_tab(p, e.id, origin, data, bytes);
        }
        arena::outside(|| drop(e));
    }
    worker::reap(p);
    // The close events re-entered the frozen world and may have started a GC: a snapshot must
    // hold neither.
    let js = &root(p).js;
    if ran_script && js.has_ctx() {
        js::freeze(js.ctx as *mut js::Context);
    }
}

/// App::wake, after revive (possibly in another process).
pub fn on_revive(p: *mut Root) {
    crate::gpu::on_revive(p); // gpu-apis: warm the GPU adapter off-thread
    let Some(s) = peek(p) else { return };
    let old = s.key();
    arena::outside(|| {
        if let Ok(mut q) = EVENTS.lock() {
            q.retain(|e| e.key != old);
        }
    });
    s.epoch = EPOCH.fetch_add(1, Ordering::Relaxed);
    // Another process counts from 1 again: new ids must not meet the tab's old ones.
    let ids = s.owners.iter().map(|o| o.id).chain(s.workers.iter().map(worker::Worker::last_id)).chain(s.ports.keys().copied()).chain(s.channels.iter().map(|c| c.0)).chain(s.fetches.iter().map(worker::Fetch::id));
    NEXT_ID.fetch_max(ids.max().unwrap_or(0) as u64 + 1, Ordering::Relaxed);
    s.decoding.iter().for_each(|&id| post(s.key(), id, "img", Data::Bytes(Vec::new())));
    messaging::register(p, 0);
    worker::revive(p);
    socket::revive(p);
}

/// Sec-WebSocket-Accept for a handshake key (used by the test servers in tests/web).
pub fn ws_accept_key(key: &str) -> String {
    socket::accept_key(key)
}

/// jsdom::native for ops 300..=399. Runs inside the tab arena.
pub fn native(p: *mut Root, op_: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    match op_ {
        300..=309 | 311..=319 => store::native(p, op_, a),
        310 => match arg(0).str() {
            "canvas" => Ret::Str(format!("{}{}", boot_js!("web/image_data.js"), boot_js!("web/canvas.js"))),
            "idb" => Ret::Str(boot_js!("web/idb.js").into()),
            "cache" => Ret::Str(boot_js!("web/cache.js").into()),
            "webaudio" => Ret::Str(boot_js!("webstd/webaudio.js").into()),
            _ => Ret::Null,
        },
        320..=329 => canvas::native(p, op_, a),
        330..=339 => socket::native(p, op_, a),
        340..=349 => worker::native(p, op_, a),
        350 => {
            let b = Blob { ty: arg(1).string(), bytes: unlatin1(arg(2).str()), worker: worker::calling(p) };
            state(p).blobs.insert(arg(0).string(), b);
            Ret::Undef
        }
        351 => {
            if let Some(s) = peek(p) {
                s.blobs.remove(arg(0).str());
            }
            Ret::Undef
        }
        352 => Ret::Str(worker::origin(p)),
        353..=369 => messaging::native(p, op_, a),
        370..=379 => cache::native(p, op_, a),
        380..=389 => crate::sw::native(p, op_, a),
        _ => Ret::Throw(format!("unknown web op {op_}")),
    }
}

/// A post from page code (a worker script that may not load) must leave nothing of the arena in
/// the queue: the tab can close before the next `tick`.
#[test]
fn posts_from_page_code_outlive_the_tab() {
    let arena = arena::Arena::create().expect("arena");
    let key = (usize::MAX, 0);
    arena.enter(|| {
        for _ in 0..64 {
            post(key, 1, "fetch", arena::outside(|| Data::Text("0\n\nrefused".into())));
        }
    });
    let mut q = EVENTS.lock().unwrap();
    assert!(arena::slot_of(q.as_ptr() as usize).is_none(), "the queue's buffer is arena memory");
    assert!(q.iter().filter(|e| e.key == key).all(|e| matches!(&e.data, Data::Text(t) if arena::slot_of(t.as_ptr() as usize).is_none())));
    drop(arena);
    q.retain(|e| e.key != key);
}

#[test]
fn ops_unique() {
    let mut v: Vec<i32> = OPS.iter().map(|o| o.1).collect();
    v.sort();
    v.dedup();
    assert_eq!(v.len(), OPS.len());
    assert!(v.iter().all(|o| (300..400).contains(o)));
    assert_eq!(op("module"), 310);
}
