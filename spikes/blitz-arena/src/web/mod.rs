//! Web platform breadth: storage (localStorage, IndexedDB, document.cookie), canvas 2D,
//! WebSocket / EventSource, Web Workers. JS side: net.js (sockets, EventSource, IndexedDB:
//! every realm, workers included), web.js (pages, after platform.js), worker.js, and lazily
//! evaluated modules (canvas.js, idb.js); native ops 300..=399.
//!
//! State split (see tasks/web-apis.md):
//! - Per-tab state (`WebState`: canvases and their bitmaps, worker contexts, message queues,
//!   pending worker fetches, EventSource records) lives in the tab arena, reachable through
//!   arena user word 3, so it hibernates with the page.
//! - OS resources (sockets, network threads, profile files) live outside arenas. Threads post
//!   `Event`s into a process queue keyed by (arena slot, epoch); `tick` delivers them inside
//!   the arena. The epoch is renewed on every revive, so nothing from a previous life of the
//!   tab (or another process) is ever delivered to it.

mod canvas;
mod canvas_blit;
mod canvas_text;
mod socket;
pub mod store;
mod wire;
mod worker;
pub(crate) use worker::{ctx_of as worker_ctx, js_string};

use crate::arena;
use crate::engine::{App, Root};
use crate::js::{self, Arg, Ret};
use std::collections::HashMap;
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
];

#[cfg(test)]
fn op(name: &str) -> i32 {
    OPS.iter().find(|(n, _)| *n == name).map_or(-1, |(_, v)| *v)
}

/// One life of a tab: its arena slot and the epoch, renewed on every revive.
pub(crate) type Key = (usize, u64);

/// An event's payload: text, or bytes that reach JS as an ArrayBuffer.
pub(crate) enum Data {
    Text(String),
    Bytes(Vec<u8>),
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
    /// "ws:open", "ws:msg", "ws:bin", "ws:close", "ws:error", "sse:...", "fetch".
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
    /// Messages from workers to the page: (worker id, serialized data).
    pub(crate) up: Vec<(u32, String)>,
    pub(crate) fetches: Vec<worker::Fetch>,
    pub(crate) sockets: Vec<u32>,
    pub(crate) streams: Vec<socket::Stream>,
    /// Object URLs (URL.createObjectURL of a Blob): URL -> (type, bytes), so the network
    /// side can answer `<img src=blob:>`, fetch() and XHR (web.js).
    blobs: HashMap<String, (String, Vec<u8>)>,
    /// The realm that created each live Worker / WebSocket / EventSource. The tab has one web
    /// state; their events go to that realm (`to_owner`).
    pub(crate) owners: Vec<Owner>,
    /// Database write locks held by the tab's realms (store.rs).
    locks: Vec<store::Held>,
    /// Canvas bitmap bytes when the last GC was asked for (or the lowest since): see `tick`.
    gc_mark: usize,
}

/// A realm: a document of the tab, or a worker one of them created.
pub(crate) struct Owner {
    id: u32,
    /// The document (`*mut Root`), for a worker the one that created it. Valid while listed:
    /// `realm_gone` removes the entries of a document before its Root is freed.
    host: usize,
    /// The worker's id, 0 for the document itself.
    worker: u32,
}

/// Canvas bitmap growth that asks for a GC: bitmaps live outside the JS heap, so the GC does
/// not see them, and detached canvases are only freed once their reflectors are collected.
const CANVAS_GC_BYTES: usize = 64 << 20;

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
            up: Vec::new(),
            fetches: Vec::new(),
            sockets: Vec::new(),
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
    let worker = worker::calling(p);
    state(p).owners.push(Owner { id, host: p as usize, worker });
}

