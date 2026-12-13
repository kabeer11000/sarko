//! The tab engine: tabs as hibernatable arenas holding Blitz documents, network glue,
//! session save/restore, shared statics. Used by the browser shell and the embedding host.

#![allow(clippy::too_many_arguments)]
use anyrender::render_to_buffer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use crate::arena::{self, Arena, Hibernated};
use crate::{common, net};
use blitz_dom::{local_name, BaseDocument, DocumentConfig, NodeId};
use blitz_html::HtmlDocument;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::{ColorScheme, Viewport};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};


pub const CHROME_H: usize = 94;
pub const HOME: &str = "about:blitz";

pub type Files = Vec<(&'static str, &'static [u8])>;

// ---------------------------------------------------------------------------------------
// Network glue. The provider lives inside the tab arena (Blitz stores it in the document),
// so it holds nothing but the tab id. Requests are queued globally on the system heap; the
// main thread delivers bytes to Blitz's handler inside the tab arena.

pub struct PendingFetch {
    tab: u64,
    url: String,
    headers: Vec<(String, String)>,
    kind: crate::loading::Kind,
    handler: Box<dyn NetHandler>,
}

pub static QUEUE: Mutex<Vec<PendingFetch>> = Mutex::new(Vec::new());

pub struct TabNet(pub u64);

impl NetProvider for TabNet {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let tab = self.0;
        arena::outside(|| {
            let url = request.url.to_string();
            // Blitz sets e.g. accept: text/css for stylesheets.
            let mut headers = request.headers.iter().filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned()))).collect();
            let kind = crate::loading::classify(&url, &mut headers);
            QUEUE.lock().unwrap().push(PendingFetch { tab, url, headers, kind, handler });
        });
    }
}

// ---------------------------------------------------------------------------------------

pub struct Root {
    pub doc: HtmlDocument,
    pub scroll: f64,
    /// Fingerprint of the statics arena this document's pointers into slot 0 assume.
    pub statics_fp: usize,
    /// JavaScript state (QuickJS context and its heap live in this arena too).
    pub js: crate::jsdom::JsState,
}

pub enum State {
    Blank,
    Live(Arena),
    Asleep(Hibernated),
}

pub struct Tab {
    pub id: u64,
    pub state: State,
    pub history: Vec<String>,
    pub hist: usize,
    pub title: String,
    pub doc_req: Option<u32>,
    pub pending: usize,
    pub note: String,
    pub last_active: Instant,
    /// First-paint gate, previous page and load timeline (loading.rs). Outside every arena.
    pub load: crate::loading::Load,
}

impl Tab {
    pub fn url(&self) -> &str {
        &self.history[self.hist]
    }
    pub fn root(&self) -> Option<&mut Root> {
        match &self.state {
            State::Live(a) if a.root() != 0 => Some(unsafe { &mut *(a.root() as *mut Root) }),
            _ => None,
        }
    }
    pub fn arena(&self) -> Option<&Arena> {
        match &self.state {
            State::Live(a) => Some(a),
            _ => None,
        }
    }
}

/// Vello output is premultiplied RGBA; composite it over the white initial canvas.
#[inline]
pub fn blend_white(c: &[u8]) -> u32 {
    let bg = 255 - c[3] as u32;
    (c[0] as u32 + bg) << 16 | (c[1] as u32 + bg) << 8 | (c[2] as u32 + bg)
}

const COUNTERS: usize = 4;

fn id_counters() -> [u64; COUNTERS] {
    let [f, s, b] = fontique::sarko_id_counters();
    [f, s, b, style::sarko_id_counter()]
}

/// Save process-global ID counters (font families/sources, blobs, anonymous layers) into the
/// arena (user word 1) so a revive in a fresh process never reissues an id in use.
fn save_counters(a: &Arena) {
    let cell = arena::user_word(a.slot(), 1);
    if *cell == 0 {
        *cell = a.enter(|| Box::into_raw(Box::new([0u64; COUNTERS]))) as usize;
    }
    unsafe { *(*cell as *mut [u64; COUNTERS]) = id_counters() };
}

fn restore_counters(a: &Arena) {
    let p = *arena::user_word(a.slot(), 1);
    if p != 0 {
        let c = unsafe { *(p as *const [u64; COUNTERS]) };
        fontique::sarko_restore_id_counters([c[0], c[1], c[2]]);
        style::sarko_restore_id_counter(c[3]);
    }
}

pub fn outside_copy(s: &str) -> String {
    arena::outside(|| s.to_owned())
}

