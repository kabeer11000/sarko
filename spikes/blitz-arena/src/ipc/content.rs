//! The content process: one tab, driven by its broker over `ipc` (tasks/process-model.md).
//!
//! It composes the engine's `App` with exactly one tab (statics slot 0, the tab in slot 1,
//! no chrome arena) and has no network of its own: a `net::Interceptor` answers every request
//! with a round trip to the broker. Input arrives as messages that map 1:1 onto App's input
//! API (input.rs); frames are painted on the CPU into the broker's shared section.

use super::os::{self, Owned, Section};
use super::{mods_from_bits, page_op, Msg};
use crate::arena::Hibernated;
use crate::common;
use crate::engine::*;
use crate::input::Mods;
use crate::net::{self, Interceptor, RequestInfo, Response, Verdict};
use crate::render::{Renderer, Want};
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The content process's tab id. Arena data stores it (TabNet), so a revived tab must keep it.
pub(crate) const TAB: u64 = 1;

/// The broker's answers to a request: parts of the body (`FetchPart`), then the end.
enum Answer {
    Part(Response),
    Done(Result<Response, String>),
}
type Waiting = Arc<Mutex<HashMap<u32, Sender<Answer>>>>;
/// Routes the Fetcher's requests to the broker (runs on Fetcher worker threads, outside arenas).
struct BrokerNet {
    tx: Arc<Mutex<File>>,
    /// Queued storage writes go first (a cookie set by script before a fetch must apply).
    calls: super::services::Calls,
    waiting: Waiting,
    next: AtomicU32,
}

impl BrokerNet {
    fn tell(&self, m: &Msg) -> bool {
        super::send(&mut *self.tx.lock().unwrap(), m).is_ok()
    }

    /// Have the broker answer `req`, giving `sink` the body as it comes.
    fn ask(&self, req: &mut RequestInfo, mut sink: Option<net::PartSink>) -> Verdict {
        // The broker drops a process that sends more (MAX_FRAME): fail the request instead.
        if req.body.as_ref().is_some_and(|b| b.len() > super::MAX_FRAME - (1 << 20)) {
            return Verdict::Block("request body too large for a content process".into());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (s, r) = channel();
        self.waiting.lock().unwrap().insert(id, s);
        let m = Msg::Fetch { id, url: req.url.clone(), method: req.method.clone(), kind: req.kind.into(), headers: req.headers.clone(), body: req.body.take() };
        self.calls.flush();
        if (sink.is_some() && !self.tell(&Msg::Stream { id, on: true })) || !self.tell(&m) {
            return Verdict::Block("broker gone".into());
        }
        let mut got: Option<Response> = None;
        let res = loop {
            match r.recv() {
                Ok(Answer::Part(p)) => {
                    let data = if let Some(h) = &mut got {
                        h.body.extend_from_slice(&p.body);
                        p.body
                    } else {
                        let data = p.body.clone();
                        got = Some(p);
                        data
                    };
                    let h = got.as_ref().expect("set above");
                    if sink.as_mut().is_some_and(|s| !s(&h.url, h.status, &h.content_type, &h.headers, &data)) {
                        self.waiting.lock().unwrap().remove(&id);
                        self.tell(&Msg::Stream { id, on: false });
                        return Verdict::Respond(Err("aborted".into()));
                    }
                }
                Ok(Answer::Done(res)) => break res.map(|r| got.unwrap_or(r)),
                Err(_) => return Verdict::Block("broker gone".into()),
            }
        };
        // The broker saved a download ("<marker><path>" or "<marker>!<error>"): the tab keeps
        // its page and reports it, as with an in-process download (forms/nav.rs).
        if let Err(e) = &res {
            if let Some(rest) = e.strip_prefix(net::DOWNLOADED) {
                let saved = match rest.strip_prefix('!') {
                    Some(err) => Err(err.to_string()),
                    None => Ok(std::path::PathBuf::from(rest)),
                };
                crate::forms::note_download(req.tab, req.req, saved);
                return Verdict::Respond(Err(net::DOWNLOADED.into()));
            }
        }
        Verdict::Respond(res)
    }
}

impl Interceptor for BrokerNet {
    fn before(&self, req: &mut RequestInfo) -> Verdict {
        self.ask(req, None)
    }
    fn before_streaming(&self, req: &mut RequestInfo, sink: net::PartSink) -> Verdict {
        self.ask(req, Some(sink))
    }
    fn is_download(&self, _: &RequestInfo, _: &net::Head) -> bool {
        false
    }
    fn download(&self, _: &RequestInfo, _: net::Head, _: &mut dyn std::io::Read) {}
    fn after(&self, _: &RequestInfo, _: &Result<Response, String>) {}
}

/// How long the broker leaves a spare alone before it sets scripts up: not while the tab that took
/// the last spare starts to load, nor at every step of a window resize.
const WARM_AFTER: Duration = Duration::from_millis(500);

pub const PROBE_SIBLING: &str = "sarko-probe-sibling.txt";

/// What a sandboxed process can still do (SARKO_PROBE=1): user files, registry (Windows),
/// network, processes. `confined` = what `os::lockdown` applied (Linux). tasks/sandbox.md.
fn probe(confined: &str) -> String {
    if std::env::var_os("SARKO_PROBE").is_none() {
        return String::new();
    }
    let home = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default();
    let home = Path::new(&home);
    let w_home = std::fs::write(home.join("sarko-probe.tmp"), b"x").is_ok();
    let _ = std::fs::remove_file(home.join("sarko-probe.tmp"));
    let w_temp = std::fs::write(std::env::temp_dir().join("sarko-probe.tmp"), b"x").is_ok();
    let _ = std::fs::remove_file(std::env::temp_dir().join("sarko-probe.tmp"));
    let tcp = "1.1.1.1:443".parse().ok().is_some_and(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_secs(2)).is_ok());
    let dns = std::net::ToSocketAddrs::to_socket_addrs(&("example.com", 443)).is_ok();
    let spawn = std::process::Command::new(if cfg!(windows) { "cmd.exe" } else { "/bin/true" }).arg(if cfg!(windows) { "/c" } else { "" }).status().is_ok();
    let mut checks = vec![
        ("write home", w_home),
        ("list home", std::fs::read_dir(home).is_ok()),
        ("list Documents", std::fs::read_dir(home.join("Documents")).is_ok()),
        ("write temp", w_temp),
        ("tcp connect", tcp),
        ("dns", dns),
        ("start process", spawn),
    ];
    // The folder of the exe: a portable build sits among the user's own files. SIBLING is
    // the file sarko_content --selftest puts there.
    let beside = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
    checks.push(("list exe folder", std::fs::read_dir(&beside).is_ok()));
    checks.push(("read beside exe", std::fs::read(beside.join(PROBE_SIBLING)).is_ok()));
    checks.extend(os::probe_os());
    let list: Vec<String> = checks.iter().map(|(what, ok)| format!("{what} {}", if *ok { "ALLOWED" } else { "denied" })).collect();
    // Snapshots need the exe at its linked base and its metadata readable (arena build_id).
    let meta = std::env::current_exe().ok().and_then(|p| std::fs::metadata(p).ok()).is_some();
    format!("{}; exe base {:#x}, exe metadata {}{}{confined}", list.join(", "), crate::common::exe_base(), if meta { "readable" } else { "UNREADABLE" }, if confined.is_empty() { "" } else { "; " })
}

