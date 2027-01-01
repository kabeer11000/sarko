//! First load: the first-paint gate and the per-tab load timeline (tasks/first-load.md).
//!
//! Gate. A freshly committed document is not styled, laid out or painted until the resources
//! that would visibly change it right after are in: its render-blocking stylesheets (head
//! `<link>`s whose media matches, as Blitz tracks them, plus their `@import` chains, which
//! Blitz does not track) and the web fonts the sheets request whose unicode-range covers Latin
//! letters, each for its `font-display` block period (auto/block 3 s, fallback/optional
//! 100 ms, swap none, as in Chrome). Body stylesheets and other subsets do not hold it (browsers render the content
//! above a body stylesheet; Blitz fetches every @font-face, used or not, so holding for all of
//! them would wait for fonts no text uses). `FIRST_PAINT_DEADLINE` after the commit the gate
//! opens whatever is still missing. Meanwhile the tab keeps showing the previous page
//! (its arena stays alive until the gate opens) or, for a new tab, a blank white canvas.
//! After first paint an `optional` font is never swapped in and a `fallback` font only within
//! its 3 s swap period (both per CSS Fonts 4); late ones are dropped.
//!
//! Timeline. Times in ms since the navigation started (`App::load`), kept outside every arena
//! on the tab, read by the bench first-load suite (bin/bench_parts/firstload.rs).

use crate::arena::Arena;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

static LEGACY: AtomicBool = AtomicBool::new(false);

/// Document requests whose response headers arrived (fetch threads; forms/nav.rs), for the
/// embedder's load indicator.
static HEADED: Mutex<Option<HashSet<u32>>> = Mutex::new(None);

/// Request `req`'s response headers are in (called on a fetch thread).
pub fn headers_arrived(req: u32) {
    HEADED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(req);
}

pub fn headed(req: u32) -> bool {
    HEADED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|h| h.contains(&req))
}

