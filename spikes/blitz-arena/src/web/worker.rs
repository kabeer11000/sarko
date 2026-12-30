//! Web Workers as separate JS contexts (SpiderMonkey globals on the tab's runtime) in the
//! same tab arena, run cooperatively on the main thread by `tick` (correctness over
//! parallelism); messages travel in the tab's queue (messaging.rs). A worker context's host
//! pointer is the document that created the worker (a frame's, not the tab's): its native calls
//! get that document's origin for storage, sockets and fetches, never the top page's. The worker
//! ends with that document (web::realm_gone), or with the worker that made it.
//!
//! A shared worker is one per storage key, URL and name in the tab, used by any of the tab's
//! documents with that key, and ends with the last of them; when its host goes first, another
//! user becomes the host. ponytail: other tabs get their own (each tab is one arena); a site
//! that coordinates its tabs through a SharedWorker sees each tab alone.
//!
//! fetch()/XHR in a worker are the page's (webstd/fetch.js over jsdom::queue_fetch): the
//! engine delivers responses into the worker's context.
//!
//! Hibernation: contexts, queues and timers are arena data. Worker script loads run on threads
//! outside; they are re-issued after revive.

use super::messaging::{self, Realm};
use super::{post, state, Data, Key};
use crate::arena;
use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use crate::modules::{self, Graph};
use std::ffi::c_void;
use std::time::{Duration, Instant};

pub struct Worker {
    id: u32,
    ctx: usize,
    /// The creating document (`*mut Root`): the context's host.
    host: usize,
    url: String,
    /// (timer id, due ms, interval)
    timers: Vec<(u32, f64, Option<f64>)>,
    /// It called close(): its current task finishes (and may still post), nothing else runs.
    closing: bool,
    ended: bool,
    /// Script to boot on the next tick (blob: workers), never inside the creating call.
    code: Option<String>,
    /// WorkerOptions.name (DedicatedWorkerGlobalScope.name).
    name: String,
    /// The creating document is a secure context (HTML: a worker's owners decide it).
    secure: bool,
    /// WorkerOptions (messaging.js workerArgs): bit 0 type "module", bits 1-2 credentials, bit 3
    /// extendedLifetime. A SharedWorker asked for with others than the running one's is an error.
    options: i32,
    /// Its script was evaluated: messages may run, and an error is no longer "cannot run".
    started: bool,
    /// Its origin is opaque: a data: worker's, and that of any worker such a one makes (HTML "set
    /// up a worker environment settings object"). Nothing of its document's origin is its own.
    opaque: bool,
    own: Own,
    shared: Option<Shared>,
    /// A service worker in its hidden host (src/sw).
    service: bool,
    /// Fetches lost with its old host (`document_gone`); the worker hears of it in `tick`.
    lost: Vec<u32>,
}

/// What a document keeps in its JsState and a worker has for itself: ids in it are the realm's
/// own, whichever document hosts it, and it is freed with the worker.
#[derive(Default)]
pub(crate) struct Own {
    /// A module worker's script and imports, and import() calls.
    pub modules: Graph,
    pub text: crate::webstd::encoding::State,
    pub compress: crate::webstd::compress::State,
}

/// What makes a worker a shared one.
struct Shared {
    /// Storage key, URL and name.
    key: String,
    /// Its SharedWorker objects: (id, document). Never empty while the worker lives.
    users: Vec<(u32, usize)>,
}

impl Worker {
    /// The highest process-unique id it holds (web::on_revive).
    pub(super) fn last_id(&self) -> u32 {
        self.shared.iter().flat_map(|s| s.users.iter().map(|u| u.0)).fold(self.id, u32::max)
    }
}

/// A worker's own script being loaded, or a module it imports.
pub struct Fetch {
    id: u32,
    worker: u32,
    url: String,
    import: bool,
    /// The request's headers (net::cors: whose it is, what it may read).
    headers: Vec<(String, String)>,
}

impl Fetch {
    pub(super) fn id(&self) -> u32 {
        self.id
    }
}

fn start(key: Key, f: &Fetch) {
    let id = f.id;
    arena::outside(|| {
        let (url, headers) = (f.url.as_str().to_owned(), f.headers.clone());
        std::thread::spawn(move || {
            let msg = match crate::net::fetch_kind(&url, "GET", None, &headers, "script") {
                Ok(r) => format!("{}\n{}\n{}\n{}", r.status, r.url, r.content_type.replace('\n', " "), String::from_utf8_lossy(&r.body)),
                Err(e) => format!("0\n\n\n{e}"),
            };
            post(key, id, "fetch", Data::Text(msg));
        });
    });
}

