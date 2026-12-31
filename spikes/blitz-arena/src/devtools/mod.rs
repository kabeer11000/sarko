//! Chrome DevTools Protocol subset (tasks/devtools.md): `browser --remote-debugging-port=N`
//! (or SARKO_CDP_PORT) and `sarko-host --remote-debugging-port=N` serve HTTP discovery and a
//! WebSocket per target, so Chrome's DevTools front end, Puppeteer and Playwright
//! `connectOverCDP` can drive sarko.
//!
//!   server.rs   transport threads (outside arenas; block on accept/read, never poll)
//!   cdp.rs      `Devtools`: sessions, targets, Browser/Target/Page/Emulation/Input/Network
//!   page.js     Runtime/DOM/CSS inside the page (RemoteObject handles and node ids live in
//!               the page's JS heap, so they survive hibernation and cross-process revive)
//!   selftest.rs `browser --selftest --cdp`
//!
//! Hooks the engine calls (each a one-line call site): `capture` (jsdom::ensure_ctx),
//! `inject::new_document`
//! (jsdom::collect_scripts), `native` ops 1120..=1139 (jsdom dispatcher), `on_log` + `in_console` (jsdom::log and the
//! console op). All are no-ops costing one atomic load unless a server was started.
//! Global state below is const-initialised system-heap queues (no lazy statics).

mod cdp;
mod domains;
mod frontend;
pub mod inject;
pub mod remote;
pub mod selftest;
pub mod server;

pub use cdp::Devtools;

/// F12 or "Inspect": the browser loop starts the server if needed (`Devtools::open_ui`).
pub struct Request {
    pub tab: u64,
    /// Window pixels of the context menu: select the element there.
    pub at: Option<(f32, f32)>,
    /// "elements" or "console".
    pub panel: &'static str,
}

/// A tab showing the embedded front end. Its URL holds the session token and dies with the
/// process, so it is neither saved in the session nor recorded in history.
pub fn is_ui_url(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:") && url.contains("/devtools_app.html?ws=127.0.0.1:")
}

use crate::js::{self, Arg, Ret};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

static ENABLED: AtomicBool = AtomicBool::new(false);
static TX: Mutex<Option<(Sender<server::Msg>, fn())>> = Mutex::new(None);
/// Page replies: (call id, JSON).
static OUT: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());
/// Console lines and uncaught errors: (arena slot, level, message, from console.*).
static LOGS: Mutex<Vec<(Option<usize>, i32, String, bool)>> = Mutex::new(Vec::new());
/// Response bodies for Network.getResponseBody, oldest first: (request id, bytes).
static BODIES: Mutex<std::collections::VecDeque<(String, Vec<u8>)>> = Mutex::new(std::collections::VecDeque::new());
const BODY_MAX: usize = 8 << 20;
const BODIES_MAX: usize = 32 << 20;

fn keep_body(id: &str, body: &[u8]) {
    if body.len() > BODY_MAX {
        return;
    }
    let mut b = mut_lock(&BODIES);
    b.push_back((id.to_string(), body.to_vec()));
    let mut total: usize = b.iter().map(|(_, v)| v.len()).sum();
    while total > BODIES_MAX {
        total -= b.pop_front().map_or(total, |(_, v)| v.len());
    }
}

fn body(id: &str) -> Option<Vec<u8>> {
    mut_lock(&BODIES).iter().rev().find(|(k, _)| k == id).map(|(_, v)| v.clone())
}

/// The front end's own requests are not the page's traffic.
fn own_request(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:") && url.contains("/devtools/")
}

/// Messages from content processes: (tab id, connection, text), remote.rs.
static PAGES: Mutex<Vec<(u64, u32, String)>> = Mutex::new(Vec::new());

/// The browser loop got `CdpOut` from tab `tab`'s process.
pub fn from_page(tab: u64, conn: u32, text: String) {
    if enabled() {
        mut_lock(&PAGES).push((tab, conn, text));
    }
}