/// Whether the calling realm opened `id`. Every op that takes an id from script asks this: ids
/// are small numbers in writable places, and a frame must not reach another realm's sockets.
pub(crate) fn owns(p: *mut Root, id: u32) -> bool {
    let worker = worker::calling(p);
    peek(p).is_some_and(|s| s.owners.iter().any(|o| o.id == id && o.host == p as usize && o.worker == worker))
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
    let o = peek(top)?.owners.iter().find(|o| o.id == id)?;
    let host = o.host as *mut Root;
    // A removed frame's Root stays readable until `realm_gone`, but its page is dead.
    if crate::frames::find(top, root(host).frame.id) != Some(host) {
        return None;
    }
    let ctx = match o.worker {
        0 => root(host).js.has_ctx().then(|| root(host).js.ctx as *mut js::Context)?,
        w => worker::ctx_of(host, w)?,
    };
    Some((ctx, host))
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
    let ids: Vec<u32> = s.owners.iter().filter(|o| o.host == p as usize).map(|o| o.id).collect();
    end_all(p, &ids);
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

/// Bytes as a JS "binary string" (one char per byte).
pub(crate) fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

pub(crate) fn unlatin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

// ---------------------------------------------------------------------------------------
// Hooks (engine.rs / jsdom.rs call sites are listed in tasks/web-apis.md).

/// jsdom::ensure_ctx, right after the boot line: keep the native dispatcher for web.js
/// (prelude.js and platform.js delete theirs).
pub fn capture(ctx: *mut js::Context) {
    js::eval(ctx, "globalThis.__sarko_web_native = globalThis.__n;", "sarko:web-boot");
}

/// jsdom::ensure_ctx, after platform.js.
pub fn install(ctx: *mut js::Context) {
    let ops: Vec<String> = OPS.iter().map(|(n, v)| format!("{n}:{v}")).collect();
    let src = format!(
        "(function (N, OP, C, NET) {{\n{}\n}})(globalThis.__sarko_web_native, {{{}}}, (function () {{ {} }})(), function (N, OP, C, ENV) {{ {} }});\ndelete globalThis.__sarko_web_native;",
        boot_js!("web.js"),
        ops.join(","),
        boot_js!("web/clone.js"),
        boot_js!("web/net.js")
    );
    js::eval(ctx, &src, "sarko:web");
}

/// App::tick_js, once per loop iteration before the tabs run: profile files, cookie jar,
/// connections of tabs that closed or navigated away.
pub fn frame(app: &App) {
    store::frame(&app.dir);
    let live: Vec<Key> = app.tabs.iter().filter_map(|t| peek(t.root()? as *const Root as *mut Root)).map(|s| s.key()).collect();
    socket::sweep(&live);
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
    if !s.up.is_empty() || EVENTS.lock().is_ok_and(|q| q.iter().any(|e| e.key == key)) {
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
}

/// App::tick_js, per live tab inside its arena: network events, worker messages and
/// timers, canvas rasterization.
pub fn tick(p: *mut Root) {
    let Some(s) = peek(p) else { return };
    let key = s.key();
    let mine: Vec<Event> = arena::outside(|| {
        let Ok(mut q) = EVENTS.lock() else { return Vec::new() };
        if !q.iter().any(|e| e.key == key) {
            return Vec::new();
        }
        let (mine, rest): (Vec<Event>, Vec<Event>) = q.drain(..).partition(|e| e.key == key);
        *q = rest;
        mine
    });
    for e in mine {
        match (&e.data, e.kind) {
            (Data::Text(t), "fetch") => worker::fetch_done(p, e.id, t),
            (Data::Text(t), kind) => to_owner(p, e.id, kind, t),
            (Data::Bytes(b), _) => {
                if let Some((ctx, host)) = owner_ctx(p, e.id) {
                    js::call_bytes(ctx, "__sarko_web_bytes", e.id as f64, b);
                    root(host).js.dirty = true;
                }
            }
        }
        if e.kind == "ws:close" {
            socket::closed(p, e.id);
        }
        arena::outside(|| drop(e)); // made on the system heap
    }
    worker::tick(p);
    if root(p).js.has_ctx() {
        let ctx = root(p).js.ctx as *mut js::Context;
        for id in crate::js::take_dead_nodes(ctx) {
            canvas::drop_canvas(p, id as u64);
        }
        // Scratch canvases (drawn, read, dropped) hold MBs each outside the JS heap: once
        // they grew by CANVAS_GC_BYTES since the last GC, collect so dead ones are freed.
        if let Some(s) = peek(p) {
            let bytes: usize = s.canvases.values().map(canvas::bytes).sum();
            s.gc_mark = s.gc_mark.min(bytes);
            if bytes > s.gc_mark + CANVAS_GC_BYTES {
                s.gc_mark = bytes;
                crate::js::collect_garbage(ctx);
                for id in crate::js::take_dead_nodes(ctx) {
                    canvas::drop_canvas(p, id as u64);
                }
            }
        }
    }
    if canvas::raster_dirty(p) {
        root(p).js.dirty = true;
    }
}

/// Canvas 2D bitmaps the tab holds: (count, bytes) (diagnostics: browser --probe).
pub fn canvas_stats(p: *mut Root) -> (usize, usize) {
    peek(p).map_or((0, 0), |s| (s.canvases.len(), s.canvases.values().map(canvas::bytes).sum()))
}

/// The (type, bytes) behind object URL `url`, copied out of the tab arena. None once revoked.
pub(crate) fn blob(p: *mut Root, url: &str) -> Option<(String, Vec<u8>)> {
    let url = url.split('#').next().unwrap_or(url);
    let (ct, bytes) = peek(p)?.blobs.get(url)?;
    Some(arena::outside(|| (ct.as_str().to_owned(), bytes.as_slice().to_vec())))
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

/// App::sleep, before hibernating: finish canvas rasters, close sockets with 1001 (close
/// events fire now), stop EventSource threads (restarted on revive).
pub fn on_freeze(p: *mut Root) {
    crate::gpu::on_freeze(p); // gpu-apis: read GPU contents back, drop GPU objects
    let Some(_) = peek(p) else { return };
    canvas::raster_dirty(p);
    socket::freeze(p);
    worker::reap(p);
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
            "canvas" => Ret::Str(boot_js!("web/canvas.js").into()),
            "idb" => Ret::Str(boot_js!("web/idb.js").into()),
            _ => Ret::Null,
        },
        320..=329 => canvas::native(p, op_, a),
        330..=339 => socket::native(p, op_, a),
        340..=349 => worker::native(p, op_, a),
        350 => {
            state(p).blobs.insert(arg(0).str().to_owned(), (arg(1).str().to_owned(), unlatin1(arg(2).str())));
            Ret::Undef
        }
        351 => {
            if let Some(s) = peek(p) {
                s.blobs.remove(arg(0).str());
            }
            Ret::Undef
        }
        352 => Ret::Str(crate::frames::origin_str(p)),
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
