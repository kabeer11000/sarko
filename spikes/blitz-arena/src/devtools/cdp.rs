//! The CDP server state on the main thread: connections, flat sessions (`sessionId`), targets
//! (one per tab; hibernated tabs stay targets and revive when a command needs their page),
//! page lifecycle derived from the tab's load state, and event fan-out. Domain handlers are
//! in domains.rs; Runtime/DOM/CSS run in the page (page.js).

use super::server::{self, Msg, Writer};
use crate::engine::{App, State};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(super) struct Sess {
    pub tab: u64,
    pub runtime: bool,
    pub page: bool,
    pub network: bool,
    pub lifecycle: bool,
    pub dom: bool,
    /// Overlay.enable was called: the front end listens for Overlay.inspectNodeRequested.
    pub overlay: bool,
    /// The console backlog was sent; disable and enable again must not repeat it.
    pub replayed: bool,
}

pub(super) struct Conn {
    /// None: a connection of the broker, seen from a content process (remote.rs).
    pub w: Option<Writer>,
    /// sessionId -> session; "" is the implicit session of a /devtools/page/<id> socket.
    pub sessions: HashMap<String, Sess>,
    pub discover: bool,
    pub auto_attach: bool,
}

#[derive(Default)]
pub(super) struct Track {
    pub ctx: i64,
    /// Isolated worlds asked for (Page.createIsolatedWorld): recreated per document.
    pub worlds: Vec<String>,
    pub loader: String,
    pub navigating: bool,
    pub loading: bool,
    pub url: String,
    /// Network request id of the current document request -> loader id.
    pub doc_req: Option<String>,
}

/// Where a page.js reply goes.
#[derive(Clone)]
pub(super) struct Route {
    pub conn: u32,
    pub session: String,
    pub id: Value,
}

pub struct Devtools {
    rx: Receiver<Msg>,
    pub port: u16,
    pub browser_id: String,
    /// The browser owns its tabs (Target.createTarget/closeTarget); sarko-host's embedder does.
    pub(super) own_tabs: bool,
    guard: Arc<server::Guard>,
    /// Channels page.js keeps sending events on (DOM mutations): call id of the
    /// DOM.getDocument that opened it -> its session.
    pub(super) watch: HashMap<u64, Route>,
    /// "Inspect" from the context menu, until the front end can take it: (tab, window px).
    pub(super) inspect: Option<(u64, (f32, f32))>,
    /// Loader id -> the network tap's request id, for documents (Network.getResponseBody).
    pub(super) doc_bodies: HashMap<String, String>,
    pub(super) conns: HashMap<u32, Conn>,
    pub(super) tracks: HashMap<u64, Track>,
    /// Execution context id -> tab id.
    pub(super) ctxs: HashMap<i64, u64>,
    pub(super) calls: HashMap<u64, Route>,
    pub(super) next_call: u64,
    next_ctx: i64,
    next_session: u64,
    next_loader: u64,
    /// Identifiers of Page.addScriptToEvaluateOnNewDocument.
    pub(super) next_script: u64,
    pub(super) shot: Option<crate::render::Renderer>,
    /// Input.synthesizeScrollGesture in progress: one wheel step per pump (frame).
    pub(super) gesture: Option<Gesture>,
    /// Browser.close was received.
    pub quit: bool,
    /// Messages for connections without a socket (remote.rs).
    pub(super) captured: std::cell::RefCell<Vec<(u32, String)>>,
}

/// A scripted wheel scroll (Input.synthesizeScrollGesture): `left` pixels (DOM sign) at
/// `speed` px/s, stepped once per frame by elapsed time, answered when done.
pub(super) struct Gesture {
    pub tab: u64,
    pub x: f32,
    pub y: f32,
    pub left: (f64, f64),
    pub speed: f64,
    pub last: std::time::Instant,
    pub route: Route,
}

/// Not listed by Target.getBrowserContexts (Chrome lists only the non-default ones).
const DEFAULT_CONTEXT: &str = "DEFAULT0000000000000000000000000";