/// Network events: (tab id, CDP method, params).
static NET: Mutex<Vec<(u64, &'static str, serde_json::Value)>> = Mutex::new(Vec::new());

thread_local! {
    static IN_CONSOLE: Cell<bool> = const { Cell::new(false) };
}

pub fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

/// The port from `--remote-debugging-port=N` / `--remote-debugging-port N` or SARKO_CDP_PORT.
pub fn port_arg() -> Option<u16> {
    let args: Vec<String> = std::env::args().collect();
    let flag = "--remote-debugging-port";
    args.iter()
        .enumerate()
        .find_map(|(i, a)| match a.strip_prefix(flag) {
            Some(v) if v.starts_with('=') => Some(v[1..].to_string()),
            Some("") => args.get(i + 1).cloned(),
            _ => None,
        })
        .or_else(|| std::env::var("SARKO_CDP_PORT").ok())
        .and_then(|v| v.trim().parse().ok())
}

/// Called from page code too: the send can allocate the channel's next block, which must not
/// land in a tab arena (the receiver reads it after the tab is gone).
fn wake() {
    crate::arena::outside(|| {
        if let Some((tx, w)) = TX.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(server::Msg::Wake);
            w();
        }
    });
}

fn mut_lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// jsdom::ensure_ctx, with the other captures: page.js, when a server runs (else on first use,
/// e.g. a page revived from a non-CDP session).
pub fn capture(ctx: *mut js::Context) {
    if enabled() {
        install(ctx);
    }
}

/// The native handle exists only while page.js takes it: nothing is left for a page to find.
fn install(ctx: *mut js::Context) {
    js::define_native(ctx, c"__sarko_cdp_n");
    js::eval(ctx, boot_js!("devtools/page.js"), "sarko:devtools");
    js::eval(ctx, "delete globalThis.__sarko_cdp_n;", "sarko:devtools-done");
}

/// Native ops 1120..=1139 (CLAUDE.md registry). 1120 (call id, JSON): a page.js reply; 1121
/// (mark name): the profiler gate; 1122 (name, payload): a CDP binding was called (inject.rs).
pub fn native(p: *mut crate::engine::Root, op: i32, a: &[Arg]) -> Ret {
    match (op, a) {
        (1122, [Arg::Str(name), Arg::Str(payload), ..]) if enabled() => {
            inject::called(p, name, payload);
            Ret::Undef
        }
        (1122, _) => Ret::Undef,
        (1120, [Arg::Num(id), Arg::Str(s), ..]) if enabled() => {
            let (id, s) = (*id as u64, s.as_str());
            crate::arena::outside(|| mut_lock(&OUT).push((id, s.to_string())));
            wake();
            Ret::Undef
        }
        (1120, _) => Ret::Undef,
        // 1121 (mark name): the profiler gate (prof.rs SARKO_PROF_GATE); "" asks whether it is on.
        (1121, [Arg::Str(s), ..]) if s.is_empty() => Ret::Bool(crate::prof::gate_wanted()),
        (1121, [Arg::Str(s), ..]) => {
            crate::prof::gate_mark(s);
            Ret::Undef
        }
        (1121, _) => Ret::Undef,
        _ => Ret::Throw(format!("unknown devtools op {op}")),
    }
}

/// jsdom::log (outside arenas): console lines and uncaught errors for Runtime events.
pub fn on_log(slot: Option<usize>, level: i32, msg: &str) {
    if enabled() {
        let console = IN_CONSOLE.with(|c| c.get());
        mut_lock(&LOGS).push((slot, level, msg.to_string(), console));
        wake();
    }
}

/// The console op wraps its log call in this, telling console lines from exceptions.
pub fn in_console<R>(f: impl FnOnce() -> R) -> R {
    IN_CONSOLE.with(|c| c.set(true));
    let r = f();
    IN_CONSOLE.with(|c| c.set(false));
    r
}

/// Network domain: wraps the Fetcher's interceptor (if any) and reports every request it
/// sees. Runs on request worker threads.
struct Tap(Option<Arc<dyn crate::net::Interceptor>>);

