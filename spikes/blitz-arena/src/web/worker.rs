//! Web Workers as separate JS contexts (SpiderMonkey globals on the tab's runtime) in the
//! same tab arena, run cooperatively on the main thread: messages are queued in the arena and delivered by `tick` (correctness over
//! parallelism). A worker context's host pointer is the document that created the worker (a
//! frame's, not the tab's): its native calls get that document's origin for storage, sockets
//! and fetches, never the top page's. The worker ends with that document (web::realm_gone).
//!
//! fetch()/XHR in a worker are the page's (webstd/fetch.js over jsdom::queue_fetch): the
//! engine delivers responses into the worker's context.
//!
//! Hibernation: contexts, queues and timers are arena data. Worker script loads run on threads
//! outside; they are re-issued after revive.

use super::{post, state, to_owner, Data, Key};
use crate::arena;
use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use std::ffi::c_void;
use std::time::{Duration, Instant};

pub struct Worker {
    id: u32,
    ctx: usize,
    /// The creating document (`*mut Root`): the context's host.
    host: usize,
    url: String,
    inbox: Vec<String>,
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
}

/// A worker's own script being loaded.
pub struct Fetch {
    id: u32,
    worker: u32,
    url: String,
}

fn start(key: Key, f: &Fetch) {
    let (id, url) = (f.id, f.url.clone());
    arena::outside(move || {
        let url = url.as_str().to_owned();
        std::thread::spawn(move || {
            let msg = match crate::net::fetch_kind(&url, "GET", None, &[], "script") {
                Ok(r) => format!("{}\n{}\n{}", r.status, r.url, String::from_utf8_lossy(&r.body)),
                Err(e) => format!("0\n\n{e}"),
            };
            post(key, id, "fetch", Data::Text(msg));
        });
    });
}

fn boot(p: *mut Root, w: usize, code: &str) {
    let s = state(p);
    let slot = arena::slot_of(p as usize).expect("roots live in arenas");
    let ctx = js::new_context(slot, s.workers[w].host as *mut c_void);
    if ctx.is_null() {
        return;
    }
    let (id, url, name, secure) = (s.workers[w].id, s.workers[w].url.clone(), s.workers[w].name.clone(), s.workers[w].secure);
    s.workers[w].ctx = ctx as usize;
    let ops: Vec<String> = super::OPS.iter().map(|(n, v)| format!("{n}:{v}")).collect();
    let src = format!(
        "(function (N, OP, C, WID, HREF, UA, NAME, SECURE, NET) {{\n{}\n}})(globalThis.__n, {{{}}}, (function () {{ {} }})(), {id}, {}, {}, {}, {secure}, function (N, OP, C, ENV) {{ {} }});\ndelete globalThis.__n;",
        boot_js!("web/worker.js"),
        ops.join(","),
        boot_js!("web/clone.js"),
        js_string(&url),
        js_string(&crate::net::user_agent()),
        js_string(&name),
        boot_js!("web/net.js")
    );
    // The page's fetch.js and perf.js take their native handles at boot: fetch() (op 40)
    // becomes this worker's op workerFetch. Each script deletes the handle it took.
    let handles = format!(
        "(function (n) {{ const hooks = {{}}; globalThis.__sarko_native = (op, ...a) => (op === 40 ? n({}, {id}, ...a) : n(op, ...a)); globalThis.__sarko_dom = {{ hooks }}; globalThis.__sarko_perf = {{ N: n, hooks }}; }})(globalThis.__n);",
        super::OPS.iter().find(|o| o.0 == "workerFetch").map_or(-1, |o| o.1)
    );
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
    js::eval(ctx, boot_js!("webstd/headers.js"), "sarko:headers");
    js::eval(ctx, boot_js!("webstd/fetch.js"), "sarko:fetch"); // fetch, Request, Response
    js::eval(ctx, boot_js!("webstd/xhr.js"), "sarko:xhr"); // XMLHttpRequest
    js::eval(ctx, boot_js!("webstd/perf.js"), "sarko:perf"); // Performance, User/Resource Timing
    js::eval(ctx, &crate::jsdom::navigator_globals(), "sarko:ua"); // WorkerNavigator = the window's values
    js::eval(ctx, &src, "sarko:worker");
    if !js::eval(ctx, code, &url) {
        state(p).up.push((id, "\u{1}error".into()));
    }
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
    let mut parts = data.splitn(3, '\n');
    let status: u16 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let (url, body) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    // Neither the URL nor a redirect may bring another origin's script into the creator's
    // origin (the URL again: a load refused before hibernation is issued again after it).
    let host = s.workers[wi].host as *mut Root;
    if (200..300).contains(&status) && may_run(host, &f.url) && (url.is_empty() || may_run(host, url)) {
        if !url.is_empty() {
            s.workers[wi].url = url.to_string(); // the final URL (WorkerLocation)
        }
        boot(p, wi, body);
    } else {
        s.workers[wi].ended = true;
        let msg = format!("failed to load worker script {}", f.url);
        to_owner(p, f.worker, "worker:err", &msg);
    }
}