pub(super) fn target_id(tab: u64) -> String {
    format!("{tab:032X}")
}

pub(super) fn tab_of(target: &str) -> Option<u64> {
    u64::from_str_radix(target, 16).ok()
}

pub(super) fn index(app: &App, tab: u64) -> Option<usize> {
    app.tabs.iter().position(|t| t.id == tab)
}

/// Document, scripts or fetches of tab `i` still in flight.
pub(super) fn busy(app: &App, i: usize) -> bool {
    let t = &app.tabs[i];
    t.doc_req.is_some() || t.pending > 0 || t.root().is_some_and(|r| r.js.busy()) || app.script_reqs.values().any(|(tab, ..)| *tab == t.id) || app.js_fetch_reqs.values().any(|(tab, _)| *tab == t.id)
}

impl Devtools {
    /// Listen on 127.0.0.1:`port` (0: any free port). `wake` runs on the server threads after
    /// each message (wakes the message wait of the browser or sarko-host).
    /// `open`: started by `--remote-debugging-port`, for any local CDP client (server::Guard);
    /// else only the front end this process opens can connect.
    pub fn start(app: &mut App, port: u16, own_tabs: bool, open: bool, wake: fn()) -> Result<Devtools, String> {
        let (tx, rx) = channel();
        let guard = Arc::new(server::Guard::new(open)?);
        let port = server::listen(port, guard.clone(), tx.clone(), wake).map_err(|e| format!("devtools: cannot listen on port {port}: {e}"))?;
        *super::mut_lock(&super::TX) = Some((tx, wake));
        super::ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
        super::tap(app);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let browser_id = format!("{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}", (nanos >> 32) as u32, (nanos >> 16) as u16, nanos as u16 & 0xfff, std::process::id() & 0xfff, nanos as u64 & 0xffff_ffff_ffff);
        if open {
            eprintln!("\nDevTools listening on ws://127.0.0.1:{port}/devtools/browser/{browser_id}");
            // As Chrome: the bound port for launchers that asked for port 0.
            let _ = std::fs::write(app.dir.join("DevToolsActivePort"), format!("{port}\n/devtools/browser/{browser_id}"));
        }
        Ok(Devtools::with(rx, port, browser_id, own_tabs, guard))
    }

    /// No server: the content process's side of a broker's DevTools (remote.rs).
    pub(super) fn embedded(app: &mut App) -> Result<Devtools, String> {
        let (tx, rx) = channel();
        let guard = Arc::new(server::Guard::new(false)?);
        *super::mut_lock(&super::TX) = Some((tx, || {}));
        super::ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
        super::tap(app);
        Ok(Devtools::with(rx, 0, String::new(), false, guard))
    }

    fn with(rx: Receiver<Msg>, port: u16, browser_id: String, own_tabs: bool, guard: Arc<server::Guard>) -> Devtools {
        Devtools {
            rx,
            port,
            browser_id,
            own_tabs,
            guard,
            watch: HashMap::new(),
            inspect: None,
            doc_bodies: HashMap::new(),
            conns: HashMap::new(),
            tracks: HashMap::new(),
            ctxs: HashMap::new(),
            calls: HashMap::new(),
            next_call: 1,
            next_ctx: 1,
            next_session: 1,
            next_loader: 1,
            next_script: 1,
            shot: None,
            gesture: None,
            quit: false,
            captured: Default::default(),
        }
    }

    /// A scripted scroll or a navigation in progress: the browser loop must keep turning at
    /// frame rate. Otherwise the server threads wake it (`start`'s `wake`).
    pub fn polling(&self) -> bool {
        self.gesture.is_some() || self.tracks.values().any(|t| t.navigating || t.loading)
    }

    /// Handle everything that arrived since the last call (never blocks). Call once per frame.
    pub fn pump(&mut self, app: &mut App) {
        let _part = crate::framelog::scope(crate::framelog::Part::Devtools);
        while let Ok(m) = self.rx.try_recv() {
            self.on_msg(app, m);
        }
        self.scroll_step(app);
        self.after(app);
    }