/// What the broker last heard about the tab; a `State` goes out when it changes.
#[derive(PartialEq, Default)]
struct Seen {
    url: String,
    title: String,
    loading: bool,
    history: Vec<String>,
    hist: usize,
    hover: String,
    cursor: String,
}

struct Proc {
    app: App,
    section: Section,
    /// render_content wants a buffer with the chrome rows; the renderer ignores it.
    scratch: Vec<u32>,
    /// Modifiers of the last pointer press: Ctrl+click opens links in a new tab.
    mods: Mods,
    /// Last pointer position (window coordinates), for hover after scrolling.
    pointer: Option<(f32, f32)>,
    scroll: f64,
    /// Pointer moves and wheel turns (a `PointerMove`, then a `Wheel`) not given to the page yet, and
    /// when it last got some: like other browsers, about one of each per frame, however fast the
    /// mouse reports. Each runs the page's handlers, a hit test and often layout.
    moved: Option<Msg>,
    turned: Option<Msg>,
    merged: Instant,
    dirty_sent: bool,
    /// The renderer not in use: the CPU one while the broker asks for scenes, or the recorder.
    other: Option<Renderer>,
    scene_tx: super::scene::Tx,
    /// A frame's scene did not fit the section: pixels from then on (ponytail: per process;
    /// sending big images over the pipe instead would keep the GPU path).
    scene_too_big: bool,
    /// A navigation or stop was taken: the old page's scripts stay short (js::LEAVING) until
    /// the next document arrives.
    leaving: bool,
    /// A navigation was taken and no State has gone out since.
    unanswered: bool,
    /// The broker's device scale (page_op::SCALE).
    dpr: f64,
    /// Where a frame due only to CSS animations paints, until the broker asks for it.
    anim: Option<crate::anim::damage::Damage>,
    /// The broker holds this page as layers, without videos; and the parts of the last animation
    /// frame over it (render_layers.rs `scene_hash`).
    layered: bool,
    parts: Option<[u64; 3]>,
    /// Wheel turns and key presses received (`Msg::Took`).
    turns: u32,
    /// CSS px of scroll applied that the broker's render thread showed first (`Msg::Alone`).
    got: f64,
    /// Index of the current find-in-page match (doc_query.rs `find`).
    found: usize,
    /// Started by the first DevTools command (devtools/remote.rs).
    devtools: Option<crate::devtools::remote::Page>,
    /// Messages from other tabs, until the document can take them (src/popups).
    posts: Vec<crate::popups::Post>,
}