/// The headers a worker's script (`import`: a module it imports, which may be another origin's
/// if that says so) is fetched with; `options`: WorkerOptions as in `Worker`.
fn script_headers(host: *mut Root, opaque: bool, options: i32, import: bool) -> Vec<(String, String)> {
    // Classic worker scripts are same-origin whatever the credentials option says.
    let credentials = ["same-origin", "omit", "include"][if options & 1 != 0 { (options >> 1 & 3).min(2) as usize } else { 0 }];
    let c = client(host, opaque).asking(&format!("{} {credentials}", if import { "cors" } else { "same-origin" }));
    crate::net::cors::request_headers(&c, &super::page_url(host), Vec::new())
}

/// The network client of a realm of document `p`; `opaque`: a worker with an opaque origin.
fn client(p: *mut Root, opaque: bool) -> crate::net::cors::Client {
    let mut c = crate::frames::client(p);
    if opaque {
        c.origin = "null".into();
    }
    c
}

/// The calling realm's.
pub(crate) fn calling_client(p: *mut Root) -> crate::net::cors::Client {
    client(p, opaque(p))
}

fn boot(p: *mut Root, w: usize, code: &str, mime: &str) {
    let s = state(p);
    let slot = arena::slot_of(p as usize).expect("roots live in arenas");
    let ctx = js::new_context(slot, s.workers[w].host as *mut c_void);
    if ctx.is_null() {
        return;
    }
    let opaque = s.workers[w].opaque;
    let (id, url, name, secure, shared) = (s.workers[w].id, s.workers[w].url.clone(), s.workers[w].name.clone(), s.workers[w].secure, s.workers[w].shared.is_some());
    s.workers[w].ctx = ctx as usize;
    let ops: Vec<String> = super::OPS.iter().map(|(n, v)| format!("{n}:{v}")).collect();
    let src = format!(
        "(function (N, OP, C, WID, HREF, UA, NAME, SECURE, SHARED, OPAQUE, NET, MSG) {{\n{}\n}})(globalThis.__n, {{{}}}, (function () {{ {} }})(), {id}, {}, {}, {}, {secure}, {shared}, {opaque}, function (N, OP, C, ENV) {{ {} }}, function (N, OP, C, ENV) {{ {} }});\ndelete globalThis.__n;",
        boot_js!("web/worker.js"),
        ops.join(","),
        boot_js!("web/clone.js"),
        js_string(&url),
        js_string(&crate::net::user_agent()),
        js_string(&name),
        boot_js!("web/net.js"),
        boot_js!("webstd/messaging.js")
    );
    // The page's fetch.js and perf.js take their native handles at boot: fetch() (op 40)
    // becomes this worker's op workerFetch. Each script deletes the handle it took.
    let handles = format!(
        "(function (n) {{ const hooks = {{}}; globalThis.__sarko_native = (op, ...a) => (op === 40 ? n({}, {id}, ...a) : n(op, ...a)); globalThis.__sarko_dom = {{ hooks }}; globalThis.__sarko_perf = {{ N: n, hooks }}; globalThis.__sarko_device_n = n; }})(globalThis.__n);",
        super::OPS.iter().find(|o| o.0 == "workerFetch").map_or(-1, |o| o.1)
    );
    if shared {
        js::eval(ctx, "globalThis.__sarko_shared = true;", "sarko:worker-kind");
    }
    // EventTarget, Event classes, AbortController, the global's prototype chain.
    js::eval(ctx, boot_js!("web/worker_events.js"), "sarko:worker-events");
    js::eval(ctx, boot_js!("webstd/rejections.js"), "sarko:rejections"); // unhandledrejection
    js::eval(ctx, boot_js!("webstd/encoding.js"), "sarko:encoding"); // TextEncoder/Decoder
    js::eval(ctx, boot_js!("webstd/crypto.js"), "sarko:crypto"); // crypto, as the window's
    js::eval(ctx, boot_js!("webstd/url.js"), "sarko:url"); // URL, URLSearchParams
    // WHATWG Streams (tasks/streams.md); worker.js deletes their internals handle.
    js::eval(ctx, boot_js!("webstd/streams.js"), "sarko:streams");
    js::eval(ctx, boot_js!("webstd/streams-bytes.js"), "sarko:streams-bytes");
    js::eval(ctx, boot_js!("webstd/streams-writable.js"), "sarko:streams-writable");
    js::eval(ctx, boot_js!("webstd/streams-transform.js"), "sarko:streams-transform");
    js::eval(ctx, boot_js!("webstd/blob.js"), "sarko:blob"); // Blob, File, FileReader, FormData
    js::eval(ctx, &handles, "sarko:worker-handles");
    js::eval(ctx, boot_js!("webstd/compression.js"), "sarko:compression"); // CompressionStream, DecompressionStream
    js::eval(ctx, boot_js!("webstd/headers.js"), "sarko:headers");
    js::eval(ctx, boot_js!("webstd/fetch.js"), "sarko:fetch"); // fetch, Request, Response
    js::eval(ctx, boot_js!("webstd/xhr.js"), "sarko:xhr"); // XMLHttpRequest
    js::eval(ctx, boot_js!("webstd/perf.js"), "sarko:perf"); // Performance, User/Resource Timing
    js::eval(ctx, &crate::jsdom::navigator_globals(), "sarko:ua"); // WorkerNavigator = the window's values
    js::eval(ctx, boot_js!("webstd/uadata.js"), "sarko:uadata"); // UA Client Hints
    js::eval(ctx, &format!("(function () {{ {}\nObject.defineProperty(globalThis, 'ImageData', {{ value: ImageData, writable: true, configurable: true }}); }})();", boot_js!("web/image_data.js")), "sarko:image-data");
    let service = s.workers[w].service;
    if service {
        js::eval(ctx, "globalThis.__sarko_service = true;", "sarko:worker-kind");
    }
    js::eval(ctx, &src, "sarko:worker");
    if service {
        js::eval(ctx, super::concat_sw!("web/sw_global.js"), "sarko:sw-global");
    }
    js::eval(ctx, boot_js!("webstd/permissions.js"), "sarko:permissions"); // navigator.permissions, .storage
    js::eval(ctx, "delete globalThis.__sarko_device_n;", "sarko:worker-handles");
    // An exception reaches the global's and the Worker's `error` (worker.js).
    if s.workers[w].options & 1 != 0 {
        s.workers[w].own.modules.arrived(&url, Some(code.to_string()), mime, |d| modules::resolve_url(&url, d));
        advance(p, id);
    } else {
        js::eval(ctx, code, &url);
        if let Some(w) = worker(p, id) {
            w.started = true;
        }
    }
}