fn kind_type(k: &str) -> &'static str {
    match k {
        "document" => "Document",
        "script" => "Script",
        "stylesheet" => "Stylesheet",
        "image" => "Image",
        "font" => "Font",
        "xhr" => "Fetch",
        _ => "Other",
    }
}

fn now_s() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn net_event(tab: u64, method: &'static str, params: serde_json::Value) {
    mut_lock(&NET).push((tab, method, params));
    wake();
}

impl Tap {
    /// Report a request as sent (or blocked).
    fn sent(&self, req: &crate::net::RequestInfo, v: crate::net::Verdict) -> crate::net::Verdict {
        if own_request(&req.url) {
            return v;
        }
        let headers: serde_json::Map<String, serde_json::Value> = req.headers.iter().filter(|(k, _)| !crate::net::cors::private(k)).map(|(k, v)| (k.clone(), v.clone().into())).collect();
        let t = now_s();
        net_event(
            req.tab,
            "Network.requestWillBeSent",
            serde_json::json!({
                "requestId": format!("{}.{}", req.tab, req.req), "documentURL": req.initiator.clone().unwrap_or_else(|| req.url.clone()),
                "request": { "url": req.url, "method": req.method, "headers": headers, "initialPriority": "High", "referrerPolicy": "strict-origin-when-cross-origin" },
                "timestamp": t, "wallTime": t, "initiator": { "type": if req.initiator.is_some() { "parser" } else { "other" } },
                "type": kind_type(req.kind), "redirectHasExtraInfo": false,
            }),
        );
        if let crate::net::Verdict::Block(e) = &v {
            net_event(req.tab, "Network.loadingFailed", serde_json::json!({ "requestId": format!("{}.{}", req.tab, req.req), "timestamp": now_s(), "type": kind_type(req.kind), "errorText": e, "blockedReason": "inspector" }));
        }
        v
    }
}

impl crate::net::Interceptor for Tap {
    fn before(&self, req: &mut crate::net::RequestInfo) -> crate::net::Verdict {
        let v = self.0.as_ref().map_or(crate::net::Verdict::Allow, |i| i.before(req));
        self.sent(req, v)
    }
    fn before_streaming(&self, req: &mut crate::net::RequestInfo, sink: crate::net::PartSink) -> crate::net::Verdict {
        let v = self.0.as_ref().map_or(crate::net::Verdict::Allow, |i| i.before_streaming(req, sink));
        self.sent(req, v)
    }
    fn is_download(&self, req: &crate::net::RequestInfo, head: &crate::net::Head) -> bool {
        self.0.as_ref().is_some_and(|i| i.is_download(req, head))
    }
    fn download(&self, req: &crate::net::RequestInfo, head: crate::net::Head, body: &mut dyn std::io::Read) {
        if let Some(i) = &self.0 {
            i.download(req, head, body)
        }
    }
    fn after(&self, req: &crate::net::RequestInfo, res: &Result<crate::net::Response, String>) {
        if let Some(i) = &self.0 {
            i.after(req, res);
        }
        if own_request(&req.url) {
            return;
        }
        let id = format!("{}.{}", req.tab, req.req);
        match res {
            Ok(r) => {
                // Repeated headers (Set-Cookie) joined with newlines, as Chromium reports them.
                let mut headers = serde_json::Map::new();
                for (k, v) in r.headers.iter().filter(|(k, _)| !crate::net::cors::private(k)) {
                    match headers.get_mut(k) {
                        Some(serde_json::Value::String(s)) => {
                            s.push('\n');
                            s.push_str(v);
                        }
                        _ => {
                            headers.insert(k.clone(), v.clone().into());
                        }
                    }
                }
                keep_body(&id, &r.body);
                let mime = r.content_type.split(';').next().unwrap_or("").trim().to_string();
                net_event(
                    req.tab,
                    "Network.responseReceived",
                    serde_json::json!({
                        "requestId": id, "timestamp": now_s(), "type": kind_type(req.kind),
                        "response": { "url": r.url, "status": r.status, "statusText": "", "headers": headers, "mimeType": mime,
                            "connectionReused": false, "connectionId": 0, "encodedDataLength": r.body.len(), "securityState": "unknown", "protocol": "http/1.1" },
                        "hasExtraInfo": false,
                    }),
                );
                net_event(req.tab, "Network.loadingFinished", serde_json::json!({ "requestId": id, "timestamp": now_s(), "encodedDataLength": r.body.len() }));
            }
            Err(e) => net_event(req.tab, "Network.loadingFailed", serde_json::json!({ "requestId": id, "timestamp": now_s(), "type": kind_type(req.kind), "errorText": e })),
        }
    }
}