/// No load is being shown: drop the set.
pub fn forget_headed() {
    *HEADED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

// ---- Input turns
//
// Page work between two scripts, responses or a GC can wait; input cannot. The window thread
// says here that input came (numbers only, outside every arena).
// ponytail: only the Windows window thread reports input that cuts a slice (`act`); page events
// (api::send) mark the user active on every host.

/// A press, key or wheel turn the engine has not taken yet.
static INPUT_WAITING: AtomicBool = AtomicBool::new(false);
/// When input of any kind last came (ms since the Unix epoch).
static INPUT_AT: AtomicU64 = AtomicU64::new(0);
/// GC waits until input has been quiet this long.
const INPUT_QUIET: u64 = 2000;

/// Window thread: input arrived; `act` if the page should get it at once (not a pointer move).
pub fn input(act: bool) {
    INPUT_AT.store(crate::jsdom::now_ms() as u64, Ordering::Relaxed);
    if act {
        INPUT_WAITING.store(true, Ordering::Relaxed);
    }
}

/// Engine thread: it is taking the input that waits.
pub fn input_taken() {
    INPUT_WAITING.store(false, Ordering::Relaxed);
}

/// Input waits: finish the current script or response and give the loop its turn.
pub fn input_waiting() -> bool {
    INPUT_WAITING.load(Ordering::Relaxed)
}

/// The user is at the page now.
pub fn input_active() -> bool {
    (crate::jsdom::now_ms() as u64).saturating_sub(INPUT_AT.load(Ordering::Relaxed)) < INPUT_QUIET
}

/// Bench A/B switch (`bench --child-firstload ... legacy`): the pre-gate pipeline (paint as
/// soon as Blitz's head stylesheets are in, previous page dropped at commit, sub-resource
/// requests sent on the next pump, every font swapped in). Holds no arena data.
pub fn set_legacy(on: bool) {
    LEGACY.store(on, Ordering::Relaxed);
}

pub fn legacy() -> bool {
    LEGACY.load(Ordering::Relaxed)
}

/// Longest a committed document waits for render-blocking resources before it is painted.
pub const FIRST_PAINT_DEADLINE: Duration = Duration::from_secs(5);
/// Block period of font-display auto/block (and swap period of fallback).
const LONG_BLOCK: Duration = Duration::from_secs(3);
/// The "extremely small" block period of fallback/optional.
const SHORT_BLOCK: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Display {
    Auto,
    Block,
    Swap,
    Fallback,
    Optional,
}

impl Display {
    fn parse(s: &str) -> Display {
        match s {
            "block" => Display::Block,
            "swap" => Display::Swap,
            "fallback" => Display::Fallback,
            "optional" => Display::Optional,
            _ => Display::Auto,
        }
    }

    fn block(self) -> Duration {
        match self {
            Display::Auto | Display::Block => LONG_BLOCK,
            Display::Fallback | Display::Optional => SHORT_BLOCK,
            Display::Swap => Duration::ZERO,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// `blocking`: a head `<link>` Blitz blocks rendering on, or an `@import` of one.
    Css { blocking: bool },
    /// `latin`: the face's unicode-range covers Latin letters (only those hold first paint).
    Font { display: Display, latin: bool },
    Image,
    Other,
}

/// Resource kind of a Blitz sub-resource request. Removes the private headers vendor/blitz-dom
/// adds (`SARKO_*_HEADER`) so they never reach the network.
pub fn classify(url: &str, headers: &mut Vec<(String, String)>) -> Kind {
    use blitz_dom::net::{SARKO_BLOCKING_HEADER, SARKO_FONT_DISPLAY_HEADER, SARKO_FONT_LATIN_HEADER};
    let mut take = |name: &str| headers.iter().position(|(k, _)| k.eq_ignore_ascii_case(name)).map(|i| headers.remove(i).1);
    let display = take(SARKO_FONT_DISPLAY_HEADER);
    let latin = take(SARKO_FONT_LATIN_HEADER);
    let blocking = take(SARKO_BLOCKING_HEADER).is_some();
    if let Some(d) = display {
        return Kind::Font { display: Display::parse(&d), latin: latin.as_deref() != Some("0") };
    }
    let accept = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("accept")).map_or("", |(_, v)| v.as_str());
    if accept.starts_with("text/css") {
        return Kind::Css { blocking };
    }
    let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
    let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
    if accept.starts_with("image/") || matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "svg" | "ico" | "bmp") {
        Kind::Image
    } else {
        Kind::Other
    }
}

/// Held first paint of a committed document.
pub struct Gate {
    committed: Instant,
    /// Render-blocking requests in flight -> when they stop blocking.
    waiting: HashMap<u32, Instant>,
}

#[derive(Default, Clone, Debug)]
pub struct Timeline {
    /// Document response arrived (network: DNS, connect, TLS, request, whole body).
    pub response_ms: f64,
    /// HTML parse + DOM build (Blitz `from_html`, includes inline `<style>` parsing).
    pub parse_ms: f64,
    /// Inline and already-available scripts run at commit.
    pub scripts_ms: f64,
    /// All script execution charged to this load: `scripts_ms` plus external and late
    /// scripts as they arrive (compile + run).
    pub js_ms: f64,
    /// Time in Blitz's response handlers: images (decode) and the rest (CSS parse, fonts).
    pub image_ms: f64,
    pub sub_ms: f64,
    /// Document committed (parsed, scripts run).
    pub commit_ms: f64,
    pub first_fetch_ms: Option<f64>,
    pub css: u32,
    pub css_done_ms: f64,
    /// Render-blocking stylesheets (head links and their imports) and when the last arrived.
    pub css_blocking: u32,
    pub css_blocking_done_ms: f64,
    pub fonts: u32,
    pub fonts_done_ms: f64,
    pub fonts_dropped: u32,
    pub images: u32,
    pub images_done_ms: f64,
    pub other: u32,
    pub other_done_ms: f64,
    /// Gate opened; `deadline` = something was still missing (block period or deadline over).
    pub gate_open_ms: Option<f64>,
    pub gate_deadline: bool,
    pub first_paint_ms: Option<f64>,
    /// Applied after first paint: stylesheets and web fonts (each restyles the page; a font
    /// relayouts all text). The visible "page changes again" events.
    pub late_css: u32,
    pub late_fonts: u32,
    /// Style + layout passes (`resolve`) and their total / largest cost.
    pub resolves: u32,
    pub resolve_ms: f64,
    pub max_resolve_ms: f64,
    /// Passes after first paint.
    pub relayouts: u32,
    pub last_resolve_ms: f64,
    /// Frames painted before the document's first paint (previous page / blank).
    pub held_frames: u32,
    /// Preload scanner requests sent / adopted by Blitz.
    pub preloads: u32,
    pub preloads_used: u32,
    /// First transport error (connect, reset, timeout; not an HTTP status) of the document or
    /// a sub-resource: the WPT reftest runner reports it instead of comparing a broken page.
    pub net_error: Option<String>,
}

#[derive(Default)]
pub struct Load {
    nav: Option<Instant>,
    /// The load that is not over yet (slowload.rs).
    pub unfinished: Option<crate::slowload::Unfinished>,
    pub gate: Option<Gate>,
    /// The next document's arena with its scripts set up (preboot.rs), while it is requested.
    pub prepared: Option<crate::preboot::Prepared>,
    /// The previous page, painted while the gate is closed.
    pub prev: Option<Arena>,
    /// Sub-resource requests in flight: kind and start.
    reqs: HashMap<u32, (Kind, Instant)>,
    /// Set while the requests a render-blocking stylesheet made (its `@import`s) are sent.
    pub importing: bool,
    /// Preload scanner requests (sent before the parser ran), by absolute URL, until Blitz
    /// asks for the same URL and adopts them.
    preloads: HashMap<String, Preload>,
    preload_ids: HashMap<u32, String>,
    /// Every URL the scanner requested for this navigation (a streamed body is rescanned).
    scanned: HashSet<String>,
    /// stream.rs: the streamed document body so far.
    pub stream: Option<Box<crate::stream::Partial>>,
    /// stream.rs: the next `document_arrived` is a preview; the shown document is one.
    pub preview_next: bool,
    pub previewing: bool,
    /// Preloaded responses adopted after they arrived: delivered on the next pump.
    pub ready: Vec<(u32, Result<crate::net::Response, String>)>,
    /// When the last frame was painted and what its style, layout and paint walk took.
    frame: Option<(Instant, Duration)>,
    pub t: Timeline,
    /// Page state (scroll, form fields, sessionStorage; webstd/pagestate.js) captured when the
    /// tab last slept, applied when it instead loads from its URL (session.rs).
    pub restore: Option<String>,
    /// The URL this tab was last unloaded at for filling its memory (engine.rs `discard_full`).
    pub filled: Option<String>,
    /// Since when the tab has been loaded and unchanged in visibility and page (engine.rs
    /// `idle_gc`), and the state it was last collected in.
    pub quiet: Option<(Instant, (bool, usize))>,
    pub collected: Option<(bool, usize)>,
}

enum Preload {
    Flight(u32),
    Done(u32, Result<crate::net::Response, String>),
}

/// What `Load::adopt` found for a URL Blitz requests.
pub enum Adopt {
    /// Not preloaded: send it.
    No,
    /// Preload request `req` is in flight: its response goes to Blitz's handler.
    Flight(u32),
    /// Preload `req` already arrived; it was queued in `ready`.
    Ready(u32),
}

impl Load {
    fn ms(&self, at: Instant) -> f64 {
        self.nav.map_or(0.0, |n| at.saturating_duration_since(n).as_secs_f64() * 1000.0)
    }

    /// When the navigation started, wall-clock ms.
    pub fn started_ms(&self) -> f64 {
        crate::jsdom::now_ms() - self.ms(Instant::now())
    }

    /// A navigation starts (the document request is sent).
    pub fn navigate(&mut self) {
        self.nav = Some(Instant::now());
        crate::slowload::navigated(&mut self.unfinished);
        self.t = Timeline::default();
        self.reqs.clear();
        self.preloads.clear();
        self.preload_ids.clear();
        self.scanned.clear();
        // Not `ready`: it holds responses of the document still shown, which may stay (204,
        // download) and counts them as outstanding until they are handled.
        self.stream = None;
        self.prepared = None;
    }

    /// First request for this URL in this navigation (the scanner runs more than once).
    pub fn first_scan(&mut self, url: &str) -> bool {
        self.scanned.insert(url.to_string())
    }

    pub fn preloads_in_flight(&self) -> usize {
        self.preloads.values().filter(|p| matches!(p, Preload::Flight(_))).count()
    }

    /// Which responses a pump handles first (`App::pump_network` works in time slices).
    /// While first paint is held: fonts, as one left for a later slice misses the gate and
    /// visibly swaps in. Then images: cheap (the header is read, pixels wait for paint) and
    /// visible, and a queue of unused font subsets or scripts would hold them for frames.
    /// The rest (0 aside) keeps its arrival order, scripts included.
    pub fn rank(&self, req: u32) -> u8 {
        match self.reqs.get(&req) {
            Some((Kind::Font { .. }, _)) if self.gate.is_some() => 0,
            Some((Kind::Image, _)) => 1,
            _ => 2,
        }
    }

    /// No stylesheet request is on the wire.
    pub fn css_arrived(&self) -> bool {
        !self.reqs.values().any(|(k, _)| matches!(k, Kind::Css { .. }))
    }

    /// Record the first transport error of this document's loads (`Timeline::net_error`).
    pub fn transport(&mut self, res: &Result<crate::net::Response, String>) {
        if let Err(e) = res {
            self.t.net_error.get_or_insert_with(|| e.clone());
        }
    }

    /// The document's response arrived.
    pub fn response(&mut self) {
        if self.nav.is_none() {
            self.nav = Some(Instant::now());
        }
        self.t.response_ms = self.ms(Instant::now());
    }

    /// A new document is committed: hold its first paint. `prev` (if any) stays visible.
    pub fn commit(&mut self, prev: Option<Arena>, parse: Duration) {
        let now = Instant::now();
        self.gate = (!legacy()).then(|| Gate { committed: now, waiting: HashMap::new() });
        if prev.is_some() {
            self.prev = prev;
        }
        self.t.parse_ms = parse.as_secs_f64() * 1000.0;
        self.t.commit_ms = self.ms(now);
    }

    /// Stop holding (hibernation, close): drop the previous page.
    pub fn abandon(&mut self) {
        self.gate = None;
        self.prev = None;
        self.reqs.clear();
    }

    /// A preload scanner request was sent. It does not hold first paint until Blitz adopts it
    /// (a preloaded font nothing uses must not block).
    pub fn preload_started(&mut self, req: u32, url: String, kind: Kind) {
        self.track(req, kind);
        self.t.preloads += 1;
        self.preload_ids.insert(req, url.clone());
        self.preloads.insert(url, Preload::Flight(req));
    }

    /// Blitz requests `url`: reuse a preload of it if there is one.
    pub fn adopt(&mut self, url: &str, kind: Kind) -> Adopt {
        // A preview takes copies: the real document asks for the same URLs again.
        if self.previewing {
            let Some(Preload::Done(req, res)) = self.preloads.get(url) else { return Adopt::No };
            let (req, res) = (*req, res.clone());
            self.reqs.insert(req, (kind, Instant::now()));
            self.ready.push((req, res));
            return Adopt::Ready(req);
        }
        let Some(p) = self.preloads.remove(url) else { return Adopt::No };
        self.t.preloads_used += 1;
        match p {
            Preload::Flight(req) => {
                self.fetch_started(req, kind);
                Adopt::Flight(req)
            }
            Preload::Done(req, res) => {
                // Already arrived and counted; only its kind matters now (a blocking sheet's
                // imports are blocking too).
                self.reqs.insert(req, (kind, Instant::now()));
                self.ready.push((req, res));
                Adopt::Ready(req)
            }
        }
    }

    /// A response arrived for a request nobody handles yet. True if it is a preload (kept for
    /// adoption); false: drop it.
    pub fn park(&mut self, req: u32, res: Result<crate::net::Response, String>) -> bool {
        let Some(url) = self.preload_ids.remove(&req) else { return false };
        if let Some(p) = self.preloads.get_mut(&url) {
            *p = Preload::Done(req, res);
        }
        self.fetch_done(req);
        true
    }

    fn track(&mut self, req: u32, kind: Kind) -> Instant {
        if let Some(e) = self.reqs.get_mut(&req) {
            e.0 = kind; // adoption: Blitz knows whether it blocks, and a font's font-display
            return e.1;
        }
        let now = Instant::now();
        let at = self.ms(now);
        self.t.first_fetch_ms.get_or_insert(at);
        match kind {
            Kind::Css { .. } => self.t.css += 1,
            Kind::Font { .. } => self.t.fonts += 1,
            Kind::Image => self.t.images += 1,
            Kind::Other => self.t.other += 1,
        }
        self.reqs.insert(req, (kind, now));
        now
    }

    pub fn fetch_started(&mut self, req: u32, kind: Kind) {
        let kind = match kind {
            // After first paint no stylesheet blocks rendering (script-inserted head links
            // included; render_content releases Blitz's block for them).
            Kind::Css { .. } if self.gate.is_none() => Kind::Css { blocking: false },
            Kind::Css { .. } if self.importing => Kind::Css { blocking: true },
            k => k,
        };
        let start = self.track(req, kind);
        if kind == (Kind::Css { blocking: true }) {
            self.t.css_blocking += 1;
        }
        if let Some(g) = self.gate.as_mut() {
            let until = match kind {
                Kind::Css { blocking: true } => Some(g.committed + FIRST_PAINT_DEADLINE),
                Kind::Font { display, latin: true } => Some((start + display.block()).min(g.committed + FIRST_PAINT_DEADLINE)),
                _ => None,
            };
            if let Some(until) = until {
                g.waiting.insert(req, until);
            }
        }
    }

    /// A sub-resource response arrived. Returns (deliver it, it is a render-blocking
    /// stylesheet). Not delivered: a font too late to swap in.
    pub fn fetch_done(&mut self, req: u32) -> (bool, bool) {
        let now = Instant::now();
        let at = self.ms(now);
        if let Some(g) = self.gate.as_mut() {
            g.waiting.remove(&req);
        }
        let Some((kind, start)) = self.reqs.remove(&req) else { return (true, false) };
        let painted = self.gate.is_none() && !legacy();
        let keep = match kind {
            Kind::Font { display: Display::Optional, .. } => !painted,
            Kind::Font { display: Display::Fallback, .. } => !painted || now - start <= LONG_BLOCK,
            _ => true,
        };
        let done = match kind {
            Kind::Css { blocking: true } => &mut self.t.css_blocking_done_ms,
            Kind::Css { .. } => &mut self.t.css_done_ms,
            Kind::Font { .. } => &mut self.t.fonts_done_ms,
            Kind::Image => &mut self.t.images_done_ms,
            Kind::Other => &mut self.t.other_done_ms,
        };
        *done = done.max(at);
        if let Kind::Css { blocking: true } = kind {
            self.t.css_done_ms = self.t.css_done_ms.max(at);
        }
        if !keep {
            self.t.fonts_dropped += 1;
        } else if self.t.first_paint_ms.is_some() {
            match kind {
                Kind::Css { .. } => self.t.late_css += 1,
                Kind::Font { .. } => self.t.late_fonts += 1,
                _ => {}
            }
        }
        (keep, kind == Kind::Css { blocking: true })
    }

    /// Whether the held document may be painted now. `blitz_blocking`: Blitz still waits for
    /// a head stylesheet it requested (possibly not started yet).
    pub fn ready(&self, blitz_blocking: bool) -> bool {
        let Some(g) = &self.gate else { return true };
        let now = Instant::now();
        now >= g.committed + FIRST_PAINT_DEADLINE || (!blitz_blocking && g.waiting.values().all(|&until| now >= until))
    }

    /// Open the gate (call when `ready`). Returns the previous page's arena for the caller to
    /// drop.
    pub fn open(&mut self, blitz_blocking: bool) -> Option<Arena> {
        if let Some(g) = self.gate.take() {
            // Anything still waiting was given up on (its block period or the deadline passed).
            self.t.gate_deadline = blitz_blocking || !g.waiting.is_empty();
            self.t.gate_open_ms = Some(self.ms(Instant::now()));
        }
        self.prev.take()
    }

    pub fn resolved(&mut self, took: Duration) {
        let ms = took.as_secs_f64() * 1000.0;
        self.t.resolves += 1;
        self.t.resolve_ms += ms;
        self.t.max_resolve_ms = self.t.max_resolve_ms.max(ms);
        if self.t.first_paint_ms.is_some() {
            self.t.relayouts += 1;
        }
        self.t.last_resolve_ms = self.ms(Instant::now());
    }

    /// A changed page that is still loading need not be painted yet: the last frame is recent
    /// enough (`frame_held`). Never before first paint, nor while the user is at the page.
    pub fn hold_frame(&self) -> bool {
        !input_active() && self.t.first_paint_ms.is_some() && self.frame.is_some_and(|(at, took)| frame_held(at.elapsed(), took))
    }

    /// A frame was painted; it took `took`.
    pub fn painted(&mut self, took: Duration) {
        self.frame = Some((Instant::now(), took));
        if self.t.first_paint_ms.is_none() {
            self.t.first_paint_ms = Some(self.ms(Instant::now()));
        }
    }
}

/// The longest a changed page goes unpainted while its load has work waiting. Chromium's main
/// thread lets loading tasks run ahead of the next frame and raises the frame's priority once
/// none was produced for this long (`kDefaultRenderingStarvationThreshold`, 100 ms).
const MAX_FRAME_GAP: Duration = Duration::from_millis(100);

/// The next frame waits until three times the last one's cost has passed, so a slow machine
/// leaves most of the thread to the load while a fast one barely waits.
fn frame_held(since: Duration, took: Duration) -> bool {
    since < (took * 3).min(MAX_FRAME_GAP)
}

/// Preload scanner: the stylesheets and preloaded styles/fonts an HTML document links, its
/// external scripts (`Kind::Other`) and images, found with a cheap byte scan before the parser
/// runs, so their requests go out while the document is still being parsed or received (and
/// preloaded fonts before the stylesheet that uses them arrives). Comments and script/style
/// contents are skipped. Not a parser: anything it misreads is simply not preloaded (Blitz
/// still requests it). The first <base href> rebases what follows it. Noscript and picture content is skipped. Also returns the offset of the
/// first script the parser would wait for.
pub fn scan_preloads(html: &str, base: &url::Url) -> (Vec<(String, Kind)>, Option<usize>) {
    let lower = html.to_ascii_lowercase(); // same byte offsets (ASCII-only change)
    let l = lower.as_bytes();
    let mut out: Vec<(String, Kind)> = Vec::new();
    let mut blocking = None;
    let mut i = 0;
    let (mut base, mut based) = (base.clone(), false);
    // `get`: skipping an unclosed <script>/<template> runs to the end, and the `i += 1`
    // below then steps past it.
    while let Some(off) = lower.get(i..).and_then(|r| r.find('<')) {
        i += off;
        let rest = &lower[i..];
        if rest.starts_with("<!--") {
            i += rest.find("-->").map_or(rest.len(), |e| e + 3);
            continue;
        }
        let tag = ["<base", "<link", "<script", "<img", "<style", "<template", "<noscript", "<picture"]
            .into_iter()
            .find(|t| rest.starts_with(t) && l.get(i + t.len()).is_some_and(|c| c.is_ascii_whitespace() || *c == b'>' || *c == b'/'));
        let Some(tag) = tag else {
            i += 1;
            continue;
        };
        let at = i;
        let end = rest.find('>').map_or(lower.len(), |e| i + e);
        let from = (i + tag.len()).min(end);
        let attrs = link_attrs(&html[from..end], &lower[from..end]);
        let get = |n: &str| attrs.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
        // <noscript> content is inert while page JS runs (and still requested by Blitz when
        // it does not): not preloaded.
        i = match tag {
            "<script" | "<style" | "<template" | "<noscript" | "<picture" => at + rest.find(&format!("</{}", &tag[1..])).unwrap_or(rest.len()),
            _ => end,
        };
        if tag == "<base" {
            if let Some(u) = get("href").filter(|_| !based).and_then(|h| base.join(&h.trim().replace("&amp;", "&")).ok()) {
                (base, based) = (u, true);
            }
            continue;
        }
        let (kind, href) = match tag {
            "<link" => {
                let rel = get("rel").unwrap_or("").to_ascii_lowercase();
                let rels: Vec<&str> = rel.split_ascii_whitespace().collect();
                let kind = if rels.contains(&"stylesheet") && !rels.contains(&"alternate") {
                    Kind::Css { blocking: false }
                } else if rels.contains(&"preload") {
                    match get("as").map(str::to_ascii_lowercase).as_deref() {
                        Some("style") => Kind::Css { blocking: false },
                        Some("font") => Kind::Font { display: Display::Auto, latin: true },
                        _ => continue,
                    }
                } else {
                    continue;
                };
                (kind, get("href"))
            }
            "<script" => {
                let ty = get("type").unwrap_or("").to_ascii_lowercase();
                // Not modules: those are CORS requests, which a preload is not (engine.rs).
                if !(ty.is_empty() || ty.contains("javascript")) || get("nomodule").is_some() || get("src").is_none() {
                    continue;
                }
                if get("async").is_none() && get("defer").is_none() {
                    blocking.get_or_insert(at);
                }
                (Kind::Other, get("src"))
            }
            // (a crossorigin one is a CORS request, which a preload is not)
            "<img" if get("srcset").is_none() && get("crossorigin").is_none() && !get("loading").is_some_and(|v| v.eq_ignore_ascii_case("lazy")) => (Kind::Image, get("src")),
            _ => continue,
        };
        let Some(href) = href.map(|h| h.trim().replace("&amp;", "&")).filter(|h| !h.is_empty()) else { continue };
        let Ok(url) = base.join(&href) else { continue };
        if !matches!(url.scheme(), "http" | "https") {
            continue;
        }
        let url = url.to_string();
        if !out.iter().any(|(u, _)| *u == url) {
            out.push((url, kind));
        }
    }
    (out, blocking)
}

/// Attributes of a tag body (`rel=stylesheet href="a.css"`): lower-cased names, raw values.
fn link_attrs(raw: &str, lower: &str) -> Vec<(String, String)> {
    let (r, l) = (raw.as_bytes(), lower.as_bytes());
    let mut out = Vec::new();
    let mut i = 0;
    while i < l.len() {
        while i < l.len() && (l[i].is_ascii_whitespace() || l[i] == b'/') {
            i += 1;
        }
        let s = i;
        while i < l.len() && !l[i].is_ascii_whitespace() && l[i] != b'=' && l[i] != b'/' {
            i += 1;
        }
        if s == i {
            break;
        }
        let name = lower[s..i].to_string();
        while i < l.len() && l[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < l.len() && l[i] == b'=' {
            i += 1;
            while i < l.len() && l[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < l.len() && (l[i] == b'"' || l[i] == b'\'') {
                let q = l[i];
                let s = i + 1;
                i = s + r[s..].iter().position(|&c| c == q).unwrap_or(r.len() - s);
                value = raw[s..i].to_string();
                i += 1;
            } else {
                let s = i;
                while i < l.len() && !l[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = raw[s..i].to_string();
            }
        }
        out.push((name, value));
    }
    out
}

#[test]
fn navigate_keeps_queued_responses() {
    let mut l = Load::default();
    l.ready.push((1, Err(String::new())));
    l.navigate();
    assert_eq!(l.ready.len(), 1);
}

#[test]
fn frames_while_loading() {
    let ms = Duration::from_millis;
    assert!(frame_held(ms(10), ms(5)) && !frame_held(ms(16), ms(5)), "a cheap frame barely waits");
    assert!(frame_held(ms(99), ms(80)) && !frame_held(ms(100), ms(80)), "never past MAX_FRAME_GAP");
}

#[test]
fn input_turns() {
    input(false);
    assert!(input_active() && !input_waiting(), "a pointer move does not cut a slice");
    input(true);
    assert!(input_waiting());
    input_taken();
    assert!(!input_waiting() && input_active());
}

#[test]
fn preload_scan() {
    let base = url::Url::parse("https://a.test/dir/page").unwrap();
    let html = r#"<html><head><!-- <link rel=stylesheet href=no.css> -->
<LINK REL="stylesheet" HREF="/s/main.css?a=1&amp;b=2"><link rel='preload' as='font' href='f.woff2' crossorigin>
<script>var x = '<link rel=stylesheet href=js.css>';</script><noscript><link rel=stylesheet href=nojs.css></noscript>
<link rel="alternate stylesheet" href="alt.css"><link rel=icon href=i.png><link rel=preload as=image href=x.png>
<link rel=stylesheet href=https://cdn.test/x.css media=print></head><body><link rel="stylesheet" href="/s/main.css?a=1&b=2"></body>"#;
    let got = scan_preloads(html, &base).0;
    let want = vec![
        ("https://a.test/s/main.css?a=1&b=2".to_string(), Kind::Css { blocking: false }),
        ("https://a.test/dir/f.woff2".to_string(), Kind::Font { display: Display::Auto, latin: true }),
        ("https://cdn.test/x.css".to_string(), Kind::Css { blocking: false }),
    ];
    assert_eq!(got, want);
}

#[test]
fn preload_scan_unclosed_raw_text() {
    // An unclosed <template>/<script> at EOF used to step past the end (WPT template-for-eof).
    let base = url::Url::parse("https://a.test/").unwrap();
    for html in ["<p>x</p><template for=p>New content", "<script>var a", "<style"] {
        assert!(scan_preloads(html, &base).0.is_empty());
    }
}

#[test]
fn preload_scan_scripts_images() {
    let base = url::Url::parse("https://a.test/dir/page").unwrap();
    let html = r#"<head><script async src=a.js></script><script type="application/ld+json" src=no.json></script>
<script type=module src=m.js></script><script defer src=d.js></script><script src=block.js></script></head><body><img src=i.png><img src=l.png loading=lazy>
<img srcset="x 2x" src=s.png><picture><img src=p.png></picture><scripted src=no.js>"#;
    let (got, blocking) = scan_preloads(html, &base);
    let want = [("a.js", Kind::Other), ("d.js", Kind::Other), ("block.js", Kind::Other), ("i.png", Kind::Image)];
    assert_eq!(got, want.map(|(u, k)| (format!("https://a.test/dir/{u}"), k)));
    assert_eq!(blocking, html.find("<script src=block.js"));
}

#[test]
fn preload_scan_base_href() {
    let base = url::Url::parse("https://a.test/dir/page").unwrap();
    let html = r#"<base href="https://cdn.test/v1/"><base href=/no/><link rel=stylesheet href=a.css>"#;
    assert_eq!(scan_preloads(html, &base).0, [("https://cdn.test/v1/a.css".to_string(), Kind::Css { blocking: false })]);
}