/// `sarko_content --content <pipe-in> <pipe-out> <section> <w> <h> <seed> <section bytes> <decoders>`
pub fn main(a: &[String], top: usize) {
    let t0 = Instant::now();
    os::quiet_crashes();
    crate::arena::stats::set_failed(crate::logging::fault::out_of_memory);
    if std::env::var_os("SARKO_ARENA_STATS").is_some() {
        crate::arena::stats::enable();
    }
    let num = |i: usize| {
        a.get(i).and_then(|s| s.parse::<u64>().ok()).unwrap_or_else(|| {
            log::error!(target: "process", "bad --content arguments");
            std::process::exit(2)
        })
    };
    let (w, h) = (num(3) as u32, num(4) as u32);
    // The broker passed these inherited handles for us alone.
    let tx = Arc::new(Mutex::new(os::into_file(Owned(num(1) as usize as _))));
    let mut from = os::into_file(Owned(num(0) as usize as _));
    let section = Section::map(Owned(num(2) as usize as _), num(6) as usize).unwrap_or_else(|e| {
        log::error!(target: "process", "frame section: {e}");
        std::process::exit(2)
    });

    // The shell's decoder probe (media::installed_mask); absent from an older broker.
    if let Some(mask) = a.get(7).and_then(|s| s.parse().ok()) {
        crate::media::preset_installed(mask);
    }
    string_cache::set_dynamic_set_locator(atom_locator);
    assert!(foldhash::set_global_seed(num(5)), "hash seed already set");
    let files = common::pack::map();
    let fonts = files.len() as u32;
    let statics = prewarm(&files);
    // vello_cpu's glyph atlas costs about 65 MB private per process (process-model.md); with
    // one process per tab that is the largest per-tab cost, so it is off unless asked for.
    if std::env::var_os("SARKO_GLYPH_CACHE").is_none() {
        // Safety: no other thread exists yet (the pipe reader and Fetcher threads start later).
        unsafe { std::env::set_var("SARKO_GLYPH_CACHE", "0") };
    }
    // The job (Windows) blocks the OS clipboard and win32k lockdown would fault on user32:
    // the broker's clipboard is used (ipc/services.rs; the process-local one until then).
    crate::input::use_fake_clipboard();
    let want = if std::env::var("SARKO_RENDER").is_ok_and(|v| v == "gpu") { Want::Gpu } else { Want::Cpu };
    let renderer = Renderer::offscreen(want, w, h + top as u32);
    let backend = renderer.backend().to_string();
    let mut app = App::new(files, crate::common::statics_fp(&statics), Default::default(), w as usize, h as usize + top);
    app.set_insets(crate::api::Insets { top, bottom: 0 });
    app.chrome_painted(); // no host UI in this process to repaint
    app.invalidate_content();
    app.next_tab = TAB;
    app.set_renderer(Some(renderer));
    app.set_idle_after(Duration::from_secs(u64::MAX / 4));
    // Storage, clipboard and file picks go to the broker (ipc/services.rs).
    let calls = super::services::Calls::new(tx.clone());
    calls.install();
    let waiting: Waiting = Arc::default();
    app.fetcher.set_interceptor(Some(Arc::new(BrokerNet { tx: tx.clone(), calls: calls.clone(), waiting: waiting.clone(), next: AtomicU32::new(1) })));
    // Messages for the loop, and what ends its sleep.
    let (mtx, mrx) = channel::<Msg>();
    let bell = Arc::new(super::bell::Bell::new());
    let b = bell.clone();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || b.ring());
    calls.set_waker(wake.clone());
    app.fetcher.set_waker(Some(wake.clone())); // sockets, workers (web::post)
    let reader_calls = calls.clone();
    std::thread::spawn(move || loop {
        match super::recv_broker(&mut from) {
            Ok(Some(Msg::FetchDone { id, res })) => {
                if let Some(s) = waiting.lock().unwrap().remove(&id) {
                    let _ = s.send(Answer::Done(res));
                }
            }
            Ok(Some(Msg::FetchPart { id, part })) => {
                if let Some(s) = waiting.lock().unwrap().get(&id) {
                    let _ = s.send(Answer::Part(part));
                }
            }
            Ok(Some(Msg::CallDone { id, res })) => reader_calls.done(id, res),
            Ok(Some(Msg::LsChanged { origin, op, key, value })) => super::services::Calls::ls_changed(&origin, op, &key, &value),
            Ok(Some(Msg::CookiesChanged)) => super::services::Calls::cookies_changed(),
            Ok(Some(m)) => {
                // The user is leaving or stopping this page: a script holding the thread must
                // not make them wait for the watchdog (js::LEAVING). After the send, so the
                // loop finds the message as soon as the script is gone.
                let leaving = matches!(m, Msg::Navigate { .. } | Msg::Go { .. } | Msg::Page { op: page_op::STOP | page_op::RELOAD_HARD, .. });
                let _ = mtx.send(m);
                wake();
                if leaving {
                    crate::js::LEAVING.store(true, Ordering::Relaxed);
                }
            }
            // Broker gone: nothing left to serve.
            _ => std::process::exit(0),
        }
    });
    let reply = |m: Msg| {
        calls.flush();
        if super::send(&mut *tx.lock().unwrap(), &m).is_err() {
            std::process::exit(0);
        }
    };
    let init_us = t0.elapsed().as_micros() as u64;
    // Init is done (fonts mapped, statics prewarmed, SpiderMonkey's layout cache written):
    // from here on the process runs page code, fully confined.
    let confined = os::lockdown();
    reply(Msg::Hello { proto: super::IPC_PROTO, engine: crate::arena::build_id(), features: super::FEATURES.iter().map(|f| f.to_string()).collect() });
    reply(Msg::Ready { backend, fonts, init_us, probe: probe(&confined) });

    let scratch = vec![0u32; app.w * app.insets.top];
    let mut p = Proc { app, section, scratch, mods: Mods::default(), pointer: None, scroll: 0.0, moved: None, turned: None, merged: Instant::now(), dirty_sent: false, other: None, scene_tx: Default::default(), scene_too_big: false, leaving: false, unanswered: false, dpr: 1.0, anim: None, layered: false, parts: None, turns: 0, got: 0.0, found: 0, devtools: None, posts: Vec::new() };
    p.app.split_animation_frames(); // paced below, as browser.rs does
    let mut next_anim = 0.0;
    let mut seen = Seen::default();
    let mut took = 0;
    // A spare: when the broker last wrote, until scripts are set up for its tab (preboot.rs).
    let mut heard = Some(Instant::now());
    loop {
        let app = &p.app;
        let busy = p.busy() || !p.posts.is_empty();
        // Sleep until the next timer / animation frame (or a message); idle pages cost nothing.
        let anim = (app.anim_frames.due && !app.content_dirty && app.visible).then_some(next_anim);
        let due = app.next_js_due().into_iter().chain(anim).reduce(f64::min).map(|d| Duration::from_secs_f64((d - crate::jsdom::now_ms()).max(0.0) / 1000.0));
        let warm = heard.filter(|_| p.app.tabs.is_empty()).map(|t| WARM_AFTER.saturating_sub(t.elapsed()));
        let due = p.input_due().into_iter().chain(due).chain(warm).min();
        let mut next = mrx.try_recv().ok();
        if next.is_none() {
            match (busy, due) {
                (true, d) => bell.wait(Some(d.map_or(Duration::from_millis(5), |d| d.min(Duration::from_millis(5))))),
                (false, d) if d != Some(Duration::ZERO) => bell.wait(d),
                _ => {}
            }
        }
        // All that is here, not one per turn: a turn can take long while a page loads, and each
        // finished request leaves a wake-up, so input would wait for one turn per request. But one
        // input event per turn: a key needs the caret, layout and focus the click before it left.
        loop {
            if let Some(m) = next.take() {
                heard = Some(Instant::now());
                let input = matches!(m, Msg::PointerDown { .. } | Msg::PointerUp { .. } | Msg::KeyDown { .. } | Msg::KeyUp { .. } | Msg::Text { .. });
                p.take(m, &reply);
                if input {
                    break;
                }
            }
            match mrx.try_recv() {
                Ok(m) => next = Some(m),
                Err(_) => break,
            }
        }
        if p.input_due() == Some(Duration::ZERO) {
            p.flush_input(&reply);
        }
        if p.turned.is_none() && took != p.turns {
            took = p.turns;
            reply(Msg::Took { n: took });
        }
        if p.app.tabs.is_empty() {
            if heard.is_some_and(|t| t.elapsed() >= WARM_AFTER) {
                heard = None;
                crate::preboot::warm(&mut p.app);
            }
            continue;
        }
        p.app.pump_network();
        p.app.tick_js();
        if p.leaving && p.app.tabs[0].doc_req.is_none() {
            p.leaving = false;
            crate::js::LEAVING.store(false, Ordering::Relaxed);
        }
        p.app.tick_input();
        p.after_input(&reply);
        for (window, req) in std::mem::take(&mut *crate::popups::WINDOWS.lock().unwrap()) {
            reply(Msg::OpenWindow { window, url: req.url, method: req.method, content_type: req.content_type, body: req.body });
        }
        p.deliver_posts();
        for (conn, text) in p.devtools.as_mut().map(|d| d.drain()).unwrap_or_default() {
            reply(Msg::CdpOut { conn, text });
        }
        // Titles are otherwise refreshed by painting, and a background tab is not painted.
        p.app.refresh_title(0);
        // Fresh, not the `busy` from before the pump: when the last load just finished, this
        // State is the only `loading: false` the broker gets before the loop sleeps.
        let s = p.seen();
        // A navigation is always answered: one that is over already (a quick download, a
        // blocked URL) leaves the state as it was, but the broker shows the tab as loading.
        if std::mem::take(&mut p.unanswered) || s != seen {
            // Before the State that ends the load: the broker picks the tab's icon then.
            if !s.loading && (s.url != seen.url || seen.loading) {
                let t = &p.app.tabs[0];
                if let (Some(a), Some(r)) = (t.arena(), t.root()) {
                    let text = a.enter(|| crate::doc_query::icon_link(&r.doc)).unwrap_or_default();
                    reply(Msg::PageData { op: page_op::ICON, flag: false, text });
                }
            }
            seen = s;
            reply(Msg::State { url: seen.url.clone(), title: seen.title.clone(), loading: seen.loading, history: seen.history.clone(), hist: seen.hist as u32, hover: seen.hover.clone(), cursor: seen.cursor.clone() });
        }
        // CSS animations. ponytail: only `calm` ones run slower; browser.rs also slows endless ones
        // that move less than can be seen (anim/throttle.rs), which needs the compositor's motion.
        let now = crate::jsdom::now_ms();
        if p.app.anim_frames.due && !p.app.content_dirty && !p.dirty_sent && p.app.visible && now >= next_anim {
            p.app.chrome_dirty = false; // there is none here, and it means a whole frame
            p.app.take_animation_frame();
            // Sent like that unless the page changes before the broker asks (`Render`).
            p.anim = p.app.anim_frames.partial.take().filter(|_| p.layered);
            if p.anim.is_some() {
                p.app.content_dirty = false;
                p.dirty_sent = true;
                reply(Msg::Dirty);
            }
            let period = crate::vsync::period_ms();
            next_anim = now + if p.app.anim_frames.calm { period.max(1000.0 / crate::anim::damage::CALM_FPS) } else { period };
        }
        if p.app.content_dirty && !p.dirty_sent && !p.app.hold_paint() {
            p.dirty_sent = true;
            crate::vsync::hold(now);
            reply(Msg::Dirty);
        }
        calls.flush(); // storage writes of this turn
    }
}