    /// The headless browser's loop: block on the server channel while nothing is loading and no
    /// JS timer is due (no polling: idle costs no CPU), else turn the engine at ~200 Hz.
    pub fn run_headless(&mut self, app: &mut App) {
        let mut buf = vec![0u32; app.w * app.h];
        app.fetcher.set_waker(Some(std::sync::Arc::new(super::wake)));
        while !self.quit {
            // Lifecycle events still to send count as work (the load event follows the commit).
            let working = (0..app.tabs.len()).any(|i| busy(app, i))
                || !crate::engine::QUEUE.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
                || app.content_dirty
                || self.tracks.values().any(|t| t.navigating || t.loading);
            // next_js_due is a wall-clock time (jsdom::now_ms).
            let due = app.next_js_due().map(|at| Duration::from_secs_f64((at - crate::jsdom::now_ms()).clamp(0.0, 60_000.0) / 1000.0));
            // ponytail: nothing wakes this loop for a content process's messages (there is no
            // window to post to), so it polls; only headless runs with SARKO_PROCESS=1.
            let due = if app.remote.is_some() { Some(due.map_or(Duration::from_millis(10), |d| d.min(Duration::from_millis(10)))) } else { due };
            let wait = if working { Some(Duration::from_millis(5)) } else { due };
            let first = match wait {
                Some(t) => self.rx.recv_timeout(t).ok(),
                None => self.rx.recv().ok(),
            };
            if let Some(m) = first {
                self.on_msg(app, m);
            }
            app.pump_network();
            app.tick_js();
            app.tick_input();
            if let Some((i, url)) = app.take_navigation() {
                app.load(i, url, true);
            }
            if app.content_dirty && !app.tabs.is_empty() {
                app.content_dirty = false;
                app.render_content(&mut buf);
            }
            self.pump(app);
        }
    }

    fn on_msg(&mut self, app: &mut App, m: Msg) {
        match m {
            Msg::Http { method, path, stream } => self.http(app, &method, &path, stream),
            Msg::Open { conn, path, writer } => {
                let mut c = Conn { w: Some(writer), sessions: HashMap::new(), discover: false, auto_attach: false };
                if let Some(t) = path.strip_prefix("/devtools/page/") {
                    match tab_of(t).filter(|&tab| index(app, tab).is_some()) {
                        Some(tab) => {
                            c.sessions.insert(String::new(), Sess { tab, runtime: false, page: false, network: false, lifecycle: false, dom: false, overlay: false, replayed: false });
                        }
                        None => {
                            let _ = c.w.as_ref().map(|w| server::send_frame(w, 8, &1008u16.to_be_bytes()));
                            return;
                        }
                    }
                }
                self.conns.insert(conn, c);
            }
            Msg::Text { conn, text } => self.command(app, conn, &text),
            Msg::Closed { conn } => {
                self.conns.remove(&conn);
                super::inject::forget(|r| r.conn == conn);
                self.calls.retain(|_, r| r.conn != conn);
                self.watch.retain(|_, r| r.conn != conn);
            }
            Msg::Wake => {}
        }
    }