pub fn mb(b: usize) -> String {
    format!("{:.1} MB", b as f64 / 1048576.0)
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn normalize_url(input: &str) -> String {
    let s = input.trim();
    if s.contains("://") || s.starts_with("about:") || s.starts_with("file:") {
        s.to_string()
    } else if s.contains('.') && !s.contains(' ') {
        format!("https://{s}")
    } else {
        let q: String = url::form_urlencoded::byte_serialize(s.as_bytes()).collect();
        format!("https://html.duckduckgo.com/html/?q={q}")
    }
}

pub const START_PAGE: &str = r#"<!doctype html><html><head><title>New tab</title><style>
body { margin: 0; font-family: sans-serif; background: #f3f4f8; color: #1d2330 }
.wrap { max-width: 720px; margin: 60px auto; padding: 0 24px }
h1 { font-size: 30px; margin: 0 0 6px 0 }
p { color: #5b6475; line-height: 1.5 }
.sites { display: grid; grid-template-columns: repeat(3, 1fr); gap: 12px; margin-top: 24px }
.sites a { display: block; background: white; border: 1px solid #e2e5ec; border-radius: 10px;
  padding: 14px; color: #2457c5; text-decoration: none; font-weight: bold }
.sites a span { display: block; color: #5b6475; font-weight: normal; font-size: 12px; margin-top: 4px }
kbd { background: #e9ebf1; border-radius: 4px; padding: 1px 6px; font-family: monospace }
</style></head><body><div class="wrap">
<h1>sarko on Blitz</h1>
<p>Every tab is one memory arena: Stylo styles, Taffy and Parley lay out, Vello paints. Press
<kbd>Ctrl+H</kbd> to hibernate a tab to disk and revive it, or close the window and start again:
tabs come back from their snapshots. No JavaScript yet.</p>
<div class="sites">
<a href="https://example.com/">example.com<span>simple</span></a>
<a href="https://news.ycombinator.com/">Hacker News<span>tables</span></a>
<a href="https://en.wikipedia.org/wiki/Hibernation_(computing)">Wikipedia<span>long article</span></a>
<a href="https://html.duckduckgo.com/html/?q=rust+browser+engine">DuckDuckGo<span>search, no JS</span></a>
<a href="https://lobste.rs/">Lobsters<span>links</span></a>
<a href="https://developer.mozilla.org/en-US/docs/Web/CSS/display">MDN<span>docs</span></a>
</div>
<p><kbd>Ctrl+L</kbd> address bar · <kbd>Ctrl+T</kbd> new tab · <kbd>Ctrl+W</kbd> close ·
<kbd>Ctrl+Tab</kbd> next tab · <kbd>Alt+Left/Right</kbd> back/forward · <kbd>F5</kbd> reload ·
<kbd>Ctrl+Shift+H</kbd> hibernate background tabs</p>
</div></body></html>"#;

pub struct App {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub next_tab: u64,
    pub next_req: u32,
    pub fetcher: net::Fetcher,
    pub handlers: HashMap<u32, (u64, Box<dyn NetHandler>)>,
    pub doc_reqs: HashMap<u32, u64>,
    /// Script fetches: request id -> (tab id, script index).
    pub script_reqs: HashMap<u32, (u64, usize)>,
    /// fetch() from page JS: request id -> (tab id, JS fetch id).
    pub js_fetch_reqs: HashMap<u32, (u64, u32)>,
    pub js_enabled: bool,
    /// GPU/CPU renderer living outside every arena (None: legacy in-arena raster).
    pub renderer: Option<crate::render::Renderer>,
    pub files: Files,
    pub statics_fp: usize,
    pub chrome: Option<Arena>,
    pub chrome_buf: Vec<u32>,
    pub chrome_dirty: bool,
    pub content_dirty: bool,
    pub edit: Option<String>,
    pub w: usize,
    pub h: usize,
    pub hover: Option<String>,
    pub status: String,
    pub dir: PathBuf,
    pub idle_after: Duration,
    pub exiting: bool,
}

impl App {
    pub fn view(&self) -> (u32, u32) {
        (self.w as u32, (self.h.saturating_sub(CHROME_H)).max(1) as u32)
    }

    pub fn snap_path(&self, slot: usize) -> PathBuf {
        self.dir.join(format!("slot-{slot}.snap"))
    }

    pub fn new_tab(&mut self, url: &str) {
        self.tabs.push(Tab {
            id: self.next_tab,
            state: State::Blank,
            history: vec![url.to_string()],
            hist: 0,
            title: url.to_string(),
            doc_req: None,
            pending: 0,
            note: String::new(),
            last_active: Instant::now(),
            load: Default::default(),
        });
        self.next_tab += 1;
        self.active = self.tabs.len() - 1;
        self.load(self.active, url.to_string(), false);
    }

    /// Start loading `url` in tab `i`; the arena is replaced when the response arrives.
    pub fn load(&mut self, i: usize, url: String, push: bool) {
        self.load_from(i, url, push, None)
    }

    /// `load` for a navigation the page started: `referrer` (the page's URL) makes the
    /// request look like one (Referer, sec-fetch-site, SameSite cookie context).
    pub fn load_from(&mut self, i: usize, url: String, push: bool, referrer: Option<String>) {
        // Forms/navigation hook (src/forms): fragment navigation and history traversal within the document.
        if crate::forms::same_document(self, i, &url, push) {
            return;
        }
        let tab = &mut self.tabs[i];
        if push {
            tab.history.truncate(tab.hist + 1);
            tab.history.push(url.clone());
            tab.hist = tab.history.len() - 1;
        } else {
            tab.history[tab.hist] = url.clone();
        }
        tab.title = url.clone();
        tab.note.clear();
        tab.load.navigate();
        let id = self.next_req;
        self.next_req += 1;
        tab.doc_req = Some(id);
        self.doc_reqs.insert(id, tab.id);
        if url == HOME {
            let res = Ok(net::Response { url: url.clone(), status: 200, content_type: "text/html".into(), body: START_PAGE.as_bytes().to_vec() });
            self.document_arrived(i, &res);
        } else {
            let headers = referrer.filter(|r| r.starts_with("http")).map(|r| ("referer".to_string(), r)).into_iter().collect();
            // Streamed: the preload scanner sees the HTML as it arrives (doc_part).
            self.fetcher.start_streaming(tab.id, id, url, "GET".into(), None, headers, "document");
        }
        self.chrome_dirty = true;
    }

    /// Drop (without running) every pending sub-resource handler of a tab; used before its
    /// arena is reset or discarded, since the handlers live in that arena.
    pub fn forget_handlers(&mut self, tab: u64) {
        let ids: Vec<u32> = self.handlers.iter().filter(|(_, (t, _))| *t == tab).map(|(k, _)| *k).collect();
        for id in ids {
            if let Some((_, h)) = self.handlers.remove(&id) {
                std::mem::forget(h);
            }
        }
        QUEUE.lock().unwrap().retain_mut(|p| p.tab != tab || {
            std::mem::forget(std::mem::replace(&mut p.handler, Box::new(Nop)));
            false
        });
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) {
            t.pending = 0;
        }
    }

    pub fn document_arrived(&mut self, i: usize, res: &Result<net::Response, String>) {
        let tab_id = self.tabs[i].id;
        self.forget_handlers(tab_id);
        self.tabs[i].load.response();
        let state = std::mem::replace(&mut self.tabs[i].state, State::Blank);
        // A painted page stays on screen (in its own arena) until the new one may paint.
        let mut prev = None;
        let arena = match state {
            State::Live(a) if a.root() != 0 && self.tabs[i].load.gate.is_none() && !crate::loading::legacy() => {
                prev = Some(a);
                Arena::create()
            }
            State::Live(a) => a.reset(),
            State::Asleep(h) => {
                let p = self.snap_path(h.slot());
                drop(h);
                let _ = std::fs::remove_file(p);
                Arena::create()
            }
            State::Blank => Arena::create(),
        };
        let arena = match arena {
            Ok(a) => a,
            Err(e) => {
                self.status = format!("cannot create arena: {e}");
                return;
            }
        };
        let (html, url) = match res {
            Ok(r) => {
                let ct = r.content_type.to_ascii_lowercase();
                let body = String::from_utf8_lossy(&r.body);
                let html = if ct.contains("html") || ct.contains("xml") || ct.is_empty() {
                    body.into_owned()
                } else if ct.starts_with("image/") {
                    format!("<body style='margin:0;background:#222'><img src=\"{}\" style='max-width:100%'></body>", esc(&r.url))
                } else if ct.starts_with("text/") || ct.contains("json") || ct.contains("javascript") {
                    format!("<pre>{}</pre>", esc(&body))
                } else {
                    format!("<h1>Cannot display this file</h1><p>{} ({} bytes)</p>", esc(&ct), r.body.len())
                };
                (html, r.url.clone())
            }
            Err(e) => (
                format!("<title>Problem loading page</title><body style='font-family:sans-serif;padding:40px'><h1>Problem loading page</h1><p>{}</p></body>", esc(e)),
                self.tabs[i].url().to_string(),
            ),
        };
        if url.starts_with("http") && !crate::loading::legacy() {
            self.preload(i, &html, &url);
        }
        let (vw, vh) = self.view();
        let files = &self.files;
        let fp = self.statics_fp;
        let t_parse = Instant::now();
        arena.enter(|| {
            let base = if url.starts_with("about:") { None } else { Some(url.clone()) };
            let config = DocumentConfig {
                viewport: Some(Viewport::new(vw, vh, 1.0, ColorScheme::Light)),
                base_url: base,
                net_provider: Some(Arc::new(TabNet(tab_id))),
                html_parser_provider: Some(Arc::new(blitz_html::HtmlProvider)),
                font_ctx: Some(common::pack_font_ctx(files)),
                ..Default::default()
            };
            let doc = HtmlDocument::from_html(&html, config);
            let root = Box::new(Root { doc, scroll: 0.0, statics_fp: fp, js: Default::default() });
            arena.set_root(Box::into_raw(root) as usize);
        });
        let parse = t_parse.elapsed();
        // Hold first paint (loading.rs) and send the requests the parser queued now, before
        // any script runs: stylesheets and fonts are on the critical path.
        self.tabs[i].load.commit(prev, parse);
        let hist = self.tabs[i].hist;
        self.tabs[i].history[hist] = url.clone();
        if !crate::loading::legacy() {
            self.start_queued();
        }
        let t_scripts = Instant::now();
        // Scripts: external ones are fetched; all run in document order as code arrives.
        let p = arena.root() as *mut Root;
        // Embedding hook (src/embed/hooks.rs): register the document, run a view's preload. No-op outside sarko-host.
        arena.enter(|| crate::embed::hooks::document_created(tab_id, p));
        let wanted = if self.js_enabled { arena.enter(|| crate::jsdom::collect_scripts(p)) } else { Vec::new() };
        let urls: Vec<(usize, String)> = wanted.into_iter().map(|(k, u)| (k, outside_copy(&u))).collect();
        for (k, url) in urls {
            let id = self.next_req;
            self.next_req += 1;
            self.script_reqs.insert(id, (tab_id, k));
            self.fetcher.start_kind(tab_id, id, url, "script"); // resource type for embedder request hooks
        }
        // Forms/navigation hook (src/forms): history entry, opener, meta refresh, before page scripts.
        arena.enter(|| crate::forms::document_created(p, tab_id, self.tabs[i].hist, self.tabs[i].history.len()));
        if self.js_enabled {
            arena.enter(|| crate::jsdom::run_scripts(p));
        }
        let tab = &mut self.tabs[i];
        tab.load.t.scripts_ms = t_scripts.elapsed().as_secs_f64() * 1000.0;
        tab.state = State::Live(arena);
        tab.doc_req = None;
        tab.history[tab.hist] = url;
        self.refresh_title(i);
        self.content_dirty = true;
        self.chrome_dirty = true;
    }

    pub fn refresh_title(&mut self, i: usize) {
        let tab = &self.tabs[i];
        let Some(root) = tab.root() else { return };
        let doc = &root.doc;
        let title = doc
            .query_selector("title")
            .ok()
            .flatten()
            .and_then(|t| doc.get_node(t))
            .map(|n| n.text_content().split_whitespace().collect::<Vec<_>>().join(" "));
        if let Some(t) = title.filter(|t| !t.is_empty()) {
            let t = outside_copy(&t);
            self.tabs[i].title = t;
        }
    }

    /// Hibernate tab `i`. Refused while it still waits for network responses (their
    /// handlers could not survive a revive in another process).
    pub fn sleep(&mut self, i: usize) -> Result<(f64, usize), String> {
        if self.tabs[i].pending > 0 || self.tabs[i].doc_req.is_some() || self.tabs[i].root().is_some_and(|r| r.js.busy()) {
            return Err("tab is still loading".into());
        }
        self.tabs[i].load.abandon(); // a snapshot never holds a gate or a previous page
        if let (Some(a), Some(r)) = (self.tabs[i].arena(), self.tabs[i].root()) {
            let p = r as *mut Root;
            a.enter(|| crate::jsdom::on_freeze(p));
            a.enter(|| crate::web::on_freeze(p)); // web stream: close sockets, finish canvases
        }
        let state = std::mem::replace(&mut self.tabs[i].state, State::Blank);
        let State::Live(a) = state else {
            self.tabs[i].state = state;
            return Err("tab is not live".into());
        };
        save_counters(&a);
        let bytes = a.used();
        let path = self.snap_path(a.slot());
        let t0 = Instant::now();
        let res = if self.exiting { a.hibernate_durable(&path) } else { a.hibernate(&path) };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        match res {
            Ok(h) => {
                self.tabs[i].state = State::Asleep(h);
                self.tabs[i].note = format!("hibernated {} in {ms:.1} ms", mb(bytes));
                self.chrome_dirty = true;
                Ok((ms, bytes))
            }
            Err(e) => Err(format!("hibernate failed: {e}")),
        }
    }

    pub fn wake(&mut self, i: usize) -> Result<f64, String> {
        let state = std::mem::replace(&mut self.tabs[i].state, State::Blank);
        let State::Asleep(h) = state else {
            self.tabs[i].state = state;
            return Err("tab is not hibernated".into());
        };
        let path = self.snap_path(h.slot());
        let t0 = Instant::now();
        let a = h.revive(&path).map_err(|e| e.to_string())?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let root = unsafe { &*(a.root() as *const Root) };
        if root.statics_fp != self.statics_fp {
            // Pointers into slot 0 assume a different statics layout: discard, reload.
            drop(a);
            return Err("snapshot was made with different statics".into());
        }
        restore_counters(&a);
        let p = a.root() as *mut Root;
        a.enter(|| crate::jsdom::on_revive(p));
        a.enter(|| crate::web::on_revive(p)); // web stream: reopen streams, revive workers
        self.tabs[i].state = State::Live(a);
        self.tabs[i].note = format!("revived in {ms:.2} ms");
        self.content_dirty = true;
        self.chrome_dirty = true;
        Ok(ms)
    }

    pub fn ensure_live(&mut self) {
        let i = self.active;
        self.tabs[i].last_active = Instant::now();
        match self.tabs[i].state {
            State::Asleep(_) => {
                if let Err(e) = self.wake(i) {
                    self.status = format!("revive failed ({e}); reloading");
                    let url = self.tabs[i].url().to_string();
                    self.load(i, url, false);
                }
            }
            State::Blank if self.tabs[i].doc_req.is_none() => {
                let url = self.tabs[i].url().to_string();
                self.load(i, url, false);
            }
            _ => {}
        }
        self.content_dirty = true;
        self.chrome_dirty = true;
    }

    pub fn activate(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.active = i;
            self.edit = None;
            self.ensure_live();
        }
    }

    pub fn close_tab(&mut self, i: usize) {
        let id = self.tabs[i].id;
        self.forget_handlers(id);
        let tab = self.tabs.remove(i);
        if let State::Asleep(h) = tab.state {
            let p = self.snap_path(h.slot());
            drop(h);
            let _ = std::fs::remove_file(p);
        }
        if i < self.active || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        if self.tabs.is_empty() {
            self.new_tab(HOME);
        } else {
            self.activate(self.active.min(self.tabs.len() - 1));
        }
    }

    pub fn round_trip(&mut self) {
        let i = self.active;
        match self.sleep(i).and_then(|(s, b)| self.wake(i).map(|w| (s, b, w))) {
            Ok((s, b, w)) => self.tabs[i].note = format!("hibernated {} in {s:.1} ms, revived in {w:.2} ms", mb(b)),
            Err(e) => {
                self.status = e;
                self.ensure_live();
            }
        }
        self.chrome_dirty = true;
    }

    /// Send the sub-resource requests Blitz queued.
    fn start_queued(&mut self) {
        let queued: Vec<PendingFetch> = std::mem::take(&mut *QUEUE.lock().unwrap());
        for p in queued {
            let mut headers = p.headers;
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == p.tab) {
                match t.load.adopt(&p.url, p.kind) {
                    crate::loading::Adopt::Flight(req) => {
                        self.handlers.insert(req, (p.tab, p.handler));
                        continue;
                    }
                    crate::loading::Adopt::Ready(req) => {
                        t.pending += 1;
                        self.handlers.insert(req, (p.tab, p.handler));
                        continue;
                    }
                    crate::loading::Adopt::No => {}
                }
            }
            let id = self.next_req;
            self.next_req += 1;
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == p.tab) {
                t.pending += 1;
                t.load.fetch_started(id, p.kind);
                if t.url().starts_with("http") {
                    headers.push(("referer".into(), t.url().to_owned()));
                }
            }
            self.fetcher.start_with(p.tab, id, p.url, "GET".into(), None, headers);
            self.handlers.insert(id, (p.tab, p.handler));
        }
    }

    /// A part of a streamed document response: collect the bytes, run the preload scanner
    /// on what has arrived (sub-resource requests start before the last byte), commit at End.
    fn doc_part(&mut self, tab_id: u64, req: u32, part: net::Part) {
        let Some(i) = self.tabs.iter().position(|t| t.id == tab_id) else { return };
        if self.tabs[i].doc_req != Some(req) {
            if matches!(part, net::Part::End(_)) {
                self.doc_reqs.remove(&req);
            }
            return;
        }
        let load = &mut self.tabs[i].load;
        match part {
            net::Part::Head { url, status, content_type } => load.doc = Some(crate::loading::DocStream { url, status, content_type, body: Vec::new(), scanned: 0 }),
            net::Part::Data(d) => {
                let Some(doc) = load.doc.as_mut() else { return };
                doc.body.extend_from_slice(&d);
                // ponytail: rescans the whole prefix at most every 32 KB (quadratic in theory;
                // ~1 ms per 100 KB scan); an incremental scanner if documents get huge.
                let html_ok = doc.content_type.to_ascii_lowercase().contains("html") && doc.url.starts_with("http") && doc.status < 300;
                // SARKO_NO_EARLY_SCAN: bench A/B switch (scan only the complete document, as before).
                if !html_ok || crate::loading::legacy() || doc.body.len() < doc.scanned + (32 << 10) || std::env::var_os("SARKO_NO_EARLY_SCAN").is_some() {
                    return;
                }
                doc.scanned = doc.body.len();
                let (html, url) = (String::from_utf8_lossy(&doc.body).into_owned(), doc.url.clone());
                self.preload(i, &html, &url);
            }
            net::Part::End(r) => {
                self.doc_reqs.remove(&req);
                let res = r.and_then(|()| load.doc.take().map(|d| net::Response { url: d.url, status: d.status, content_type: d.content_type, body: d.body }).ok_or_else(|| "no response".to_string()));
                self.document_arrived(i, &res);
            }
        }
    }

    /// Preload scanner (loading.rs): request the stylesheets and preloaded fonts the document
    /// links before it is parsed; Blitz's own requests for them adopt these. Also resolves the
    /// hosts of hinted and linked origins early (net::dns_prefetch). Runs again on more of a
    /// streaming document: what was started already is skipped.
    fn preload(&mut self, i: usize, html: &str, url: &str) {
        let Ok(base) = url::Url::parse(url) else { return };
        for origin in crate::loading::scan_hints(html, &base) {
            net::dns_prefetch(&origin);
        }
        for (href, kind) in crate::loading::scan_preloads(html, &base) {
            if self.tabs[i].load.has_preload(&href) {
                continue;
            }
            let id = self.next_req;
            self.next_req += 1;
            let mut headers = vec![("referer".to_string(), url.to_string())];
            if matches!(kind, crate::loading::Kind::Css { .. }) {
                headers.push(("accept".into(), "text/css,*/*;q=0.1".into()));
            }
            let tab = &mut self.tabs[i];
            tab.pending += 1;
            tab.load.preload_started(id, href.clone(), kind);
            self.fetcher.start_with(tab.id, id, href, "GET".into(), None, headers);
        }
    }

    /// Open tab `i`'s first-paint gate if its render-blocking resources are in (or the
    /// deadline passed). True when the tab's document may be painted.
    pub fn check_gate(&mut self, i: usize) -> bool {
        let tab = &mut self.tabs[i];
        if tab.load.gate.is_none() {
            return true;
        }
        let (Some(a), Some(root)) = (tab.arena(), tab.root()) else { return false };
        let blocking = root.doc.has_pending_critical_resources();
        if !tab.load.ready(blocking) {
            return false;
        }
        if blocking {
            a.enter(|| root.doc.sarko_release_render_blocking());
        }
        let prev = tab.load.open(blocking);
        drop(prev); // unmaps the previous page's arena
        if i == self.active {
            self.content_dirty = true;
        }
        true
    }

    pub fn pump_network(&mut self) {
        self.start_queued();
        // fetch() calls made by page scripts.
        let mut starts = Vec::new();
        for t in &self.tabs {
            let Some(r) = t.root() else { continue };
            for f in r.js.fetches.iter_mut().filter(|f| !f.issued) {
                f.issued = true;
                starts.push((t.id, f.id, outside_copy(&f.url), outside_copy(&f.method), arena::outside(|| (f.body.clone(), f.headers.clone())), outside_copy(t.url())));
            }
        }
        // Scripts and module sources discovered after load (inserted <script>, import graph).
        let mut script_starts = Vec::new();
        for t in &self.tabs {
            let (Some(a), Some(r)) = (t.arena(), t.root()) else { continue };
            let p = r as *mut Root;
            for (k, url) in a.enter(|| crate::jsdom::pending_script_urls(p)) {
                script_starts.push((t.id, k, outside_copy(&url)));
            }
        }
        for (tab, k, url) in script_starts {
            let id = self.next_req;
            self.next_req += 1;
            self.script_reqs.insert(id, (tab, k));
            self.fetcher.start_kind(tab, id, url, "script"); // resource type for embedder request hooks
        }
        for (tab, fid, url, method, (body, extra), referer) in starts {
            let id = self.next_req;
            self.next_req += 1;
            self.js_fetch_reqs.insert(id, (tab, fid));
            let method = if method.is_empty() { "GET".to_string() } else { method.to_ascii_uppercase() };
            let body = (method != "GET" && method != "HEAD").then_some(body);
            let mut headers = if referer.starts_with("http") { vec![("referer".to_string(), referer)] } else { Vec::new() };
            // Page-set request headers (content-type etc.); hop-by-hop ones are left to the client.
            headers.extend(extra.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).filter(|(k, _)| !matches!(k.as_str(), "host" | "content-length" | "connection" | "cookie" | "referer" | "accept-encoding")));
            // Streamed: page code sees body bytes as they arrive (Response.body, media segments).
            self.fetcher.start_streaming(tab, id, url, method, body, headers, "xhr"); // resource type for embedder request hooks
        }
        for (tab_id, req, part) in self.fetcher.poll_parts() {
            if self.doc_reqs.contains_key(&req) {
                self.doc_part(tab_id, req, part);
                continue;
            }
            let end = matches!(part, net::Part::End(_));
            let fid = if end { self.js_fetch_reqs.remove(&req) } else { self.js_fetch_reqs.get(&req).copied() };
            let (Some((_, fid)), Some(i)) = (fid, self.tabs.iter().position(|t| t.id == tab_id)) else { continue };
            let (Some(a), Some(r)) = (self.tabs[i].arena(), self.tabs[i].root()) else { continue };
            let p = r as *mut Root;
            a.enter(|| match &part {
                net::Part::Head { url, status, content_type } => crate::jsdom::fetch_head(p, fid, *status, content_type, url),
                net::Part::Data(d) => crate::jsdom::fetch_chunk(p, fid, d),
                net::Part::End(r) => crate::jsdom::fetch_end(p, fid, r.as_ref().err().map(|e| e.as_str())),
            });
            if i == self.active {
                self.content_dirty = true;
            }
        }
        let mut done = self.fetcher.poll();
        for t in &mut self.tabs {
            done.extend(t.load.ready.drain(..).map(|(req, res)| (t.id, req, res)));
        }
        for (tab_id, req, res) in done {
            let Some(i) = self.tabs.iter().position(|t| t.id == tab_id) else { continue };
            if let Some((_, k)) = self.script_reqs.remove(&req) {
                if let (Some(a), Some(r)) = (self.tabs[i].arena(), self.tabs[i].root()) {
                    let p = r as *mut Root;
                    a.enter(|| {
                        let code = match &res {
                            Ok(r) if r.status < 400 => String::from_utf8_lossy(&r.body).into_owned(),
                            _ => String::new(),
                        };
                        crate::jsdom::script_arrived(p, k, code);
                    });
                    if i == self.active {
                        self.content_dirty = true;
                    }
                }
                continue;
            }
            if self.doc_reqs.remove(&req).is_some() {
                if self.tabs[i].doc_req == Some(req) {
                    self.document_arrived(i, &res);
                }
                continue;
            }
            let Some((_, handler)) = self.handlers.remove(&req) else {
                // A preload Blitz has not asked for yet: keep the response for when it does.
                if self.tabs[i].load.park(req, res) {
                    self.tabs[i].pending = self.tabs[i].pending.saturating_sub(1);
                }
                continue;
            };
            self.tabs[i].pending = self.tabs[i].pending.saturating_sub(1);
            let (keep, blocking_css) = self.tabs[i].load.fetch_done(req);
            let held = self.tabs[i].load.gate.is_some();
            let Some(a) = self.tabs[i].arena() else {
                std::mem::forget(handler);
                continue;
            };
            let root = unsafe { &mut *(a.root() as *mut Root) };
            a.enter(|| {
                match &res {
                    Ok(r) if !keep => handler.error(r.url.clone(), "font arrived after its font-display swap period".into()),
                    Ok(r) if r.status < 400 => handler.bytes(r.url.clone(), Bytes::from(r.body.clone())),
                    Ok(r) => handler.error(r.url.clone(), format!("HTTP {}", r.status)),
                    Err(e) => handler.error(String::new(), e.clone()),
                }
                root.doc.handle_messages();
            });
            if blocking_css {
                // Its @imports (just queued by the parse above) block rendering like it does.
                self.tabs[i].load.importing = true;
                self.start_queued();
                self.tabs[i].load.importing = false;
            }
            // While first paint is held there is nothing new to show.
            if i == self.active && !held {
                self.content_dirty = true;
            }
            if self.tabs[i].pending == 0 {
                self.chrome_dirty = true;
            }
        }
        // Fonts and @imports requested by the sheets that just arrived go out now, not a frame later.
        self.start_queued();
        for i in 0..self.tabs.len() {
            self.check_gate(i);
        }
    }

    /// Run due JS timers in every live tab and follow page-initiated navigations.
    pub fn tick_js(&mut self) {
        crate::web::frame(self); // web stream: profile store, cookie persistence
        let now = crate::jsdom::now_ms();
        let mut navs = Vec::new();
        let mut dirty_active = false;
        for (i, t) in self.tabs.iter().enumerate() {
            let (Some(a), Some(r)) = (t.arena(), t.root()) else { continue };
            let p = r as *mut Root;
            a.enter(|| {
                crate::jsdom::run_timers(p, now);
                crate::web::tick(p); // web stream: socket/worker events, canvas raster
                let r = unsafe { &mut *p };
                if let Some(nav) = r.js.nav.take() {
                    navs.push((i, outside_copy(&nav)));
                }
            });
            let r = unsafe { &mut *p };
            if r.js.dirty {
                r.js.dirty = false;
                dirty_active |= i == self.active;
            }
        }
        if dirty_active {
            self.content_dirty = true;
        }
        for (i, url) in navs {
            let from = self.tabs[i].url().to_string();
            self.load_from(i, url, true, Some(from));
        }
        crate::forms::tick(self); // forms stream: page navigations, history, file dialogs, auth, downloads
    }

    /// Click at window coordinates: JS listeners first, then the default action (links).
    /// Returns a URL to navigate to.
    pub fn click(&mut self, x: f32, y: f32) -> Option<String> {
        let tab = &self.tabs[self.active];
        let (a, r) = (tab.arena()?, tab.root()?);
        let p = r as *mut Root;
        let node = a.enter(|| r.doc.element_from_point(x, y - CHROME_H as f32))?;
        let prevented = a.enter(|| crate::jsdom::click(p, node));
        let nav = a.enter(|| unsafe { (*p).js.nav.take() }.map(|n| outside_copy(&n)));
        self.content_dirty = true;
        if nav.is_some() {
            return nav;
        }
        if prevented {
            return None;
        }
        self.page_hit(x, y).map(|(_, url)| url)
    }

    pub fn page_hit(&self, x: f32, y: f32) -> Option<(NodeId, String)> {
        let tab = &self.tabs[self.active];
        let root = tab.root()?;
        let a = tab.arena()?;
        a.enter(|| {
            let doc: &BaseDocument = &root.doc;
            let mut n = doc.element_from_point(x, y - CHROME_H as f32)?;
            loop {
                let node = doc.get_node(n)?;
                if let Some(el) = node.element_data() {
                    if el.name.local == local_name!("a") {
                        if let Some(href) = node.attr(local_name!("href")) {
                            let href = href.trim();
                            if href.starts_with('#') || href.to_ascii_lowercase().starts_with("javascript:") {
                                return None;
                            }
                            let url = doc.url().join(href).ok()?.to_string();
                            return Some((n, outside_copy(&url)));
                        }
                    }
                }
                n = node.parent?;
            }
        })
    }

    pub fn scroll_by(&mut self, dy: f64) {
        let tab = &self.tabs[self.active];
        if let (Some(root), Some(_)) = (tab.root(), tab.arena()) {
            let (_, vh) = self.view();
            let height = root.doc.try_root_element().map_or(0.0, |r| r.final_layout().size.height as f64);
            root.scroll = (root.scroll + dy).min((height - vh as f64).max(0.0)).max(0.0);
            self.content_dirty = true;
        }
    }

    pub fn render_content(&mut self, buf: &mut [u32]) {
        let (vw, vh) = self.view();
        let i = self.active;
        let dirty = self.content_dirty;
        let open = self.check_gate(i);
        self.content_dirty = dirty;
        let tab = &self.tabs[i];
        let w = self.w;
        let content = &mut buf[CHROME_H * w..];
        // While first paint is held, the previous page is shown as it was (no restyle).
        let target = if open {
            tab.arena().zip(tab.root())
        } else {
            tab.load.prev.as_ref().filter(|a| a.root() != 0).map(|a| (a, unsafe { &mut *(a.root() as *mut Root) }))
        };
        let mut resolved = None;
        let mut painted = false;
        match target {
            Some((a, root)) => {
                if open {
                    // Style and layout mutate the document: inside the arena.
                    let t0 = Instant::now();
                    a.enter(|| {
                        let doc = &mut root.doc;
                        if doc.viewport().window_size != (vw, vh) {
                            doc.set_viewport(Viewport::new(vw, vh, 1.0, ColorScheme::Light));
                        }
                        doc.handle_messages();
                        // A head stylesheet inserted after first paint (by script) would make
                        // Blitz skip style, layout and paint, blanking the page until it loads;
                        // browsers keep rendering. The gate already waited for the parser's.
                        if !crate::loading::legacy() && tab.load.t.first_paint_ms.is_some() && doc.has_pending_critical_resources() {
                            doc.sarko_release_render_blocking();
                        }
                        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: root.scroll });
                        doc.resolve_at_time_origin();
                    });
                    // Blitz skips style, layout and paint while a head stylesheet loads.
                    painted = !root.doc.has_pending_critical_resources();
                    resolved = painted.then(|| t0.elapsed());
                }
                match self.renderer.as_mut() {
                    // Painting only reads the document and keeps every cache outside (render.rs).
                    Some(r) => r.paint_document(a, &mut root.doc, (0, CHROME_H as u32, vw, vh)),
                    None => a.enter(|| {
                        // Legacy path (no Renderer installed): raster inside the arena.
                        let doc = &mut root.doc;
                        let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(|s| blitz_paint::paint_scene(s, doc, 1.0, vw, vh, 0, 0), vw, vh);
                        for (px, c) in content.iter_mut().zip(rgba.chunks_exact(4)) {
                            *px = blend_white(c);
                        }
                    }),
                }
            }
            None => {
                // Held new tab: the blank initial canvas, not a half-styled page.
                let shade = if !open { 0xffffff } else if tab.doc_req.is_some() { 0xf3f4f8 } else { 0xe8e8ec };
                match self.renderer.as_mut() {
                    Some(r) => r.fill((0, CHROME_H as u32, vw, vh), shade),
                    None => content.iter_mut().for_each(|p| *p = shade),
                }
            }
        }
        let load = &mut self.tabs[i].load;
        if let Some(t) = resolved {
            load.resolved(t);
        }
        if painted {
            load.painted();
        } else if !open {
            load.t.held_frames += 1;
        }
        self.refresh_title(i);
    }

    pub fn chrome_html(&self) -> String {
        let mut tabs = String::new();
        for (i, t) in self.tabs.iter().enumerate() {
            let mut class = String::from("tab");
            if i == self.active {
                class += " active";
            }
            if matches!(t.state, State::Asleep(_)) {
                class += " sleep";
            }
            let busy = if t.doc_req.is_some() || t.pending > 0 { "&#8987; " } else { "" };
            let zz = if matches!(t.state, State::Asleep(_)) { "zz " } else { "" };
            tabs += &format!(
                "<div class='{class}' id='tab-{i}'><span class='t' id='tab-{i}-t'>{busy}{zz}{}</span><span class='x' id='close-{i}'>&#215;</span></div>",
                esc(&t.title.chars().take(60).collect::<String>())
            );
        }
        let tab = &self.tabs[self.active];
        let (url, url_class) = match &self.edit {
            Some(e) => (format!("{}|", esc(e)), "edit"),
            None => (esc(tab.url()), ""),
        };
        let off = |on: bool| if on { "" } else { " off" };
        let status = match &self.hover {
            Some(h) => esc(h),
            None => esc(&self.status_line()),
        };
        format!(
            r#"<html><head><style>
body {{ margin: 0; font-family: sans-serif; font-size: 13px; background: #dee1e6; color: #202124 }}
.tabs {{ display: flex; height: 32px; align-items: flex-end; padding: 0 6px; gap: 2px }}
.tab {{ width: 200px; height: 28px; background: #ebedf0; border-radius: 8px 8px 0 0; display: flex;
  align-items: center; padding: 0 8px; overflow: hidden; white-space: nowrap }}
.tab.active {{ background: #ffffff }}
.t {{ flex: 1; overflow: hidden }}
.x {{ width: 16px; color: #80868b; text-align: center }}
.sleep .t {{ color: #8c9096 }}
#new {{ padding: 0 12px 4px 12px; font-size: 18px; color: #5f6368 }}
.bar {{ display: flex; height: 40px; background: #ffffff; align-items: center; gap: 4px; padding: 0 8px }}
.btn {{ width: 30px; text-align: center; font-size: 17px; color: #3c4043 }}
.off {{ color: #c4c7cc }}
#url {{ flex: 1; height: 28px; background: #f1f3f4; border-radius: 14px; padding: 5px 14px;
  white-space: nowrap; overflow: hidden; font-size: 14px }}
#url.edit {{ background: #ffffff; border: 2px solid #1a73e8; padding: 3px 12px }}
#hib {{ padding: 5px 12px; background: #e8f0fe; color: #1967d2; border-radius: 6px; font-weight: bold; margin-left: 4px }}
.status {{ height: 22px; background: #f8f9fa; border-bottom: 1px solid #dadce0; padding: 3px 12px;
  font-size: 12px; color: #5f6368; white-space: nowrap; overflow: hidden }}
</style></head><body>
<div class="tabs">{tabs}<span id="new">+</span></div>
<div class="bar"><span class="btn{back}" id="back">&#8592;</span><span class="btn{fwd}" id="fwd">&#8594;</span><span class="btn" id="reload">&#8635;</span>
<div id="url" class="{url_class}">{url}</div><span id="hib">Hibernate</span></div>
<div class="status">{status}</div>
</body></html>"#,
            back = off(tab.hist > 0),
            fwd = off(tab.hist + 1 < tab.history.len()),
        )
    }

    pub fn status_line(&self) -> String {
        if !self.status.is_empty() {
            return self.status.clone();
        }
        let tab = &self.tabs[self.active];
        let mut parts = Vec::new();
        match &tab.state {
            State::Live(a) => {
                parts.push(format!("slot {}", a.slot()));
                parts.push(format!("arena {}", mb(a.used())));
            }
            State::Asleep(h) => parts.push(format!("hibernated (slot {})", h.slot())),
            State::Blank => parts.push("loading".into()),
        }
        if tab.pending > 0 {
            parts.push(format!("{} resources loading", tab.pending));
        }
        let asleep = self.tabs.iter().filter(|t| matches!(t.state, State::Asleep(_))).count();
        parts.push(format!("{} tabs, {asleep} hibernated", self.tabs.len()));
        if !tab.note.is_empty() {
            parts.push(tab.note.clone());
        }
        parts.join("   |   ")
    }

    pub fn render_chrome(&mut self) {
        let html = self.chrome_html();
        let w = self.w as u32;
        let chrome = self.chrome.take().unwrap().reset().expect("chrome arena");
        let files = &self.files;
        let gpu = self.renderer.is_some();
        let out = &mut self.chrome_buf;
        out.resize(self.w * CHROME_H, 0);
        chrome.enter(|| {
            let config = DocumentConfig {
                viewport: Some(Viewport::new(w, CHROME_H as u32, 1.0, ColorScheme::Light)),
                font_ctx: Some(common::pack_font_ctx(files)),
                ..Default::default()
            };
            let mut doc = HtmlDocument::from_html(&html, config);
            doc.resolve_at_time_origin();
            if !gpu {
                let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(|s| blitz_paint::paint_scene(s, &mut doc, 1.0, w, CHROME_H as u32, 0, 0), w, CHROME_H as u32);
                for (px, c) in out.iter_mut().zip(rgba.chunks_exact(4)) {
                    *px = blend_white(c);
                }
            }
            chrome.set_root(Box::into_raw(Box::new(doc)) as usize);
        });
        self.chrome = Some(chrome);
        self.chrome_dirty = false;
    }

    /// Paint the (already built) chrome document through the renderer.
    pub fn paint_chrome(&mut self) {
        let (Some(r), Some(chrome)) = (self.renderer.as_mut(), self.chrome.as_ref()) else { return };
        if chrome.root() == 0 {
            return;
        }
        let doc = unsafe { &mut *(chrome.root() as *mut HtmlDocument) };
        r.paint_document(chrome, doc, (0, 0, self.w as u32, CHROME_H as u32));
    }

    /// The id attribute of the chrome element under (x, y), if any.
    pub fn chrome_hit(&self, x: f32, y: f32) -> Option<String> {
        let chrome = self.chrome.as_ref()?;
        let doc = unsafe { &*(chrome.root() as *const HtmlDocument) };
        chrome.enter(|| {
            let mut n = doc.element_from_point(x, y)?;
            loop {
                let node = doc.get_node(n)?;
                if let Some(id) = node.attr(local_name!("id")) {
                    return Some(outside_copy(id));
                }
                n = node.parent?;
            }
        })
    }

    pub fn auto_sleep(&mut self) {
        for i in 0..self.tabs.len() {
            let t = &self.tabs[i];
            if i != self.active && matches!(t.state, State::Live(_)) && t.last_active.elapsed() > self.idle_after && t.pending == 0 {
                let _ = self.sleep(i);
            }
        }
    }

    pub fn save_session(&mut self) {
        self.exiting = true;
        crate::web::flush_profile(); // web stream: storage and cookies to disk
        for i in 0..self.tabs.len() {
            if matches!(self.tabs[i].state, State::Live(_)) {
                let _ = self.sleep(i);
            }
        }
        let mut out = format!("active\t{}\n", self.active);
        for t in &self.tabs {
            let slot = match &t.state {
                State::Asleep(h) => h.slot().to_string(),
                _ => "-".into(),
            };
            out += &format!("{slot}\t{}\t{}\n", t.hist, t.history.join("\u{1f}"));
        }
        let _ = std::fs::write(self.dir.join("session.txt"), out);
    }

    pub fn restore_session(&mut self) -> bool {
        let Ok(text) = std::fs::read_to_string(self.dir.join("session.txt")) else { return false };
        let mut lines = text.lines();
        let active: usize = lines.next().and_then(|l| l.strip_prefix("active\t")).and_then(|v| v.parse().ok()).unwrap_or(0);
        for line in lines {
            let mut p = line.splitn(3, '\t');
            let (Some(slot), Some(hist), Some(urls)) = (p.next(), p.next(), p.next()) else { continue };
            let history: Vec<String> = urls.split('\u{1f}').map(String::from).collect();
            let hist = hist.parse::<usize>().unwrap_or(0).min(history.len().saturating_sub(1));
            let state = slot
                .parse::<usize>()
                .ok()
                .and_then(|s| Hibernated::open(&self.snap_path(s)).ok())
                .map_or(State::Blank, State::Asleep);
            self.tabs.push(Tab {
                id: self.next_tab,
                state,
                title: history[hist].clone(),
                history,
                hist,
                doc_req: None,
                pending: 0,
                note: String::new(),
                last_active: Instant::now(),
                load: Default::default(),
            });
            self.next_tab += 1;
        }
        if self.tabs.is_empty() {
            return false;
        }
        self.active = active.min(self.tabs.len() - 1);
        let was_asleep = matches!(self.tabs[self.active].state, State::Asleep(_));
        self.ensure_live();
        if was_asleep {
            let n = &mut self.tabs[self.active].note;
            *n = format!("restored from disk: {n}");
        }
        true
    }
}

pub struct Nop;
impl NetHandler for Nop {
    fn bytes(self: Box<Self>, _: String, _: Bytes) {}
}

pub fn data_dir() -> PathBuf {
    let d = std::env::var_os("SARKO_DATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("sarko-blitz")))
        .unwrap_or_else(|| PathBuf::from(".sarko-blitz"));
    let _ = std::fs::create_dir_all(&d);
    d
}

/// One secret hash seed per profile, so arena hash maps hash identically in every process.
pub fn profile_seed(dir: &std::path::Path) -> u64 {
    let path = dir.join("seed");
    if let Some(s) = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse().ok()) {
        return s;
    }
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    let s = t ^ (std::process::id() as u64).rotate_left(32) ^ (&path as *const _ as u64);
    let _ = std::fs::write(&path, s.to_string());
    s
}

/// Initialise Stylo/Parley/Vello lazy globals inside the statics arena (slot 0), which is
/// never freed or hibernated, so no tab arena ever hosts them.
pub fn prewarm(files: &Files) -> Arena {
    let statics = Arena::create().expect("statics arena");
    assert_eq!(statics.slot(), 0);
    statics.enter(|| {
        let config = DocumentConfig {
            viewport: Some(Viewport::new(320, 200, 1.0, ColorScheme::Light)),
            font_ctx: Some(common::pack_font_ctx(files)),
            ..Default::default()
        };
        let mut doc = HtmlDocument::from_html(
            "<html><head><style>p{color:red;display:flex} .a{grid-template-columns:1fr 2fr}</style></head>\
             <body><p class=a>prewarm <b>bold</b> <i>it</i> <code>mono</code></p><ul><li>x</li></ul><table><tr><td>t</td></tr></table></body></html>",
            config,
        );
        doc.resolve_at_time_origin();
        let _ = render_to_buffer::<VelloCpuImageRenderer, _>(|s| blitz_paint::paint_scene(s, &mut doc, 1.0, 320, 200, 0, 0), 320, 200);
        drop(doc);
        // Every lazy Stylo/Blitz singleton and this thread's style caches now live in slot 0;
        // seal it: shared entries become permanent and nothing may allocate there again.
        style::sarko_seal_statics(arena::BASE, arena::SLOT_SIZE);
    });
    statics
}

/// Per-arena atom tables: atoms created while an arena is active live in that arena's own
/// table (so they hibernate with it); freeing an atom goes to the table of the arena that
/// owns the entry. Atoms created outside any arena use string_cache's global table.
pub fn atom_locator(hint: *const u8) -> *const string_cache::DynamicSet {
    let slot = if hint.is_null() { arena::current_slot() } else { arena::slot_of(hint as usize) };
    let Some(slot) = slot else { return std::ptr::null() };
    let cell = arena::user_word(slot, 0);
    if *cell == 0 {
        *cell = arena::with_slot(slot, || Box::into_raw(string_cache::new_dynamic_set())) as usize;
    }
    *cell as *const string_cache::DynamicSet
}