impl Proc {
    /// `handle`, but for the input that is merged.
    fn take(&mut self, m: Msg, reply: &impl Fn(Msg)) {
        self.turns = self.turns.wrapping_add(matches!(m, Msg::Wheel { .. } | Msg::KeyDown { .. }) as u32);
        match (m, &mut self.turned) {
            (m @ Msg::PointerMove { .. }, _) => self.moved = Some(m),
            (Msg::Wheel { x, y, dy }, Some(Msg::Wheel { x: x0, y: y0, dy: sum })) if (x, y) == (*x0, *y0) => *sum += dy,
            (m, _) => {
                // The rest finds the page as the user left it; a frame need not wait for that.
                if !matches!(m, Msg::Render { .. }) {
                    self.flush_input(reply);
                }
                match m {
                    Msg::Wheel { .. } => self.turned = Some(m),
                    m => self.handle(m, reply),
                }
            }
        }
    }

    /// How long the merged input still waits. Less than a frame, so that every frame has some.
    fn input_due(&self) -> Option<Duration> {
        let every = Duration::from_secs_f64(crate::vsync::period_ms() * 0.75 / 1000.0);
        (self.moved.is_some() || self.turned.is_some()).then(|| every.saturating_sub(self.merged.elapsed()))
    }

    fn flush_input(&mut self, reply: &impl Fn(Msg)) {
        if self.input_due().is_some() {
            self.merged = Instant::now(); // before: the page's own time counts
        }
        for m in [self.moved.take(), self.turned.take()].into_iter().flatten() {
            self.handle(m, reply);
        }
    }