    fn http(&mut self, app: &mut App, method: &str, path: &str, stream: std::net::TcpStream) {
        let (route, query) = path.split_once('?').unwrap_or((path, ""));
        let route = route.trim_end_matches('/');
        let host = format!("127.0.0.1:{}", self.port);
        let body = match route {
            "/json/version" => json!({
                "Browser": super::product(),
                "Protocol-Version": "1.3", "User-Agent": crate::net::user_agent(), "V8-Version": "", "WebKit-Version": "",
                "webSocketDebuggerUrl": format!("ws://{host}/devtools/browser/{}", self.browser_id),
            }),
            "/json" | "/json/list" => Value::Array(app.tabs.iter().map(|t| self.list_entry(&host, t.id, &t.title, t.url())).collect()),
            "/json/protocol" => serde_json::from_str(include_str!("protocol.json")).unwrap_or(Value::Null),
            "/json/new" if self.own_tabs => {
                // Chrome wants PUT (CSRF); GET is refused like Chrome does.
                if method != "PUT" {
                    return server::http_reply(stream, "405 Method Not Allowed", "\"Using unsafe HTTP verb GET to invoke /json/new. This action supports only PUT verb.\"");
                }
                let url = if query.is_empty() { "about:blank".to_string() } else { crate::engine::normalize_url(&percent_decode(query)) };
                let cur = app.active;
                app.new_tab(&url);
                let t = &app.tabs[app.tabs.len() - 1];
                let e = self.list_entry(&host, t.id, &t.title, t.url());
                if !app.tabs.is_empty() && cur < app.tabs.len() {
                    app.activate(cur);
                }
                e
            }
            r if r.starts_with("/json/close/") || r.starts_with("/json/activate/") => {
                let id = r.rsplit('/').next().and_then(tab_of).and_then(|t| index(app, t));
                match id {
                    Some(i) if r.starts_with("/json/close/") && self.own_tabs => {
                        app.close_tab(i);
                        json!("Target is closing")
                    }
                    Some(i) => {
                        app.activate(i);
                        json!("Target activated")
                    }
                    None => return server::http_reply(stream, "404 Not Found", "\"No such target id\""),
                }
            }
            _ => return server::http_reply(stream, "404 Not Found", "\"Unknown command\""),
        };
        server::http_reply(stream, "200 OK", &serde_json::to_string_pretty(&body).unwrap_or_default());
    }

    /// The embedded front end's URL for `tab`; `panel` as its `panel=` parameter.
    pub fn ui_url(&self, tab: u64, panel: &str) -> String {
        let (port, token) = (self.port, &self.guard.token);
        format!("http://127.0.0.1:{port}/devtools/{token}/devtools_app.html?ws=127.0.0.1:{port}/devtools/{token}/page/{}&panel={panel}", target_id(tab))
    }

    /// F12 / Inspect: open the front end for the requested tab in a new tab, or switch to the
    /// one already open. Asked from a DevTools tab, close it (F12 toggles).
    pub fn open_ui(&mut self, app: &mut App, req: super::Request) {
        let Some(i) = index(app, req.tab) else { return };
        let url = app.tabs[i].url().to_string();
        if super::is_ui_url(&url) {
            let inspected = url.split("/page/").nth(1).and_then(|p| p.split('&').next()).and_then(tab_of);
            app.close_tab(i);
            if let Some(k) = inspected.and_then(|t| index(app, t)) {
                app.activate(k);
            }
            return;
        }
        if !super::frontend::AVAILABLE {
            app.status = "this build has no DevTools front end (scripts/fetch-devtools.sh)".into();
            app.chrome_dirty = true;
            return;
        }
        self.inspect = req.at.map(|at| (req.tab, at));
        let page = format!("/page/{}&", target_id(req.tab));
        match app.tabs.iter().position(|t| super::is_ui_url(t.url()) && t.url().contains(&page)) {
            Some(k) => {
                app.activate(k);
                let listening = self.conns.iter().find_map(|(&c, v)| v.sessions.iter().find(|(_, s)| s.tab == req.tab && s.overlay).map(|(n, _)| (c, n.clone())));
                if let Some((conn, session)) = listening {
                    self.send_inspect(app, conn, &session, req.tab);
                }
            }
            None => app.new_tab(&self.ui_url(req.tab, req.panel)),
        }
        app.chrome_dirty = true;
    }

    fn list_entry(&self, host: &str, tab: u64, title: &str, url: &str) -> Value {
        let id = target_id(tab);
        json!({
            "description": "", "id": id, "title": title, "type": "page", "url": url, "faviconUrl": "",
            "devtoolsFrontendUrl": format!("/devtools/{}/devtools_app.html?ws={host}/devtools/page/{id}", self.guard.token),
            "webSocketDebuggerUrl": format!("ws://{host}/devtools/page/{id}"),
        })
    }

    pub(super) fn send(&self, conn: u32, v: &Value) {
        match self.conns.get(&conn).map(|c| &c.w) {
            Some(Some(w)) => {
                let _ = server::send_frame(w, 1, v.to_string().as_bytes());
            }
            Some(None) => self.captured.borrow_mut().push((conn, v.to_string())),
            None => {}
        }
    }