/// Fetch what worker `id`'s modules want, start its script once its graph is here, settle its
/// import() calls. No code of it is on the stack. Calls made meanwhile wait for the next tick:
/// a script that imports in a loop must not hold the tab.
fn advance(p: *mut Root, id: u32) {
    let Some(last) = worker(p, id).map(|w| w.own.modules.last_import()) else { return };
    loop {
        let Some(w) = worker(p, id) else { return };
        let (ctx, url) = (w.ctx as *mut js::Context, w.url.clone());
        let wanted = w.own.modules.take_wanted();
        for dep in &wanted {
            load(p, id, &url, dep);
        }
        let Some(w) = worker(p, id) else { return };
        if !w.started && w.own.modules.ready(&url) {
            js::load_module(ctx, "", &url);
            if let Some(w) = worker(p, id) {
                w.started = true;
            }
        } else if !(w.started && Graph::settle(&mut w.own.modules, ctx, last)) && wanted.is_empty() {
            return;
        }
        settle(p, id);
    }
}

/// Load module `url` for worker `id` (its script: `base`).
fn load(p: *mut Root, id: u32, base: &str, url: &str) {
    let blob = super::blob(p, url);
    let Some(w) = worker(p, id) else { return };
    let scheme = url.split(':').next().unwrap_or("");
    if blob.is_some() || !(matches!(scheme, "http" | "https" | "data") || (scheme == "file" && base.starts_with("file:"))) {
        let code = blob.as_ref().map(|(_, b)| String::from_utf8_lossy(b).into_owned());
        w.own.modules.arrived(url, code, blob.as_ref().map_or("", |b| &b.0), |d| modules::resolve_url(url, d));
        arena::outside(|| drop(blob)); // made on the system heap
        return;
    }
    let headers = script_headers(w.host as *mut Root, w.opaque, w.options, true);
    let f = Fetch { id: super::next_id(), worker: id, url: url.to_string(), headers, import: true };
    let s = state(p);
    start(s.key(), &f);
    s.fetches.push(f);
}

/// The running worker's own state; None: a document's code runs.
pub(crate) fn own<'a>(p: *mut Root) -> Option<&'a mut Own> {
    let id = calling(p);
    if id == 0 { None } else { state(p).workers.iter_mut().find(|w| w.id == id).map(|w| &mut w.own) }
}