    fn deliver_posts(&mut self) {
        let app = &mut self.app;
        // In order: a later message waits behind one that cannot go yet.
        while let Some(post) = self.posts.first() {
            if app.tabs.is_empty() || !crate::popups::deliver_local(app, 0, post) {
                break;
            }
            self.posts.remove(0);
        }
    }

    /// Network work in flight (documents, sub-resources, scripts, page fetches).
    fn busy(&self) -> bool {
        let app = &self.app;
        app.tabs.iter().any(|t| t.doc_req.is_some() || t.pending > 0)
            || !app.script_reqs.is_empty()
            || !app.js_fetch_reqs.is_empty()
            || !QUEUE.lock().unwrap().is_empty()
    }

    fn seen(&self) -> Seen {
        let t = &self.app.tabs[0];
        Seen {
            url: t.url().to_string(),
            title: t.title.clone(),
            // What the shell shows as loading, as for a local tab. Not the page's own fetch()es
            // (`busy`): a polling page never ends those, and would never load or hibernate. Nor
            // what a page goes on to load after its load event (devtools/cdp.rs `lifecycle`).
            loading: t.doc_req.is_some() || ((t.pending > 0 || self.app.script_reqs.values().any(|s| s.0 == t.id)) && !t.root().is_some_and(|r| r.js.load_fired())),
            history: t.history.clone(),
            hist: t.hist,
            hover: self.app.hover_link().unwrap_or_default(),
            cursor: self.app.cursor().name().to_string(),
        }
    }

    /// Navigations the page asked for (links, forms) and hover after scrolling.
    fn after_input(&mut self, reply: &impl Fn(Msg)) {
        if let Some((_, url)) = self.app.take_navigation() {
            if self.mods.ctrl {
                reply(Msg::OpenTab { url });
            } else {
                self.app.load(0, url, true);
            }
        }
        let scroll = self.app.tabs[0].root().map_or(0.0, |r| r.scroll);
        if scroll != self.scroll {
            self.scroll = scroll;
            if let Some((x, y)) = self.pointer {
                self.app.pointer_move(x, y, Mods::default());
            }
        }
    }

    /// Record scenes for the broker's GPU (`scene`) or raster pixels on the CPU.
    fn use_scene(&mut self, scene: bool) {
        let recording = self.app.renderer.as_ref().is_some_and(|r| r.scene().is_some());
        if scene == recording {
            return;
        }
        let (w, h) = (self.app.w as u32, self.app.h as u32);
        let r = self.other.take().unwrap_or_else(|| if scene { Renderer::recorder(w, h) } else { Renderer::offscreen(Want::Cpu, w, h) });
        self.other = self.app.renderer.replace(r);
        self.rescale(if scene { self.dpr } else { self.pixel_scale() });
    }

