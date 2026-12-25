//! Web platform breadth: storage (localStorage, IndexedDB, document.cookie), canvas 2D,
//! WebSocket / EventSource, Web Workers. JS side: web.js (loaded after platform.js) plus
//! lazily evaluated modules (canvas.js, idb.js, worker.js); native ops 300..=399.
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
    ("blobPut", 350),
    ("blobDrop", 351),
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

/// A message from a network thread for one tab.
pub(crate) struct Event {
    key: (usize, u64),
    /// Socket / stream / fetch id the event belongs to.
    id: u32,
    /// "ws:open", "ws:msg", "ws:bin", "ws:close", "ws:error", "sse:...", "fetch".
    kind: &'static str,
    data: String,
}

static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());
static EPOCH: AtomicU64 = AtomicU64::new(1);
/// Ids of sockets/streams/fetches; only compared together with the epoch-carrying key.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Called on network threads (system heap).
pub(crate) fn post(key: (usize, u64), id: u32, kind: &'static str, data: String) {
    if let Ok(mut q) = EVENTS.lock() {
        q.push(Event { key, id, kind, data });
    }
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
    /// Worker / WebSocket / EventSource ids created by a frame's document -> that frame's id.
    /// The tab has one web state; their events go to the creating realm (`to_owner`). Ids of
    /// the top document are not listed.
    pub(crate) owners: Vec<(u32, u32)>,
    /// Canvas bitmap bytes when the last GC was asked for (or the lowest since): see `tick`.
    gc_mark: usize,
}

/// Canvas bitmap growth that asks for a GC: bitmaps live outside the JS heap, so the GC does
/// not see them, and detached canvases are only freed once their reflectors are collected.
const CANVAS_GC_BYTES: usize = 64 << 20;

impl WebState {
    pub(crate) fn key(&self) -> (usize, u64) {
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

/// Deliver `kind\npayload` to the page's `__sarko_web(id, s)`.
pub(crate) fn to_page(p: *mut Root, id: u32, kind: &str, payload: &str) {
    let r = root(p);
    if r.js.has_ctx() {
        let s = format!("{kind}\n{payload}");
        js::call(r.js.ctx as *mut js::Context, "__sarko_web", id as f64, Some(&s));
        r.js.dirty = true;
    }
}

/// Bytes as a JS "binary string" (one char per byte).
/// Record that `id` (worker, socket, stream) belongs to the realm of `p` (a frame or the top
/// document), so `to_owner` delivers its events there.
pub(crate) fn own(p: *mut Root, id: u32) {
    let frame = root(p).frame.id;
    if frame != 0 {
        state(p).owners.push((id, frame));
    }
}

/// Forget `id` (closed, ended).
pub(crate) fn disown(p: *mut Root, id: u32) {
    if let Some(s) = peek(p) {
        s.owners.retain(|o| o.0 != id);
    }
}

/// Deliver an event for `id` to the realm that created it (`top` = the tab's top document);
/// dropped if that frame is gone.
pub(crate) fn to_owner(top: *mut Root, id: u32, kind: &str, payload: &str) {
    let frame = peek(top).and_then(|s| s.owners.iter().find(|o| o.0 == id)).map_or(0, |o| o.1);
    if let Some(owner) = crate::frames::find(top, frame) {
        to_page(owner, id, kind, payload);
    }
}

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
        "(function (N, OP, C) {{\n{}\n}})(globalThis.__sarko_web_native, {{{}}}, (function () {{ {} }})());\ndelete globalThis.__sarko_web_native;",
        boot_js!("web.js"),
        ops.join(","),
        boot_js!("web/clone.js")
    );
    js::eval(ctx, &src, "sarko:web");
}

/// App::tick_js, once per loop iteration before the tabs run: profile files, cookie jar.
pub fn frame(app: &App) {
    store::frame(&app.dir);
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
        if e.kind == "fetch" {
            worker::fetch_done(p, e.id, &e.data);
        } else {
            to_owner(p, e.id, e.kind, &e.data);
        }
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

/// App::sleep, before hibernating: finish canvas rasters, close sockets with 1001 (close
/// events fire now), stop EventSource threads (restarted on revive).
pub fn on_freeze(p: *mut Root) {
    crate::gpu::on_freeze(p); // gpu-apis: read GPU contents back, drop GPU objects
    let Some(_) = peek(p) else { return };
    canvas::raster_dirty(p);
    socket::freeze(p);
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
        300..=309 => store::native(p, op_, a),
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
        _ => Ret::Throw(format!("unknown web op {op_}")),
    }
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
