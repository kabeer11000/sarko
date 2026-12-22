//! Web Workers as separate JS contexts (SpiderMonkey globals on the tab's runtime) in the
//! same tab arena, run cooperatively on the main thread: messages are queued in the arena and delivered by `tick` (correctness over
//! parallelism). A worker context's host pointer is the tab's Root, so its native calls
//! reach the same dispatcher; worker.js tags its calls with the worker id.
//!
//! Hibernation: contexts, queues and timers are arena data. Worker script loads and worker
//! fetch() calls run on threads outside; they are re-issued after revive.

use super::{post, state, to_page};
use crate::arena;
use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use std::ffi::c_void;

pub struct Worker {
    id: u32,
    ctx: usize,
    url: String,
    inbox: Vec<String>,
    /// (timer id, due ms, interval)
    timers: Vec<(u32, f64, Option<f64>)>,
    ended: bool,
    /// Script to boot on the next tick (blob: workers), never inside the creating call.
    code: Option<String>,
    /// The frame whose document created it (0 = the tab's document): the tab has one web
    /// state, so its messages and errors are routed to that realm, not the top document's.
    frame: u32,
}

pub struct Fetch {
    id: u32,
    /// Worker id; `script` = this is the worker's own script.
    worker: u32,
    script: bool,
    url: String,
    method: String,
    body: String,
}

fn start(key: (usize, u64), f: &Fetch) {
    let (id, url, method, body) = (f.id, f.url.clone(), f.method.clone(), f.body.clone());
    arena::outside(move || {
        let (url, method, body) = (url.as_str().to_owned(), method.as_str().to_owned(), body.as_str().to_owned());
        std::thread::spawn(move || {
            let body = (method != "GET" && method != "HEAD").then(|| body.into_bytes());
            let msg = match crate::net::fetch_kind(&url, &method, body, &[], "xhr") {
                Ok(r) => format!("{}\n{}\n{}", r.status, r.content_type, String::from_utf8_lossy(&r.body)),
                Err(e) => format!("0\n\n{e}"),
            };
            post(key, id, "fetch", msg);
        });
    });
}

fn boot(p: *mut Root, w: usize, code: &str) {
    let s = state(p);
    let slot = arena::slot_of(p as usize).expect("roots live in arenas");
    let ctx = js::new_context(slot, p as *mut c_void);
    if ctx.is_null() {
        return;
    }
    let (id, url) = (s.workers[w].id, s.workers[w].url.clone());
    s.workers[w].ctx = ctx as usize;
    let ops: Vec<String> = super::OPS.iter().map(|(n, v)| format!("{n}:{v}")).collect();
    let src = format!(
        "(function (N, OP, C, WID, HREF, UA) {{\n{}\n}})(globalThis.__n, {{{}}}, (function () {{ {} }})(), {id}, {}, {});\ndelete globalThis.__n;",
        boot_js!("web/worker.js"),
        ops.join(","),
        boot_js!("web/clone.js"),
        js_string(&url),
        js_string(&crate::net::user_agent())
    );
    js::eval(ctx, boot_js!("webstd/encoding.js"), "sarko:encoding"); // TextEncoder/Decoder
    // WHATWG Streams (tasks/streams.md); worker.js deletes their internals handle.
    js::eval(ctx, boot_js!("webstd/streams.js"), "sarko:streams");
    js::eval(ctx, boot_js!("webstd/streams-bytes.js"), "sarko:streams-bytes");
    js::eval(ctx, boot_js!("webstd/streams-writable.js"), "sarko:streams-writable");
    js::eval(ctx, boot_js!("webstd/streams-transform.js"), "sarko:streams-transform");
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
    if f.script {
        let mut parts = data.splitn(3, '\n');
        let status: u16 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let body = parts.nth(1).unwrap_or("");
        if (200..300).contains(&status) {
            boot(p, wi, body);
        } else {
            s.workers[wi].ended = true;
            let msg = format!("failed to load worker script {}", f.url);
            to_owner(p, f.worker, "worker:err", &msg);
        }
    } else if s.workers[wi].ctx != 0 {
        js::call(s.workers[wi].ctx as *mut js::Context, "__sarko_wfetch", id as f64, Some(data));
    }
}

/// Deliver to the realm that created worker `id` (`p` = the tab's top document); dropped if
/// that frame is gone.
fn to_owner(p: *mut Root, id: u32, kind: &str, payload: &str) {
    let frame = state(p).workers.iter().find(|w| w.id == id).map_or(0, |w| w.frame);
    if let Some(owner) = crate::frames::find(p, frame) {
        to_page(owner, id, kind, payload);
    }
}