pub(crate) fn js_string(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn worker<'a>(p: *mut Root, id: u32) -> Option<&'a mut Worker> {
    state(p).workers.iter_mut().find(|w| w.id == id && !w.ended)
}

pub(super) fn fetch_done(p: *mut Root, id: u32, data: &str) {
    let s = state(p);
    let Some(i) = s.fetches.iter().position(|f| f.id == id) else { return };
    let f = s.fetches.remove(i);
    let Some(wi) = s.workers.iter().position(|w| w.id == f.worker && !w.ended) else { return };
    let mut parts = data.splitn(4, '\n');
    let status: u16 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut part = || parts.next().unwrap_or("");
    let (url, mime, body) = (part(), part(), part());
    if f.import {
        // ponytail: named by the URL asked for, as the page's modules are; a redirect's target
        // should be the base of its imports.
        let code = (200..300).contains(&status).then(|| body.to_string());
        if code.is_none() {
            let line = format!("module {} of a worker not loaded (status {status})", f.url);
            arena::outside(|| log::warn!(target: "net", "{line}"));
        }
        s.workers[wi].own.modules.arrived(&f.url, code, mime, |d| modules::resolve_url(&f.url, d));
        return advance(p, f.worker);
    }
    // Neither the URL nor a redirect may bring another origin's script into the creator's
    // origin (the URL again: a load refused before hibernation is issued again after it).
    let (host, opaque) = (s.workers[wi].host as *mut Root, s.workers[wi].opaque);
    // HTML "fetch a classic worker script": over HTTP only a JavaScript MIME type runs.
    let runs = !url.starts_with("http") || modules::is_js(mime);
    if (200..300).contains(&status) && runs && may_run(host, &f.url, opaque) && (url.is_empty() || may_run(host, url, opaque)) {
        if !url.is_empty() {
            s.workers[wi].url = url.to_string(); // the final URL (WorkerLocation)
        }
        boot(p, wi, body, mime);
    } else {
        let url = arena::outside(|| f.url.as_str().to_owned());
        arena::outside(|| log::warn!(target: "net", "worker script {url} not loaded (status {status}, type {mime:?})"));
        fail(p, wi);
        arena::outside(|| drop(url));
    }
}

/// Worker `wi`'s script cannot run: `error` at its Worker or SharedWorker objects, then its end.
fn fail(p: *mut Root, wi: usize) {
    let s = state(p);
    let w = &s.workers[wi];
    let id = w.id;
    match &w.shared {
        Some(sh) => sh.users.iter().for_each(|&(user, doc)| messaging::notify(p, Realm::Doc(doc), "workerfail", user)),
        None => {
            if let Some(o) = s.owners.iter().find(|o| o.id == id) {
                messaging::notify(p, o.realm, "workerfail", id);
            }
        }
    }
    end(p, id);
}

/// A live worker's context (jsdom routes its fetch responses there).
pub(crate) fn ctx_of(p: *mut Root, id: u32) -> Option<*mut js::Context> {
    state(p).workers.iter().find(|w| w.id == id && !w.ended && w.ctx != 0).map(|w| w.ctx as *mut js::Context)
}

/// The context and host of worker `id` for a message to it: null while its script loads; None:
/// it ended.
pub(super) fn at(p: *mut Root, id: u32) -> Option<(*mut js::Context, *mut Root)> {
    state(p).workers.iter().find(|w| w.id == id && !w.ended && !w.closing).map(|w| (if w.started { w.ctx as *mut js::Context } else { std::ptr::null_mut() }, w.host as *mut Root))
}

/// Whether a realm of document `p` (`opaque`: a worker with an opaque origin) may run `url` as a
/// worker script: it must be same-origin (HTML "fetch a classic worker script", mode
/// "same-origin"; a blob: URL has the origin that made it), a local file only for a local page.
fn may_run(p: *mut Root, url: &str, opaque: bool) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    match u.scheme() {
        "data" => true,
        _ if opaque => u.scheme() == "blob" && u.origin().ascii_serialization() == "null",
        "file" => super::page_url(p).starts_with("file:"),
        _ => u.origin().ascii_serialization() == crate::frames::origin_str(p),
    }
}

/// Whether `client` may read object URL `url`: only its own origin's (it is in the URL).
pub(crate) fn same_blob(client: &crate::net::cors::Client, url: &str) -> bool {
    let own = if client.origin == "file://" { "null" } else { &client.origin };
    url::Url::parse(url).is_ok_and(|u| u.origin().ascii_serialization() == own)
}

/// The id of the worker whose code is running, 0 for a document's own code.
pub(crate) fn calling(p: *mut Root) -> u32 {
    let ctx = js::caller() as usize;
    super::peek(p).and_then(|s| s.workers.iter().find(|w| w.ctx != 0 && w.ctx == ctx)).map_or(0, |w| w.id)
}