    pub(super) fn reply(&self, conn: u32, session: &str, id: &Value, res: Result<Value, String>) {
        let mut m = match res {
            Ok(r) => json!({ "id": id, "result": r }),
            Err(e) => json!({ "id": id, "error": { "code": -32000, "message": e } }),
        };
        if !session.is_empty() {
            m["sessionId"] = json!(session);
        }
        self.send(conn, &m);
    }

    /// Send an event to every session on `tab` that `want`s it.
    pub(super) fn emit(&self, tab: u64, want: fn(&Sess) -> bool, method: &str, params: Value) {
        for (&id, c) in &self.conns {
            for (s, sess) in &c.sessions {
                if sess.tab == tab && want(sess) {
                    let mut m = json!({ "method": method, "params": params });
                    if !s.is_empty() {
                        m["sessionId"] = json!(s);
                    }
                    self.send(id, &m);
                }
            }
        }
    }

    /// A browser-level event to connections with target discovery on.
    fn emit_browser(&self, method: &str, params: Value) {
        for (&id, c) in &self.conns {
            if c.discover || c.auto_attach {
                self.send(id, &json!({ "method": method, "params": params }));
            }
        }
    }

    pub(super) fn target_info(&self, app: &App, tab: u64) -> Value {
        let t = index(app, tab).map(|i| &app.tabs[i]);
        let attached = self.conns.values().any(|c| c.sessions.values().any(|s| s.tab == tab));
        json!({
            "targetId": target_id(tab), "type": "page", "title": t.map_or("", |t| t.title.as_str()), "url": t.map_or("", |t| t.url()),
            "attached": attached, "canAccessOpener": false,
            // One profile per process: every page is in the default context (Playwright needs an id).
            "browserContextId": DEFAULT_CONTEXT,
        })
    }

    pub(super) fn attach(&mut self, app: &App, conn: u32, tab: u64) -> String {
        let sid = format!("{:032X}", (self.next_session << 32) | tab);
        self.next_session += 1;
        if let Some(c) = self.conns.get_mut(&conn) {
            c.sessions.insert(sid.clone(), Sess { tab, runtime: false, page: false, network: false, lifecycle: false, dom: false, overlay: false, replayed: false });
        }
        let info = self.target_info(app, tab);
        self.send(conn, &json!({ "method": "Target.attachedToTarget", "params": { "sessionId": sid, "targetInfo": info, "waitingForDebugger": false } }));
        sid
    }

    pub(super) fn new_ctx(&mut self, tab: u64) -> i64 {
        let id = self.next_ctx;
        self.next_ctx += 1;
        self.ctxs.insert(id, tab);
        id
    }

    pub(super) fn track(&mut self, tab: u64) -> &mut Track {
        if !self.tracks.contains_key(&tab) {
            let ctx = self.new_ctx(tab);
            let loader = self.loader();
            self.tracks.insert(tab, Track { ctx, loader, ..Default::default() });
        }
        self.tracks.get_mut(&tab).unwrap()
    }

    pub(super) fn loader(&mut self) -> String {
        self.next_loader += 1;
        format!("{:032X}", (self.next_loader << 40) ^ 0x5a5a)
    }

    pub(super) fn frame(&mut self, app: &App, tab: u64) -> Value {
        let url = index(app, tab).map_or(String::new(), |i| app.tabs[i].url().to_string());
        let origin = url::Url::parse(&url).map_or("null".to_string(), |u| u.origin().ascii_serialization());
        let loader = self.track(tab).loader.clone();
        json!({
            "id": target_id(tab), "loaderId": loader, "url": url, "domainAndRegistry": "", "securityOrigin": origin,
            "mimeType": "text/html", "adFrameStatus": { "adFrameType": "none" }, "secureContextType": "Secure",
            "crossOriginIsolatedContextType": "NotIsolated", "gatedAPIFeatures": [],
        })
    }