/// A live worker's context (jsdom routes its fetch responses there).
pub(crate) fn ctx_of(p: *mut Root, id: u32) -> Option<*mut js::Context> {
    state(p).workers.iter().find(|w| w.id == id && !w.ended && w.ctx != 0).map(|w| w.ctx as *mut js::Context)
}

/// Whether document `p` may run `url` as a worker script: it must be same-origin (HTML "fetch
/// a classic worker script", mode "same-origin"; a blob: URL has the origin that made it), a
/// local file only for a local page.
fn may_run(p: *mut Root, url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    match u.scheme() {
        "data" => true,
        "file" => super::page_url(p).starts_with("file:"),
        _ => u.origin().ascii_serialization() == crate::frames::origin_str(p),
    }
}

/// The id of the worker whose code is running, 0 for a document's own code.
pub(super) fn calling(p: *mut Root) -> u32 {
    let ctx = js::caller() as usize;
    super::peek(p).and_then(|s| s.workers.iter().find(|w| w.ctx != 0 && w.ctx == ctx)).map_or(0, |w| w.id)
}

/// Whether the running code is a data: worker's: its origin is opaque (HTML "set up a worker
/// environment settings object"), so nothing of its creator's origin is its own.
pub(super) fn opaque(p: *mut Root) -> bool {
    let id = calling(p);
    id != 0 && state(p).workers.iter().any(|w| w.id == id && w.url.starts_with("data:"))
}

/// End worker `id` (terminate(), its document is gone) and what it opened. Its realm is freed
/// by the next `tick`: this may be called while its code is on the stack.
pub(super) fn end(p: *mut Root, id: u32) {
    let s = state(p);
    let Some(w) = s.workers.iter_mut().find(|w| w.id == id && !w.ended) else { return };
    w.ended = true;
    w.inbox.clear();
    w.timers.clear();
    let ids: Vec<u32> = s.owners.iter().filter(|o| o.worker == id).map(|o| o.id).collect();
    super::end_all(p, &ids);
    super::store::release(p, |l| l.worker == id);
}

/// Free the realms of ended workers. No worker code is on the stack (in `tick`, freezing).
pub(super) fn reap(p: *mut Root) {
    let s = state(p);
    for w in s.workers.iter().filter(|w| w.ended && w.ctx != 0) {
        js::free_realm(w.ctx as *mut js::Context);
    }
    // Its last messages may still wait in `up`; they need the owner.
    s.owners.retain(|o| !s.workers.iter().any(|w| w.ended && w.id == o.id && !s.up.iter().any(|u| u.0 == w.id)));
    s.workers.retain(|w| !w.ended);
}

/// When a worker next has something to do: a message, its script to start, a timer.
pub(super) fn next_due(p: *mut Root, now: f64) -> Option<f64> {
    state(p)
        .workers
        .iter()
        .filter_map(|w| {
            let ready = w.ended || w.closing || w.code.is_some() || (w.ctx != 0 && !w.inbox.is_empty());
            if ready { Some(now) } else { w.timers.iter().map(|t| t.1).reduce(f64::min) }
        })
        .reduce(f64::min)
}

/// How long one tick may keep passing messages between a page and its workers: a round trip
/// then costs no trip through the event loop, and a chatty pair cannot hold up a frame.
const TURN: Duration = Duration::from_millis(4);

pub(super) fn tick(p: *mut Root) {
    // `up` can outlive its worker: messages posted right before close() or a hibernation.
    if state(p).workers.is_empty() && state(p).up.is_empty() {
        return;
    }
    let t0 = Instant::now();
    loop {
        reap(p);
        run_due(p);
        for (id, data) in std::mem::take(&mut state(p).up) {
            match data.strip_prefix('\u{1}') {
                Some(err) => to_owner(p, id, "worker:err", err),
                None => to_owner(p, id, "worker:msg", &data),
            }
        }
        let now = crate::jsdom::now_ms();
        if t0.elapsed() >= TURN || next_due(p, now).is_none_or(|at| at > now) {
            return;
        }
    }
}