/// Whether the running code is a worker's with an opaque origin.
pub(super) fn opaque(p: *mut Root) -> bool {
    let id = calling(p);
    id != 0 && state(p).workers.iter().any(|w| w.id == id && w.opaque)
}

/// The calling realm's origin: a worker's is its document's, except an opaque worker's.
pub(super) fn origin(p: *mut Root) -> String {
    if opaque(p) { "null".into() } else { crate::frames::origin_str(p) }
}

/// Document `p` is about to be freed: its shared workers, and the workers those made, go on for
/// the documents that still use them, with one of those as their host, or end.
pub(super) fn document_gone(p: *mut Root) {
    // One pass: a worker is listed after the one that made it, which has its new host by then.
    for i in 0..state(p).workers.len() {
        let s = state(p);
        let w = &mut s.workers[i];
        if w.ended {
            continue;
        }
        let id = w.id;
        let host = if let Some(sh) = &mut w.shared {
            sh.users.retain(|u| u.1 != p as usize);
            let Some(user) = sh.users.first() else {
                end(p, id);
                continue;
            };
            user.1
        } else {
            // A worker's own worker goes where its maker went; a document's ends with it (web::realm_gone).
            let maker = s.owners.iter().find(|o| o.id == id).map(|o| o.realm);
            let Some(m) = s.workers.iter().find(|m| maker == Some(Realm::Worker(m.id))) else { continue };
            m.host
        };
        let w = &mut s.workers[i];
        if w.host != p as usize || host == p as usize {
            continue;
        }
        w.host = host;
        if w.ctx != 0 {
            js::rehost(w.ctx as *mut js::Context, host as *mut c_void);
        }
        // SAFETY: `p` is the Root being released, still whole (frames `Grave`); `host` is another
        // live document of the tab.
        let (old, new) = unsafe { (&(*p).js, &mut (*(host as *mut Root)).js) };
        w.lost.extend(old.fetches.iter().filter(|f| f.worker == id).map(|f| f.id));
        new.next_fetch = new.next_fetch.max(old.next_fetch); // its next requests get none of the lost ids
        super::store::rehost(p, id, host);
    }
}

/// End worker `id` (terminate(), its document is gone) and what it opened. Its realm is freed
/// by the next `tick`: this may be called while its code is on the stack.
pub(super) fn end(p: *mut Root, id: u32) {
    let s = state(p);
    let Some(w) = s.workers.iter_mut().find(|w| w.id == id && !w.ended) else { return };
    w.ended = true;
    w.timers.clear();
    let ids: Vec<u32> = s.owners.iter().filter(|o| o.realm == Realm::Worker(id)).map(|o| o.id).collect();
    super::end_all(p, &ids);
    messaging::realm_gone(p, Realm::Worker(id));
    super::store::release(p, |l| l.worker == id);
    s.blobs.retain(|_, b| b.worker != id);
}

/// After a task of worker `id`: one that called close() ends now, and its Worker object hears
/// nothing after the messages sent before.
pub(super) fn settle(p: *mut Root, id: u32) {
    let s = state(p);
    if s.workers.iter().any(|w| w.id == id && w.closing && !w.ended) {
        if let Some(o) = s.owners.iter().find(|o| o.id == id) {
            messaging::notify(p, o.realm, "workerend", id);
        }
        end(p, id);
    }
}

/// Free the realms of ended workers. No worker code is on the stack (in `tick`, freezing).
pub(super) fn reap(p: *mut Root) {
    let s = state(p);
    let dead: Vec<*mut js::Context> = s.workers.iter().filter(|w| w.ended && w.ctx != 0).map(|w| w.ctx as *mut js::Context).collect();
    dead.iter().for_each(|&ctx| js::free_realm(ctx));
    s.owners.retain(|o| !s.workers.iter().any(|w| w.ended && w.id == o.id));
    s.workers.retain(|w| !w.ended);
    let t0 = Instant::now();
    js::collect_realms(&dead);
    if !dead.is_empty() {
        log::debug!(target: "js", "{} ended workers collected in {:.1} ms", dead.len(), t0.elapsed().as_secs_f64() * 1000.0);
    }
}

/// When a worker next has something to do besides messages: its script to start, a timer.
pub(super) fn next_due(p: *mut Root, now: f64) -> Option<f64> {
    state(p)
        .workers
        .iter()
        .filter_map(|w| {
            let ready = w.ended || w.closing || w.code.is_some() || !w.lost.is_empty() || w.own.modules.due();
            if ready { Some(now) } else { w.timers.iter().map(|t| t.1).reduce(f64::min) }
        })
        .reduce(f64::min)
}