    pub(super) fn ctx_event(&self, app: &App, tab: u64, id: i64, world: Option<&str>) -> Value {
        let url = index(app, tab).map_or(String::new(), |i| app.tabs[i].url().to_string());
        let origin = url::Url::parse(&url).map_or("null".to_string(), |u| u.origin().ascii_serialization());
        json!({ "context": {
            "id": id, "origin": origin, "name": world.unwrap_or(""), "uniqueId": format!("{tab}.{id}"),
            "auxData": { "isDefault": world.is_none(), "type": if world.is_some() { "isolated" } else { "default" }, "frameId": target_id(tab) },
        }})
    }

    /// Lifecycle, targets and queued engine events, after commands and engine work.
    fn after(&mut self, app: &mut App) {
        let outs = std::mem::take(&mut *super::mut_lock(&super::OUT));
        for (id, json) in outs {
            self.page_reply(id, &json);
        }
        let logs = std::mem::take(&mut *super::mut_lock(&super::LOGS));
        let nets = std::mem::take(&mut *super::mut_lock(&super::NET));
        // Taken before the lifecycle events, sent after: the calling document's context must be
        // announced first.
        let calls = std::mem::take(&mut *super::mut_lock(&super::inject::CALLS));
        if self.conns.is_empty() {
            self.tracks.retain(|&t, _| index(app, t).is_some());
            return;
        }
        // Targets that appeared or went away.
        let ids: Vec<u64> = app.tabs.iter().map(|t| t.id).collect();
        for &tab in &ids {
            if !self.tracks.contains_key(&tab) {
                self.track(tab);
                self.emit_browser("Target.targetCreated", json!({ "targetInfo": self.target_info(app, tab) }));
                let auto: Vec<u32> = self.conns.iter().filter(|(_, c)| c.auto_attach).map(|(&k, _)| k).collect();
                for conn in auto {
                    self.attach(app, conn, tab);
                }
            }
        }
        let gone: Vec<u64> = self.tracks.keys().copied().filter(|t| !ids.contains(t)).collect();
        for tab in gone {
            self.tracks.remove(&tab);
            super::inject::forget(|r| r.tab == tab);
            self.ctxs.retain(|_, t| *t != tab);
            for (&id, c) in self.conns.iter_mut() {
                let sids: Vec<String> = c.sessions.iter().filter(|(_, s)| s.tab == tab).map(|(k, _)| k.clone()).collect();
                for s in sids {
                    c.sessions.remove(&s);
                    if !s.is_empty() {
                        let ev = json!({ "method": "Target.detachedFromTarget", "params": { "sessionId": s, "targetId": target_id(tab) } });
                        let _ = c.w.as_ref().map(|w| server::send_frame(w, 1, ev.to_string().as_bytes()));
                    }
                }
                let _ = id;
            }
            self.emit_browser("Target.targetDestroyed", json!({ "targetId": target_id(tab) }));
        }
        for i in 0..app.tabs.len() {
            self.lifecycle(app, i);
        }
        for (slot, level, msg, console) in logs {
            let Some(tab) = slot.and_then(|s| app.tabs.iter().find(|t| t.arena().is_some_and(|a| a.slot() == s))).map(|t| t.id) else { continue };
            self.log_event(tab, level, &msg, console);
        }
        for (tab, name, payload) in calls {
            self.binding_called(tab, &name, &payload);
        }
        for (tab, conn, text) in std::mem::take(&mut *super::mut_lock(&super::PAGES)) {
            self.from_page(app, tab, conn, &text);
        }
        let nets = nets.into_iter().chain(std::mem::take(&mut *super::mut_lock(&super::NET)));
        self.net_events(nets);
        for i in 0..app.tabs.len() {
            if matches!(app.tabs[i].state, State::Remote(_)) {
                // A finished load changes the URL with no events of its own to notice it by.
                let (tab, url) = (app.tabs[i].id, app.tabs[i].url().to_string());
                if app.tabs[i].doc_req.is_none() && self.track(tab).url != url {
                    self.track(tab).url = url;
                    let info = self.target_info(app, tab);
                    self.emit_browser("Target.targetInfoChanged", json!({ "targetInfo": info }));
                }
            }
        }
    }