/// Boot new workers, deliver queued messages and due timers, one task each.
fn run_due(p: *mut Root) {
    let now = crate::jsdom::now_ms();
    // One task of worker `i`; close() called in it ends the worker. False once it ended.
    let task = |i: usize, f: &mut dyn FnMut(*mut js::Context)| {
        let w = &state(p).workers[i];
        if w.ended || w.ctx == 0 {
            return false;
        }
        f(w.ctx as *mut js::Context);
        let w = &state(p).workers[i];
        if w.closing {
            end(p, w.id);
        }
        !state(p).workers[i].ended
    };
    for i in 0..state(p).workers.len() {
        let w = &mut state(p).workers[i];
        if w.ended {
            continue;
        }
        if w.closing {
            let id = w.id; // close() at the top level of a loaded script, or in a fetch callback
            end(p, id);
            continue;
        }
        if let Some(code) = w.code.take() {
            boot(p, i, &code);
            task(i, &mut |_| {});
        }
        if state(p).workers[i].ctx == 0 {
            continue; // its script is loading: messages wait
        }
        let inbox = std::mem::take(&mut state(p).workers[i].inbox);
        if !inbox.into_iter().all(|m| task(i, &mut |ctx| _ = js::call(ctx, "__sarko_wmsg", 0.0, Some(&m)))) {
            continue;
        }
        let mut due: Vec<(f64, u32)> = state(p).workers[i].timers.iter().filter(|t| t.1 <= now).map(|t| (t.1, t.0)).collect();
        due.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        for (_, tid) in due {
            let w = &mut state(p).workers[i];
            let Some(k) = w.timers.iter().position(|t| t.0 == tid) else { continue };
            match w.timers[k].2 {
                Some(iv) => w.timers[k].1 = now + iv,
                None => {
                    w.timers.remove(k);
                }
            }
            if !task(i, &mut |ctx| _ = js::call(ctx, "__sarko_wtimer", tid as f64, None)) {
                break;
            }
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

pub(super) fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    // A worker's own ops: only for the worker that is running.
    if (343..=346).contains(&op) && arg(0).num() as u32 != calling(p) {
        return Ret::Throw("not this worker's".into());
    }
    match op {
        340 => {
            // new Worker(url[, inline code of a data: URL[, name[, creator is a secure context]]])
            let url = super::resolve(p, arg(0).str());
            let allowed = may_run(p, &url);
            let s = state(p);
            let id = super::next_id();
            let code = if !allowed { None } else if arg(1).is_none() { super::blob(p, &url).map(|(_, b)| String::from_utf8_lossy(&b).into_owned()) } else { Some(arg(1).string()) };
            let inline = code.is_some();
            s.workers.push(Worker { id, ctx: 0, host: p as usize, url: url.clone(), inbox: Vec::new(), timers: Vec::new(), closing: false, ended: false, code, name: arg(2).string(), secure: arg(3).int() != 0 });
            super::own(p, id); // its messages go to this realm
            if !inline {
                let f = Fetch { id: super::next_id(), worker: id, url };
                if allowed {
                    start(s.key(), &f);
                } else {
                    // HTML "run a worker": a script that may not be fetched is an error event,
                    // fired later, not an exception.
                    post(s.key(), f.id, "fetch", arena::outside(|| Data::Text("0\n\ncross-origin script".into())));
                }
                s.fetches.push(f);
            }
            Ret::Num(id as f64)
        }
        341 => {
            let id = arg(0).num() as u32;
            if let Some(w) = worker(p, id).filter(|_| super::owns(p, id)) {
                w.inbox.push(arg(1).string());
            }
            Ret::Undef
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
            // From a worker: message (arg2 absent) or uncaught error (arg2 = 1).
            let id = arg(0).num() as u32;
            let msg = if arg(2).int() == 1 { format!("\u{1}{}", arg(1).str()) } else { arg(1).string() };
            if worker(p, id).is_some() {
                state(p).up.push((id, msg));
            }
            Ret::Undef
        }
        344 => {
            // importScripts: synchronous fetch, as in browsers (blocks this tab's tick).
            let Some(base) = worker(p, arg(0).num() as u32).map(|w| w.url.clone()) else { return Ret::Throw("worker ended".into()) };
            let url = url::Url::parse(&base).and_then(|b| b.join(arg(1).str())).map(|u| u.to_string()).unwrap_or_else(|_| arg(1).string());
            // A site's worker reads no local files (its creator could not either).
            if url.starts_with("file:") && !base.starts_with("file:") {
                return Ret::Throw(format!("NetworkError: importScripts {url}: not allowed"));
            }
            let res = match super::blob(p, &url) {
                Some((_, b)) => Ok((200, arena::outside(|| String::from_utf8_lossy(&b).into_owned()))),
                None => arena::outside(|| crate::net::fetch(&url).map(|r| (r.status, String::from_utf8_lossy(&r.body).into_owned()))),
            };
            match res {
                Ok((s, code)) if s < 400 => Ret::Script(code.as_str().to_owned(), url),
                Ok((s, _)) => Ret::Throw(format!("NetworkError: importScripts {url}: HTTP {s}")),
                Err(e) => Ret::Throw(format!("NetworkError: importScripts {url}: {e}")),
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
        _ => Ret::Throw(format!("unknown worker op {op}")),
    }
}