/// How long one tick may keep passing messages between a page and its workers: a round trip
/// then costs no trip through the event loop, and a chatty pair cannot hold up a frame.
const TURN: Duration = Duration::from_millis(4);

pub(super) fn tick(p: *mut Root) {
    if state(p).workers.is_empty() && state(p).mail.is_empty() {
        return;
    }
    let t0 = Instant::now();
    loop {
        reap(p);
        start_new(p);
        messaging::deliver(p);
        run_timers(p);
        let now = crate::jsdom::now_ms();
        if t0.elapsed() >= TURN || !(messaging::due(p) || next_due(p, now).is_some_and(|at| at <= now)) {
            return;
        }
    }
}

/// Boot the workers whose script is here; end those that closed outside a task of ours (at the
/// top level of the script, in a fetch callback).
fn start_new(p: *mut Root) {
    for i in 0..state(p).workers.len() {
        let w = &mut state(p).workers[i];
        for fid in std::mem::take(&mut w.lost) {
            let w = &state(p).workers[i];
            if !w.ended {
                js::call(w.ctx as *mut js::Context, "__sarko_fetch_end", fid as f64, Some("network error"));
            }
        }
        let w = &mut state(p).workers[i];
        if let Some(code) = w.code.take().filter(|_| !w.ended && !w.closing) {
            boot(p, i, &code, "");
        }
        let id = state(p).workers[i].id;
        if state(p).workers[i].own.modules.due() {
            advance(p, id);
        }
        settle(p, id);
    }
}

/// Due timers of every worker, one task each.
fn run_timers(p: *mut Root) {
    let now = crate::jsdom::now_ms();
    for i in 0..state(p).workers.len() {
        let mut due: Vec<(f64, u32)> = state(p).workers[i].timers.iter().filter(|t| t.1 <= now).map(|t| (t.1, t.0)).collect();
        due.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        for (_, tid) in due {
            let w = &mut state(p).workers[i];
            if w.ended || w.ctx == 0 {
                break;
            }
            let Some(k) = w.timers.iter().position(|t| t.0 == tid) else { continue };
            match w.timers[k].2 {
                Some(iv) => w.timers[k].1 = now + iv,
                None => {
                    w.timers.remove(k);
                }
            }
            let id = w.id;
            js::call(w.ctx as *mut js::Context, "__sarko_wtimer", tid as f64, None);
            settle(p, id);
        }
    }
}

pub(super) fn revive(p: *mut Root) {
    let s = state(p);
    for w in s.workers.iter().filter(|w| w.ctx != 0) {
        js::revived(w.ctx as *mut js::Context);
    }
    let key = s.key();
    for f in &s.fetches {
        start(key, f);
    }
}

/// The service worker of a host's document `p`: `code` stored from `url`; it starts on the
/// next tick.
pub(crate) fn spawn_service(p: *mut Root, url: &str, code: &str) -> u32 {
    let id = super::next_id();
    state(p).workers.push(Worker { id, ctx: 0, host: p as usize, url: url.into(), timers: Vec::new(), closing: false, ended: false, code: Some(code.into()), name: String::new(), secure: true, options: 0, started: false, opaque: false, own: Own::default(), shared: None, lost: Vec::new(), service: true });
    id
}

/// The context of worker `id` once its script ran.
pub(crate) fn started(p: *mut Root, id: u32) -> Option<*mut js::Context> {
    state(p).workers.iter().find(|w| w.id == id && !w.ended && w.started && w.ctx != 0).map(|w| w.ctx as *mut js::Context)
}

/// A new worker of the calling realm; `a`: op 340's arguments after the (resolved) URL.
fn spawn(p: *mut Root, url: String, a: &[Arg], shared: Option<Shared>) -> u32 {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let maker = opaque(p);
    let allowed = may_run(p, &url, maker);
    let id = super::next_id();
    let code = if !allowed { None } else if arg(1).is_none() { super::blob(p, &url).map(|(_, b)| String::from_utf8_lossy(&b).into_owned()) } else { Some(arg(1).string()) };
    let s = state(p);
    if code.is_none() {
        let f = Fetch { id: super::next_id(), worker: id, url: url.clone(), headers: script_headers(p, maker, arg(4).int() as i32, false), import: false };
        if allowed {
            start(s.key(), &f);
        } else {
            // HTML "run a worker": a script that may not be fetched is an error event, fired
            // later, not an exception.
            post(s.key(), f.id, "fetch", arena::outside(|| Data::Text("0\n\n\ncross-origin script".into())));
        }
        s.fetches.push(f);
    }
    let opaque = maker || url.starts_with("data:");
    s.workers.push(Worker { id, ctx: 0, host: p as usize, url, timers: Vec::new(), closing: false, ended: false, code, name: arg(2).string(), secure: arg(3).int() != 0, options: arg(4).int() as i32, started: false, opaque, own: Own::default(), shared, lost: Vec::new(), service: false });
    id
}