    /// Runtime.bindingCalled to the sessions that added `name`, Runtime.enable or not (Chrome).
    pub(super) fn binding_called(&mut self, tab: u64, name: &str, payload: &str) {
        let ctx = self.track(tab).ctx;
        let to: Vec<(u32, String)> = super::mut_lock(&super::inject::REGS).iter().filter(|r| r.tab == tab && matches!(&r.what, super::inject::What::Binding(n) if n == name)).map(|r| (r.conn, r.session.clone())).collect();
        for (conn, session) in to {
            let mut m = json!({ "method": "Runtime.bindingCalled", "params": { "name": name, "payload": payload, "executionContextId": ctx } });
            if !session.is_empty() {
                m["sessionId"] = json!(session);
            }
            self.send(conn, &m);
        }
    }

    pub(super) fn log_event(&mut self, tab: u64, level: i32, msg: &str, console: bool) {
            let ctx = self.track(tab).ctx;
            let ts = super::now_s() * 1000.0;
            if console || level < 2 {
                let kind = ["log", "warning", "error"][level.clamp(0, 2) as usize];
                self.emit(tab, |s| s.runtime, "Runtime.consoleAPICalled", json!({ "type": kind, "args": [{ "type": "string", "value": msg }], "executionContextId": ctx, "timestamp": ts }));
            } else if !msg.lines().all(|l| l.contains('@')) {
                // Uncaught errors; the stack line SpiderMonkey logs after the message is skipped.
                self.emit(tab, |s| s.runtime, "Runtime.exceptionThrown", json!({ "timestamp": ts, "exceptionDetails": {
                    "exceptionId": 1, "text": msg, "lineNumber": 0, "columnNumber": 0, "executionContextId": ctx,
                    "exception": { "type": "object", "subtype": "error", "className": "Error", "description": msg },
                }}));
            }
    }