pub(super) fn tick(p: *mut Root) {
    let now = crate::jsdom::now_ms();
    let n = state(p).workers.len();
    for i in 0..n {
        let s = state(p);
        if let Some(code) = s.workers[i].code.take() {
            boot(p, i, &code);
        }
        let w = &mut state(p).workers[i];
        if w.ctx == 0 || w.ended {
            continue;
        }
        let ctx = w.ctx as *mut js::Context;
        let inbox = std::mem::take(&mut w.inbox);
        for m in inbox {
            js::call(ctx, "__sarko_wmsg", 0.0, Some(&m));
        }
        let due: Vec<u32> = state(p).workers[i].timers.iter().filter(|t| t.1 <= now).map(|t| t.0).collect();
        for tid in due {
            let w = &mut state(p).workers[i];
            let Some(k) = w.timers.iter().position(|t| t.0 == tid) else { continue };
            match w.timers[k].2 {
                Some(iv) => w.timers[k].1 = now + iv.max(1.0),
                None => {
                    w.timers.remove(k);
                }
            }
            js::call(ctx, "__sarko_wtimer", tid as f64, None);
        }
    }
    let up = std::mem::take(&mut state(p).up);
    for (id, data) in up {
        match data.strip_prefix('\u{1}') {
            Some(err) => to_owner(p, id, "worker:err", err),
            None => to_owner(p, id, "worker:msg", &data),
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
    match op {
        340 => {
            // new Worker(url[, inline code for blob: URLs])
            let url = super::resolve(p, arg(0).str());
            let s = state(p);
            let id = super::next_id();
            let code = (!arg(1).is_none()).then(|| arg(1).string());
            let inline = code.is_some();
            let frame = unsafe { &*p }.frame.id; // SAFETY: p is the calling realm's live Root
            s.workers.push(Worker { id, ctx: 0, url: url.clone(), inbox: Vec::new(), timers: Vec::new(), ended: false, code, frame });
            if !inline {
                let f = Fetch { id: super::next_id(), worker: id, script: true, url, method: "GET".into(), body: String::new() };
                start(s.key(), &f);
                s.fetches.push(f);
            }
            Ret::Num(id as f64)
        }
        341 => {
            if let Some(w) = worker(p, arg(0).num() as u32) {
                w.inbox.push(arg(1).string());
            }
            Ret::Undef
        }
        342 => {
            if let Some(w) = worker(p, arg(0).num() as u32) {
                // ponytail: the context stays allocated until the page navigates (no free API
                // in the shim); it never runs again.
                w.ended = true;
                w.inbox.clear();
                w.timers.clear();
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
            let res = arena::outside(|| crate::net::fetch(&url).map(|r| (r.status, String::from_utf8_lossy(&r.body).into_owned())));
            match res {
                Ok((s, code)) if s < 400 => Ret::Str(code.as_str().to_owned()),
                Ok((s, _)) => Ret::Throw(format!("NetworkError: importScripts {url}: HTTP {s}")),
                Err(e) => Ret::Throw(format!("NetworkError: importScripts {url}: {e}")),
            }
        }
        345 => {
            // (worker, timer id, ms, repeat) or ms < 0 to clear.
            if let Some(w) = worker(p, arg(0).num() as u32) {
                let tid = arg(1).num() as u32;
                w.timers.retain(|t| t.0 != tid);
                let ms = arg(2).num();
                if ms >= 0.0 {
                    let iv = (arg(3).int() == 1).then_some(ms);
                    w.timers.push((tid, crate::jsdom::now_ms() + ms, iv));
                }
            }
            Ret::Undef
        }
        346 => {
            let wid = arg(0).num() as u32;
            let Some(base) = worker(p, wid).map(|w| w.url.clone()) else { return Ret::Throw("worker ended".into()) };
            let url = url::Url::parse(&base).and_then(|b| b.join(arg(1).str())).map(|u| u.to_string()).unwrap_or_else(|_| arg(1).string());
            let method = if arg(2).str().is_empty() { "GET".to_string() } else { arg(2).str().to_ascii_uppercase() };
            let s = state(p);
            let f = Fetch { id: super::next_id(), worker: wid, script: false, url, method, body: arg(3).string() };
            start(s.key(), &f);
            let id = f.id;
            s.fetches.push(f);
            Ret::Num(id as f64)
        }
        _ => Ret::Throw(format!("unknown worker op {op}")),
    }
}
