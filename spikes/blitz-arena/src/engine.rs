//! The tab engine: tabs as hibernatable arenas holding Blitz documents, network glue,
//! session save/restore, shared statics. Used by the browser shell and the embedding host.

#![allow(clippy::too_many_arguments)]
use anyrender::render_to_buffer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use crate::arena::{self, Arena, Hibernated};
use crate::{common, net};
use crate::api::TabEvent;
use blitz_dom::DocumentConfig;
use blitz_html::HtmlDocument;
use blitz_traits::net::{Body, Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::{ColorScheme, Viewport};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};


pub const HOME: &str = "about:blitz";
/// A tab not visible for this long is throttled as hidden (App::throttled). Slack for embedders
/// that mark visible views once per turn.
pub const HIDDEN_AFTER: Duration = Duration::from_secs(1);
/// Longest a woken tab keeps showing its last frame while its images decode (render/last.rs).
const LAST_SWAP: Duration = Duration::from_millis(300);

pub type Files = Vec<(&'static str, &'static [u8])>;

// ---------------------------------------------------------------------------------------
// Network glue. The provider lives inside the tab arena (Blitz stores it in the document),
// so it holds nothing but the tab id. Requests are queued globally on the system heap; the
// main thread delivers bytes to Blitz's handler inside the tab arena.

pub struct PendingFetch {
    pub(crate) tab: u64,
    /// Blitz's id of the document that asks.
    doc: usize,
    url: String,
    headers: Vec<(String, String)>,
    /// A form POSTed into a frame (the only Blitz request that is not a GET).
    post: Option<Vec<u8>>,
    kind: crate::loading::Kind,
    handler: Box<dyn NetHandler>,
}

pub static QUEUE: Mutex<Vec<PendingFetch>> = Mutex::new(Vec::new());

/// A sub-resource request Blitz waits on.
pub struct Waiting {
    pub(crate) tab: u64,
    handler: Box<dyn NetHandler>,
    /// The request URL. Blitz matches results by it: errors always report it (so a failed
    /// `<img>` becomes broken and fires `error`), and images report it on success too (the
    /// waiting `<img>` elements are keyed by it; a redirected image was never applied).
    /// Stylesheets get the response URL, against which their relative URLs resolve.
    pub(crate) url: String,
    image: bool,
    /// Resource Timing (observers stream): request start (wall ms) and initiatorType.
    pub(crate) t0: f64,
    pub(crate) initiator: &'static str,
}

pub struct TabNet(pub u64);

impl NetProvider for TabNet {
    fn fetch(&self, doc: usize, request: Request, handler: Box<dyn NetHandler>) {
        let tab = self.0;
        arena::outside(|| {
            let url = request.url.to_string();
            // Blitz sets e.g. accept: text/css for stylesheets.
            let mut headers = request.headers.iter().filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned()))).collect();
            let kind = crate::loading::classify(&url, &mut headers);
            let post = match &request.body {
                Body::Bytes(b) if request.method.as_str() == "POST" => Some(b.to_vec()),
                _ => None,
            };
            QUEUE.lock().unwrap().push(PendingFetch { tab, doc, url, headers, post, kind, handler });
        });
    }
}

// ---------------------------------------------------------------------------------------

pub struct Root {
    pub doc: HtmlDocument,
    pub scroll: f64,
    /// Fingerprint of the statics arena this document's pointers into slot 0 assume.
    pub statics_fp: usize,
    /// JavaScript state (the JS context and its heap live in this arena too).
    pub js: crate::jsdom::JsState,
    /// iframes (src/frames): this document's place in the tab's frame tree.
    pub frame: crate::frames::Link,
    /// Animation/transition states seen at the last frame (animation events, anim.rs).
    pub anim: crate::anim::Track,
}

pub enum State {
    Blank,
    Live(Arena),
    Asleep(Hibernated),
    /// In a content process (src/remote.rs).
    Remote(crate::remote::Remote),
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

/// A tab with less than this left in its slot is unloaded (`discard_full`).
const SLOT_HEADROOM: usize = 256 << 20;

/// How much of its slot a tab may use before it is unloaded. `SARKO_TEST_SLOT_MB` lowers it
/// for tests.
pub(crate) fn slot_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        arena::outside(|| std::env::var("SARKO_TEST_SLOT_MB").ok().and_then(|v| v.parse::<usize>().ok()))
            .map_or(arena::SLOT_SIZE - SLOT_HEADROOM, |mb| mb << 20)
    })
}