    fn net_events(&mut self, nets: impl Iterator<Item = (u64, &'static str, Value)>) {
        for (tab, method, mut params) in nets {
            let tr = self.track(tab);
            if method == "Network.requestWillBeSent" && params["type"] == "Document" {
                tr.doc_req = params["requestId"].as_str().map(String::from);
            }
            let loader = tr.loader.clone();
            let doc = tr.doc_req.clone().filter(|d| Some(d.as_str()) == params["requestId"].as_str());
            if let Some(raw) = doc {
                self.doc_bodies.insert(loader.clone(), raw);
                params["requestId"] = json!(loader);
            }
            params["loaderId"] = json!(loader);
            params["frameId"] = json!(target_id(tab));
            self.emit(tab, |s| s.network, method, params);
        }
    }

    fn lifecycle(&mut self, app: &App, i: usize) {
        let t = &app.tabs[i];
        // A tab in a content process has no document here: its load state is what there is.
        let (tab, req, live) = (t.id, t.doc_req.is_some(), t.root().is_some() || matches!(t.state, State::Remote(_)));
        // As Chrome: the load event, not network idle (fetch/XHR after load does not delay it).
        // `busy` alone covers documents that never run scripts (JavaScript disabled).
        let loading = busy(app, i) && !(t.doc_req.is_none() && t.root().is_some_and(|r| r.js.load_fired()));
        let tr = self.track(tab);
        let ts = super::now_s();
        let fid = target_id(tab);
        if req && !tr.navigating {
            tr.navigating = true;
            self.emit(tab, |s| s.page, "Page.frameStartedLoading", json!({ "frameId": fid }));
            return;
        }
        let tr = self.track(tab);
        if tr.navigating && !req && live {
            tr.navigating = false;
            tr.loading = true;
            let old = tr.ctx;
            let worlds = tr.worlds.clone();
            self.ctxs.remove(&old);
            let ctx = self.new_ctx(tab);
            self.track(tab).ctx = ctx;
            self.track(tab).url = t.url().to_string();
            self.emit(tab, |s| s.runtime, "Runtime.executionContextDestroyed", json!({ "executionContextId": old }));
            self.emit(tab, |s| s.runtime, "Runtime.executionContextsCleared", json!({}));
            let frame = self.frame(app, tab);
            let loader = frame["loaderId"].clone();
            self.emit(tab, |s| s.page, "Page.frameNavigated", json!({ "frame": frame, "type": "Navigation" }));
            for name in ["init", "commit"] {
                self.emit(tab, |s| s.lifecycle, "Page.lifecycleEvent", json!({ "frameId": fid, "loaderId": loader, "name": name, "timestamp": ts }));
            }
            self.emit(tab, |s| s.dom, "DOM.documentUpdated", json!({}));
            self.emit(tab, |s| s.runtime, "Runtime.executionContextCreated", self.ctx_event(app, tab, ctx, None));
            for w in worlds {
                let id = self.new_ctx(tab);
                self.emit(tab, |s| s.runtime, "Runtime.executionContextCreated", self.ctx_event(app, tab, id, Some(&w)));
            }
            let info = self.target_info(app, tab);
            self.emit_browser("Target.targetInfoChanged", json!({ "targetInfo": info }));
            return;
        }
        let tr = self.track(tab);
        if tr.loading && !loading {
            tr.loading = false;
            let loader = tr.loader.clone();
            self.emit(tab, |s| s.page, "Page.domContentEventFired", json!({ "timestamp": ts }));
            self.emit(tab, |s| s.page, "Page.loadEventFired", json!({ "timestamp": ts }));
            for name in ["DOMContentLoaded", "load", "networkAlmostIdle", "networkIdle"] {
                self.emit(tab, |s| s.lifecycle, "Page.lifecycleEvent", json!({ "frameId": fid, "loaderId": loader, "name": name, "timestamp": ts }));
            }
            self.emit(tab, |s| s.page, "Page.frameStoppedLoading", json!({ "frameId": fid }));
            let info = self.target_info(app, tab);
            self.emit_browser("Target.targetInfoChanged", json!({ "targetInfo": info }));
        }
    }

    pub(super) fn page_reply(&mut self, id: u64, text: &str) {
        let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        // Events only: a watch channel (stays open). With a result or error: the call's reply.
        let done = v.get("result").is_some() || v.get("error").is_some() || v.is_null();
        let Some(r) = (if done { self.calls.remove(&id) } else { self.watch.get(&id).cloned() }) else { return };
        for e in v["events"].as_array().into_iter().flatten() {
            let mut m = json!({ "method": e[0], "params": e[1] });
            if !r.session.is_empty() {
                m["sessionId"] = json!(r.session);
            }
            self.send(r.conn, &m);
        }
        if !done || r.id.is_null() {
            return;
        }
        let res = match v.get("error") {
            Some(e) => Err(e.as_str().unwrap_or("error").to_string()),
            None => Ok(v.get("result").cloned().unwrap_or(json!({}))),
        };
        self.reply(r.conn, &r.session, &r.id, res);
    }

    /// Make tab `i`'s page live for a command: revive it if hibernated (in this or another
    /// process), reload it if it was never loaded here.
    pub(super) fn live(&mut self, app: &mut App, i: usize) -> Result<(), String> {
        app.tabs[i].last_active = Instant::now();
        match app.tabs[i].state {
            State::Asleep(_) => {
                if let Err(e) = app.wake(i) {
                    let url = app.tabs[i].url().to_string();
                    app.load(i, url, false);
                    return Err(format!("revive failed ({e}); reloading"));
                }
                Ok(())
            }
            State::Blank => {
                if app.tabs[i].doc_req.is_none() {
                    let url = app.tabs[i].url().to_string();
                    app.load(i, url, false);
                }
                Err("page is loading".into())
            }
            State::Live(_) if app.tabs[i].root().is_none() => Err("page is loading".into()),
            State::Live(_) => Ok(()),
            // Its process is started or revived; the command then goes there.
            State::Remote(_) => {
                app.remote_with(i, |tabs, j| tabs.ensure_live(j));
                Ok(())
            }
        }
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