    /// The scale of frames sent as pixels: the window's, or 1 when the section cannot hold that.
    fn pixel_scale(&self) -> f64 {
        let px = self.app.w as f64 * self.dpr * self.app.h as f64 * self.dpr;
        if px * 4.0 <= self.section.len as f64 { self.dpr } else { 1.0 }
    }

    /// Pixel frames need the WebGL canvases' pixels, which the broker has.
    fn pull_canvases(&mut self) {
        let t = &self.app.tabs[0];
        if let (Some(a), Some(r)) = (t.arena(), t.root()) {
            let r: *mut Root = r;
            a.enter(|| crate::gpu::pull_canvases(r));
        }
    }

    /// Give the renderer in use `scale`, at the view's size in device pixels.
    fn rescale(&mut self, scale: f64) {
        let (w, h) = (self.app.w as f64, self.app.h as f64);
        let Some(r) = self.app.renderer.as_mut() else { return };
        r.set_scale(scale);
        r.resize((w * scale).round() as u32, (h * scale).round() as u32);
        self.app.content_dirty = true;
    }

    fn scroll_page(&mut self, k: f64) {
        let vh = self.app.view().1 as f64;
        self.app.scroll_by(vh * k);
    }

    fn handle(&mut self, m: Msg, reply: &impl Fn(Msg)) {
        let err = |text: String| reply(Msg::Error { text });
        let app = &mut self.app;
        let live = !app.tabs.is_empty();
        match m {
            Msg::Open { url, dir } if !live => {
                app.dir = dir.into();
                app.new_tab(&url);
            }
            Msg::Navigate { url } if live => {
                (self.leaving, self.unanswered) = (true, true);
                app.load(0, normalize_url(&url), true)
            }
            Msg::Revive { file, history, hist } if !live && (hist as usize) < history.len() => {
                let t0 = Instant::now();
                app.warm = None; // it may hold the snapshot's slot
                let a = match os::take_file(file).and_then(Hibernated::revive_from_rw) {
                    Ok(a) => a,
                    Err(e) => return err(format!("revive: {e}")),
                };
                let title = history[hist as usize].clone();
                app.tabs.push(Tab { id: TAB, state: State::Blank, history, hist: hist as usize, title, doc_req: None, pending: 0, note: String::new(), last_active: Instant::now(), load: Default::default() });
                match app.adopt(0, a, t0) {
                    Ok(_) => reply(Msg::Revived { us: t0.elapsed().as_micros() as u64 }),
                    Err(e) => {
                        app.tabs.clear();
                        err(format!("revive: {e}"))
                    }
                }
            }
            Msg::PointerMove { x, y, mods } if live => {
                self.pointer = Some((x, y));
                app.pointer_move(x, y, mods_from_bits(mods));
            }
            Msg::PointerDown { x, y, button, mods } if live => {
                self.mods = mods_from_bits(mods);
                app.pointer_down(x, y, button, self.mods);
                // Middle click on a link: a background tab.
                if button == 1 {
                    if let Some(url) = app.link_at(x, y) {
                        reply(Msg::OpenTab { url });
                    }
                }
            }
            Msg::PointerUp { x, y, button, mods } if live => app.pointer_up(x, y, button, mods_from_bits(mods)),
            Msg::PointerLeave if live => {
                self.pointer = None;
                app.pointer_leave();
            }
            Msg::Wheel { x, y, dy } if live => app.wheel(x, y, 0.0, dy as f64),
            // As browser.rs does for a page of its own.
            Msg::Alone { x, y, wheel, view, forced } if live => {
                if view != 0.0 {
                    app.scroll_by(view);
                }
                if wheel != 0.0 {
                    let before = app.scroll_pos(0);
                    app.wheel(x, y, 0.0, wheel);
                    if forced && app.scroll_pos(0) == before {
                        app.scroll_by(wheel);
                    }
                }
                self.got += wheel + view;
                app.content_dirty = true; // a frame must say it is applied, whether or not it moved
            }
            Msg::OsDrag { kind, x, y, mods, files, text } if live => {
                crate::dnd::os_push(crate::dnd::os_event(kind, x, y, mods_from_bits(mods), files, text));
                crate::dnd::os_tick(app);
                reply(Msg::DragOp { op: crate::dnd::OS_OP.load(std::sync::atomic::Ordering::Relaxed) });
            }
            Msg::KeyDown { key, code, mods } if live => {
                if !app.key_down(&key, &code, mods_from_bits(mods)) && mods & super::KEY_SHOWN == 0 {
                    // The shell's scrolling keys, when the page did not take the key.
                    match key.as_str() {
                        "ArrowDown" => app.scroll_by(40.0),
                        "ArrowUp" => app.scroll_by(-40.0),
                        "PageDown" => self.scroll_page(0.9),
                        "PageUp" => self.scroll_page(-0.9),
                        "Home" => app.scroll_by(-1e9),
                        "End" => app.scroll_by(1e9),
                        _ => {}
                    }
                }
            }
            Msg::KeyUp { key, code, mods } if live => app.key_up(&key, &code, mods_from_bits(mods)),
            Msg::Text { text, mods } if live => {
                if !app.text_input(&text) && text == " " {
                    self.scroll_page(if mods_from_bits(mods).shift { -0.9 } else { 0.9 });
                }
            }
            Msg::Resize { w, h } => {
                if w as usize * h as usize > self.section.len / 4 || w == 0 || h == 0 {
                    return err(format!("resize {w}x{h}: larger than the frame section"));
                }
                app.w = w as usize;
                app.h = h as usize + app.insets.top;
                self.scratch = vec![0; app.w * app.insets.top];
                if let Some(r) = app.renderer.as_mut() {
                    let s = r.scale();
                    r.resize((w as f64 * s).round() as u32, (app.h as f64 * s).round() as u32);
                }
                app.content_dirty = true;
            }
            // The shell's traversal: back/forward revives kept pages (bfcache), 0 reloads.
            Msg::Go { delta } if live => {
                self.leaving = true;
                app.go(0, delta as isize)
            }
            // Also to a spare, which has no page yet: the page it gets starts at this scale.
            Msg::Page { op: page_op::SCALE, n, .. } => {
                self.dpr = (n as f64).clamp(0.5, 5.0);
                self.rescale(self.dpr);
            }
            Msg::Page { op, n, text } if live => match op {
                page_op::STOP => {
                    self.leaving = true;
                    app.stop(0)
                }
                page_op::RELOAD_HARD => {
                    self.leaving = true;
                    app.reload_hard(0)
                }
                page_op::ZOOM => {
                    app.overrides.zoom.insert(TAB, n.clamp(0.25, 5.0));
                    app.content_dirty = true;
                }
                page_op::FIND => {
                    let (count, index) = app.find(0, &text, self.found, n as isize);
                    self.found = index;
                    reply(Msg::Found { count: count as u32, index: index as u32 });
                }
                page_op::FIND_CLOSE => {
                    self.found = 0;
                    app.find_clear(0);
                }
                page_op::CONTEXT => {
                    let (text, flag) = app.selection();
                    reply(Msg::PageData { op, flag, text });
                }
                page_op::SOURCE => {
                    let mut text = crate::doc_query::html(&app.tabs[0]).unwrap_or_default();
                    // ponytail: a longer document is cut to fit one message; chunk it if one matters.
                    let mut end = text.len().min(crate::ipc::MAX_FRAME / 2);
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    text.truncate(end);
                    reply(Msg::PageData { op, flag: false, text });
                }
                page_op::EVAL => {
                    let text = crate::forms::selftest::eval(app, &text);
                    reply(Msg::PageData { op, flag: false, text });
                }
                _ => {}
            },
            // Also before the page (ipc/tabs.rs): its first requests are then seen.
            Msg::Cdp { conn, session, text } => {
                if self.devtools.is_none() {
                    self.devtools = crate::devtools::remote::Page::new(app);
                }
                if conn != crate::devtools::remote::EVENTS {
                    app.warm = None; // may change what the boot scripts read (user agent)
                }
                if let Some(d) = self.devtools.as_mut() {
                    d.command(app, conn, &session, &text);
                }
            }
            Msg::Popup { frame, from, origin, target, data, bytes } if live => self.posts.push(crate::popups::Post { frame, from, origin, target, data, bytes }),
            Msg::Render { scene } if live => {
                let t0 = Instant::now();
                let scene = scene && !self.scene_too_big;
                self.use_scene(scene);
                if !scene {
                    self.pull_canvases();
                }
                let anim = self.anim.take();
                let app = &mut self.app;
                app.anim_frames.partial = anim.filter(|_| scene && self.layered && !app.content_dirty);
                app.content_dirty = false; // before: the paint may ask for another
                app.render_content(&mut self.scratch);
                self.dirty_sent = false;
                crate::vsync::hold(0.0);
                let (w, h) = (app.w, app.h - app.insets.top);
                if scene {
                    let r = app.renderer.as_mut().expect("recorder");
                    // Safety: the section stays mapped while self lives, and the broker reads it
                    // only after `Frame` (one Render in flight).
                    let out = unsafe { std::slice::from_raw_parts_mut(self.section.ptr, self.section.len) };
                    // Recorded at device scale; sent in CSS px, which the broker scales.
                    let s = r.scale();
                    let to_css = vello::kurbo::Affine::scale(1.0 / s);
                    let css = |scene: &vello::Scene| {
                        let mut css = vello::Scene::new();
                        css.append(scene, Some(to_css));
                        css
                    };
                    if let Some(a) = r.take_anim() {
                        let parts = a.hashes();
                        let held = self.parts.unwrap_or_default();
                        let n = self.scene_tx.encode_anim(&a, std::array::from_fn(|i| self.parts.is_some() && held[i] == parts[i]), w as u32, h as u32, out);
                        r.present();
                        if let Some(n) = n {
                            self.parts = Some(parts);
                            return reply(Msg::Frame { w: w as u32, h: h as u32, us: t0.elapsed().as_micros() as u64, scene: n as u32 });
                        }
                        return err("an animated element does not fit the section".into());
                    }
                    let (jobs, keeps) = r.take_filters();
                    let page = r.take_page();
                    self.parts = None;
                    self.layered = page.as_ref().is_some_and(|p| !p.items.iter().any(|i| matches!(i.body, crate::render_layers::Body::Video { .. })));
                    let layers = page.is_some();
                    let n = self.scene_tx.encode_filters(&jobs, &keeps, out).and_then(|at| {
                        let out = &mut out[at..];
                        if let Some(page) = page {
                            return Some(at + self.scene_tx.encode_page(&page, w as u32, h as u32, out)?);
                        }
                        let n = match r.take_video_parts() {
                        Some((base, mut overs)) => {
                            for o in &mut overs {
                                o.rect = to_css.transform_rect_bbox(o.rect);
                                (o.cov, o.above) = (css(&o.cov), css(&o.above));
                            }
                            self.scene_tx.encode_cut(&css(&base), &overs, w as u32, h as u32, out)
                        }
                        None => r.scene().and_then(|scene| {
                            if s == 1.0 {
                                return self.scene_tx.encode(scene, w as u32, h as u32, out);
                            }
                            self.scene_tx.encode(&css(scene), w as u32, h as u32, out)
                        }),
                        };
                        Some(at + n?)
                    });
                    r.present();
                    if let Some(n) = n {
                        let moves = if layers { crate::offthread::page(app, None, 0.0) } else { Err("no-layers") };
                        reply(crate::offthread::Page::tell(&moves, self.got, app));
                        return reply(Msg::Frame { w: w as u32, h: h as u32, us: t0.elapsed().as_micros() as u64, scene: n as u32 });
                    }
                    log::warn!(target: "process", "a frame's scene does not fit the {} MB section; CPU raster from now on", self.section.len >> 20);
                    self.scene_too_big = true;
                    self.use_scene(false);
                    self.pull_canvases();
                    self.app.render_content(&mut self.scratch);
                }
                (self.parts, self.layered) = (None, false);
                let s = self.pixel_scale();
                if self.app.renderer.as_ref().is_some_and(|r| r.scale() != s) {
                    self.rescale(s);
                }
                let app = &mut self.app;
                if app.content_dirty {
                    app.render_content(&mut self.scratch);
                    app.content_dirty = false;
                }
                let Some(frame) = app.renderer.as_mut().and_then(|r| r.present()) else { return err("no frame".into()) };
                // Device pixels; the broker knows the scale from the size (remote.rs).
                let px = |v: usize| (v as f64 * s).round() as usize;
                let (top, w) = (px(app.insets.top), px(app.w));
                let h = px(app.h) - top;
                if w * h * 4 > self.section.len || frame.len() < (top + h) * w {
                    return err("the frame does not fit its section".into());
                }
                // Safety: w * h pixels fit in the section (checked above), mapped while self lives.
                let out = unsafe { std::slice::from_raw_parts_mut(self.section.ptr as *mut u32, w * h) };
                out.copy_from_slice(&frame[top * w..(top + h) * w]);
                reply(crate::offthread::Page::tell(&Err("no-layers"), self.got, app));
                reply(Msg::Frame { w: w as u32, h: h as u32, us: t0.elapsed().as_micros() as u64, scene: 0 });
            }
            Msg::Hibernate { durable, file } if live => {
                let t0 = Instant::now();
                let f = match os::take_file(file) {
                    Ok(f) => f,
                    Err(e) => return err(format!("hibernate: {e}")),
                };
                app.exiting = durable;
                // A hidden tab gives up its open fetches to sleep, as `App::auto_sleep` does.
                if !app.visible && app.tabs[0].pending == 0 {
                    app.drop_requests(0);
                }
                match app.sleep_to(0, Some(f)) {
                    Ok((_, bytes, in_place)) => {
                        let t = &app.tabs[0];
                        reply(Msg::Hibernated { history: t.history.clone(), hist: t.hist as u32, bytes: bytes as u64, us: t0.elapsed().as_micros() as u64, in_place });
                        // The snapshot is the tab now: the process ends and its memory goes back to the OS.
                        std::process::exit(0);
                    }
                    Err(e) => err(e),
                }
            }
            Msg::Visible { visible } => app.visible = visible,
            // Safety: deliberate fault for the crash isolation test.
            Msg::Crash => unsafe { std::ptr::null_mut::<u8>().write_volatile(1) },
            // No page to scroll, but counted: the broker would wait for it forever.
            Msg::Alone { wheel, view, .. } => self.got += wheel + view,
            // Input for a tab that is not there yet (or no longer): nothing to do.
            Msg::PointerMove { .. } | Msg::PointerDown { .. } | Msg::PointerUp { .. } | Msg::PointerLeave | Msg::Wheel { .. } | Msg::KeyDown { .. } | Msg::KeyUp { .. } | Msg::Text { .. } | Msg::Go { .. } | Msg::Page { .. } | Msg::Popup { .. } => {}
            Msg::Unknown { .. } => {} // from a newer broker: it checks FEATURES before relying on one
            _ => err("unexpected message".into()),
        }
    }
}