/// "sarko/<version> Chrome/<major>": the Chromium version the User-Agent claims (net.rs).
fn product() -> String {
    let ua = crate::net::user_agent();
    let chrome = ua.split_whitespace().find(|p| p.starts_with("Chrome/")).unwrap_or("Chrome/0");
    format!("{chrome} sarko/{}", env!("CARGO_PKG_VERSION"))
}

/// Put the Network tap in front of the Fetcher's interceptor (installed by then).
fn tap(app: &mut crate::engine::App) {
    let inner = app.fetcher.interceptor();
    app.fetcher.set_interceptor(Some(Arc::new(Tap(inner))));
}

/// SARKO_PROF_MAIN=<file>: sample the main thread (src/prof.rs) for SARKO_PROF_MAIN_SECS
/// (default 60; SARKO_PROF_MAIN_DELAY seconds skipped first, e.g. to see only the idle phase
/// after a load) and write the stacks from a helper thread, so a hung main loop is caught
/// (compat: pages whose CDP commands go unanswered). scripts/perf/prof.py symbolizes them.
/// Headless and windowed (browser.rs) runs alike. The env check comes first: Prof::start()
/// spawns the sampler, which has no Drop, so starting it unconditionally sampled every
/// process forever (--cdp idle CPU 0 -> 62 ms/3 s).
pub fn prof_main() {
    let delay = std::env::var("SARKO_PROF_MAIN_DELAY").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    if let Some((path, p)) = std::env::var_os("SARKO_PROF_MAIN").and_then(|path| Some((path, crate::prof::Prof::start_after(std::time::Duration::from_secs(delay))?))) {
        let secs = std::env::var("SARKO_PROF_MAIN_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(delay + secs));
            log::info!(target: "prof", "main-thread prof: {:?} samples -> {path:?}", p.finish(std::path::Path::new(&path)));
        });
    }
}

/// `browser --headless --remote-debugging-port=N [--restore] [url...]`: no window, the CPU
/// renderer offscreen, the engine turned only while something happens (`run_headless`).
/// Browser.close saves the session (every tab hibernated); `--restore` revives it in the
/// next process.
pub fn headless(app: &mut crate::engine::App) {
    let Some(port) = port_arg() else {
        log::error!(target: "devtools", "--headless needs --remote-debugging-port=N (or SARKO_CDP_PORT)");
        std::process::exit(2);
    };
    app.fetcher.set_interceptor(Some(crate::forms::download_interceptor(None)));
    app.renderer = Some(crate::render::Renderer::offscreen(crate::render::Want::Cpu, app.w as u32, app.h as u32));
    if let Some(exe) = crate::remote::content_exe() {
        crate::remote::install(app, exe, None); // SARKO_PROCESS=1
    }
    prof_main();
    let mut dt = match Devtools::start(app, port, true, true, || {}) {
        Ok(d) => d,
        Err(e) => {
            log::error!(target: "devtools", "{e}");
            std::process::exit(2);
        }
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Page URLs: the arguments that are neither flags nor the value of a spaced port flag.
    let urls: Vec<&String> = args.iter().enumerate().filter(|(i, a)| !a.starts_with("--") && (*i == 0 || args[i - 1] != "--remote-debugging-port")).map(|(_, a)| a).collect();
    if !(std::env::args().any(|a| a == "--restore") && app.restore_session()) && urls.is_empty() {
        app.new_tab("about:blank");
    }
    for u in &urls {
        app.new_tab(&crate::engine::normalize_url(u));
    }
    dt.run_headless(app);
    app.save_session();
}