pub(super) fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    // A worker's own ops: only for the worker that is running.
    if (343..=346).contains(&op) && arg(0).num() as u32 != calling(p) {
        return Ret::Throw("not this worker's".into());
    }
    match op {
        340 => {
            // new Worker(url, inline code of a data: URL, name, the creator is a secure context, module)
            let id = spawn(p, super::resolve(p, arg(0).str()), a, None);
            super::own(p, id); // its messages go to this realm
            Ret::Num(id as f64)
        }
        347 => {
            // new SharedWorker(the same) -> [id, port]
            if calling(p) != 0 {
                return Ret::Throw("SharedWorker is not defined in workers".into());
            }
            let url = super::resolve(p, arg(0).str());
            let key = format!("{}\n{url}\n{}", crate::frames::storage_key(p, None), arg(2).str());
            let (user, me) = (super::next_id(), Realm::Doc(p as usize));
            super::own(p, user);
            let running = state(p).workers.iter_mut().find(|w| !w.ended && !w.closing && w.shared.as_ref().is_some_and(|s| s.key == key));
            let id = match running {
                // HTML 10.2.6.4: the same worker asked for as another type is an error.
                Some(w) if w.options != arg(4).int() as i32 || w.secure != (arg(3).int() != 0) => 0,
                Some(w) => {
                    if let Some(s) = &mut w.shared {
                        s.users.push((user, p as usize));
                    }
                    w.id
                }
                None => spawn(p, url, a, Some(Shared { key, users: vec![(user, p as usize)] })),
            };
            let port = if id == 0 {
                messaging::notify(p, me, "workerfail", user);
                messaging::channel(p, me, me).0
            } else {
                messaging::connect(p, me, id)
            };
            Ret::List(vec![user as f64, port as f64])
        }
        341 => {
            // (worker, data, ports, bytes)
            let id = arg(0).num() as u32;
            let to = (super::owns(p, id) && worker(p, id).is_some()).then_some(Realm::Worker(id));
            messaging::send(p, to, "message", 0, String::new(), arg(1), arg(2), arg(3))
        }
        342 => {
            // terminate() from its owner, or close() by the worker itself.
            let id = arg(0).num() as u32;
            if id != 0 && calling(p) == id {
                if let Some(w) = worker(p, id) {
                    w.closing = true;
                }
            } else if super::owns(p, id) {
                end(p, id);
                super::disown(p, id);
            }
            Ret::Undef
        }
        343 => {
            // From a dedicated worker to its Worker object: (worker, data, ports, bytes, 1 = an
            // uncaught error, 2 = one before the script ran: true if that ends it).
            let id = arg(0).num() as u32;
            if arg(4).int() == 2 {
                let at = state(p).workers.iter().position(|w| w.id == id && !w.started && !w.ended);
                at.into_iter().for_each(|i| fail(p, i));
                return Ret::Bool(at.is_some());
            }
            let to = state(p).owners.iter().find(|o| o.id == id).map(|o| o.realm).filter(|_| worker(p, id).is_some());
            messaging::send(p, to, if arg(4).int() == 1 { "workererror" } else { "worker" }, id, String::new(), arg(1), arg(2), arg(3))
        }
        344 => {
            // importScripts: synchronous fetch, as in browsers (blocks this tab's tick).
            // (worker, absolute URL) -> what went wrong; null in a module worker, "" loads nothing.
            let Some((base, module)) = worker(p, arg(0).num() as u32).map(|w| (w.url.clone(), w.options & 1 != 0)) else { return Ret::Throw("worker ended".into()) };
            let url = arg(1).string();
            if module || url.is_empty() {
                return if module { Ret::Null } else { Ret::Undef };
            }
            // A site's worker reads no local files (its creator could not either).
            if url.starts_with("file:") && !base.starts_with("file:") {
                return Ret::Str(format!("The script at '{url}' failed to load."));
            }
            // Any origin's script may run (mode "no-cors"), but it says nothing of itself: what it
            // throws is another origin's data ("muted errors").
            let headers = crate::net::cors::request_headers(&calling_client(p).asking("no-cors same-origin"), &base, Vec::new());
            let service = crate::sw::import(p, &url);
            match &service {
                Some(Some(Ok(code))) => return Ret::Script(code.clone(), url, false),
                Some(Some(Err(()))) => return Ret::Str(format!("The script at '{url}' was not imported during install.")),
                _ => {}
            }
            let res = match super::blob(p, &url) {
                Some((_, b)) => Ok((200, String::new(), arena::outside(|| String::from_utf8_lossy(&b).into_owned()), false)),
                None => arena::outside(|| crate::net::fetch_kind(&url, "GET", None, &headers.clone(), "script").map(|r| (r.status, r.content_type, String::from_utf8_lossy(&r.body).into_owned(), crate::net::cors::is_opaque(&r.headers)))),
            };
            match res {
                Ok((s, ct, code, muted)) if s < 400 && (!url.starts_with("http") || modules::is_js(&ct)) => {
                    if service.is_some() {
                        crate::sw::imported(p, &url, &code);
                    }
                    Ret::Script(code.as_str().to_owned(), url, muted)
                }
                // Nor why it did not load: only the log says that.
                r => {
                    arena::outside(|| match &r {
                        Ok((s, ct, ..)) => log::warn!(target: "net", "importScripts: HTTP {s}, type {ct:?}"),
                        Err(e) => log::warn!(target: "net", "importScripts: {}", e.replace(url.as_str(), "(url)")),
                    });
                    Ret::Str(format!("The script at '{url}' failed to load."))
                }
            }
        }
        345 => {
            // (worker, timer id, ms, repeat), ms < 0 to clear; repeat 2: an interval's new minimum.
            if let Some(w) = worker(p, arg(0).num() as u32) {
                let tid = arg(1).num() as u32;
                if arg(3).int() == 2 {
                    for iv in w.timers.iter_mut().filter(|t| t.0 == tid).filter_map(|t| t.2.as_mut()) {
                        *iv = iv.max(arg(2).num());
                    }
                    return Ret::Undef;
                }
                w.timers.retain(|t| t.0 != tid);
                let ms = arg(2).num();
                if ms >= 0.0 {
                    let iv = (arg(3).int() == 1).then_some(ms.max(1.0)); // the first run is due as a timeout's is
                    w.timers.push((tid, crate::jsdom::now_ms() + ms, iv));
                }
            }
            Ret::Undef
        }
        346 => {
            // fetch()/XHR from worker arg0: op 40's arguments after it, resolved against the
            // worker's URL.
            let wid = arg(0).num() as u32;
            let Some(base) = worker(p, wid).map(|w| w.url.clone()) else { return Ret::Throw("worker ended".into()) };
            let url = url::Url::parse(&base).and_then(|b| b.join(arg(1).str())).map(|u| u.to_string()).unwrap_or_else(|_| arg(1).string());
            Ret::Num(crate::jsdom::queue_fetch(p, url, a.get(1..).unwrap_or(&[]), wid) as f64)
        }
        348 => {
            // A synchronous XMLHttpRequest of any realm (it blocks this tab's tick, as in browsers):
            // op 40's arguments, the URL absolute -> head lines (jsdom::fetch_head), NUL, body;
            // null: network error.
            // ponytail: the embedder's request hooks do not see it, as with importScripts.
            let url = arg(0).string();
            let client = calling_client(p);
            if let Some((ct, body)) = super::blob(p, &url).filter(|_| same_blob(&client, &url)) {
                return Ret::Bytes([format!("200\n{ct}\n{url}\ncontent-type: {ct}\0").as_bytes(), &body].concat());
            }
            let method = arg(1).string();
            let headers = crate::net::cors::request_headers(&client.asking(arg(5).str()), &super::page_url(p), crate::jsdom::header_lines(arg(3).str()));
            let body = crate::jsdom::body_bytes(arg(2), arg(4));
            let r = arena::outside(|| {
                // Copies on the system heap: the request may outlive this call in the client.
                let headers = headers.clone();
                let body = (method != "GET" && method != "HEAD").then(|| body.as_slice().to_vec());
                crate::net::fetch_kind(&url, &method, body, &headers, "xhr")
            });
            let out = match &r {
                Ok(r) => Ret::Bytes([format!("{}\n{}\n{}\n{}\0", r.status, r.content_type, r.url, crate::net::headers_to_lines(&r.headers)).as_bytes(), &r.body].concat()),
                Err(_) => Ret::Null,
            };
            arena::outside(|| drop(r));
            out
        }
        _ => Ret::Throw(format!("unknown worker op {op}")),
    }
}