/// Whether the tab in `slot` (mapped) is about to run out of memory.
pub(crate) fn slot_full(slot: usize) -> bool {
    arena::stats::used(slot) > slot_limit()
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
pub(crate) fn save_counters(a: &Arena) {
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

/// The HTML a navigation to a resource of type `ct` (lowercase) shows, in the tab or a frame:
/// documents as they are, images, text and others in a page made for them. Text must never be
/// parsed as markup.
fn shown_html(ct: &str, url: &str, body: String, len: usize) -> String {
    // By essence: "openxmlformats" or "name=a.html" must not be parsed as markup.
    let essence = crate::jsdom::mime_essence(ct);
    if matches!(essence.as_str(), "" | "text/html" | "text/xml" | "application/xml") || essence.ends_with("+xml") {
        body
    } else if ct.starts_with("image/") {
        format!("<body style='margin:0;background:#222'><img src=\"{}\" style='max-width:100%'></body>", esc(url))
    } else if ct.starts_with("text/") || ct.contains("json") || ct.contains("javascript") {
        // The parser drops a newline right after <pre>: not one of the text's.
        format!("<pre>\n{}</pre>", esc(&body))
    } else {
        format!("<h1>Cannot display this file</h1><p>{} ({len} bytes)</p>", esc(ct))
    }
}

/// A URL of the host's own pages.
pub fn is_host_url(url: &str) -> bool {
    url.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("sarko:"))
}

/// The page of a failed load: the host's (`api::policy`), else a plain one.
fn error_html(tab: u64, url: &str, error: &str) -> String {
    crate::api::policy::error_page(tab, url, error)
        .unwrap_or_else(|| format!("<!doctype html><title>Problem loading page</title><h1>Problem loading page</h1><p>{}</p><p>{}</p>", esc(url), esc(error)))
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

static SEARCH: Mutex<&str> = Mutex::new("https://www.google.com/search?q=");

/// The search URL typed text is appended to (the host's search engine setting).
pub fn set_search(template: &'static str) {
    *SEARCH.lock().unwrap_or_else(|e| e.into_inner()) = template;
}

fn search_url(query: &str) -> String {
    format!("{}{query}", SEARCH.lock().unwrap_or_else(|e| e.into_inner()))
}

/// What the address bar does with typed text: a URL as typed, a host (+ path) over https,
/// local hosts over http, else a search with the chosen engine. A leading "?" forces a search;
/// a host needs a non-numeric top-level label of 2+ letters ("3.14" and "file.1" search) unless
/// it is a full IPv4 address.
pub fn normalize_url(input: &str) -> String {
    let s = input.trim();
    let host = s.split(['/', '?', '#']).next().unwrap_or_default();
    let name = host.rsplit_once('@').map_or(host, |(_, h)| h).split(':').next().unwrap_or_default();
    let tld = name.rsplit('.').next().unwrap_or_default();
    let ipv4 = name.split('.').count() == 4 && name.split('.').all(|p| p.parse::<u8>().is_ok());
    let hostish = name.contains('.') && !name.ends_with('.') && !name.starts_with('.') && (ipv4 || (tld.len() >= 2 && tld.chars().all(|c| c.is_alphabetic() || c == '-')));
    let scheme = s.split_once(':').is_some_and(|(sc, rest)| matches!(sc.to_ascii_lowercase().as_str(), "about" | "file" | "data" | "sarko") && !rest.is_empty());
    if s.starts_with('?') {
        let q: String = url::form_urlencoded::byte_serialize(s[1..].trim().as_bytes()).collect();
        search_url(&q)
    } else if s.contains("://") || scheme {
        s.to_string()
    } else if (name == "localhost" || name.starts_with("127.") || host.starts_with('[')) && !s.contains(' ') {
        format!("http://{s}")
    } else if hostish && !s.contains(char::is_whitespace) {
        format!("https://{s}")
    } else {
        let q: String = url::form_urlencoded::byte_serialize(s.as_bytes()).collect();
        search_url(&q) // the search engine setting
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
<p>Every tab is one memory arena: Stylo styles, Taffy and Parley lay out, Vello paints, SpiderMonkey
runs scripts. Press <kbd>Ctrl+Alt+H</kbd> to hibernate a tab to disk and revive
it, or close the window and start again: tabs come back from their snapshots.</p>
<div class="sites">
<a href="https://example.com/">example.com<span>simple</span></a>
<a href="https://news.ycombinator.com/">Hacker News<span>tables</span></a>
<a href="https://en.wikipedia.org/wiki/Hibernation_(computing)">Wikipedia<span>long article</span></a>
<a href="https://html.duckduckgo.com/html/?q=rust+browser+engine">DuckDuckGo<span>search, no JS</span></a>
<a href="https://lobste.rs/">Lobsters<span>links</span></a>
<a href="https://developer.mozilla.org/en-US/docs/Web/CSS/display">MDN<span>docs</span></a>
</div>
<p><kbd>Ctrl+L</kbd> address bar · <kbd>Ctrl+T</kbd> new tab · <kbd>Ctrl+W</kbd> close ·
<kbd>Ctrl+Shift+T</kbd> reopen · <kbd>Ctrl+Tab</kbd> / <kbd>Ctrl+1..9</kbd> switch ·
<kbd>Alt+Left/Right</kbd> back/forward · <kbd>F5</kbd> reload · <kbd>Ctrl+F</kbd> find ·
<kbd>Ctrl +/-/0</kbd> zoom · <kbd>F12</kbd> developer tools · <kbd>Shift+F12</kbd> diagnostics ·
<kbd>Ctrl+Shift+H</kbd> hibernate background tabs. Right-click a tab for hibernate/wake.</p>
</div></body></html>"#;

pub struct App {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub next_tab: u64,
    /// Scripts set up for the first document of a spare content process (preboot.rs).
    pub warm: Option<crate::preboot::Prepared>,
    pub next_req: u32,
    pub fetcher: net::Fetcher,
    /// Request id -> Blitz's handler for a sub-resource request.
    pub handlers: HashMap<u32, Waiting>,
    pub doc_reqs: HashMap<u32, u64>,
    /// Script fetches: request id -> (tab id, script index).
    pub script_reqs: HashMap<u32, (u64, usize, f64)>,
    /// fetch() from page JS: request id -> (tab id, JS fetch id).
    pub js_fetch_reqs: HashMap<u32, (u64, u32)>,
    pub js_enabled: bool,
    /// GPU/CPU renderer living outside every arena (None: legacy in-arena raster).
    pub renderer: Option<crate::render::Renderer>,
    pub files: Files,
    pub statics_fp: usize,
    /// Something the host shows about tabs changed (and the partial-repaint gate).
    pub chrome_dirty: bool,
    pub content_dirty: bool,
    /// Animation-only frames (anim/damage.rs).
    pub anim_frames: crate::anim::damage::Frames,
    pub w: usize,
    pub h: usize,
    pub status: String,
    pub dir: PathBuf,
    pub idle_after: Duration,
    /// The active tab is on screen. False in a content process whose tab the broker hides
    /// (ipc Msg::Visible): it then gets no animation frames and throttled timers.
    pub visible: bool,
    /// Tabs (ids) an embedder shows on screen besides the active one (split views).
    pub shown_views: Vec<u64>,
    pub exiting: bool,
    /// Tab (id) `activate` left asleep to show its last frame first; `tick_js` wakes it.
    pub waking: Option<u64>,
    pub overrides: crate::api::Overrides,
    /// Content processes of `State::Remote` tabs (src/remote.rs); None: one process.
    pub remote: Option<Box<crate::ipc::tabs::Tabs>>,
    /// Page area the host's own UI takes from the window (CSS px).
    pub insets: crate::api::Insets,
    /// Tab events for the host (src/api/events.rs); None: nobody listens, nothing is queued.
    pub events: Option<Vec<crate::api::TabEvent>>,
    /// Host lines of session.txt: written by save, returned by restore.
    pub host_lines: Vec<String>,
}

impl Drop for App {
    /// Sub-resource handlers live in their tabs' arenas, which go first (`tabs`): never drop them
    /// (as `forget_handlers`; it crashed when closing the browser during a load).
    fn drop(&mut self) {
        for (_, w) in self.handlers.drain() {
            std::mem::forget(w.handler);
        }
    }
}

impl App {
    pub fn view(&self) -> (u32, u32) {
        (self.w as u32, (self.h.saturating_sub(self.insets.top + self.insets.bottom)).max(1) as u32)
    }

    /// The host's UI changed size: the page area and remote views (at their next tick) follow.
    pub fn set_insets(&mut self, insets: crate::api::Insets) {
        if self.insets != insets {
            self.insets = insets;
            crate::input::set_screen_top(insets.top);
            (self.content_dirty, self.chrome_dirty) = (true, true);
        }
    }

    /// Device pixels per CSS pixel: the renderer's (monitor DPI / 96), 1 without one.
    /// `w`, `h`, insets, pointer and scroll coordinates are CSS pixels throughout.
    pub fn scale(&self) -> f64 {
        self.renderer.as_ref().map_or(1.0, |r| r.scale())
    }

    /// Blitz viewport for a `w` x `h` CSS-pixel area at the current scale.
    pub fn viewport(&self, w: u32, h: u32) -> Viewport {
        let s = self.scale();
        Viewport::new((w as f64 * s).round() as u32, (h as f64 * s).round() as u32, s as f32, ColorScheme::Light)
    }

    pub fn snap_path(&self, slot: usize) -> PathBuf {
        self.dir.join(format!("slot-{slot}.snap"))
    }

    pub fn new_tab(&mut self, url: &str) {
        // Pages reach here (ctrl+click, middle click): the host's own pages are opened with
        // `push_tab` and `load_html`, never by URL.
        let url = if is_host_url(url) { "about:blank" } else { url };
        self.active = self.push_tab(vec![url.to_string()], 0);
        self.load(self.active, url.to_string(), false);
    }

    /// A tab with this history, not loaded and not activated; returns its index.
    pub fn push_tab(&mut self, history: Vec<String>, hist: usize) -> usize {
        self.tabs.push(Tab {
            id: self.next_tab,
            state: State::Blank,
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
        self.tabs.len() - 1
    }

    /// Start loading `url` in tab `i`; the arena is replaced when the response arrives.
    pub fn load(&mut self, i: usize, url: String, push: bool) {
        self.load_from(i, url, push, None)
    }

    /// `load` for a navigation the page started: `referrer` (the page's URL) makes the
    /// request look like one (Referer, sec-fetch-site, SameSite cookie context).
    pub fn load_from(&mut self, i: usize, url: String, push: bool, referrer: Option<String>) {
        self.load_mode(i, url, push, referrer, net::CacheMode::Default)
    }

    /// `load_from` with the document request's Fetch cache mode (net/cache.rs): reload =
    /// NoCache, hard reload = Reload (its sub-resources too), back/forward = ForceCache after
    /// the back/forward cache (bfcache.rs) had no page for the entry.
    pub fn load_mode(&mut self, i: usize, url: String, push: bool, referrer: Option<String>, mode: net::CacheMode) {
        // `sarko:` pages are the host's own (they change its settings): a web page must never
        // reach them.
        let host = is_host_url(&url);
        // HTML "navigate to a javascript: URL": the script runs in the current page and the
        // page stays (href="javascript:void(0)" links, bookmarklets typed in the address bar).
        // ponytail: a string result does not replace the document (rare; HTML says it should).
        if let Some(code) = javascript_url(&url) {
            let _ = self.eval_page(i, &code);
            self.content_dirty = true;
            return;
        }
        if host {
            // Refused unless the tab is on such a page already (a new entry also needs the
            // document on screen to be one), and when nobody listens to show it.
            let shown = self.tabs[i].root().is_none_or(|r| is_host_url(r.doc.url().as_str()));
            if !is_host_url(self.tabs[i].url()) || (push && !shown) || self.events.is_none() {
                self.status = format!("blocked navigation to {url}");
                return;
            }
            if mode == net::CacheMode::ForceCache && crate::bfcache::restore(self, i, &url) {
                (self.content_dirty, self.chrome_dirty) = (true, true);
                return;
            }
            // Leave a content process now: until the host answers, its next tick would copy its
            // own history position back over the tab's.
            if matches!(self.tabs[i].state, State::Remote(_)) {
                self.remote_close(i);
                self.tabs[i].state = State::Blank;
                self.tabs[i].doc_req = None;
            }
            let tab = self.tabs[i].id;
            crate::api::events::push(&mut self.events, || TabEvent::HostPage { tab, url: url.clone(), push });
            return;
        }
        if matches!(self.tabs[i].state, State::Remote(_)) && self.remote_load(i, &url, push, mode) {
            return;
        }
        // Forms/navigation hook (src/forms): fragment navigation and history traversal within the document.
        if crate::forms::same_document(self, i, &url, push) {
            return;
        }
        // Embedder policy (src/api/policy.rs): cancel or redirect a new document load.
        let url = match crate::api::policy::will_navigate(self.tabs[i].id, &url) {
            crate::api::policy::Nav::Allow => url,
            crate::api::policy::Nav::Redirect(u) => u,
            crate::api::policy::Nav::Cancel => return,
        };
        if mode == net::CacheMode::ForceCache && crate::bfcache::restore(self, i, &url) {
            self.content_dirty = true;
            self.chrome_dirty = true;
            return;
        }
        if self.remote_load(i, &url, push, mode) {
            return;
        }
        let page = (url == HOME).then(|| START_PAGE.to_string());
        self.open_document(i, url, push, referrer, mode, page);
    }

    /// Show the host's own page `html` in tab `i` as the document of `url`. Host only: the
    /// answer to `TabEvent::HostPage` and to the host's own navigations.
    pub fn load_html(&mut self, i: usize, url: String, html: String, push: bool) {
        // A content process only shows web pages: this closes it.
        if self.remote_load(i, &url, push, net::CacheMode::Default) || crate::forms::same_document(self, i, &url, push) {
            return;
        }
        self.open_document(i, url, push, None, net::CacheMode::Default, Some(html));
    }

    /// Record the history entry and fetch `url`, or parse `page` as its response.
    fn open_document(&mut self, i: usize, url: String, push: bool, referrer: Option<String>, mode: net::CacheMode, page: Option<String>) {
        if push {
            crate::bfcache::prune(self, self.tabs[i].id, self.tabs[i].hist);
        }
        crate::sw::install_router(self);
        net::set_tab_cache_mode(self.tabs[i].id, if mode == net::CacheMode::Reload { mode } else { net::CacheMode::Default });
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
        let fetched = page.is_none().then(|| url.clone());
        if let Some(body) = page {
            let res = Ok(net::Response { url: url.clone(), status: 200, content_type: "text/html".into(), body: body.into_bytes(), headers: Vec::new() });
            self.document_arrived(i, &res);
        } else {
            let mut headers: Vec<(String, String)> = referrer.filter(|r| r.starts_with("http")).map(|r| ("referer".to_string(), r)).into_iter().collect();
            if mode != net::CacheMode::Default {
                headers.push(mode.header());
            }
            if crate::stream::mode() == crate::stream::Mode::Off {
                self.fetcher.start_kind_with(self.tabs[i].id, id, url, "GET".into(), None, headers, "document");
            } else {
                self.fetcher.start_streaming(self.tabs[i].id, id, url, "GET".into(), None, headers, "document");
            }
        }
        if let Some(url) = fetched {
            crate::preboot::prepare(self, i, &url); // while the request is on its way
        }
        self.chrome_dirty = true;
    }

    /// Drop (without running) every pending sub-resource handler of a tab; used before its
    /// arena is reset or discarded, since the handlers live in that arena.
    pub fn forget_handlers(&mut self, tab: u64) {
        let ids: Vec<u32> = self.handlers.iter().filter(|(_, w)| w.tab == tab).map(|(k, _)| *k).collect();
        for id in ids {
            if let Some(Waiting { handler: h, .. }) = self.handlers.remove(&id) {
                std::mem::forget(h);
            }
        }
        QUEUE.lock().unwrap().retain_mut(|p| p.tab != tab || {
            std::mem::forget(std::mem::replace(&mut p.handler, Box::new(Nop)));
            false
        });
        // Their responses, if any still come, are for this document: not counted, not run.
        self.script_reqs.retain(|_, s| s.0 != tab);
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) {
            t.pending = 0;
        }
    }

    /// Make sure a new arena can be had for tab `keep`. When every slot is taken, give up the
    /// oldest back/forward page, else the document of the hibernated tab used longest ago: its
    /// tab stays, with its URL, history and captured page state, and loads again when shown.
    fn free_slot(&mut self, keep: usize) -> bool {
        if arena::slot_free() || crate::sw::free_one() || crate::bfcache::drop_oldest(self) {
            return true;
        }
        let lru = (0..self.tabs.len())
            .filter(|&j| j != keep && !self.shown(j) && matches!(self.tabs[j].state, State::Asleep(_)))
            .min_by_key(|&j| self.tabs[j].last_active);
        let Some(j) = lru else { return false };
        let State::Asleep(h) = std::mem::replace(&mut self.tabs[j].state, State::Blank) else { return false };
        log::info!(target: "hibernate", "all arena slots in use: unloading tab {}", self.tabs[j].id);
        let path = self.snap_path(h.slot());
        drop(h);
        let _ = std::fs::remove_file(path);
        if let Some(r) = self.renderer.as_mut() {
            r.drop_last(self.tabs[j].id);
        }
        self.tabs[j].note = "unloaded to free memory; reloads when shown".into();
        arena::slot_free()
    }

    pub fn document_arrived(&mut self, i: usize, res: &Result<net::Response, String>) {
        // The new document's scripts get their full time again (content processes).
        crate::js::LEAVING.store(false, std::sync::atomic::Ordering::Relaxed);
        let tab_id = self.tabs[i].id;
        // stream.rs: `res` is the prefix of a document still arriving. A preview it replaces
        // is never a back/forward page.
        let preview = std::mem::take(&mut self.tabs[i].load.preview_next);
        let was_preview = std::mem::replace(&mut self.tabs[i].load.previewing, preview);
        // A user who scrolled the preview stays there.
        let scroll = if was_preview { self.tabs[i].root().map_or(0.0, |r| r.scroll) } else { 0.0 };
        // bfcache.rs: unload the shown document (kept when it stays on screen as the previous page).
        let kept = !was_preview && self.tabs[i].root().is_some() && self.tabs[i].load.gate.is_none() && !crate::loading::legacy();
        crate::bfcache::unloading(self, i, kept);
        if let Some(a) = self.tabs[i].arena() {
            crate::gpu::on_close(a.slot()); // gpu-apis: the old document's GPU objects
        }
        self.forget_handlers(tab_id);
        self.tabs[i].pending = self.tabs[i].load.preloads_in_flight(); // stream.rs: sent early
        self.tabs[i].load.response();
        self.tabs[i].load.transport(res);
        // Navigation Timing (observers stream): navigation start, response, body size, status.
        let now = crate::jsdom::now_ms();
        let nav_timing = [now - self.tabs[i].load.t.response_ms, now, now, res.as_ref().map_or(0, |r| r.body.len()) as f64, res.as_ref().map_or(0.0, |r| r.status as f64)];
        // The arena made while the request was on its way (preboot.rs).
        let vp = self.page_viewport(i);
        let booted = match res {
            _ if preview => None, // the whole document takes it
            Ok(r) => crate::preboot::take(&mut self.tabs[i], r, &vp),
            Err(_) => {
                self.tabs[i].load.prepared = None;
                None
            }
        };
        let prepared = booted.is_some();
        let state = std::mem::replace(&mut self.tabs[i].state, State::Blank);
        // A painted page stays on screen (in its own arena) until the new one may paint.
        let mut prev = None;
        let arena = match state {
            // With no slot to be had the new page takes the old one's (`reset` below) instead.
            State::Live(a) if a.root() != 0 && self.tabs[i].load.gate.is_none() && !crate::loading::legacy() && (prepared || self.free_slot(i)) => {
                prev = Some(a);
                booted.map_or_else(Arena::create, Ok)
            }
            State::Live(a) if !prepared => a.reset(),
            State::Asleep(h) => {
                let p = self.snap_path(h.slot());
                drop(h);
                let _ = std::fs::remove_file(p);
                booted.map_or_else(Arena::create, Ok)
            }
            State::Live(_) | State::Blank | State::Remote(_) => {
                if !prepared {
                    self.free_slot(i);
                }
                booted.map_or_else(Arena::create, Ok)
            }
        };
        let arena = match arena {
            Ok(a) => a,
            Err(e) => {
                self.status = format!("cannot create arena: {e}");
                return;
            }
        };
        crate::sw::document_created(arena.slot(), tab_id);
        let (html, url, enc) = match res {
            Ok(r) => {
                let ct = r.content_type.to_ascii_lowercase();
                // encoding stream: BOM, charset, <meta> prescan (webstd/encoding.rs).
                let (body, enc) = crate::webstd::encoding::decode_document(&r.body, &ct, &r.url, None);
                (shown_html(&ct, &r.url, body, r.body.len()), r.url.clone(), Some(enc))
            }
            Err(e) => (error_html(tab_id, self.tabs[i].url(), e), self.tabs[i].url().to_string(), None),
        };
        if url.starts_with("http") && !crate::loading::legacy() {
            if !preview {
                self.preload(i, &html, &url);
            }
        }
        // <noscript> is raw text while page JS runs (vendor/blitz-html SARKO_SCRIPTING); also
        // covers iframe documents and innerHTML parsed later in this process.
        let js = self.js_enabled && crate::api::policy::javascript(tab_id); // embedder content setting (src/api)
        blitz_html::SARKO_SCRIPTING.store(js, std::sync::atomic::Ordering::Relaxed);
        let files = &self.files;
        let fp = self.statics_fp;
        let hidden = !self.shown(i); // Page Visibility from the first script on
        let t_parse = Instant::now();
        arena.enter(|| {
            let base = if url.starts_with("about:") { None } else { Some(url.clone()) };
            let config = DocumentConfig {
                viewport: Some(vp),
                base_url: base,
                net_provider: Some(Arc::new(TabNet(tab_id))),
                // iframes (src/frames): sub-documents become frames with their own JS realm.
                html_parser_provider: Some(if preview { Arc::new(blitz_html::HtmlProvider) } else { Arc::new(crate::frames::Provider) }),
                font_ctx: Some(common::pack_font_ctx(files)),
                style_threading: style_threading(),
                ..Default::default()
            };
            let doc = HtmlDocument::from_html(&html, config);
            if prepared {
                return crate::preboot::attach(arena.root() as *mut Root, doc, scroll, hidden, &nav_timing);
            }
            let mut js = crate::jsdom::JsState::default();
            js.hidden = hidden;
            let root = Box::new(Root { doc, scroll, statics_fp: fp, js, anim: Default::default(), frame: Default::default() });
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
        if preview {
            self.tabs[i].state = State::Live(arena);
            self.content_dirty = true;
            return;
        }
        let t_scripts = Instant::now();
        // Scripts: external ones are fetched; all run in document order as code arrives.
        let p = arena.root() as *mut Root;
        // SAFETY: p is the new document's live root; a plain array, no allocation.
        unsafe { (*p).js.nav_timing = Some(nav_timing) };
        // SAFETY: as above.
        unsafe { (*p).js.tab = tab_id };
        // SAFETY: as above; a `&'static Encoding` points into the exe image.
        unsafe { (*p).js.text.doc = enc };
        // Embedding hook (src/embed/hooks.rs): register the document, run a view's preload. No-op outside sarko-host.
        arena.enter(|| crate::embed::hooks::document_created(tab_id, p));
        let wanted = if js { arena.enter(|| crate::jsdom::collect_scripts(p)) } else { Vec::new() };
        let headers = arena.enter(|| wanted.iter().map(|&(k, _)| crate::jsdom::script_headers(p, k)).collect::<Vec<_>>());
        let urls: Vec<(usize, String, Vec<(String, String)>)> = wanted.iter().zip(&headers).map(|((k, u), h)| (*k, outside_copy(u), arena::outside(|| h.clone()))).collect();
        arena.enter(|| drop((wanted, headers)));
        for (k, url, headers) in urls {
            // A streamed body's scanner may have requested it already (stream.rs). Never a module:
            // it is a CORS request, and a preload is not (a redirect may have led it to another origin).
            let adopted = if crate::jsdom::is_module(p, k) { crate::loading::Adopt::No } else { self.tabs[i].load.adopt(&url, crate::loading::Kind::Other) };
            match adopted {
                crate::loading::Adopt::Flight(req) => {
                    self.tabs[i].pending = self.tabs[i].pending.saturating_sub(1); // counted as a script now
                    self.script_reqs.insert(req, (tab_id, k, crate::jsdom::now_ms()));
                    continue;
                }
                crate::loading::Adopt::Ready(req) => {
                    self.script_reqs.insert(req, (tab_id, k, crate::jsdom::now_ms()));
                    continue;
                }
                crate::loading::Adopt::No => {}
            }
            let id = self.next_req;
            self.next_req += 1;
            self.script_reqs.insert(id, (tab_id, k, crate::jsdom::now_ms()));
            self.fetcher.start_kind_with(tab_id, id, url, "GET".into(), None, headers, "script"); // resource type for embedder request hooks
        }
        // Forms/navigation hook (src/forms): history entry, opener, meta refresh, before page scripts.
        arena.enter(|| crate::forms::document_created(p, tab_id, self.tabs[i].hist, self.tabs[i].history.len()));
        if js {
            arena.enter(|| crate::jsdom::run_scripts(p));
        }
        if res.is_ok() {
            crate::api::events::push(&mut self.events, || TabEvent::Visited { tab: tab_id, url: url.clone(), title: self.tabs[i].title.clone() });
        }
        let tab = &mut self.tabs[i];
        tab.load.t.scripts_ms = t_scripts.elapsed().as_secs_f64() * 1000.0;
        tab.load.t.js_ms = tab.load.t.scripts_ms;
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
            let tab = &self.tabs[i];
            crate::api::events::push(&mut self.events, || TabEvent::Title { tab: tab.id, url: tab.url().to_string(), title: t.clone() });
            self.tabs[i].title = t;
        }
    }

    /// Why tab `i` cannot hibernate yet, if it cannot (shown in the refusal).
    fn loading_reason(&self, i: usize) -> Option<String> {
        let t = &self.tabs[i];
        if t.pending > 0 || t.doc_req.is_some() {
            return Some(format!("{} sub-resources, document request {}", t.pending, t.doc_req.is_some()));
        }
        let r = t.root()?;
        if r.js.blocks_sleep() {
            let f = r.js.fetches.first().map_or("", |f| f.url.as_str());
            return Some(format!("scripts/fetches/imports {:?}, first fetch {f:.120}", r.js.progress()));
        }
        // At exit the snapshot goes first: the revived transaction finds its lock gone and aborts.
        if !self.exiting && crate::web::writing(r as *const Root as *mut Root) {
            return Some("an IndexedDB write transaction".into());
        }
        if !self.exiting && crate::web::decoding(r as *const Root as *mut Root) {
            return Some("an image is being decoded".into());
        }
        crate::frames::busy(r).then(|| "a frame is loading".into())
    }

    /// Hibernate tab `i`. Refused while it still waits for network responses (their
    /// handlers could not survive a revive in another process).
    pub fn sleep(&mut self, i: usize) -> Result<(f64, usize), String> {
        self.sleep_to(i, None).map(|(ms, bytes, _)| (ms, bytes))
    }

    /// `sleep` into `file` (an empty, writable file a broker opened) instead of `snap_path`;
    /// a tab revived with `Hibernated::revive_from_rw` rewrites only what changed into the
    /// file it came from instead (third value true, `file` unused).
    pub fn sleep_to(&mut self, i: usize, file: Option<std::fs::File>) -> Result<(f64, usize, bool), String> {
        // Asked, not waited for: a page stuck in a script must not stop the window.
        if let Some(asked) = self.remote_with(i, |tabs, j| {
            let live = tabs.tabs[j].proc.is_some();
            tabs.begin_hibernate(j, false, false);
            live
        }) {
            return if asked { Ok((0.0, 0, false)) } else { Err("tab is not live".into()) };
        }
        if let Some(why) = self.loading_reason(i) {
            return Err(format!("tab is still loading ({why})"));
        }
        self.tabs[i].load.abandon(); // a snapshot never holds a gate or a previous page
        crate::session::take_captured(); // drop a stale capture: on_freeze makes this tab's
        use crate::framelog::{lap, Cause};
        let mut step = Instant::now();
        // What the tab shows now, kept to be shown at once when it is clicked (render/last.rs).
        let (vw, vh) = self.view();
        if let (false, Some(r), Some(root)) = (self.exiting, self.renderer.as_mut(), self.tabs[i].root()) {
            r.capture_last(self.tabs[i].id, &mut root.doc, (0, 0, vw, vh));
        }
        lap(Cause::SleepShot, &mut step);
        crate::anim::pause(self.tabs[i].id); // animations are paused while hibernated
        if let (Some(a), Some(r)) = (self.tabs[i].arena(), self.tabs[i].root()) {
            let p = r as *mut Root;
            a.enter(|| crate::jsdom::on_freeze(p));
            a.enter(|| crate::frames::on_freeze(p)); // iframes: freeze every frame's realm
            a.enter(|| crate::web::on_freeze(p)); // web stream: close sockets, finish canvases
        }
        // Kept beside the snapshot: the floor when it cannot be revived (session.rs).
        if let Some(s) = crate::session::take_captured() {
            self.tabs[i].load.restore = Some(s);
        }
        let state = std::mem::replace(&mut self.tabs[i].state, State::Blank);
        let State::Live(a) = state else {
            self.tabs[i].state = state;
            return Err("tab is not live".into());
        };
        save_counters(&a);
        crate::session::stamp(&a); // which session entry this snapshot belongs to (session.rs)
        let bytes = a.used();
        let path = self.snap_path(a.slot());
        lap(Cause::SleepFreeze, &mut step);
        arena::SNAPSHOT_FILE_US.store(0, std::sync::atomic::Ordering::Relaxed);
        let t0 = Instant::now();
        let res = match file {
            Some(f) => a.hibernate_kept(f, self.exiting),
            None if self.exiting => a.hibernate_durable(&path).map(|h| (h, false)),
            // The snapshot is written on a thread (src/arena_snapshot.rs write_later).
            None => a.hibernate_later(&path).map(|h| (h, false)),
        };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        lap(Cause::SleepWrite, &mut step);
        crate::framelog::split(Cause::SleepWrite, Cause::SleepFile, arena::SNAPSHOT_FILE_US.load(std::sync::atomic::Ordering::Relaxed));
        match res {
            Ok((h, in_place)) => {
                self.tabs[i].state = State::Asleep(h);
                self.tabs[i].note = format!("hibernated {} in {ms:.1} ms", mb(bytes));
                let tab = self.tabs[i].id;
                crate::api::events::push(&mut self.events, || TabEvent::Slept { tab, ms, bytes });
                self.chrome_dirty = true;
                Ok((ms, bytes, in_place))
            }
            Err(e) => Err(format!("hibernate failed: {e}")),
        }
    }

    pub fn wake(&mut self, i: usize) -> Result<f64, String> {
        if let Some(res) = self.remote_with(i, |tabs, j| tabs.revive(j)) {
            (self.content_dirty, self.chrome_dirty) = (true, true);
            return res;
        }
        let state = std::mem::replace(&mut self.tabs[i].state, State::Blank);
        let State::Asleep(h) = state else {
            self.tabs[i].state = state;
            return Err("tab is not hibernated".into());
        };
        let path = self.snap_path(h.slot());
        let t0 = Instant::now();
        let a = h.revive(&path).map_err(|e| e.to_string())?;
        // The first wake of the run, split for the host's stats: mapping (read, verify, rebase) here,
        // the page's resume hooks in "wake tab".
        crate::stats::stage("revive map", t0.elapsed());
        let res = self.adopt(i, a, t0);
        crate::framelog::lap(crate::framelog::Cause::Wake, &mut { t0 });
        res
    }

    /// Make tab i live with an arena revived by the caller (a content process maps the
    /// snapshot from a file handle its broker sent); `t0` = when the revive started.
    pub fn adopt(&mut self, i: usize, a: Arena, t0: Instant) -> Result<f64, String> {
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let root = unsafe { &*(a.root() as *const Root) };
        if root.statics_fp != self.statics_fp {
            // Pointers into slot 0 or the font pack assume another statics layout or other font
            // files (common::statics_fp): discard, reload (with the kept page state).
            drop(a);
            return Err("snapshot was made with different statics or font files".into());
        }
        restore_counters(&a);
        let p = a.root() as *mut Root;
        let hidden = !self.shown(i);
        // SAFETY: p is the revived arena's live root; a plain integer, no allocation.
        unsafe { (*p).js.tab = self.tabs[i].id };
        a.enter(|| crate::jsdom::on_revive(p, hidden));
        a.enter(|| crate::frames::on_revive(p, hidden)); // iframes: every frame's realm
        a.enter(|| crate::web::on_revive(p)); // web stream: reopen streams, revive workers
        self.tabs[i].state = State::Live(a);
        self.tabs[i].load.restore = None; // revived: the page has its own state
        crate::anim::pause(self.tabs[i].id); // continue from the hibernated frame
        self.tabs[i].note = format!("revived in {ms:.2} ms");
        let tab = self.tabs[i].id;
        crate::api::events::push(&mut self.events, || TabEvent::Woke { tab, ms });
        self.content_dirty = true;
        self.chrome_dirty = true;
        Ok(ms)
    }

    pub fn ensure_live(&mut self) {
        let i = self.active;
        self.tabs[i].last_active = Instant::now();
        match self.tabs[i].state {
            State::Remote(_) => {
                self.remote_with(i, |tabs, j| tabs.ensure_live(j));
            }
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
            // A hibernated tab with a kept last frame shows it in the next frame and wakes on
            // the tick after that (render/last.rs, render_tab, tick_js).
            let (vw, vh) = self.view();
            let id = self.tabs[i].id;
            if matches!(self.tabs[i].state, State::Asleep(_)) && self.renderer.as_mut().and_then(|r| r.last_state(id, (0, 0, vw, vh))).is_some() {
                self.tabs[i].last_active = Instant::now();
                (self.content_dirty, self.chrome_dirty) = (true, true);
                self.waking = Some(id);
                return;
            }
            self.ensure_live();
        }
    }

    pub fn close_tab(&mut self, i: usize) {
        let id = self.tabs[i].id;
        self.forget_handlers(id);
        crate::bfcache::forget_tab(self, id);
        self.remote_close(i);
        let tab = self.tabs.remove(i);
        if let Some(r) = self.renderer.as_mut() {
            r.drop_last(id);
        }
        if let Some(a) = tab.arena() {
            crate::gpu::on_close(a.slot()); // gpu-apis: free the tab's GPU objects
            crate::media::on_close(a.slot()); // youtube: the tab's players and posters
        }
        if let State::Asleep(h) = tab.state {
            let p = self.snap_path(h.slot());
            drop(h);
            let _ = std::fs::remove_file(p);
        }
        if i < self.active || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        // The browser opens its new tab page before it closes the last one (chrome).
        if self.tabs.is_empty() {
            self.new_tab(HOME);
        } else {
            self.activate(self.active.min(self.tabs.len() - 1));
        }
    }

    /// A page asked to close tab `i`: the host decides (`CloseRequested`), else it closes.
    pub(crate) fn request_close(&mut self, i: usize) {
        if self.events.is_none() {
            return self.close_tab(i);
        }
        let tab = self.tabs[i].id;
        crate::api::events::push(&mut self.events, || TabEvent::CloseRequested { tab });
    }

    pub fn round_trip(&mut self) {
        let i = self.active;
        if self.remote_with(i, |tabs, j| tabs.begin_hibernate(j, false, true)).is_some() {
            return;
        }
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
    /// The client and URL of document `doc` (Blitz's id) of tab `tab`, for a CORS request. Ids
    /// can repeat between a revived document and a newer frame: then the opaque client, which
    /// may read only what is public.
    fn asking(&self, tab: u64, doc: usize) -> (net::cors::Client, String) {
        let t = self.tabs.iter().find(|t| t.id == tab);
        let found = t.and_then(|t| Some((t.arena()?, t.root()? as *mut Root))).and_then(|(a, top)| {
            a.enter(|| {
                let mut docs = crate::frames::roots(top);
                // SAFETY: roots() lists live documents of this tab.
                docs.retain(|&d| unsafe { &*d }.doc.id() == doc);
                match docs[..] {
                    [d] => Some(arena::outside(|| (crate::frames::client(d), crate::web::page_url(d)))),
                    _ => None,
                }
            })
        });
        found.unwrap_or_else(|| (net::cors::Client { origin: "null".into(), ..Default::default() }, String::new()))
    }

    fn start_queued(&mut self) {
        let queued: Vec<PendingFetch> = std::mem::take(&mut *QUEUE.lock().unwrap());
        for p in queued {
            let mut headers = p.headers;
            // `<img crossorigin>`: a CORS request of its document (tasks/networking.md).
            let cors = headers.iter().position(|(k, _)| k == blitz_dom::net::SARKO_CROSSORIGIN_HEADER).map(|i| headers.remove(i).1);
            if let Some(how) = &cors {
                let (client, referer) = self.asking(p.tab, p.doc);
                let how = if how == "include" { "cors include" } else { "cors same-origin" };
                headers = net::cors::request_headers(&client.asking(how), &referer, headers);
            }
            let iframe = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("accept") && v.starts_with("text/html"));
            let initiator = match p.kind {
                crate::loading::Kind::Other if iframe => "iframe",
                crate::loading::Kind::Image => "img",
                crate::loading::Kind::Css { .. } => "link",
                crate::loading::Kind::Font { .. } => "css",
                crate::loading::Kind::Other => "other",
            };
            let waiting = Waiting { tab: p.tab, image: matches!(p.kind, crate::loading::Kind::Image), url: p.url.clone(), handler: p.handler, t0: crate::jsdom::now_ms(), initiator };
            // (a preload is no CORS request)
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == p.tab && cors.is_none() && p.post.is_none()) {
                match t.load.adopt(&p.url, p.kind) {
                    crate::loading::Adopt::Flight(req) => {
                        self.handlers.insert(req, waiting);
                        continue;
                    }
                    crate::loading::Adopt::Ready(req) => {
                        t.pending += 1;
                        self.handlers.insert(req, waiting);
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
                // With service workers the referrer says whose worker may answer: the asking
                // document's, never the top page's for a frame's request.
                if cors.is_none() && !crate::sw::enabled() && t.url().starts_with("http") {
                    headers.push(("referer".into(), t.url().to_owned()));
                }
            }
            if cors.is_none() && crate::sw::enabled() {
                let referer = self.asking(p.tab, p.doc).1;
                if referer.starts_with("http") {
                    headers.push(("referer".into(), referer));
                }
            }
            self.handlers.insert(id, waiting);
            if p.url.starts_with("blob:") {
                // An object URL: its bytes are in the page, not on the network.
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == p.tab) {
                    let found = match (t.arena(), t.root()) {
                        (Some(a), Some(r)) => a.enter(|| crate::web::blob(r as *const Root as *mut Root, &p.url)),
                        _ => None,
                    };
                    let res = match found {
                        Some((content_type, body)) => Ok(net::Response { url: p.url, status: 200, content_type, body, headers: Vec::new() }),
                        None => Err("object URL not found".to_string()),
                    };
                    t.load.ready.push((id, res));
                }
                continue;
            }
            let method = if p.post.is_some() { "POST" } else { "GET" };
            self.fetcher.start_with(p.tab, id, p.url, method.into(), p.post, headers);
        }
    }

    /// Whether request `req` is an iframe's document (sw/fetch.rs).
    pub(crate) fn requests_frame(&self, req: u32) -> bool {
        self.handlers.get(&req).is_some_and(|w| w.initiator == "iframe")
    }

    /// Preload scanner (loading.rs): request what the document links before it is parsed;
    /// Blitz's own requests (and the script loader's) adopt these. Scripts and images only
    /// for a streamed body (stream.rs): a whole one is parsed within milliseconds anyway.
    /// Returns the offset of the first parser-blocking script.
    pub(crate) fn preload(&mut self, i: usize, html: &str, url: &str) -> Option<usize> {
        // A controlled page's requests go to its worker, each as what it is.
        if crate::sw::controlled_url(self.tabs[i].id, url) {
            return None;
        }
        use crate::loading::Kind;
        let base = url::Url::parse(url).ok()?;
        let (found, blocking) = crate::loading::scan_preloads(html, &base);
        let streamed = crate::stream::mode() != crate::stream::Mode::Off;
        let scripts = self.js_enabled;
        for (href, kind) in found {
            let wanted = match kind {
                Kind::Other => streamed && scripts,
                Kind::Image => streamed,
                _ => true,
            };
            if !wanted || !self.tabs[i].load.first_scan(&href) {
                continue;
            }
            let id = self.next_req;
            self.next_req += 1;
            let mut headers = vec![("referer".to_string(), url.to_string())];
            if matches!(kind, Kind::Css { .. }) {
                headers.push(("accept".into(), "text/css,*/*;q=0.1".into()));
            }
            let tab = &mut self.tabs[i];
            tab.pending += 1;
            tab.load.preload_started(id, href.clone(), kind);
            match kind {
                Kind::Other => self.fetcher.start_kind_with(tab.id, id, href, "GET".into(), None, headers, "script"),
                Kind::Image => self.fetcher.start_kind_with(tab.id, id, href, "GET".into(), None, headers, "image"),
                _ => self.fetcher.start_with(tab.id, id, href, "GET".into(), None, headers),
            }
        }
        blocking
    }

    /// Open tab `i`'s first-paint gate if its render-blocking resources are in (or the
    /// deadline passed). True when the tab's document may be painted.
    pub fn check_gate(&mut self, i: usize) -> bool {
        let tab = &mut self.tabs[i];
        if tab.load.gate.is_none() {
            // Only the gate may hold a paint. A head stylesheet added later (by script) would
            // make Blitz skip style, layout and paint: white frames until it arrives. Browsers
            // keep rendering. Here, so animation-only frames are covered too.
            if !crate::loading::legacy()
                && let (Some(a), Some(root)) = (tab.arena(), tab.root())
                && root.doc.has_pending_critical_resources()
            {
                a.enter(|| root.doc.sarko_release_render_blocking());
            }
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
        if let Some(prev) = tab.load.open(blocking) {
            crate::bfcache::release(prev); // kept for back/forward, or unmapped
        }
        if i == self.active {
            self.content_dirty = true;
        }
        true
    }

    pub fn pump_network(&mut self) {
        let _part = crate::framelog::scope(crate::framelog::Part::Net);
        crate::bfcache::tick(self); // pages released last frame go to disk now, after its paint
        self.start_queued();
        // fetch() calls made by page scripts.
        let mut starts = Vec::new();
        let mut cancels = Vec::new();
        for t in &self.tabs {
            let Some(r) = t.root() else { continue };
            cancels.extend(r.js.cancels.drain(..).map(|fid| (t.id, fid)));
            for f in r.js.fetches.iter_mut().filter(|f| !f.issued) {
                f.issued = true;
                starts.push((t.id, f.id, outside_copy(&f.url), outside_copy(&f.method), arena::outside(|| (f.body.clone(), f.headers.clone()))));
            }
        }
        // Scripts and module sources discovered after load (inserted <script>, import graph).
        let mut script_starts = Vec::new();
        for t in &self.tabs {
            let (Some(a), Some(r)) = (t.arena(), t.root()) else { continue };
            let p = r as *mut Root;
            for (k, url) in a.enter(|| crate::jsdom::pending_script_urls(p)) {
                let headers = a.enter(|| crate::jsdom::script_headers(p, k));
                script_starts.push((t.id, k, outside_copy(&url), arena::outside(|| headers.clone())));
                a.enter(|| drop(headers));
            }
        }
        for (tab, k, url, headers) in script_starts {
            let id = self.next_req;
            self.next_req += 1;
            self.script_reqs.insert(id, (tab, k, crate::jsdom::now_ms()));
            self.fetcher.start_kind_with(tab, id, url, "GET".into(), None, headers, "script"); // resource type for embedder request hooks
        }
        for (tab, fid) in cancels {
            self.cancel_fetch(tab, fid);
        }
        for (tab, fid, url, method, (body, headers)) in starts {
            if url.starts_with("blob:") {
                // fetch() / XHR of an object URL: answered from the page's own bytes.
                if let Some(t) = self.tabs.iter().find(|t| t.id == tab) {
                    if let (Some(a), Some(r)) = (t.arena(), t.root()) {
                        let p = r as *const Root as *mut Root;
                        a.enter(|| crate::web::fetch_blob(p, fid, &url));
                    }
                }
                continue;
            }
            let id = self.next_req;
            self.next_req += 1;
            self.js_fetch_reqs.insert(id, (tab, fid));
            let body = (method != "GET" && method != "HEAD").then_some(body);
            // Streamed: page code sees body bytes as they arrive (Response.body, media segments).
            self.fetcher.start_streaming(tab, id, url, method, body, headers, "xhr"); // resource type for embedder request hooks
        }
        for (tab_id, req, part) in self.fetcher.poll_parts() {
            if self.doc_reqs.contains_key(&req) {
                if let Some(i) = self.tabs.iter().position(|t| t.id == tab_id) {
                    self.document_part(i, req, part); // stream.rs
                }
                continue;
            }
            let end = matches!(part, net::Part::End(_));
            let fid = if end { self.js_fetch_reqs.remove(&req) } else { self.js_fetch_reqs.get(&req).copied() };
            let (Some((_, fid)), Some(i)) = (fid, self.tabs.iter().position(|t| t.id == tab_id)) else { continue };
            let (Some(a), Some(r)) = (self.tabs[i].arena(), self.tabs[i].root()) else { continue };
            let p = r as *mut Root;
            a.enter(|| match &part {
                net::Part::Head { url, status, content_type, headers } => crate::jsdom::fetch_head(p, fid, *status, content_type, url, headers),
                net::Part::Data(d) => crate::jsdom::fetch_chunk(p, fid, d),
                net::Part::End(r) => crate::jsdom::fetch_end(p, fid, r.as_ref().err().map(|e| e.as_str())),
            });
            // Only if the page's handlers changed something (a beacon's 204 does not).
            // SAFETY: p is this tab's live root, read after its arena work above.
            if i == self.active && unsafe { (*p).js.dirty } {
                self.content_dirty = true;
            }
        }
        self.stream_tick();
        // Left over from an earlier turn first: they arrived first.
        let mut done = Vec::new();
        for t in &mut self.tabs {
            done.extend(t.load.ready.drain(..).map(|(req, res)| (t.id, req, res)));
        }
        done.extend(self.fetcher.poll());
        // Stable sort, so script order is kept (loading.rs `rank`).
        done.sort_by_key(|(tab, req, _)| self.tabs.iter().find(|t| t.id == *tab).map_or(2, |t| t.load.rank(*req)));
        self.parse_sheets(&done);
        // Like TIMER_SLICE: a burst of responses (scripts, a page of thumbnails) is handled in
        // slices with input and a frame between them.
        let started = Instant::now();
        let mut done = done.into_iter();
        let mut handled = 0;
        while let Some((tab_id, req, res)) = done.next() {
            if handled > 0 && (started.elapsed() >= crate::jsdom::TIMER_SLICE || crate::loading::input_waiting()) {
                for (tab_id, req, res) in std::iter::once((tab_id, req, res)).chain(done.by_ref()) {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        t.load.ready.push((req, res));
                    }
                }
                break;
            }
            handled += 1;
            // iframes (src/frames): scripts and fetch() of frame documents.
            if crate::frames::response(self, tab_id, req, &res) {
                continue;
            }
            let Some(i) = self.tabs.iter().position(|t| t.id == tab_id) else { continue };
            if let Some((_, k, t0)) = self.script_reqs.remove(&req) {
                self.tabs[i].load.transport(&res);
                if let (Some(a), Some(r)) = (self.tabs[i].arena(), self.tabs[i].root()) {
                    let p = r as *mut Root;
                    let t = Instant::now();
                    a.enter(|| {
                        let code = match &res {
                            // SAFETY: p is the tab's live root (we are inside its arena).
                            Ok(r) if r.status < 400 => {
                                let code = if crate::jsdom::is_module(p, k) {
                                    let body = r.body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&r.body);
                                    String::from_utf8_lossy(body).into_owned()
                                } else {
                                    crate::webstd::encoding::decode_script(&r.body, &r.content_type, unsafe { (*p).js.text.encoding() })
                                };
                                Some((code, r.content_type.as_str()))
                            }
                            _ => None,
                        };
                        if let Ok(r) = &res {
                            crate::webstd::observe::resource(p, r, "script", t0); // Resource Timing
                        }
                        crate::jsdom::script_arrived(p, k, code);
                    });
                    self.tabs[i].load.t.js_ms += t.elapsed().as_secs_f64() * 1000.0;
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
            let Some(Waiting { handler, url: req_url, image, t0, initiator, .. }) = self.handlers.remove(&req) else {
                // A preload Blitz has not asked for yet: keep the response for when it does.
                if self.tabs[i].load.park(req, res) {
                    self.tabs[i].pending = self.tabs[i].pending.saturating_sub(1);
                }
                continue;
            };
            self.tabs[i].pending = self.tabs[i].pending.saturating_sub(1);
            self.tabs[i].load.transport(&res);
            let (keep, blocking_css) = self.tabs[i].load.fetch_done(req);
            let held = self.tabs[i].load.gate.is_some();
            let Some(a) = self.tabs[i].arena() else {
                std::mem::forget(handler);
                continue;
            };
            let root = unsafe { &mut *(a.root() as *mut Root) };
            let preview_doc = self.tabs[i].load.previewing;
            let t_handler = Instant::now();
            a.enter(|| {
                // HTML "obtain a style sheet": outside quirks mode a sheet must be text/css (a broken
                // type counts as none); with X-Content-Type-Options: nosniff it must be, in any mode.
                let wrong_type = initiator == "link"
                    && matches!(&res, Ok(r) if {
                        let m = crate::jsdom::mime_essence(&r.content_type);
                        let nosniff = r.headers.iter().any(|(k, v)| k == "x-content-type-options" && v.split(',').next().is_some_and(|v| v.trim().eq_ignore_ascii_case("nosniff")));
                        m != "text/css" && (nosniff || (m.contains('/') && !root.doc.sarko_quirks_mode()))
                    });
                match &res {
                    Ok(_) if wrong_type => handler.error(req_url.clone(), "style sheet is not text/css".into()),
                    Ok(_) if !keep => handler.error(req_url.clone(), "font arrived after its font-display swap period".into()),
                    // encoding stream: an iframe document is sniffed like the top one (BOM, charset,
                    // <meta>, then the parent's encoding) and handed on as UTF-8 behind a BOM, which
                    // vendor/blitz-dom's DocumentSrcHandler removes (a second U+FEFF stays content).
                    // A frame shows an HTTP error page like any document (and fires `load`).
                    Ok(r) if initiator == "iframe" => {
                        let ct = r.content_type.to_ascii_lowercase();
                        let (text, enc) = crate::webstd::encoding::decode_document(&r.body, &ct, &r.url, Some(root.js.text.encoding()));
                        crate::frames::PARSING_ENCODING.set(Some(enc));
                        let html = shown_html(&ct, &r.url, text, r.body.len());
                        handler.bytes(r.url.clone(), Bytes::from(format!("\u{FEFF}{html}")))
                    }
                    // (an image: the request URL, and where a redirect led; net.rs ImageHandler)
                    Ok(r) if r.status < 400 && image && r.url != req_url => handler.bytes(format!("{}\n{req_url}", r.url), Bytes::from(r.body.clone())),
                    Ok(r) if r.status < 400 => handler.bytes(r.url.clone(), Bytes::from(r.body.clone())),
                    Ok(r) => handler.error(req_url.clone(), format!("HTTP {}", r.status)),
                    Err(e) => handler.error(req_url.clone(), e.clone()),
                }
                root.doc.handle_messages();
                crate::frames::PARSING_ENCODING.set(None);
                // webstd: load/error events for <link> elements (CSS chunk loaders wait for them).
                if let Ok(r) = &res {
                    crate::webstd::observe::resource(root as *mut Root, r, initiator, t0); // Resource Timing
                }
                if preview_doc {
                    return; // stream.rs: nothing of a preview runs
                }
                crate::jsdom::resource_done(root as *mut Root, &req_url, !wrong_type && matches!(&res, Ok(r) if r.status < 400));
            });
            let t = &mut self.tabs[i].load.t;
            *if image { &mut t.image_ms } else { &mut t.sub_ms } += t_handler.elapsed().as_secs_f64() * 1000.0;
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
            self.watch_load(i); // slowload.rs
        }
    }

    /// Parse the style sheets among `done` side by side on the style pool (tasks/parallel.md).
    /// Their handlers then wait in the document's queue as if they had run in turn: `pump_network`
    /// finds nothing left to hand over, and goes on with each sheet's events and scripts.
    fn parse_sheets(&mut self, done: &[(u64, u32, Result<net::Response, String>)]) {
        struct Parsed;
        impl NetHandler for Parsed {
            fn bytes(self: Box<Self>, _: String, _: Bytes) {}
        }
        for i in 0..self.tabs.len() {
            let (id, Some(a)) = (self.tabs[i].id, self.tabs[i].arena()) else { continue };
            let sheets: Vec<_> = done
                .iter()
                .filter(|(tab, req, _)| *tab == id && self.handlers.get(req).is_some_and(|w| w.initiator == "link"))
                .filter_map(|(_, req, res)| Some((*req, res.as_ref().ok().filter(|r| r.status < 400 && crate::jsdom::mime_essence(&r.content_type) == "text/css" && crate::sheets::parses_apart(&r.body))?)))
                .collect();
            if sheets.len() < 2 || sheets.iter().map(|(_, r)| r.body.len()).sum::<usize>() < 32 << 10 {
                continue; // waking the pool costs more
            }
            let jobs = sheets
                .into_iter()
                .filter_map(|(req, r)| {
                    let handler = std::mem::replace(&mut self.handlers.get_mut(&req)?.handler, Box::new(Parsed));
                    let (url, body) = (r.url.clone(), r.body.clone());
                    let job = move || handler.bytes(url.as_str().into(), Bytes::from(body));
                    Some(Box::new(job) as Box<dyn FnOnce() + Send>)
                })
                .collect();
            a.enter(|| blitz_dom::sarko_run_parallel(jobs));
        }
    }

    /// Tab `i` is the active tab and on screen: it gets animation frames.
    pub fn foreground(&self, i: usize) -> bool {
        i == self.active && self.visible
    }

    /// Rendering steps (animation frames, observers, paint timing) run in tab `i`: not while its
    /// first paint waits for stylesheets. HTML `update the rendering`: a render-blocked document
    /// is left out; its steps would also force layouts of the unstyled page.
    pub fn renders(&self, i: usize) -> bool {
        self.foreground(i) && self.tabs[i].load.gate.is_none()
    }

    /// Tab `i` is on screen: the focused tab or a view an embedder shows (`shown_views`).
    /// Drives Page Visibility (document.visibilityState) at once and, after HIDDEN_AFTER off
    /// screen, throttling.
    pub fn shown(&self, i: usize) -> bool {
        self.foreground(i) || self.shown_views.contains(&self.tabs[i].id)
    }

    /// Whether tab `i` is throttled as a hidden page: timers at most once a second
    /// (jsdom::timer_clock); a tab playing media is exempt, as in Chrome.
    pub fn throttled(&self, i: usize) -> bool {
        self.hidden(i) && !self.audible(i)
    }

    /// Tab `i` has been off screen for HIDDEN_AFTER: its timers are throttled and its video
    /// frames are not converted.
    pub fn hidden(&self, i: usize) -> bool {
        !self.shown(i) && self.tabs[i].last_active.elapsed() >= HIDDEN_AFTER
    }

    /// Run due JS timers in every live tab and follow page-initiated navigations.
    pub fn tick_js(&mut self) {
        crate::web::frame(self); // web stream: profile store, cookie persistence
        self.remote_tick(); // process per tab (src/remote.rs)
        crate::sw::tick(self); // service workers: hosts, routed requests, messages
        crate::imagecodec::sweep(); // decoded pixels of images not drawn lately (tab-economy)
        if crate::imagecodec::take_landed() | crate::gpu::gl::remote::frame_drawn() {
            self.content_dirty = true; // decodes queued by a paint finished (imagecodec workers)
        }
        // The active tab's last frame was shown (activate): wake it now. Also when that frame is
        // gone before it was drawn (render/last.rs keeps a few, of one size): nothing would draw it.
        let (vw, vh) = self.view();
        let (i, id) = (self.active, self.tabs.get(self.active).map_or(0, |t| t.id));
        if i < self.tabs.len() && matches!(self.tabs[i].state, State::Asleep(_)) {
            let last = self.renderer.as_mut().and_then(|r| r.last_state(id, (0, 0, vw, vh)));
            if last == Some(crate::render::LastState::Shown) || (last.is_none() && self.waking == Some(id)) {
                self.waking = None;
                self.ensure_live();
            }
        }
        let now = crate::jsdom::now_ms();
        // last_active = when the tab was last visible: hidden-tab throttling and auto_sleep
        // count from the moment it was hidden, not from when it was opened.
        for i in 0..self.tabs.len() {
            if self.shown(i) {
                self.tabs[i].last_active = Instant::now();
            }
        }
        for t in &mut self.tabs {
            crate::session::apply_restore(t); // page state of a tab that reloaded instead of reviving
        }
        let mut navs = Vec::new();
        let mut full = Vec::new();
        let mut dirty_active = false;
        for (i, t) in self.tabs.iter().enumerate() {
            let (Some(a), Some(r)) = (t.arena(), t.root()) else { continue };
            if t.load.previewing {
                continue; // stream.rs: nothing of a preview runs
            }
            let p = r as *mut Root;
            let active = self.renders(i);
            let shown = self.shown(i);
            let clock = crate::jsdom::timer_clock(now, self.throttled(i));
            crate::media::set_visibility(a.slot(), &r.doc, self.hidden(i));
            let tab_id = t.id;
            a.enter(|| {
                // SAFETY: p is this tab's live root; page work runs inside its arena.
                let r = unsafe { &mut *p };
                // Only once loaded: during load the clock starts with the first frames.
                if active && r.js.loaded() && !r.doc.sarko_needs_frames() {
                    crate::anim::catch_up(tab_id, &mut r.doc);
                }
                crate::jsdom::set_hidden(p, !shown); // Page Visibility
                crate::jsdom::run_timers(p, clock);
                crate::web::tick(p); // web stream: socket/worker events, canvas raster
                // Animation frames only for the visible tab (background tabs are throttled
                // to nothing, as in browsers); this runs right before render_content.
                if active {
                    crate::jsdom::run_frame(p, now);
                }
                let r = unsafe { &mut *p };
                if let Some(nav) = r.js.nav.take() {
                    navs.push((i, outside_copy(&nav)));
                }
            });
            if slot_full(a.slot()) {
                full.push(i);
            }
            let r = unsafe { &mut *p };
            if r.js.dirty | std::mem::take(&mut r.js.repaint) {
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
        for i in full {
            self.discard_full(i);
        }
        crate::forms::tick(self); // forms stream: page navigations, history, file dialogs, auth, downloads
        crate::popups::tick(self); // popups: messages, navigations and close between windows
        let _part = crate::framelog::scope(crate::framelog::Part::Frames);
        crate::frames::tick(self); // iframes: frame scripts, timers, messages, loads, navigations
    }

    /// Running out of its arena would abort the whole browser: unload a tab that is close,
    /// keeping URL and history. The shown one loads again at once.
    /// ponytail: checked between turns, so one task allocating more than SLOT_HEADROOM still
    /// aborts (SARKO_PROCESS=1 contains that); `top` also counts free blocks.
    fn discard_full(&mut self, i: usize) {
        let id = self.tabs[i].id;
        let Some(slot) = self.tabs[i].arena().map(|a| a.slot()) else { return };
        log::warn!(target: "hibernate", "tab {id} filled its memory slot: unloading it");
        crate::bfcache::unloading(self, i, false);
        crate::gpu::on_close(slot);
        crate::media::on_close(slot);
        self.forget_handlers(id);
        let t = &mut self.tabs[i];
        t.load.abandon();
        (t.doc_req, t.pending) = (None, 0);
        t.state = State::Blank;
        t.note = "used too much memory; reloads when shown".into();
        // A page that fills the slot again as soon as it loads is not reloaded by itself.
        let url = t.url().to_string();
        let again = t.load.filled.replace(url.clone()) == Some(url);
        if i == self.active && !again {
            self.ensure_live();
        }
    }

    /// Wall-clock ms at which some live tab next needs tick_js (timers, animation frames of
    /// the active tab, sockets/workers polling). None = only network or input can wake us.
    pub fn next_js_due(&self) -> Option<f64> {
        let mut due: Option<f64> = None;
        for (i, t) in self.tabs.iter().enumerate() {
            let (Some(a), Some(r)) = (t.arena(), t.root()) else { continue };
            // Work pump_network or run_scripts left for the next turn: no idle wait.
            // Or requests of its timers and handlers, which pump_network starts.
            let asked = r.js.fetches.iter().any(|f| !f.issued) || !r.js.cancels.is_empty() || r.js.scripts.iter().any(|s| s.url.is_some() && !s.requested);
            if !t.load.ready.is_empty() || r.js.yielded || asked {
                return Some(crate::jsdom::now_ms());
            }
            // ponytail: 4 ms poll while a script compiles off-thread; a wake from the helper
            // thread would save the poll.
            if r.js.compiling {
                due = earliest(due, Some(crate::jsdom::now_ms() + 4.0));
            }
            // Smooth scrolls and scroll events of the shown tab (input::scroll_steps), pages
            // without scripts included.
            if self.foreground(i) && !t.load.previewing {
                let p = r as *mut Root;
                // SAFETY: p and its frames are this tab's live roots, read inside its arena.
                if a.enter(|| crate::frames::all(p).into_iter().chain([p]).any(|f| unsafe { &*f }.doc.sarko_scrolling())) {
                    due = earliest(due, Some(crate::jsdom::now_ms() + crate::vsync::period_ms()));
                }
            }
            if !r.js.has_ctx() {
                continue;
            }
            let p = r as *mut Root;
            let throttled = self.throttled(i);
            let focused = self.renders(i);
            // The tab's document and every frame in it (frames run timers and animation frames
            // too), their messages, and the tab's workers and sockets (their threads wake the loop).
            let d = a.enter(|| {
                let mut docs = crate::frames::all(p);
                docs.push(p);
                if docs.iter().any(|&f| crate::frames::has_blob_fetch(f) || crate::frames::wants_step(f)) {
                    return Some(crate::jsdom::now_ms());
                }
                docs.into_iter().fold(crate::web::next_due(p), |d, f| earliest(d, crate::jsdom::next_due(f, focused, throttled)))
            });
            due = earliest(due, d);
        }
        earliest(due, crate::sw::next_due())
    }

    /// Keyboard / chrome scrolling of the page by `dy` CSS px. Goes through Blitz's viewport
    /// scroll like the wheel does: the range is the viewport's scrolling area (including
    /// boxes positioned against the initial containing block), `overflow: hidden` on the
    /// viewport blocks it, and scroll events fire.
    pub fn scroll_by(&mut self, dy: f64) {
        if self.remote_alone((0.0, 0.0), 1.0, 0.0, dy, false) {
            return;
        }
        // SAFETY: with_page passes a live Root of the active tab, inside its arena.
        self.with_page(|p| unsafe { &mut *p }.doc.scroll_viewport_by(0.0, -dy));
    }

    /// Browser loops: leave this content repaint for a later turn (keep the dirty flag). Only
    /// while the active page is loading with responses or scripts waiting for the thread, so an
    /// idle thread, input and a loaded page paint at once (loading::Load::hold_frame).
    pub fn hold_paint(&self) -> bool {
        let Some(t) = self.tabs.get(self.active) else { return false };
        let Some(r) = t.root() else { return false };
        (!t.load.ready.is_empty() || r.js.yielded) && !r.js.load_fired() && t.load.hold_frame()
    }

    pub fn render_content(&mut self, buf: &mut [u32]) {
        let (vw, vh) = self.view();
        let i = self.active;
        let vp = self.page_viewport(i);
        let w = self.w;
        let animating = self.render_tab(i, vp, (0, self.insets.top as u32, vw, vh), &mut buf[self.insets.top * w..]);
        crate::dnd::paint_overlay(self); // the drag image (src/dnd)
        // Frames only while a CSS animation or transition runs (anim.rs).
        let f = &mut self.anim_frames;
        f.due = animating && f.split;
        if animating && !f.split {
            self.content_dirty = true;
        }
    }

    /// A frame due only to running CSS animations (`anim_frames.due`, browser.rs): resolve
    /// them. True if they paint inside the viewport (the caller paints the frame); false if
    /// not: their events ran and the next such frame is due while they run (anim/damage.rs).
    pub fn animation_frame_visible(&mut self) -> bool {
        let i = self.active;
        let dirty = self.content_dirty;
        let open = self.check_gate(i);
        self.content_dirty = dirty;
        let (tab_id, Some(a), Some(root)) = (self.tabs[i].id, self.tabs[i].arena(), self.tabs[i].root()) else { return true };
        if !open {
            return true;
        }
        let p = root as *mut Root;
        let (d, calm, w, h) = a.enter(|| {
            // SAFETY: p is the active tab's live root; page work runs inside its arena.
            let r = unsafe { &mut *p };
            r.doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: r.scroll });
            crate::anim::note(r);
            crate::anim::resolve(tab_id, &mut r.doc);
            self.anim_frames.endless = crate::anim::damage::endless(&r.doc);
            let vp = r.doc.viewport();
            let k = vp.scale_f64();
            let d = crate::anim::damage::frame_damage(&r.doc);
            (d, crate::anim::damage::calm(&r.doc, d), vp.window_size.0 as f64 / k, vp.window_size.1 as f64 / k)
        });
        self.anim_frames.calm = calm;
        let last = std::mem::replace(&mut self.anim_frames.last, Some((tab_id, d)));
        // Not known where they painted last (another tab, an unmeasured paint): paint whole.
        let Some((_, last)) = last.filter(|(t, _)| *t == tab_id) else { return true };
        if d.union(last).visible(w, h) {
            // Only the content changes this frame (the chrome is not repainted): partial repaint.
            self.anim_frames.partial = Some(d.union(last)).filter(|u| *u != crate::anim::damage::Damage::Full && !self.chrome_dirty);
            return true;
        }
        self.anim_frames.due = a.enter(|| crate::anim::after_frame(p));
        false
    }

    /// Style, lay out and paint tab `i` at viewport `vp` into `region` (x, y, w, h in the
    /// renderer's CSS px) of the renderer's frame; without a renderer (legacy) into `content`
    /// (rows of `region.2` pixels). Shared by the browser (`render_content`) and embedders
    /// (src/api). True while a CSS animation or transition runs (render again).
    pub fn render_tab(&mut self, i: usize, vp: Viewport, region: (u32, u32, u32, u32), content: &mut [u32]) -> bool {
        let (vw, vh) = (region.2, region.3);
        if self.remote_paint(i, region, content) {
            return false;
        }
        crate::imagecodec::begin_frame(); // the frame's budget for decodes in paint calls
        let began = Instant::now();
        let dirty = self.content_dirty;
        let open = self.check_gate(i);
        self.content_dirty = dirty;
        let tab = &self.tabs[i];
        // While first paint is held, the previous page is shown as it was (no restyle).
        let target = if open {
            tab.arena().zip(tab.root())
        } else {
            tab.load.prev.as_ref().filter(|a| a.root() != 0).map(|a| (a, unsafe { &mut *(a.root() as *mut Root) }))
        };
        let mut resolved = None;
        let mut again = false; // paint again next turn (a woken tab's last frame is showing)
        let mut painted = false;
        let mut animating = false;
        let tab_id = tab.id;
        // An animation-only frame (animation_frame_visible): repaint where the animations
        // painted, measured again after this resolve (anim/damage.rs). Hosts that skip or
        // partially repaint animation frames measure every paint (`last`).
        let mut partial = self.anim_frames.partial.take().filter(|_| open);
        let measure = self.anim_frames.split;
        if let Some(r) = self.renderer.as_mut() {
            r.set_tab(tab_id);
        }
        match target {
            Some((a, root)) => {
                if open {
                    // Style and layout mutate the document: inside the arena.
                    let t0 = Instant::now();
                    a.enter(|| {
                        // A partial frame was resolved and measured by animation_frame_visible
                        // just now, and nothing else asked for a paint since.
                        if partial.is_some() {
                            return;
                        }
                        crate::anim::note(root);
                        let doc = &mut root.doc;
                        if *doc.viewport() != vp {
                            let old = doc.viewport();
                            root.js.resized |= old.window_size != vp.window_size || old.scale_f64() != vp.scale_f64();
                            doc.set_viewport(vp.clone()); // size, DPI, zoom (src/chrome)
                        }
                        doc.handle_messages();
                        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: root.scroll });
                        crate::anim::resolve(tab_id, doc);
                        if measure {
                            let now = doc.sarko_needs_frames().then(|| crate::anim::damage::frame_damage(doc));
                            partial = partial.zip(now).map(|(d, n)| d.union(n)).filter(|u| *u != crate::anim::damage::Damage::Full);
                            self.anim_frames.last = now.map(|n| (tab_id, n));
                        }
                    });
                    // Blitz skips style, layout and paint while a head stylesheet loads.
                    painted = !root.doc.has_pending_critical_resources();
                    resolved = painted.then(|| t0.elapsed());
                    if let Some(r) = self.renderer.as_mut() {
                        r.stats.resolve += t0.elapsed().as_secs_f64() * 1e3; // renderperf: frame stats
                    }
                }
                let quiet = partial.is_some();
                match self.renderer.as_mut() {
                    // Painting only reads the document and keeps every cache outside (render.rs).
                    Some(r) => {
                        // A tab woken from its last frame (activate) keeps showing it while the
                        // images it shows decode, at most LAST_SWAP (render/last.rs).
                        use crate::render::LastState;
                        let last = if open { r.last_state(tab_id, region) } else { None };
                        let keep = match last {
                            Some(LastState::Shown) => {
                                let (k, s) = (vp.scale_f64(), root.scroll as f32);
                                crate::imagecodec::prefetch(&root.doc, s, s + (vp.window_size.1 as f64 / k) as f32, k);
                                r.set_last_state(tab_id, LastState::Swapping(Instant::now()));
                                crate::imagecodec::pending() > 0
                            }
                            Some(LastState::Swapping(t)) => crate::imagecodec::pending() > 0 && t.elapsed() < LAST_SWAP,
                            _ => false,
                        };
                        if keep && r.draw_last(tab_id, region) {
                            again = true;
                        } else {
                            if last.is_some() {
                                r.drop_last(tab_id);
                            }
                            let part = match partial {
                                Some(crate::anim::damage::Damage::Rect(d)) => r.paint_document_partial(&mut root.doc, region, d),
                                _ => false,
                            };
                            if !part {
                                r.paint_document(a, &mut root.doc, region);
                            }
                        }
                    }
                    None => a.enter(|| {
                        // Legacy path (no Renderer installed): raster inside the arena.
                        let doc = &mut root.doc;
                        let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(|s| blitz_paint::paint_scene(s, doc, 1.0, vw, vh, 0, 0), vw, vh);
                        for (px, c) in content.iter_mut().zip(rgba.chunks_exact(4)) {
                            *px = blend_white(c);
                        }
                    }),
                }
                // Images within a viewport of the visible part decode on the workers before
                // they scroll in (imagecodec::prefetch; throttled walk, reads the document).
                let k = vp.scale_f64();
                let view = (vp.window_size.1 as f64 / k) as f32;
                if open && crate::imagecodec::prefetch_due(root as *const Root as usize, root.scroll as f32, view, quiet) {
                    crate::imagecodec::prefetch(&root.doc, root.scroll as f32, root.scroll as f32 + view, k);
                }
                // Animation events run page JS: after the paint, so it never sees a half-resolved tree.
                if open {
                    animating = a.enter(|| crate::anim::after_frame(root));
                }
            }
            None => {
                // Held new tab: the blank initial canvas, not a half-styled page.
                let shade = if !open { 0xffffff } else if tab.doc_req.is_some() { 0xf3f4f8 } else { 0xe8e8ec };
                match self.renderer.as_mut() {
                    // A hibernated tab just activated: its last frame; tick_js wakes it next.
                    Some(r) => {
                        if matches!(tab.state, State::Asleep(_)) && r.draw_last(tab_id, region) {
                            r.set_last_state(tab_id, crate::render::LastState::Shown);
                        } else {
                            r.fill(region, shade);
                        }
                    }
                    None => content.iter_mut().for_each(|p| *p = shade),
                }
            }
        }
        if again {
            self.content_dirty = true;
        }
        // A navigation's first paint is its new document's: the previous page painting while
        // the document request is in flight does not count (quality gates measured 3 ms).
        let navigating = self.tabs[i].doc_req.is_some();
        let load = &mut self.tabs[i].load;
        if let Some(t) = resolved {
            load.resolved(t);
        }
        if painted {
            // A streamed preview (stream.rs) is the new document's first paint.
            if !navigating || (load.previewing && load.gate.is_none()) {
                load.painted(began.elapsed());
            }
        } else if !open {
            load.t.held_frames += 1;
        }
        self.refresh_title(i);
        animating
    }

    pub fn auto_sleep(&mut self) {
        let _part = crate::framelog::scope(crate::framelog::Part::Sleep);
        for i in 0..self.tabs.len() {
            let t = &self.tabs[i];
            if i != self.active && t.doc_req.is_none() && t.last_active.elapsed() > self.idle_after && !self.audible(i) {
                self.remote_with(i, |tabs, j| tabs.begin_hibernate(j, false, false));
            }
            self.idle_gc(i);
            let t = &self.tabs[i];
            // A tab playing media stays live (keep-alive, tasks/multitasking.md).
            if i != self.active && matches!(t.state, State::Live(_)) && t.last_active.elapsed() > self.idle_after && t.pending == 0 && !self.audible(i) {
                self.drop_requests(i);
                let _ = self.sleep(i);
            }
        }
    }

    /// Collect a tab's JS heap once it has settled: load-time garbage otherwise stays until
    /// SpiderMonkey's own triggers (Maps: 103 -> 45 MB of live arena). Once per page while it is
    /// hidden, once while it is shown.
    // It waits while the user is at the page (loading::input_active).
    // ponytail: one unsliced 15-50 ms pause (more on a slow CPU); slice it if still felt.
    fn idle_gc(&mut self, i: usize) {
        let hidden = !self.shown(i);
        let t = &mut self.tabs[i];
        if t.pending > 0 || t.doc_req.is_some() {
            t.load.quiet = None;
            return;
        }
        let key = (hidden, t.history.len() * 1000 + t.hist);
        if t.load.collected == Some(key) {
            return;
        }
        let Some((since, _)) = t.load.quiet.filter(|q| q.1 == key) else {
            t.load.quiet = Some((Instant::now(), key));
            return;
        };
        if since.elapsed() < Duration::from_secs(if hidden { 3 } else { 10 }) || crate::loading::input_active() {
            return;
        }
        t.load.collected = Some(key);
        if let (State::Live(a), Some(r)) = (&t.state, t.root()) {
            if r.js.has_ctx() {
                let ctx = r.js.ctx as *mut crate::js::Context;
                let started = Instant::now();
                a.enter(|| crate::js::collect_garbage(ctx));
                crate::framelog::lap(crate::framelog::Cause::IdleGc, &mut { started });
                log::info!(target: "js", "idle gc: tab {i} in {:.0} ms", started.elapsed().as_secs_f64() * 1000.0);
            }
        }
    }

    /// A tab idle this long with a request still open is long polling or streaming, which is no
    /// reason to stay live (tasks/multitasking.md "Keep-alive"): fail those requests as a dropped
    /// connection, so the page retries, and the retry goes out after the revive. Sleeping by
    /// hand or at exit does not come here.
    pub(crate) fn drop_requests(&mut self, i: usize) {
        let t = &self.tabs[i];
        let (Some(a), Some(r), None) = (t.arena(), t.root(), &t.doc_req) else { return };
        let mut drops = Vec::new();
        for p in crate::frames::roots(r as *const Root as *mut Root) {
            // SAFETY: the page and its frames are live roots of this tab's arena.
            let Some(ids) = (unsafe { (*p).js.droppable() }) else { return };
            drops.extend(ids.into_iter().map(|id| (p, id)));
        }
        for &(p, id) in &drops {
            a.enter(|| crate::jsdom::fetch_end(p, id, Some("network error")));
        }
        let tab = t.id;
        for (_, fid) in drops {
            self.cancel_fetch(tab, fid);
        }
    }

    /// Stop the network side of page request `fid` of tab `tab` and forget it.
    fn cancel_fetch(&mut self, tab: u64, fid: u32) {
        let Some((&req, _)) = self.js_fetch_reqs.iter().find(|(_, v)| **v == (tab, fid)) else { return };
        self.js_fetch_reqs.remove(&req);
        self.fetcher.cancel(tab, req);
    }
}

pub struct Nop;
impl NetHandler for Nop {
    fn bytes(self: Box<Self>, _: String, _: Bytes) {}
}

/// The script of a `javascript:` URL (scheme matched case-insensitively, percent-decoded as
/// HTML's "evaluate a javascript: URL" does), None for any other URL.
pub fn javascript_url(url: &str) -> Option<String> {
    let url = url.trim_start();
    let rest = url.get(..11).filter(|s| s.eq_ignore_ascii_case("javascript:")).map(|_| &url[11..])?;
    Some(percent_encoding::percent_decode_str(rest).decode_utf8_lossy().into_owned())
}

/// The profile folder: SARKO_DATA, else the platform's per-user data folder (%LOCALAPPDATA%,
/// ~/Library/Application Support, $XDG_DATA_HOME or ~/.local/share) + sarko-blitz.
pub fn data_dir() -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let platform = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".local/share")))
    };
    let d = std::env::var_os("SARKO_DATA").map(PathBuf::from).or_else(|| platform.map(|d| d.join("sarko-blitz"))).unwrap_or_else(|| PathBuf::from(".sarko-blitz"));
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
/// Big restyles run on Stylo's thread pool (tasks/parallel.md); SARKO_PARALLEL_STYLE=0 keeps
/// them on the page thread.
pub(crate) fn style_threading() -> blitz_dom::StyleThreading {
    if std::env::var_os("SARKO_PARALLEL_STYLE").is_some_and(|v| v == "0") {
        blitz_dom::StyleThreading::Sequential
    } else {
        blitz_dom::StyleThreading::Parallel
    }
}

/// Start the style pool outside every arena and tell the traversal how to follow a tab's
/// allocator from a worker.
fn install_parallel_style() {
    if style_threading() != blitz_dom::StyleThreading::Parallel {
        return;
    }
    const NONE: usize = usize::MAX;
    let _ = blitz_dom::SARKO_STYLE_ARENA.set(blitz_dom::StyleArena {
        current: || crate::arena::current_slot().unwrap_or(NONE),
        inside: |slot, f| if slot == NONE { f() } else { crate::arena::with_cached_slot(slot, f) },
        outside: |f| crate::arena::outside(f),
        flush: crate::arena::flush_cache,
    });
    style::global_style_data::STYLE_THREAD_POOL.pool();
}

pub fn prewarm(files: &Files) -> Arena {
    crate::imagecodec::install(); // native decoders for AVIF/HEIF/JPEG XL (outside arenas)
    // A document's selector cache only keeps parses made in the document's own arena.
    let _ = blitz_dom::SARKO_ALLOCATING_NEAR.set(|p| crate::arena::slot_of(p as usize) == crate::arena::current_slot());
    // Make parking_lot's process-wide table now, outside every arena (vendor/parking_lot_core).
    let parked = parking_lot::Mutex::new(());
    parking_lot::Condvar::new().wait_for(&mut parked.lock(), std::time::Duration::ZERO);
    install_parallel_style();
    let statics = Arena::create().expect("statics arena");
    assert_eq!(statics.slot(), 0);
    // Diagnostics: SARKO_STYLE_STATS=1 prints Stylo's traversal statistics (elements styled,
    // matched, shared) for every traversal over 50 elements. Read before Stylo's options are.
    if std::env::var_os("SARKO_STYLE_STATS").is_some() {
        style::context::DEFAULT_DUMP_STYLE_STATISTICS.store(true, std::sync::atomic::Ordering::Relaxed);
    }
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
    crate::js_sm::prewarm(); // JS engine process state: not on a tab's open or revive path
    arena::warm_modules(); // DLL list for snapshot rebasing: not on the revive path either
    // Export lists of this boot's DLL versions, for revives after Windows Update.
    arena::record_exports(data_dir().join("dll-exports"));
    seed_blob_ids();
    statics
}

/// Blob ids are cache and binding keys (vello image overrides, glyph and image atlases), and
/// revived arenas carry ids issued by older processes. Restoring the saved counter only raises
/// it after the revive, so an id this process issued before (a layer placeholder, a chrome
/// image) could equal one inside the revived arena: vello then drew an unbound placeholder and
/// the render thread panicked. Each process continues from its start time in ns instead, above
/// every id an earlier process issued (unless it made more blobs than ns elapsed in between).
/// The statics arena's ids stay deterministic: they are issued before this point.
fn seed_blob_ids() {
    let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    fontique::sarko_restore_id_counters([0, 0, ns]);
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

fn earliest(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}
