//! JavaScript for Blitz documents. Each tab gets a JS context allocated in its own
//! arena (so the JS heap hibernates with the page). The DOM API lives in prelude.js /
//! platform.js on top of one native dispatcher; this module implements that dispatcher over
//! blitz-dom, plus script loading, timers, events and fetch.
//!
//! Host pointer handed to the engine = `*mut Root` (the tab's root object in its arena).

use crate::bindings::{dom::Dom, ElementImpl as _, NodeImpl as _};
use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use blitz_dom::{local_name, ns, BaseDocument, LocalName, NodeData, NodeId, QualName};
use std::collections::HashSet;
use std::ffi::c_void;
pub use crate::shadow::{scope_css, Shadow};
use crate::shadow::nid;

pub struct Timer {
    id: u32,
    due: f64,
    interval: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Classic,
    /// `<script type=module>` entry: evaluated (in order) once its whole graph is fetched.
    Module,
    /// A module dependency being prefetched; never run directly.
    Source,
}

#[derive(Default)]
pub struct Script {
    pub url: Option<String>,
    pub code: Option<String>,
    pub requested: bool,
    pub kind: Kind,
    /// The <script> element (raw Blitz id), 0 if none; gets load/error events.
    pub node: u64,
    /// The fetch failed: `error` instead of `load`.
    failed: bool,
    /// Off-thread compile of `code` (js::prefetch).
    job: Option<u64>,
}

pub struct JsFetch {
    pub id: u32,
    pub url: String,
    pub method: String,
    pub body: Vec<u8>,
    /// Request headers: the page's (content-type, accept, ...), whose request it is, the referer
    /// (net::cors::request_headers).
    pub headers: Vec<(String, String)>,
    pub issued: bool,
    /// 0: the page; else the dedicated worker (web/worker.rs) whose context gets the response.
    pub worker: u32,
}

#[derive(Default)]
pub struct JsState {
    pub ctx: usize, // *mut js::Context; usize keeps Root Send-agnostic
    /// The tab of a top document (frames ask theirs); set again on revive, ids are per process.
    pub tab: u64,
    /// Page Visibility state the page was told (set_hidden); hibernates with the page.
    pub hidden: bool,
    timers: Vec<Timer>,
    next_timer: u32,
    pub scripts: Vec<Script>,
    /// Run order (indices into `scripts`, which stays append-only because fetches refer to
    /// script indices). document.write inserts written scripts after the running one.
    order: Vec<usize>,
    next_script: usize,
    /// `run_scripts` stopped at its time slice with scripts still runnable.
    pub(crate) yielded: bool,
    /// run_scripts waits for the next script's off-thread compile: poll again shortly.
    pub(crate) compiling: bool,
    /// While a parser script runs: where scripts it inserts (document.write) go in `order`.
    write_at: Option<usize>,
    loaded: bool,
    /// The window `load` event fired (after DOMContentLoaded, once images are in).
    load_fired: bool,
    /// Style sheets that block the parser's scripts (HTML "has a style sheet that is
    /// blocking scripts"): the media-matching `<link rel=stylesheet>` fetches in flight when
    /// parsing ended, as (request id, raw link id). Blitz parses the whole document before
    /// any script runs, so a classic script waits only for the sheets before it in tree
    /// order (lower node ids: a parse allocates ids in order), deferred ones and the load
    /// event for all of them.
    css_wait: Vec<(usize, u64)>,
    pub nav: Option<String>,
    pub errors: u32,
    pub fetches: Vec<JsFetch>,
    /// Sent requests the page aborted (op 39), for the engine to stop.
    pub cancels: Vec<u32>,
    pub(crate) next_fetch: u32,
    pub dirty: bool,
    /// Only pixels changed (a new video frame): repaint, but nothing moved, so the observers
    /// (`__sarko_observe`, which forces a layout) are not run for it.
    pub repaint: bool,
    pub(crate) modules: crate::modules::Graph,
    /// The iframe elements the parser made (raw ids), for `frame_may_start`.
    pub(crate) parsed_iframes: Vec<u64>,
    /// <script> elements already started (raw ids), so moving one never re-runs it.
    started: HashSet<u64>,
    inline_modules: usize,
    /// Registered import maps and the resolved module set (webstd/import_map.rs).
    import_map: crate::webstd::import_map::State,
    pub shadow: Shadow,
    /// Document character encoding and TextDecoder streams (webstd/encoding.rs).
    pub text: crate::webstd::encoding::State,
    /// CompressionStream / DecompressionStream coders in progress (webstd/compress.rs).
    pub compress: crate::webstd::compress::State,
    /// Web Audio graphs (webstd/webaudio).
    pub audio: crate::webstd::webaudio::State,
    /// Navigation Timing of this document (observers stream, webstd/perf.js `__sarko_nav`):
    /// [navigation start, response start, response end, body bytes, status], wall ms.
    pub nav_timing: Option<[f64; 5]>,
    /// Resource Timing records that arrived before the realm existed (webstd/observe.rs).
    pub early_resources: Vec<String>,
    /// requestAnimationFrame callbacks are waiting for the next frame (op 51).
    pub want_frame: bool,
    /// HTML "autofocus processed flag", and whether no new candidate can have appeared since
    /// the last search (input/focus.rs).
    pub(crate) autofocus_done: bool,
    pub(crate) autofocus_idle: bool,
    /// The viewport changed size: `resize` is due at the next rendering opportunity (run_frame).
    pub resized: bool,
    /// Wall-clock ms of the last animation frame run in this tab.
    last_frame: f64,
    /// <link> elements (raw ids) that got the load/error event of their last request for a URL.
    link_events: HashSet<(u64, String)>,
    /// IntersectionObserver / ResizeObserver targets exist (op 58).
    pub want_observe: bool,
    /// Observer callbacks changed the DOM: check the observers again next tick.
    observe_again: bool,
    /// Viewport scroll at the last observer check.
    observed_scroll: f64,
    /// Ranges, selection and editing state (src/editing).
    pub editing: crate::editing::State,
    /// Popover/dialog hook state (src/html, wpt-html).
    pub html: crate::html::State,
    /// Slot bytes used at the last GC for detached nodes (web::reap).
    pub(crate) gc_top: usize,
}

impl JsState {
    pub(crate) fn ctx(&self) -> *mut js::Context {
        self.ctx as *mut js::Context
    }
    pub fn has_ctx(&self) -> bool {
        self.ctx != 0
    }
    /// (scripts run, scripts to run, fetches in flight, import() pending) for diagnostics.
    pub fn progress(&self) -> (usize, usize, usize, usize) {
        (self.next_script, self.order.len(), self.fetches.len(), self.modules.importing())
    }
    /// Every script so far ran and the load events fired.
    pub fn loaded(&self) -> bool {
        self.loaded
    }
    pub fn load_fired(&self) -> bool {
        self.load_fired
    }
    /// Scripts still to run or fetches in flight: the tab must not hibernate yet. `order`,
    /// not `scripts`: module sources found after parsing (need_module) are listed but never
    /// run in order, so comparing with `scripts` kept such pages (Reddit) busy forever.
    pub fn busy(&self) -> bool {
        self.loading() || !self.fetches.is_empty()
    }

    fn loading(&self) -> bool {
        self.next_script < self.order.len() || self.modules.importing() > 0
    }

    /// Like `busy`, for hibernation: a request not yet sent is plain arena data and goes out
    /// after the revive, so only one on the wire holds the tab.
    pub fn blocks_sleep(&self) -> bool {
        self.loading() || self.fetches.iter().any(|f| f.issued)
    }

    /// Requests on the wire that sleep may give up on (ids), None while something else is still
    /// loading. ponytail: a body over 64 KiB counts as an upload and is waited for.
    pub fn droppable(&self) -> Option<Vec<u32>> {
        if self.loading() || self.fetches.iter().any(|f| f.issued && f.body.len() > 64 << 10) {
            return None;
        }
        Some(self.fetches.iter().filter(|f| f.issued).map(|f| f.id).collect())
    }
}

pub fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

fn root<'a>(p: *mut Root) -> &'a mut Root {
    unsafe { &mut *p }
}

/// Register the Blitz engine as the process's JS host (idempotent).
pub fn install_host() {
    js::set_host(|h, op, args| native(h as *mut Root, op, args), log);
    js::set_module_host(crate::modules::host());
}

/// Uncaught page errors written to the local log per minute (a page can throw every frame).
const PAGE_ERRORS_PER_MIN: u32 = 60;

/// The log area of a console line, None to drop it. The page console is off in release builds;
/// uncaught errors then still reach the local log as `page-error`, never telemetry (they may
/// hold page text, src/logging).
fn console_area(uncaught: bool, level: log::Level) -> Option<&'static str> {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static MINUTE: AtomicU64 = AtomicU64::new(0); // minute << 32 | lines in it
    if !uncaught || log::log_enabled!(target: "page-console", level) {
        return Some("page-console");
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 60) << 32;
    let old = MINUTE.load(Relaxed);
    let n = if old & !0xffff_ffff == now { old + 1 } else { now + 1 };
    MINUTE.store(n, Relaxed);
    (n as u32 <= PAGE_ERRORS_PER_MIN).then_some("page-error")
}

fn log(host: *mut c_void, level: i32, msg: &str) {
    let (uncaught, level) = (level == js::UNCAUGHT, level.clamp(0, 2));
    // Embedding hook (src/embed/hooks.rs): console capture + page->host channel. No-op outside sarko-host.
    if crate::embed::hooks::on_log(host, level, msg) {
        return;
    }
    if level >= 2 {
        root(host as *mut Root).js.errors += 1;
    }
    let tag = ["log", "warn", "error"][level as usize];
    // Chained errors put the root cause at the end: keep the head and the tail.
    let n = msg.chars().count();
    let msg: String = if n <= 1200 { msg.to_string() } else { format!("{} ... {}", msg.chars().take(300).collect::<String>(), msg.chars().skip(n - 900).collect::<String>()) };
    let slot = crate::arena::current_slot();
    crate::arena::outside(|| {
        let lv = [log::Level::Info, log::Level::Warn, log::Level::Error][level as usize];
        if let Some(area) = console_area(uncaught, lv) {
            let line = if area == "page-error" { msg.trim_end().replace('\n', " | ") } else { format!("{tag}: {msg}") };
            log::log!(target: area, lv, "{line}");
        }
        crate::console::log(slot, level, &msg); // shown by the browser console panel
        crate::devtools::on_log(slot, level, &msg); // CDP Runtime events (src/devtools)
    });
}

pub fn ensure_ctx(p: *mut Root) -> *mut js::Context {
    let r = root(p);
    if r.js.ctx == 0 {
        install_host();
        let mut laps = crate::boot::Laps::start(); // boot.rs profile (bench --only boot)
        let slot = crate::arena::slot_of(p as usize).expect("roots live in arenas");
        // iframes (src/frames): a frame gets a realm on its tab's runtime.
        let ctx = if crate::frames::is_frame(p) { crate::frames::new_realm(p) } else { js::new_context(slot, p as *mut c_void) };
        laps.lap("context");
        if ctx.is_null() {
            return ctx;
        }
        root(p).js.ctx = ctx as usize;
        // prelude.js deletes __n; keep a handle for platform.js (which deletes it too).
        js::eval(ctx, "globalThis.__sarko_native = globalThis.__sarko_media_native = globalThis.__n;", "sarko:boot");
        crate::web::capture(ctx); // web stream (src/web): native handle for web.js
        crate::forms::capture(ctx); // forms stream (src/forms): native handle for forms.js
        crate::frames::capture(ctx); // iframes (src/frames): native handle for frames.js
        crate::gpu::capture(ctx); // gpu-apis (src/gpu): native handle for gpu/boot.js
        crate::devtools::capture(ctx); // devtools (src/devtools): native handle for page.js
        laps.lap("captures");
        js::eval(ctx, "globalThis.__sarko_dnd_native = globalThis.__n;", "sarko:dnd-boot"); // dnd: handle for webstd/dnd.js
        js::eval(ctx, "globalThis.__sarko_edit_native = globalThis.__n;", "sarko:edit-boot"); // editing: handle for webstd/selection.js
        js::eval(ctx, "globalThis.__sarko_anim_native = globalThis.__n;", "sarko:anim-boot"); // animations: handle for anim/waapi.js
        js::eval(ctx, "globalThis.__sarko_fullscreen_native = globalThis.__n;", "sarko:fullscreen-boot"); // youtube: handle for webstd/fullscreen.js
        js::eval(ctx, "globalThis.__sarko_pagestate_native = globalThis.__sarko_xpath_native = globalThis.__n;", "sarko:pagestate-boot"); // session: handle for webstd/pagestate.js
        crate::bindings::install(ctx); // bindings stream: DOM reflectors + generated members (src/bindings)
        js::eval(ctx, boot_js!("../../../src/prelude.js"), "sarko:prelude");
        laps.lap("prelude");
        js::eval(ctx, boot_js!("webstd/events.js"), "sarko:events"); // webstd: event model, messaging
        laps.lap("events");
        js::eval(ctx, boot_js!("webstd/streams.js"), "sarko:streams"); // WHATWG Streams (tasks/streams.md)
        laps.lap("streams");
        js::eval(ctx, boot_js!("webstd/streams-bytes.js"), "sarko:streams-bytes");
        laps.lap("streams-bytes");
        js::eval(ctx, boot_js!("webstd/streams-writable.js"), "sarko:streams-writable");
        laps.lap("streams-writable");
        js::eval(ctx, boot_js!("webstd/streams-transform.js"), "sarko:streams-transform");
        laps.lap("streams-transform");
        js::eval(ctx, boot_js!("webstd/headers.js"), "sarko:headers"); // Fetch Headers (tasks/conformance.md)
        laps.lap("headers");
        js::eval(ctx, boot_js!("webstd/fetch.js"), "sarko:fetch"); // Fetch: Request, Response, fetch()
        js::eval(ctx, boot_js!("webstd/xhr.js"), "sarko:xhr"); // XMLHttpRequest
        laps.lap("fetch");
        js::eval(ctx, boot_js!("platform.js"), "sarko:platform");
        js::eval(ctx, boot_js!("webstd/shadow.js"), "sarko:shadow"); // shadow-dom: attachShadow, getHTML, DSD
        js::eval(ctx, boot_js!("webstd/internals.js"), "sarko:internals"); // shadow-dom: ElementInternals
        laps.lap("platform");
        js::eval(ctx, boot_js!("webstd/encoding.js"), "sarko:encoding"); // webstd: TextEncoder/Decoder (also in workers)
        js::eval(ctx, boot_js!("webstd/crypto.js"), "sarko:crypto"); // Web Crypto (also in workers)
        js::eval(ctx, boot_js!("webstd/url.js"), "sarko:url"); // URL, URLSearchParams (also in workers)
        js::eval(ctx, boot_js!("webstd/blob.js"), "sarko:blob"); // Blob, File, FileReader, FormData (also in workers)
        js::eval(ctx, boot_js!("webstd/rejections.js"), "sarko:rejections"); // unhandledrejection (also in workers)
        // webstd/device.js runs after conform.js, once the boot handles are gone: keep its own.
        js::eval(ctx, "globalThis.__sarko_device_n = globalThis.__sarko_webstd.N;", "sarko:device-handle");
        js::eval(ctx, boot_js!("webstd/compression.js"), "sarko:compression"); // Compression Streams (webstd/compress.rs)
        laps.lap("encoding");
        js::eval(ctx, boot_js!("webstd/dom.js"), "sarko:webstd"); // webstd: CSSOM, geometry
        js::eval(ctx, boot_js!("webstd/svgdom.js"), "sarko:svgdom"); // SVG DOM: SVGAnimated*, getBBox
        if let Some(t) = root(p).js.nav_timing {
            js::eval(ctx, &format!("globalThis.__sarko_nav = {t:?};"), "sarko:nav-timing");
        }
        js::eval(ctx, boot_js!("webstd/perf.js"), "sarko:perf"); // observers: Performance, timing APIs
        js::eval(ctx, boot_js!("webstd/fonts.js"), "sarko:fonts"); // sitefix: FontFace, document.fonts
        js::eval(ctx, boot_js!("html/popover.js"), "sarko:popover"); // wpt-html: popover, dialog, commandfor (src/html)
        js::eval(ctx, boot_js!("html/tree.js"), "sarko:tree"); // workspace: table DOM, insertAdjacent*
        for json in std::mem::take(&mut root(p).js.early_resources) {
            js::call(ctx, "__sarko_resource", 0.0, Some(&json));
        }
        js::eval(ctx, boot_js!("webstd/observers.js"), "sarko:observers"); // observers: IntersectionObserver, ResizeObserver
        js::eval(ctx, boot_js!("webstd/observable.js"), "sarko:observable"); // Observable, EventTarget.when
        laps.lap("webstd");
        js::eval(ctx, boot_js!("media.js"), "sarko:media");
        laps.lap("media");
        js::eval(ctx, boot_js!("anim/anim.js"), "sarko:anim"); // animations stream: events, WAAPI
        js::eval(ctx, boot_js!("anim/effect.js"), "sarko:anim-effect"); // Web Animations: effects, timing
        js::eval(ctx, boot_js!("anim/waapi.js"), "sarko:waapi"); // Web Animations: Animation, timelines
        js::eval(ctx, boot_js!("anim/css.js"), "sarko:anim-css"); // CSSAnimation, CSSTransition
        laps.lap("anim");
        crate::web::install(ctx); // web stream (src/web): storage, canvas, sockets, workers
        laps.lap("web");
        js::eval(ctx, boot_js!("webstd/navigator.js"), "sarko:navigator"); // BarProp, mediaDevices
        js::eval(ctx, boot_js!("webstd/fullscreen.js"), "sarko:fullscreen"); // Fullscreen API (ops 1200-1209)
        js::eval(ctx, boot_js!("webstd/xpath.js"), "sarko:xpath"); // DOM XPath (op 1240)
        js::eval(ctx, boot_js!("webstd/pagestate.js"), "sarko:pagestate"); // session: page state beside snapshots (op 1230)
        js::eval(ctx, &navigator_globals(), "sarko:ua");
        js::eval(ctx, boot_js!("webstd/uadata.js"), "sarko:uadata"); // UA Client Hints (also in workers)
        js::eval(ctx, boot_js!("conform.js"), "sarko:conform"); // navigator, screen (tasks/youtube.md)
        js::eval(ctx, boot_js!("webstd/environment.js"), "sarko:environment"); // recaptcha: NetworkInformation, VisualViewport, Screen events
        js::eval(ctx, boot_js!("webstd/permissions.js"), "sarko:permissions"); // navigator.permissions, .storage (also in workers)
        js::eval(ctx, boot_js!("webstd/device.js"), "sarko:device"); // recaptcha: geolocation, battery, credentials, mediaCapabilities
        laps.lap("conform");
        crate::gpu::install(ctx); // gpu-apis (src/gpu): navigator.gpu, getContext('webgpu')
        laps.lap("gpu");
        crate::forms::install(ctx); // forms stream (src/forms): forms, files, history, location
        laps.lap("forms");
        js::eval(ctx, boot_js!("webstd/dnd.js"), "sarko:dnd"); // dnd stream (src/dnd): DataTransfer, drag and drop
        js::eval(ctx, boot_js!("webstd/selection.js"), "sarko:selection"); // editing (src/editing): Range, Selection, execCommand
        js::eval(ctx, boot_js!("webstd/xmlserializer.js"), "sarko:xmlserializer");
        laps.lap("dnd");
        crate::frames::install(ctx); // iframes (src/frames): parent/top/frames, contentWindow, postMessage
        // bindings stream: HTML/ARIA reflected attributes (generated table), after every boot script.
        js::eval(ctx, boot_js!("bindings/generated/reflect-data.js"), "sarko:reflect-data");
        js::eval(ctx, boot_js!("bindings/reflect.js"), "sarko:reflect");
        laps.lap("frames");
        // conform-last.js: the last boot script, once every interface exists.
        js::eval(ctx, boot_js!("bindings/generated/idl-lengths.js"), "sarko:idl-lengths");
        js::eval(ctx, boot_js!("conform-last.js"), "sarko:conform-last");
        laps.lap("conform-last");
        if root(p).js.hidden {
            js::call(ctx, "__sarko_lifecycle", 0.0, Some("hidden-init")); // booted in a hidden tab
        }
        // Embedding hook (src/embed/hooks.rs): IPC bridge + preload, before page scripts. No-op outside sarko-host.
        crate::embed::hooks::context_created(p, ctx);
        laps.lap("embed");
        // Debug hook: SARKO_PRELOAD_JS runs before page scripts (e.g. console/error hooks).
        if let Some(code) = crate::arena::outside(|| std::env::var("SARKO_PRELOAD_JS").ok()) {
            let code = code.clone();
            js::eval(ctx, &code, "sarko:preload-env");
        }
        laps.done();
    }
    root(p).js.ctx()
}

// ---------------------------------------------------------------------------------------
// ES modules: resolve, scan imports, prefetch the graph.

/// Resolve a module specifier (import map, then URL-like) for a script/module name. Inline
/// scripts ("<doc url> (inline #n)", "<doc url>#sarko-inline-module-n") and other non-URL
/// names use the document base URL.
pub(crate) fn resolve_module(p: *mut Root, base: &str, spec: &str) -> Option<String> {
    let r = root(p);
    let inline = base.contains(' ') || base.contains("#sarko-inline-module-");
    let base = (!inline).then(|| url::Url::parse(base).ok()).flatten().unwrap_or_else(|| doc_base(&r.doc));
    r.js.import_map.resolve(spec, &base).ok().map(String::from)
}

/// The document base URL (HTML 2.4.1): the first <base href> parsed against the document URL.
/// ponytail: a selector walk per call; only inline scripts and import maps ask. Cache it with a
/// DOM generation counter if pages with many inline-module imports show it in profiles.
fn doc_base(doc: &BaseDocument) -> url::Url {
    let fallback: &url::Url = doc.url();
    doc.query_selector("base[href]")
        .ok()
        .flatten()
        .and_then(|n| doc.get_node(n)?.attr(local_name!("href")).and_then(|h| fallback.join(h).ok()))
        .unwrap_or_else(|| fallback.clone())
}

/// List the modules the graph wants as scripts to fetch. Fetched only, never run in order
/// (run_scripts skips sources): no `order` entry. One made here went stale when collect_scripts
/// moved the sources after the module entries, and an inline module with imports then ran before
/// the classic scripts around it.
fn list_wanted(p: *mut Root) {
    let js = &mut root(p).js;
    for url in js.modules.take_wanted() {
        js.scripts.push(Script { url: Some(url), kind: Kind::Source, ..Default::default() });
    }
}

fn module_arrived(p: *mut Root, url: &str, code: Option<String>, mime: &str) {
    root(p).js.modules.arrived(url, code, mime, |d| resolve_module(p, url, d));
    list_wanted(p);
}

/// A module is compiling off the page thread: loading it now would compile it again here.
/// ponytail: holds every module and import() of the document, not only graphs that reach it.
fn module_compiling(p: *mut Root) -> bool {
    let js = &mut root(p).js;
    let busy = js.scripts.iter().any(|s| s.kind != Kind::Classic && s.job.is_some_and(js::compiling));
    js.compiling |= busy;
    busy
}

/// Settle the import() calls made so far whose graphs are complete; fetch those of new ones. A
/// call made meanwhile waits for the next turn (`next_due`): `for (;;) await import(x)` must yield.
fn run_imports(p: *mut Root) {
    if !root(p).js.has_ctx() {
        return;
    }
    if module_compiling(p) {
        return;
    }
    let last = root(p).js.modules.last_import();
    while crate::modules::Graph::settle(&mut root(p).js.modules, root(p).js.ctx(), last) {
        root(p).js.dirty = true;
    }
    list_wanted(p);
}

// ---------------------------------------------------------------------------------------
// Scripts.

/// https://html.spec.whatwg.org/#prepare-the-script-element steps 8-9 (wpt-html): the script
/// block's type string from the type attribute (whitespace-stripped) or, without one, from
/// `language` ("text/" + value, not stripped); a JavaScript MIME type essence match is
/// classic, "module" a module, anything else is a data block. MIME parameters are tolerated
/// (ponytail: the spec matches essences only; kept for sites with "; charset=").
fn script_kind(ty: Option<&str>, language: Option<&str>) -> Option<Kind> {
    let ty = match (ty, language) {
        (Some(""), _) | (None, None) | (None, Some("")) => return Some(Kind::Classic),
        (Some(t), _) => t.trim_matches(['\t', '\n', '\x0c', '\r', ' ']).to_string(),
        (None, Some(l)) => format!("text/{l}"),
    };
    if ty.eq_ignore_ascii_case("module") {
        return Some(Kind::Module);
    }
    let essence = match ty.split_once(';') {
        Some((e, _)) => e.trim_end_matches([' ', '\t']),
        None => &ty,
    };
    crate::modules::JS_MIME.iter().any(|j| j.eq_ignore_ascii_case(essence)).then_some(Kind::Classic)
}

/// Declarative shadow roots of the parsed document (shadow-dom: shadow/html.rs), then
/// `<template for>` patching (shadow/template_for.rs).
pub(crate) fn declarative_shadow(p: *mut Root) {
    let r = root(p);
    let top = r.doc.root_node().id;
    r.js.shadow.declarative(&mut r.doc, top, false);
    // ponytail: a template[for] that exists only inside another template's contents is not found.
    if r.doc.query_selector("template[for]").is_ok_and(|t| t.is_some()) {
        r.js.shadow.patch_templates(&mut r.doc, top, true);
    }
}

/// Build the Script entry for a <script> element (None if it must not run).
fn script_for(p: *mut Root, id: NodeId) -> Option<Script> {
    let r = root(p);
    let doc: &BaseDocument = &r.doc;
    let node = doc.get_node(id)?;
    let ty = node.attr(local_name!("type")).unwrap_or("");
    // Not trimmed: " importmap" is no import map (whatwg/html#13012, WPT type-whitespace).
    if ty.eq_ignore_ascii_case("importmap") {
        let json = node.text_content();
        if json.is_empty() && node.attr(local_name!("src")).is_none() {
            return None; // not "already started": text or a type change may still make it run
        }
        r.js.started.insert(id.as_u64());
        if node.attr(local_name!("src")).is_some() {
            // External import maps are not supported by the spec: an error event in script
            // order, nothing fetched or run (an empty "already fetched" external script).
            return Some(Script { kind: Kind::Classic, url: Some(String::new()), code: Some(String::new()), requested: true, node: id.as_u64(), failed: true, ..Default::default() });
        }
        if let Err((class, msg)) = r.js.import_map.register(&json, &doc_base(doc)) {
            // "Register an import map": report the exception on the window.
            let code = format!("reportError(new {class}({}))", serde_json::Value::from(msg));
            let ctx = ensure_ctx(p);
            if !ctx.is_null() {
                js::eval(ctx, &code, "sarko:importmap");
            }
        }
        return None;
    }
    let kind = script_kind(node.attr(local_name!("type")), node.attr(LocalName::from("language")))?;
    if kind == Kind::Classic && node.attr(LocalName::from("nomodule")).is_some() {
        return None;
    }
    // HTML "prepare the script element": the old for/event pair runs only for window onload.
    if kind == Kind::Classic {
        if let (Some(f), Some(event)) = (node.attr(LocalName::from("for")), node.attr(LocalName::from("event"))) {
            let f = f.trim_matches(|c: char| c.is_ascii_whitespace());
            let event = event.trim_matches(|c: char| c.is_ascii_whitespace());
            if !f.eq_ignore_ascii_case("window") || !(event.eq_ignore_ascii_case("onload") || event.eq_ignore_ascii_case("onload()")) {
                return None;
            }
        }
    }
    let mut s = Script { kind, node: id.as_u64(), ..Default::default() };
    match node.attr(local_name!("src")) {
        Some(src) => s.url = Some(doc.sarko_base_url().join(src.trim()).map(|u| u.to_string()).unwrap_or_default()),
        None => {
            let code = node.text_content();
            s.requested = true;
            if kind == Kind::Module {
                r.js.inline_modules += 1;
                let name = format!("{}#sarko-inline-module-{}", doc.url(), r.js.inline_modules);
                s.url = Some(name.clone());
                module_arrived(p, &name, Some(code), "");
            } else {
                s.code = Some(code);
            }
        }
    }
    root(p).js.started.insert(id.as_u64());
    Some(s)
}

/// Collect <script> elements after parsing. Classic scripts run in document order, then
/// module scripts (deferred, as in browsers). Returns URLs to fetch (index, url).
pub fn collect_scripts(p: *mut Root) -> Vec<(usize, String)> {
    crate::devtools::inject::new_document(p); // CDP init scripts and bindings, before any page script
    declarative_shadow(p);
    let r = root(p);
    r.js.css_wait = r.doc.sarko_live_pending_sheets().map(|(req, n)| (req, n.as_u64())).collect();
    r.js.parsed_iframes = r.doc.query_selector_all("iframe").map(|v| v.iter().map(|n| n.as_u64()).collect()).unwrap_or_default();
    let ids = root(p).doc.query_selector_all("script").map(|v| v.to_vec()).unwrap_or_default();
    let mut modules = Vec::new();
    for id in ids {
        if let Some(s) = script_for(p, id) {
            if s.kind == Kind::Module {
                modules.push(s)
            } else {
                root(p).js.scripts.push(s)
            }
        }
    }
    let r = root(p);
    // Module sources queued by inline modules go after the entries.
    let sources: Vec<Script> = r.js.scripts.extract_if(.., |s| s.kind == Kind::Source).collect();
    r.js.scripts.extend(modules);
    r.js.scripts.extend(sources);
    // Everything not yet ordered runs in list order after what is already queued.
    let mut seen: HashSet<usize> = r.js.order.iter().copied().collect();
    let rest: Vec<usize> = (0..r.js.scripts.len()).filter(|i| seen.insert(*i)).collect();
    r.js.order.extend(rest);
    pending_script_urls(p)
}

/// Script/module URLs not yet requested; marks them requested. (index, url)
pub fn pending_script_urls(p: *mut Root) -> Vec<(usize, String)> {
    list_wanted(p); // an import() since the last look
    let mut out = Vec::new();
    for (i, s) in root(p).js.scripts.iter_mut().enumerate() {
        if let (Some(url), false) = (&s.url, s.requested) {
            s.requested = true;
            out.push((i, url.clone()));
        }
    }
    out
}

/// The request headers of script `index` of `p`'s list: a classic one may come from anywhere, a
/// module (which can be JSON or text, handed to its importer) only from where CORS allows.
pub fn script_headers(p: *mut Root, index: usize) -> Vec<(String, String)> {
    let module = is_module(p, index);
    // ponytail: `crossorigin` is read on module scripts only, and not passed on to their imports.
    let with = |n: u64| root(p).doc.get_node(NodeId::from_u64(n)).and_then(|n| n.element_data()).and_then(|e| e.attr(local_name!("crossorigin"))).is_some_and(|v| v.eq_ignore_ascii_case("use-credentials"));
    let include = !module || root(p).js.scripts.get(index).is_some_and(|s| s.node != 0 && with(s.node));
    let how = format!("{} {}", if module { "cors" } else { "no-cors" }, if include { "include" } else { "same-origin" });
    crate::net::cors::request_headers(&crate::frames::client(p).asking(&how), &crate::web::page_url(p), Vec::new())
}

/// Start <script> elements inserted by page JS (subtree of `id`, if connected): inline
/// classic scripts run now, the rest are queued.
fn start_inserted_scripts(p: *mut Root, id: NodeId) {
    let doc: &BaseDocument = &root(p).doc;
    if !doc.get_node(id).is_some_and(|n| n.flags.is_in_document()) {
        return;
    }
    let mut found = Vec::new();
    if doc.get_node(id).and_then(|n| n.element_data()).is_some_and(|e| e.name.local == local_name!("script")) {
        found.push(id);
    }
    if let Ok(v) = doc.query_selector_all_in(id, "script") {
        found.extend(v);
    }
    for sid in found {
        if root(p).js.started.contains(&sid.as_u64()) {
            continue;
        }
        let Some(mut s) = script_for(p, sid) else { continue };
        // wpt-html: only scripts document.write inserts wait for the running parser script;
        // scripts the DOM inserts run now (html::State::writing, op 1195).
        if let Some(at) = root(p).js.write_at.filter(|_| root(p).js.html.writing) {
            // Written by a running parser script (document.write): run next, in order.
            let r = root(p);
            r.js.scripts.push(s);
            r.js.order.insert(at, r.js.scripts.len() - 1);
            r.js.write_at = Some(at + 1);
        } else if s.kind == Kind::Classic && s.url.is_none() {
            let code = s.code.take().unwrap_or_default();
            let name = format!("{} (inline)", root(p).doc.url());
            run_classic(p, &code, &name, s.node);
        } else {
            let r = root(p);
            r.js.scripts.push(s);
            r.js.order.push(r.js.scripts.len() - 1);
        }
    }
}

fn run_classic(p: *mut Root, code: &str, name: &str, node: u64) {
    if code.trim().is_empty() {
        return;
    }
    let ctx = ensure_ctx(p);
    if ctx.is_null() {
        return;
    }
    // https://html.spec.whatwg.org/#execute-the-script-element: currentScript is the element,
    // or null in a shadow tree; the previous value is restored afterwards (-2).
    let r = root(p);
    let in_shadow = node != 0 && r.js.shadow.host_of_tree(&r.doc, NodeId::from_u64(node)).is_some();
    let cur = if node != 0 && !in_shadow { to_js(NodeId::from_u64(node)) } else { -1.0 };
    js::call(ctx, "__sarko_current_script", cur, None);
    if !js::eval(ctx, code, name) {
        log(p as *mut c_void, 1, &format!("(script above failed: {name})"));
    }
    js::call(ctx, "__sarko_current_script", -2.0, None);
    root(p).js.dirty = true;
}

/// HTML "update the image data", last steps: when an `<img>` request completes, queue a task
/// to fire `load` (completely available) or `error` (broken) at the element. Blitz records the
/// results (vendor/blitz-dom `sarko_image_events`); they fire here, on the next tick.
/// https://html.spec.whatwg.org/multipage/images.html#update-the-image-data
fn image_events(p: *mut Root) {
    let r = root(p);
    // <style> sheets changed by the last task: parsed now, so their `load` events (and
    // @font-face loads) are not held until the next style resolution.
    r.doc.flush_pending_styles();
    if r.doc.sarko_image_events.is_empty() {
        return;
    }
    let mut events = std::mem::take(&mut r.doc.sarko_image_events);
    // A parser-inserted script still waiting for its turn (compiling, yielded, or behind a
    // style sheet): a browser has not parsed the images after it yet, and their handlers use
    // what it defines. Their events wait for it.
    if r.js.compiling || r.js.yielded || !r.js.css_wait.is_empty() {
        let waiting = r.js.order.get(r.js.next_script..).unwrap_or(&[]);
        if let Some(script) = waiting.iter().map(|&i| &r.js.scripts[i]).find(|s| s.kind == Kind::Classic && s.node != 0).map(|s| s.node) {
            let (held, ready): (Vec<_>, Vec<_>) = events.into_iter().partition(|(node, _)| node.as_u64() > script);
            r.doc.sarko_image_events = held;
            events = ready;
        }
    }
    if !r.js.has_ctx() {
        return;
    }
    for (node, ok) in events {
        script_event(p, node.as_u64(), ok);
    }
}

/// A sub-resource response was handed to Blitz: fire `load` / `error` on the <link>
/// elements that requested `url` (CSS chunk loaders such as mini-css-extract wait for it).
pub fn resource_done(p: *mut Root, url: &str, ok: bool) {
    let r = root(p);
    let doc = &r.doc;
    let Ok(links) = doc.query_selector_all("link[href]") else { return };
    // No script has run yet: only an inline handler can be waiting for the event.
    if !r.js.has_ctx() {
        let handled = links.iter().any(|&n| doc.get_node(n).is_some_and(|x| x.attr(local_name!("onload")).is_some() || x.attr(local_name!("onerror")).is_some()));
        if !handled || ensure_ctx(p).is_null() {
            run_scripts(p);
            return;
        }
    }
    let r = root(p);
    // A link inserted again loads again.
    for n in std::mem::take(&mut r.doc.sarko_sheet_requests) {
        r.js.link_events.retain(|(of, _)| *of != n.as_u64());
    }
    let doc = &r.doc;
    let mut hit = Vec::new();
    for n in links {
        let Some(href) = doc.get_node(n).and_then(|x| x.attr(local_name!("href"))) else { continue };
        if doc.sarko_base_url().join(href).is_ok_and(|u| u.as_str() == url) && r.js.link_events.insert((n.as_u64(), url.to_string())) {
            hit.push(n.as_u64());
        }
    }
    for n in hit {
        script_event(p, n, ok);
    }
    // A script-blocking sheet may have arrived (Blitz ingested it before this call).
    let r = root(p);
    if !r.js.css_wait.is_empty() || !r.js.load_fired {
        run_scripts(p);
    }
    root(p).js.dirty = true;
}

fn script_event(p: *mut Root, node: u64, ok: bool) {
    let r = root(p);
    if node != 0 && r.js.has_ctx() {
        js::call(r.js.ctx(), "__sarko_node_event", to_js(NodeId::from_u64(node)), Some(if ok { "load" } else { "error" }));
    }
}

/// A script fetch finished: its decoded code and Content-Type, or None (network error or HTTP
/// error status). A response of a MIME type that must not run as this kind of script counts
/// as failed: `error` at the element.
pub fn script_arrived(p: *mut Root, index: usize, res: Option<(String, &str)>) {
    let r = root(p);
    let Some(s) = r.js.scripts.get_mut(index) else { return };
    let kind = s.kind;
    let mime = res.as_ref().map_or("", |r| r.1).to_string();
    let code = res.filter(|(_, ct)| kind != Kind::Classic || classic_mime_ok(ct)).map(|(code, _)| code);
    match kind {
        Kind::Classic => {
            s.failed = code.is_none();
            let code = code.unwrap_or_default();
            // Big bundles parse on a helper thread while the page goes on.
            let big = s.url.clone().filter(|_| code.len() >= 16 << 10);
            let job = big.and_then(|url| {
                let ctx = ensure_ctx(p);
                if ctx.is_null() { None } else { js::prefetch(ctx, &code, &url, false) }
            });
            let s = &mut root(p).js.scripts[index];
            s.job = job;
            s.code = Some(code);
        }
        Kind::Module | Kind::Source => {
            let url = s.url.clone().unwrap_or_default();
            if let Some(code) = code.as_deref().filter(|c| c.len() >= 16 << 10 && crate::modules::is_js(&mime)) {
                let ctx = ensure_ctx(p);
                if !ctx.is_null() {
                    let job = js::prefetch(ctx, code, &url, true);
                    root(p).js.scripts[index].job = job;
                }
            }
            module_arrived(p, &url, code, &mime);
        }
    }
    run_scripts(p);
}

/// Module sources are UTF-8 whatever the response says (classic scripts are sniffed).
pub fn is_module(p: *mut Root, index: usize) -> bool {
    root(p).js.scripts.get(index).is_some_and(|s| s.kind != Kind::Classic)
}

pub(crate) fn mime_essence(content_type: &str) -> String {
    content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

/// https://fetch.spec.whatwg.org/#should-response-to-request-be-blocked-due-to-mime-type
fn classic_mime_ok(content_type: &str) -> bool {
    let m = mime_essence(content_type);
    !(m.starts_with("image/") || m.starts_with("audio/") || m.starts_with("video/") || m == "text/csv")
}

fn has_handler_attribute(doc: &blitz_dom::BaseDocument) -> bool {
    let Ok(all) = doc.query_selector_all("*") else { return false };
    all.iter().any(|&n| doc.get_node(n).and_then(|x| x.attrs()).is_some_and(|a| a.iter().any(|a| a.name.local.starts_with("on"))))
}

/// Stop waiting for the sheets that arrived, or whose `<link>` was removed.
fn drop_arrived_sheets(p: *mut Root) {
    let r = root(p);
    if !r.js.css_wait.is_empty() {
        let doc = &r.doc;
        r.js.css_wait.retain(|(req, _)| doc.sarko_live_pending_sheets().any(|(q, _)| q == *req));
    }
}

/// Run scripts in document order as their code arrives, then fire load events.
pub fn run_scripts(p: *mut Root) {
    root(p).js.compiling = false;
    run_imports(p);
    drop_arrived_sheets(p);
    let r = root(p);
    r.js.yielded = false;
    let started = std::time::Instant::now();
    let first = r.js.next_script;
    loop {
        let r = root(p);
        if r.js.next_script >= r.js.order.len() {
            break;
        }
        let i = r.js.order[r.js.next_script];
        let (kind, node) = (r.js.scripts[i].kind, r.js.scripts[i].node);
        // Wait for the style sheets that block this script. ponytail: scripts inserted while
        // the parser's sheets load queue behind them too (browsers run those at once).
        // The script before may have removed the sheet's <link>.
        drop_arrived_sheets(p);
        let r = root(p);
        if r.js.css_wait.iter().any(|&(_, sheet)| kind != Kind::Classic || node == 0 || sheet < node) {
            return;
        }
        // At least one script per call; then input and frames get their turn, at once if
        // input waits.
        if kind != Kind::Source && r.js.next_script > first && (started.elapsed() >= TIMER_SLICE || crate::loading::input_waiting()) {
            r.js.yielded = true;
            return;
        }
        match kind {
            Kind::Source => r.js.next_script += 1,
            Kind::Module => {
                let url = r.js.scripts[i].url.clone().unwrap_or_default();
                if !r.js.modules.ready(&url) || module_compiling(p) {
                    return;
                }
                root(p).js.next_script += 1;
                let ctx = ensure_ctx(p);
                if !ctx.is_null() {
                    let base = root(p).doc.url().to_string();
                    let ok = js::load_module(ctx, &base, &url);
                    root(p).js.dirty = true;
                    script_event(p, node, ok);
                }
                run_imports(p);
            }
            Kind::Classic => {
                if r.js.scripts[i].job.is_some_and(js::compiling) {
                    r.js.compiling = true;
                    return;
                }
                let Some(code) = r.js.scripts[i].code.take() else { return };
                let external = r.js.scripts[i].url.is_some();
                let failed = r.js.scripts[i].failed;
                let name = r.js.scripts[i].url.clone().unwrap_or_else(|| format!("{} (inline #{i})", r.doc.url()));
                r.js.next_script += 1;
                r.js.write_at = Some(r.js.next_script);
                run_classic(p, &code, &name, node);
                root(p).js.write_at = None;
                if external {
                    ensure_ctx(p);
                    script_event(p, node, !failed);
                }
            }
        }
    }
    let r = root(p);
    if !r.js.loaded && r.js.css_wait.is_empty() {
        r.js.loaded = true;
        // HTML "scroll to the fragment": a document loaded at #frag shows it and it matches
        // :target (unless a scroll position is being restored).
        if let Some(frag) = r.doc.url().fragment().filter(|_| r.scroll == 0.0).map(str::to_owned) {
            r.doc.resolve_at_time_origin();
            if r.doc.scroll_to_fragment(&frag) {
                r.scroll = r.doc.viewport_scroll().y;
            }
        }
        // A page with no <script> can still have handler attributes (`<body onload>`,
        // `onclick`): they need a context too.
        if !r.js.has_ctx() && has_handler_attribute(&r.doc) {
            ensure_ctx(p);
        }
        let r = root(p);
        if r.js.has_ctx() {
            let ctx = r.js.ctx();
            js::call(ctx, "__sarko_lifecycle", 0.0, Some("DOMContentLoaded"));
            root(p).js.dirty = true;
        }
    }
    window_load(p);
}

/// Whether the document of iframe `node` of `p` may run its scripts. The whole page is parsed
/// before any script runs, so its frames exist too early: one the parser made waits for the
/// parser-blocking scripts before it (a browser would not have reached it yet), and every frame
/// for scripts that are only waiting for their turn (a frame's document takes a browser longer).
/// A later script still on the network holds nothing up, nor does anything queued behind an async,
/// deferred or module script that is: a browser's parser does not wait for that one.
pub(crate) fn frame_may_start(p: *mut Root, node: u64) -> bool {
    let r = root(p);
    if r.js.yielded || r.js.compiling {
        return false;
    }
    let waiting = r.js.order.get(r.js.next_script..).unwrap_or(&[]);
    !r.js.parsed_iframes.contains(&node)
        || waiting.first().is_some_and(|&i| !parser_blocking(r, i))
        || !waiting.iter().any(|&i| r.js.scripts[i].node < node && parser_blocking(r, i))
}

/// Whether a browser's parser would stop at script `i` until it ran.
fn parser_blocking(r: &Root, i: usize) -> bool {
    let s = &r.js.scripts[i];
    let free = |n: &blitz_dom::Node| s.url.is_some() && (n.attr(local_name!("async")).is_some() || n.attr(local_name!("defer")).is_some());
    s.kind == Kind::Classic && s.node != 0 && !r.doc.get_node(NodeId::from_u64(s.node)).is_some_and(free)
}

/// Whether the next script to run is one a browser's parser would be waiting for.
pub(crate) fn parser_waits(r: &Root) -> bool {
    r.js.order.get(r.js.next_script).is_some_and(|&i| parser_blocking(r, i))
}

/// The window `load` event: after DOMContentLoaded, when no `<img>` request or event, no
/// style sheet fetch and no child frame's load is left.
pub(crate) fn window_load(p: *mut Root) {
    let r = root(p);
    if !r.js.loaded || r.js.load_fired || r.doc.sarko_images_loading() || r.doc.sarko_live_pending_sheets().next().is_some() || crate::frames::loading(p) {
        return;
    }
    r.js.load_fired = true;
    if r.js.has_ctx() {
        js::call(r.js.ctx(), "__sarko_lifecycle", 0.0, Some("load"));
        root(p).js.dirty = true;
    }
}

/// Run page JS `f` and flag a repaint (`js.dirty`) only if it changed something painted: the
/// document (`change_gen`), the scroll, or state that ops flag themselves (`js.dirty`: canvas
/// raster, media, GPU present, observers, CSSOM). A flag already set before `f` stays set.
pub(crate) fn repaint_if_changed<T>(p: *mut Root, f: impl FnOnce() -> T) -> T {
    let r = root(p);
    let (was, change, scroll) = (std::mem::replace(&mut r.js.dirty, false), r.doc.change_gen(), r.scroll);
    let out = f();
    let r = root(p);
    r.js.dirty |= was || r.doc.change_gen() != change || r.scroll != scroll;
    out
}

/// Longest run of timer callbacks in one call of `run_timers` (one loop turn).
pub(crate) const TIMER_SLICE: std::time::Duration = std::time::Duration::from_millis(8);

/// Fire due timers. Returns true if any fired.
pub fn run_timers(p: *mut Root, now: f64) -> bool {
    flush_kids(p);
    run_imports(p);
    // Scripts inserted after load whose code is already here (inline modules, external
    // import map errors) wait for no fetch: nothing else would call run_scripts for them.
    let r = root(p);
    // Not while input waits: a script may just have run in this turn (pump_network).
    // (css_wait: a removed <link> releases the scripts and no response says so)
    if (r.js.yielded || r.js.compiling || !r.js.css_wait.is_empty() || (r.js.loaded && r.js.next_script < r.js.order.len())) && !crate::loading::input_waiting() {
        run_scripts(p);
    }
    image_events(p);
    window_load(p);
    // HTML runs timers in order of their due time, ties by creation order.
    let mut due: Vec<(f64, u32)> = root(p).js.timers.iter().filter(|t| t.due <= now).map(|t| (t.due, t.id)).collect();
    due.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    // Timers due together (a page woken from hibernation, a tab shown again) run in slices
    // of TIMER_SLICE: the rest stay due for the next loop turn, so input and frames are not
    // held up behind the whole burst (YouTube's wake: 37 ms of timers in one turn). Order is
    // kept: the next turn sorts what is left by due time again.
    let t0 = std::time::Instant::now();
    // A polling interval that touches nothing repainted the page each time it fired.
    repaint_if_changed(p, || for &(_, id) in &due {
        if t0.elapsed() >= TIMER_SLICE {
            break;
        }
        let r = root(p);
        let Some(i) = r.js.timers.iter().position(|t| t.id == id) else { continue };
        match r.js.timers[i].interval {
            Some(iv) => {
                let t = &mut r.js.timers[i];
                t.due = if t.due + iv < now { now + iv } else { t.due + iv };
            }
            None => {
                r.js.timers.remove(i);
            }
        }
        if r.js.has_ctx() {
            js::call(r.js.ctx(), "__sarko_fire", id as f64, None);
        }
    });
    !due.is_empty()
}

fn scroll_behavior(v: i64) -> blitz_dom::ScrollBehavior {
    use blitz_dom::ScrollBehavior as B;
    match v { 1 => B::Instant, 2 => B::Smooth, _ => B::Auto }
}

/// The smooth scrolls the scroll call just made started, for its promise.
fn scroll_waiting(doc: &mut BaseDocument) -> Ret {
    let ids = doc.sarko_take_scroll_waiting();
    if ids.is_empty() { Ret::Undef } else { Ret::List(ids.into_iter().map(f64::from).collect()) }
}

/// The rendering steps of the active tab, right before style, layout and paint: run
/// requestAnimationFrame callbacks if a frame is due, then the resize/intersection
/// observers and paint timing (webstd/observers.js) if the DOM or the scroll position changed.
/// Both get the frame time: the display's latest vblank (src/vsync.rs), else `now`.
pub fn run_frame(p: *mut Root, now: f64) {
    crate::input::scroll_steps(p, now); // also for pages without scripts
    crate::input::autofocus(p); // likewise, and before rAF callbacks
    let r = root(p);
    if !r.js.has_ctx() {
        return;
    }
    flush_kids(p);
    // HTML "update the rendering": the resize steps run before animation frame callbacks.
    if std::mem::take(&mut root(p).js.resized) {
        let ctx = root(p).js.ctx();
        js::call(ctx, "__sarko_lifecycle", 0.0, Some("resize"));
    }
    let r = root(p);
    // Once per display refresh, at its rate (tasks/compositor.md). With vblank timing a frame is
    // due once a new vblank has passed: exact whatever the loop's jitter. Without, once 3/4 of a
    // period went by (painted frames wait for vsync, so they come about a period apart; a gate
    // at a whole period minus 1 ms skipped every early one and ran callbacks at 30-40 fps).
    // The timestamp never exceeds now and only moves forward (HR Time); a wall clock stepped
    // back (last frame "in the future") does not stall frames.
    let (period, vblank) = crate::vsync::timing(now);
    let last = r.js.last_frame;
    let frame = period * crate::vsync::raf_divisor();
    let due = last > now || now - last >= frame - period * 0.25 || vblank.is_some_and(|v| v - last > frame - period / 2.0);
    let now = vblank.filter(|&v| v > last).unwrap_or(now).min(now);
    if r.js.want_frame && due && now >= crate::vsync::held_until() && !crate::gpu::gl::remote::behind() {
        r.js.last_frame = now;
        // Cleared first: promise jobs of both calls run in their microtask checkpoints and may
        // request the next frame through op 60 after __sarko_raf computed its result: keep that
        // request (`await new Promise(requestAnimationFrame)` then rAF again stalled forever).
        r.js.want_frame = false;
        // An idle rAF loop, or animations of unrendered elements (Reddit's hidden spinners),
        // repainted and presented the whole page every frame.
        let ctx = r.js.ctx();
        let more = repaint_if_changed(p, || {
            // Web Animations' "update animations and send events" step, its promise jobs run
            // before the rAF callbacks (anim/waapi.js).
            js::call(ctx, "__sarko_wa_update", now, None);
            js::call(ctx, "__sarko_raf", now, None) != 0.0
        });
        root(p).js.want_frame |= more;
    }
    let r = root(p);
    if r.js.want_observe && (r.js.dirty || r.js.observe_again || r.scroll != r.js.observed_scroll) {
        r.js.observed_scroll = r.scroll;
        let was = std::mem::replace(&mut r.js.dirty, false);
        r.js.want_observe = js::call(r.js.ctx(), "__sarko_observe", now, None) != 0.0;
        let r = root(p);
        r.js.observe_again = r.js.dirty;
        r.js.dirty |= was;
    }
    // :valid, :in-range, ... for the frame about to be painted (src/html).
    crate::html::before_style(root(p));
}

/// The clock `run_timers` sees. A throttled (hidden) tab's timers run only at whole-second
/// wake-ups, at most once per second, as in Chrome's and Edge's hidden-page throttling, which
/// sites already tolerate. Timer callbacks still read the real time (Date.now, performance.now).
pub fn timer_clock(now: f64, throttled: bool) -> f64 {
    if throttled { (now / 1000.0).floor() * 1000.0 } else { now }
}

/// When this tab next needs JS work (wall-clock ms): the earliest timer (rounded up to the
/// next whole-second wake-up when `throttled`, see `timer_clock`), or the next frame if
/// `frames` and requestAnimationFrame callbacks wait. None = nothing scheduled.
pub fn next_due(p: *mut Root, frames: bool, throttled: bool) -> Option<f64> {
    let js = &root(p).js;
    let t = js.timers.iter().map(|t| t.due).reduce(f64::min).map(|t| if throttled { (t / 1000.0).ceil() * 1000.0 } else { t });
    // Behind: the answer to a present wakes the loop (ipc/services.rs).
    let f = (frames && js.want_frame && !crate::gpu::gl::remote::behind()).then(|| (js.last_frame + crate::vsync::period_ms() * crate::vsync::raf_divisor()).max(crate::vsync::held_until()));
    let t = if (frames && js.resized) || js.modules.import_ready() { Some(0.0) } else { t };
    match (t, f) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Dispatch a click to JS. Returns true if the page prevented the default action.
pub fn click(p: *mut Root, node: NodeId) -> bool {
    let r = root(p);
    if !r.js.has_ctx() {
        return false;
    }
    DOC_ID.with(|d| d.set(r.doc.root_node().id.as_u64()));
    let prevented = js::call(r.js.ctx(), "__sarko_event", to_js(node), Some("click")) != 0.0;
    root(p).js.dirty = true;
    prevented
}

/// fetch()/XHR from page JS (op 40) or a worker (web/worker.rs): queued for the engine, which
/// streams the response back through `fetch_head` / `fetch_chunk` / `fetch_end`. `a`: url
/// (already resolved by the caller), method, body, "name: value" header lines, 1 = the body is
/// a binary string (one char per byte), "<mode> <credentials> <redirect> <preflight>"
/// (net::cors::Client::asking). The origin is the calling realm's; JS has no say in it.
pub(crate) fn queue_fetch(p: *mut Root, url: String, a: &[Arg], worker: u32) -> u32 {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let r = root(p);
    let id = r.js.next_fetch.max(1);
    r.js.next_fetch = id + 1;
    if crate::arena::outside(|| std::env::var_os("SARKO_LOG_FETCH").is_some()) {
        let line = format!("[fetch] {} {} ({} body bytes) {}", arg(1).str(), url, arg(2).str().len(), arg(2).str().chars().take(400).collect::<String>());
        crate::arena::outside(|| log::info!(target: "net", "{line}"));
    }
    let body = body_bytes(arg(2), arg(4));
    let client = crate::web::calling_client(p);
    // Another origin's object URL is not found.
    let url = if url.starts_with("blob:") && !crate::web::same_blob(&client, &url) { "blob:".into() } else { url };
    let headers = crate::net::cors::request_headers(&client.asking(arg(5).str()), &crate::web::page_url(p), header_lines(arg(3).str()));
    let method = if arg(1).str().is_empty() { "GET".into() } else { arg(1).string() };
    r.js.fetches.push(JsFetch { id, url, method, body, headers, issued: false, worker });
    id
}

/// "name: value" lines of a request's headers (op 40, webstd/fetch.js).
pub(crate) fn header_lines(s: &str) -> Vec<(String, String)> {
    s.lines().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).filter(|(k, _)| !k.is_empty()).collect()
}

/// A request body: text, or bytes as a binary string.
pub(crate) fn body_bytes(body: &Arg, binary: &Arg) -> Vec<u8> {
    if binary.int() != 0 { body.str().chars().map(|c| c as u32 as u8).collect() } else { body.string().into_bytes() }
}

/// The page gave up on request `id` (abort(), XHR open()/timeout, body cancel()).
fn cancel_fetch(p: *mut Root, id: u32) {
    let me = crate::web::calling_worker(p); // a realm stops only its own requests
    let js = &mut root(p).js;
    if js.fetches.iter().any(|f| f.id == id && f.worker == me && f.issued) {
        js.cancels.push(id);
    }
    js.fetches.retain(|f| f.id != id || f.worker != me);
}

/// The context a fetch's response goes to: its worker's, or the page's (None: gone).
fn fetch_ctx(p: *mut Root, id: u32) -> Option<*mut js::Context> {
    let r = root(p);
    match r.js.fetches.iter().find(|f| f.id == id).map_or(0, |f| f.worker) {
        0 => r.js.has_ctx().then(|| r.js.ctx()),
        w => crate::web::worker_ctx(p, w),
    }
}

/// A fetch()/XHR response head arrived (status 200.., content type, final URL); the body
/// follows as `fetch_chunk`s and `fetch_end`.
pub fn fetch_head(p: *mut Root, id: u32, status: u16, content_type: &str, url: &str, headers: &[(String, String)]) {
    if crate::arena::outside(|| std::env::var_os("SARKO_LOG_FETCH").is_some()) {
        let line = format!("[fetch head] {status} {content_type} {url}");
        crate::arena::outside(|| log::info!(target: "net", "{line}"));
    }
    if let Some(ctx) = fetch_ctx(p, id) {
        repaint_if_changed(p, || js::call(ctx, "__sarko_fetch_head", id as f64, Some(&format!("{status}
{content_type}
{url}
{}", crate::net::headers_to_lines(headers)))));
    }
}

/// Body bytes of a fetch()/XHR response, handed to JS as an ArrayBuffer.
pub fn fetch_chunk(p: *mut Root, id: u32, bytes: &[u8]) {
    if crate::arena::outside(|| std::env::var_os("SARKO_LOG_FETCH").is_some()) {
        crate::arena::outside(|| {
            // Small chunks in hex: protocol errors (e.g. YouTube UMP) are short.
            let hex: String = if bytes.len() <= 64 { bytes.iter().map(|b| format!("{b:02x}")).collect() } else { String::new() };
            log::info!(target: "net", "[fetch chunk] {id} {} bytes {hex}", bytes.len())
        });
    }
    if let Some(ctx) = fetch_ctx(p, id) {
        repaint_if_changed(p, || js::call_bytes(ctx, "__sarko_fetch_chunk", id as f64, bytes));
    }
}

/// The fetch()/XHR request ended: `error` is None after a complete body.
pub fn fetch_end(p: *mut Root, id: u32, error: Option<&str>) {
    let r = root(p);
    if crate::arena::outside(|| std::env::var_os("SARKO_LOG_FETCH").is_some()) {
        let url = r.js.fetches.iter().find(|f| f.id == id).map(|f| f.url.clone()).unwrap_or_default();
        let line = format!("[fetch end] {} {url}", error.unwrap_or("ok"));
        crate::arena::outside(|| log::info!(target: "net", "{line}"));
    }
    let ctx = fetch_ctx(p, id);
    root(p).js.fetches.retain(|f| f.id != id);
    if let Some(ctx) = ctx {
        repaint_if_changed(p, || js::call(ctx, "__sarko_fetch_end", id as f64, error));
    }
}

/// HTML "update the visibility state": the document's tab went off (or back on) screen.
/// Fires visibilitychange once per change; a document without JS yet gets the state when its
/// context boots (ensure_ctx).
pub fn set_hidden(p: *mut Root, hidden: bool) {
    let r = root(p);
    if r.js.hidden == hidden {
        return;
    }
    r.js.hidden = hidden;
    if r.js.has_ctx() {
        js::call(r.js.ctx(), "__sarko_lifecycle", 0.0, Some(if hidden { "hidden" } else { "visible" }));
        root(p).js.dirty = true;
    }
}

/// After the arena was mapped back in (possibly in a new process). `hidden`: the tab's
/// visibility now, applied before `resume` (the snapshot holds the state at hibernate time,
/// and resume handlers such as media.js check document.hidden).
pub fn on_revive(p: *mut Root, hidden: bool) {
    install_host();
    let r = root(p);
    if r.js.has_ctx() {
        js::revived(r.js.ctx());
        set_hidden(p, hidden);
        js::call(root(p).js.ctx(), "__sarko_lifecycle", 0.0, Some("resume"));
    }
}

pub fn on_freeze(p: *mut Root) {
    let r = root(p);
    if r.js.has_ctx() {
        js::call(r.js.ctx(), "__sarko_lifecycle", 0.0, Some("freeze"));
        // After the page's own freeze handlers, before the realm stops: the page state kept
        // beside the snapshot (session.rs, op 1230).
        js::call(r.js.ctx(), "__sarko_page_state", 0.0, None);
        js::freeze(r.js.ctx());
    }
}

// ---------------------------------------------------------------------------------------
// Native DOM ops (op numbers shared with src/prelude.js).

// JS sees the document node as id 0 (prelude.js convention); Blitz ids carry a version, so
// the document's real id is mapped to and from 0 at this boundary.
thread_local! {
    static DOC_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(crate) fn to_js(n: NodeId) -> f64 {
    if n.as_u64() == DOC_ID.with(|d| d.get()) { 0.0 } else { n.as_u64() as f64 }
}

pub(crate) fn id_of(a: &Arg) -> Option<NodeId> {
    match a {
        Arg::Num(n) if *n == 0.0 => Some(NodeId::from_u64(DOC_ID.with(|d| d.get()))),
        Arg::Num(n) if *n > 0.0 => Some(NodeId::from_u64(*n as u64)),
        _ => None,
    }
}

fn num(id: Option<NodeId>) -> Ret {
    Ret::Num(id.map_or(-1.0, to_js))
}

fn list(ids: impl IntoIterator<Item = NodeId>) -> Ret {
    Ret::List(ids.into_iter().map(to_js).collect())
}

/// DOM "set/get/remove an attribute by name": the name is ASCII-lowercased only when the
/// element is in the HTML namespace (HTML document); SVG and MathML names keep their case
/// (`viewBox`, `preserveAspectRatio`).
/// https://dom.spec.whatwg.org/#dom-element-setattribute (step 2)
/// The name `setAttribute(name)` writes: the attribute with that qualified name (whatever its
/// namespace), else a new one without a namespace.
pub(crate) fn attr_name(doc: &BaseDocument, n: NodeId, name: &str) -> QualName {
    match qualified_attr(doc, n, name) {
        Some(a) => a.name.clone(),
        None => QualName::new(None, ns!(), attr_local(doc, n, name)),
    }
}

/// The first attribute whose qualified name ("prefix:local") is `name`, ASCII-lowercased for
/// HTML elements (https://dom.spec.whatwg.org/#concept-element-attributes-get-by-name).
fn qualified_attr<'d>(doc: &'d BaseDocument, n: NodeId, name: &str) -> Option<&'d blitz_dom::node::Attribute> {
    let e = doc.get_node(n)?.element_data()?;
    let html = e.name.ns == ns!(html);
    let same = |l: &str, name: &[u8]| l.len() == name.len() && if html { l.bytes().zip(name).all(|(a, b)| a == b.to_ascii_lowercase()) } else { l.as_bytes() == name };
    let name = name.as_bytes();
    e.attrs.iter().find(|a| match a.name.prefix.as_deref() {
        None | Some("") => same(&a.name.local, name),
        Some(p) => name.get(p.len()) == Some(&b':') && same(p, &name[..p.len()]) && same(&a.name.local, &name[p.len() + 1..]),
    })
}

pub(crate) fn attr_local(doc: &BaseDocument, n: NodeId, name: &str) -> LocalName {
    let html = doc.get_node(n).and_then(|x| x.element_data()).is_none_or(|e| e.name.ns == ns!(html));
    if html && name.bytes().any(|b| b.is_ascii_uppercase()) { LocalName::from(name.to_ascii_lowercase()) } else { LocalName::from(name) }
}

/// The value of attribute `name` of element `n` by the same rule as `attr_local`, without
/// allocating or atomizing the name (getAttribute/hasAttribute are hot).
pub(crate) fn find_attr<'d>(doc: &'d BaseDocument, n: NodeId, name: &str) -> Option<&'d str> {
    qualified_attr(doc, n, name).map(|a| &*a.value)
}

/// "prefix:local" (the local name when there is no prefix).
fn qualified(name: &QualName) -> String {
    match name.prefix.as_deref() {
        None | Some("") => name.local.to_string(),
        Some(p) => format!("{p}:{}", &*name.local),
    }
}

/// A custom element candidate: an autonomous name, or an `is` attribute (customized built-in).
pub(crate) fn is_custom_candidate(node: &blitz_dom::Node) -> bool {
    node.element_data().is_some_and(|e| e.name.local.contains('-') || e.attrs.iter().any(|a| &*a.name.local == "is"))
}

pub(crate) fn is_element(doc: &BaseDocument, id: NodeId) -> bool {
    doc.get_node(id).is_some_and(|n| n.element_data().is_some())
}

/// The removal half of DOM "replace all" (textContent, innerHTML): a child script can still
/// reach (a reflector somewhere in its subtree) is detached and stays a valid node; the rest is
/// unreachable and dropped. Dropping all of them left script holding dead nodes: an empty
/// localName, attachShadow throwing NotSupportedError (Perf-Dashboard's pages).
/// ponytail: reflectors are strong, so a detached subtree script touched lives as long as the
/// tab (as after removeChild); upgrade path: collectable detached nodes (tasks/sitefix.md).
pub(crate) fn remove_children(doc: &mut BaseDocument, ctx: Option<*mut js::Context>, n: NodeId) {
    let held = |doc: &BaseDocument, c: NodeId| {
        let Some(ctx) = ctx else { return false };
        let mut stack = vec![c];
        while let Some(x) = stack.pop() {
            if js::has_reflector(ctx, to_js(x)) {
                return true;
            }
            stack.extend(doc.get_node(x).map(|x| x.children.iter().copied()).into_iter().flatten());
        }
        false
    };
    doc.mutate().remove_all_children_keeping(n, &held);
}

pub(crate) fn detach(doc: &mut BaseDocument, child: NodeId) {
    if doc.get_node(child).is_some_and(|n| n.parent.is_some()) {
        doc.mutate().remove_node(child);
    }
}

/// Mark the `<script>` elements under `n` as "already started" (fragment-parsed scripts).
pub(crate) fn mark_scripts_started(r: &mut Root, n: NodeId) {
    if let Ok(v) = r.doc.query_selector_all_in(n, "script") {
        r.js.started.extend(v.into_iter().map(|s| s.as_u64()));
    }
}

/// The cloning steps of a script element copy its "already started" flag.
fn copy_started(r: &mut Root, orig: NodeId, copy: NodeId) {
    if r.js.started.contains(&orig.as_u64()) {
        r.js.started.insert(copy.as_u64());
    }
    let (a, b) = (r.doc.get_node(orig).map(|n| n.children.to_vec()).unwrap_or_default(), r.doc.get_node(copy).map(|n| n.children.to_vec()).unwrap_or_default());
    for (x, y) in a.into_iter().zip(b) {
        copy_started(r, x, y);
    }
}

/// Deep clone that also deep-clones <template> contents (Blitz shares them).
fn clone_deep(doc: &mut BaseDocument, n: NodeId) -> NodeId {
    let c = doc.mutate().deep_clone_node(n);
    fix_template_clones(doc, n, c);
    c
}

fn fix_template_clones(doc: &mut BaseDocument, orig: NodeId, copy: NodeId) {
    let contents = doc.get_node(orig).and_then(|n| n.element_data()).and_then(|e| e.template_contents);
    if let Some(tc) = contents {
        let nc = clone_deep(doc, tc);
        if let Some(e) = doc.get_node_mut(copy).and_then(|n| n.element_data_mut()) {
            e.template_contents = Some(nc);
        }
    }
    let (a, b) = (doc.get_node(orig).map(|n| n.children.to_vec()).unwrap_or_default(), doc.get_node(copy).map(|n| n.children.to_vec()).unwrap_or_default());
    for (x, y) in a.into_iter().zip(b) {
        fix_template_clones(doc, x, y);
    }
}

/// Element.setAttribute on element `n` (src/bindings/dom.rs): set, mark the page dirty, and
/// redistribute a shadow host's slots when `slot`/`name` changed.
pub(crate) fn set_attr(r: &mut Root, n: NodeId, name: &str, value: &str) {
    let qn = attr_name(&r.doc, n, name);
    let html_had = crate::html::before_attr(r, n, name); // wpt-html: attribute change steps
    let (doc, sh): (&mut BaseDocument, _) = (&mut r.doc, &mut r.js.shadow);
    doc.mutate().set_attribute(n, qn, value);
    r.js.dirty = true;
    if name.eq_ignore_ascii_case("autofocus") {
        r.js.autofocus_idle = false;
    }
    if sh.active() && (name.eq_ignore_ascii_case("slot") || name.eq_ignore_ascii_case("name")) {
        // The host whose light child `n` is (slot=), and the host of the tree `n` is in
        // (name= of a slot, which may itself be another host's light child).
        let light = sh.lparent.get(&n.as_u64()).copied().filter(|h| sh.roots.contains_key(h));
        let tree = sh.host_of_tree(doc, n);
        for h in light.into_iter().chain(tree.filter(|t| Some(*t) != light)) {
            sh.distribute(doc, h);
        }
        crate::shadow::after_op(r); // shadow-dom: slotchange
    }
    crate::html::attr_changed(r, n, name, html_had); // wpt-html: popover/dialog/details attribute change steps
}

pub(crate) fn is_template(doc: &BaseDocument, n: NodeId) -> bool {
    doc.get_node(n).and_then(|n| n.element_data()).is_some_and(|e| e.name.local == local_name!("template"))
}

/// Insert `child` (a fragment inserts its children) into `parent` before `before`, keeping
/// shadow distribution, inserted-script starting and live ranges (src/editing) current.
/// Refuses cycles (`child` an inclusive ancestor of `parent`); returns false then.
/// HTML document.title: the first HTML `title` element (an SVG document: the root's first
/// SVG `title` child), its child text with ASCII whitespace stripped and collapsed.
fn document_title(doc: &BaseDocument) -> String {
    const SVG: &str = "http://www.w3.org/2000/svg";
    const HTML: &str = "http://www.w3.org/1999/xhtml";
    let is_title = |n: NodeId, ns: &str| doc.get_node(n).and_then(|n| n.element_data()).is_some_and(|e| e.name.local.as_ref() as &str == "title" && e.name.ns.as_ref() as &str == ns);
    let root = doc.try_root_element();
    let svg = root.filter(|r| r.element_data().is_some_and(|e| e.name.ns.as_ref() as &str == SVG && e.name.local.as_ref() as &str == "svg"));
    let title = match svg {
        Some(r) => r.children.iter().copied().find(|&c| is_title(c, SVG)),
        None => doc.query_selector_all("title").ok().and_then(|all| all.into_iter().find(|&n| is_title(n, HTML))),
    };
    let Some(title) = title.and_then(|t| doc.get_node(t)) else { return String::new() };
    let mut text = String::new();
    for &c in title.children.iter() {
        if let Some(NodeData::Text(t)) = doc.get_node(c).map(|n| &n.data) {
            text.push_str(&t.content);
        }
    }
    text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn insert_children(r: &mut Root, parent: NodeId, child: NodeId, before: Option<NodeId>) -> bool {
    let p = r as *mut Root;
    let doc: &mut BaseDocument = &mut r.doc;
    let mut a = Some(parent);
    while let Some(x) = a {
        if x == child {
            return false;
        }
        a = doc.get_node(x).and_then(|n| n.parent);
    }
    let before = before.filter(|&b| b != child);
    let parent = if is_template(doc, parent) { doc.mutate().template_contents(parent) } else { parent };
    let is_fragment = doc.get_node(child).and_then(|n| n.element_data()).is_some_and(|e| matches!(e.name.local.as_ref() as &str, "sarko-fragment" | "#document-fragment"));
    let nodes: Vec<NodeId> = if is_fragment { doc.get_node(child).unwrap().children.to_vec() } else { vec![child] };
    for &c in &nodes {
        crate::editing::hooks::removing(r, c); // editing: live ranges (DOM "remove" steps)
    }
    let (doc, sh) = (&mut r.doc, &mut r.js.shadow);
    let dirty = sh.insert(doc, parent, &nodes, before);
    for h in dirty {
        sh.distribute(doc, h);
    }
    r.js.dirty = true;
    if let Some(&first) = nodes.first() {
        crate::editing::hooks::inserted(r, parent, first, nodes.len()); // editing: live ranges
    }
    crate::html::tree_changed(r); // wpt-html: dialog insertion steps
    for c in nodes {
        start_inserted_scripts(p, c);
    }
    true
}

/// textContent = `text` (op 9 and the textContent setter, src/bindings): the data of a text
/// node or comment, else all children replaced by one text node (none for "").
pub(crate) fn set_text(r: &mut Root, n: NodeId, text: &str) {
    let doc: &mut BaseDocument = &mut r.doc;
    if matches!(doc.get_node(n).map(|x| &x.data), Some(NodeData::Text(_) | NodeData::Comment { .. })) {
        crate::editing::dom::set_data(r, n, text); // editing: live ranges
        return;
    }
    crate::editing::hooks::replacing_all(r, n); // editing: live ranges
    let ctx = r.js.has_ctx().then_some(r.js.ctx as *mut js::Context);
    let (doc, sh) = (&mut r.doc, &mut r.js.shadow);
    if sh.list(n).is_some() {
        sh.clear(doc, n);
        let t = doc.mutate().create_text_node(text);
        let dirty = sh.insert(doc, n, &[t], None);
        for h in dirty {
            sh.distribute(doc, h);
        }
    } else {
        remove_children(doc, ctx, n);
        if !text.is_empty() {
            let mut m = doc.mutate();
            let t = m.create_text_node(text);
            m.append_children(n, &[t]);
        }
    }
    if let Some(h) = sh.active().then(|| sh.host_of_tree(doc, n)).flatten() {
        sh.distribute(doc, h);
    }
    r.js.dirty = true;
}

/// Remove `child` from its (logical) parent.
pub(crate) fn remove_child(r: &mut Root, child: NodeId) {
    crate::editing::hooks::removing(r, child); // editing: live ranges
    let (doc, sh) = (&mut r.doc, &mut r.js.shadow);
    for h in sh.detach(doc, child) {
        sh.distribute(doc, h);
    }
    r.js.dirty = true;
    crate::html::tree_changed(r); // wpt-html: popover/dialog removing steps
}

/// The navigator values the window (conform.js) and workers (web/worker.js) share, as
/// `__sarko_*` globals those scripts read and delete: userAgent is the User-Agent the network
/// layer sends (HTML: "default User-Agent value"), languages its Accept-Language list,
/// hardwareConcurrency the logical processors (HTML 8.9.1.7), platform the OS family.
pub fn navigator_globals() -> String {
    let langs: Vec<String> = crate::net::ACCEPT_LANGUAGE.split(',').map(|l| crate::web::js_string(l.split(';').next().unwrap_or("").trim())).collect();
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    format!(
        "globalThis.__sarko_ua = {}; globalThis.__sarko_langs = [{}]; globalThis.__sarko_cores = {cores}; globalThis.__sarko_memory = {}; globalThis.__sarko_platform = 'Win32';",
        crate::web::js_string(&crate::net::user_agent()),
        langs.join(","),
        crate::webstd::device::device_memory_gib()
    )
}

/// Native op dispatcher (op table: CLAUDE.md "Shared registries"). A duplicate op number is a
/// compile error, not a silently shadowed arm.
pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let ret = dispatch(p, op, a);
    crate::shadow::after_op(p); // shadow-dom: slotchange events for this op's redistributions
    flush_kids(p);
    ret
}

/// Refill the live childNodes/children lists (platform.js `__sarko_kids`) of nodes whose child
/// list changed, so a list script captured reads the current children (Bing's
/// `for (f = div.childNodes; f.length;) frag.appendChild(f[0])` spun 10 s on a snapshot).
/// Runs after every native op (here, bindings `mutated`) and before timers and frames.
/// ponytail: a change made outside any op (the parser between scripts) reaches a captured
/// list at the next op, timer or frame; an event handler reading it first sees it stale.
pub(crate) fn flush_kids(p: *mut Root) {
    let r = root(p);
    if r.doc.sarko_kids_changed.is_empty() || !r.js.has_ctx() {
        return;
    }
    DOC_ID.with(|d| d.set(r.doc.root_node().id.as_u64())); // to_js of the document node
    let mut ids = std::mem::take(&mut r.doc.sarko_kids_changed);
    ids.sort_unstable();
    ids.dedup();
    for n in ids {
        let ctx = root(p).js.ctx();
        let id = to_js(n);
        // No reflector left: its lists went with it; stop recording the node.
        if !js::has_reflector(ctx, id) || js::call(ctx, "__sarko_kids", id, None) == 0.0 {
            if let Some(node) = root(p).doc.get_node_mut(n) {
                node.flags.remove(blitz_dom::node::NodeFlags::SARKO_LIVE_KIDS);
            }
        }
    }
}

#[deny(unreachable_patterns)]
fn dispatch(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let r = root(p);
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let doc: &mut BaseDocument = &mut r.doc;
    let sh = &mut r.js.shadow;
    DOC_ID.with(|d| d.set(doc.root_node().id.as_u64()));
    let node_ok = |doc: &BaseDocument, i: usize| id_of(arg(i)).filter(|&n| doc.get_node(n).is_some());
    let jid = |i: usize| if let Arg::Num(n) = arg(i) { *n } else { -1.0 };
    match op {
        1 => {
            let level = arg(0).int().clamp(0, js::UNCAUGHT as i64) as i32; // console 0-2; UNCAUGHT from boot scripts
            crate::devtools::in_console(|| log(p as *mut c_void, level, arg(1).str())); // devtools: console vs exception
            Ret::Undef
        }
        2 => num(doc.get_element_by_id(arg(0).str())),
        3 | 31 => {
            let Some(scope) = node_ok(doc, 0) else { return Ret::List(Vec::new()) };
            let sel = arg(1).str();
            crate::html::before_selector(r, sel, scope);
            let doc = &mut r.doc;
            let sh = &r.js.shadow;
            if op == 31 {
                return match doc.matches_selector(scope, sel) {
                    Ok(b) => Ret::Bool(b),
                    Err(_) => Ret::Throw(format!("'{sel}' is not a valid selector")),
                };
            }
            let scope = if is_template(doc, scope) { doc.mutate().template_contents(scope) } else { scope };
            let res = if scope == doc.root_node().id { doc.query_selector_all(sel) } else { doc.query_selector_all_in(scope, sel) };
            match res {
                Ok(v) if sh.active() => list(v.into_iter().filter(|&n| sh.within(doc, n, scope))),
                Ok(v) => list(v.into_iter()),
                Err(_) => Ret::Throw(format!("'{sel}' is not a valid selector")),
            }
        }
        4 => Ret::Str(
            node_ok(doc, 0).and_then(|n| doc.get_node(n)?.element_data().map(|e| e.name.local.to_string())).unwrap_or_default(),
        ),
        // Node/Element members with generated bindings: one implementation (src/bindings/dom.rs).
        5 => Dom::new(r).get_attribute(jid(0), arg(1).str()).map_or(Ret::Null, Ret::Str),
        6 => {
            Dom::new(r).set_attribute(jid(0), arg(1).str(), &arg(2).string());
            Ret::Undef
        }
        7 => {
            Dom::new(r).remove_attribute(jid(0), arg(1).str());
            Ret::Undef
        }
        8 => Ret::Str(match node_ok(doc, 0) {
            Some(n) => match &doc.get_node(n).unwrap().data {
                NodeData::Comment { contents, .. } => contents.clone(),
                _ if sh.active() => {
                    let mut out = String::new();
                    sh.text(doc, n, &mut out);
                    out
                }
                _ => doc.get_node(n).unwrap().text_content(),
            },
            None => String::new(),
        }),
        9 => {
            if let Some(n) = node_ok(doc, 0) {
                set_text(r, n, &arg(1).string());
            }
            Ret::Undef
        }
        10 => {
            if let Some(n) = node_ok(doc, 0).filter(|&n| is_element(doc, n)) {
                // wpt-html: scripts the fragment parser creates are "already started" (never run),
                // except in template contents, markup document.write inserts and setHTMLUnsafe
                // with runScripts (taken here so innerHTML in those scripts is unaffected).
                let run_scripts = std::mem::take(&mut r.js.html.run_scripts);
                let mark_started = !is_template(doc, n) && !r.js.html.writing && !run_scripts;
                let n = if is_template(doc, n) { doc.mutate().template_contents(n) } else { n };
                if !r.js.autofocus_done && arg(1).str().contains("autofocus") {
                    r.js.autofocus_idle = false;
                }
                crate::editing::hooks::replacing_all(r, n); // editing: live ranges
                let ctx = r.js.has_ctx().then_some(r.js.ctx as *mut js::Context);
                let (doc, sh) = (&mut r.doc, &mut r.js.shadow);
                let dsd = std::mem::take(&mut sh.dsd); // shadow-dom: setHTMLUnsafe (op 901)
                if sh.list(n).is_some() {
                    let tmp = doc.mutate().create_element(QualName::new(None, ns!(html), local_name!("div")), Vec::new());
                    doc.mutate().set_inner_html(tmp, arg(1).str());
                    if dsd {
                        sh.declarative(doc, tmp, true);
                    }
                    if crate::shadow::may_patch(arg(1).str()) {
                        sh.patch_templates(doc, tmp, false);
                    }
                    let kids = doc.get_node(tmp).unwrap().children.to_vec();
                    sh.clear(doc, n);
                    let dirty = sh.insert(doc, n, &kids, None);
                    for h in dirty {
                        sh.distribute(doc, h);
                    }
                } else {
                    remove_children(doc, ctx, n);
                    doc.mutate().set_inner_html(n, arg(1).str());
                    if dsd {
                        sh.declarative(doc, n, true);
                    }
                    if crate::shadow::may_patch(arg(1).str()) {
                        sh.patch_templates(doc, n, false);
                    }
                }
                if let Some(h) = sh.active().then(|| sh.host_of_tree(doc, n)).flatten() {
                    sh.distribute(doc, h);
                }
                r.js.dirty = true;
                drop(sh);
                if mark_started {
                    mark_scripts_started(root(p), n);
                }
                start_inserted_scripts(p, n);
            }
            Ret::Undef
        }
        11 => Dom::new(r).parent_node(jid(0)).map_or(Ret::Num(-1.0), Ret::Num),
        12 => match node_ok(doc, 0) {
            Some(n) => list(sh.children(doc, n).into_iter().filter(|&c| is_element(doc, c))),
            None => Ret::List(Vec::new()),
        },
        13 => Ret::List(Dom::new(r).child_nodes(jid(0))),
        14 => {
            let tag = arg(0).str().to_ascii_lowercase();
            let tag = if tag == "#fragment" { "sarko-fragment".to_string() } else { tag };
            // (names are validated by createElement / createElementNS in platform.js)
            if tag.is_empty() || tag.starts_with('<') || tag.contains(|c: char| c.is_ascii_whitespace() || c == '>' || c == '\0') {
                return Ret::Throw(format!("invalid tag name '{tag}'"));
            }
            // createElement (no namespace argument): HTML, lower-cased. createElementNS: the
            // given namespace (null = ""), "prefix:local" split, no case change.
            let qn = if arg(1).is_none() {
                QualName::new(None, ns!(html), LocalName::from(tag))
            } else {
                let (prefix, local) = arg(0).str().split_once(':').map_or((None, arg(0).str()), |(p, l)| (Some(blitz_dom::Prefix::from(p)), l));
                QualName::new(prefix, blitz_dom::Namespace::from(arg(1).str()), LocalName::from(local))
            };
            let id = doc.mutate().create_element(qn, Vec::new());
            num(Some(id))
        }
        15 => num(Some(doc.mutate().create_text_node(&arg(0).string()))),
        16 => {
            let (Some(parent), Some(child)) = (node_ok(doc, 0), node_ok(doc, 1)) else { return Ret::Bool(false) };
            let before = node_ok(doc, 2);
            Ret::Bool(insert_children(r, parent, child, before))
        }
        17 => {
            if let Some(child) = node_ok(doc, 1) {
                remove_child(r, child);
            }
            Ret::Undef
        }
        19 => {
            let id = r.js.next_timer.max(1);
            r.js.next_timer = id + 1;
            let ms = arg(0).num().max(0.0);
            let interval = (arg(1).int() != 0).then_some(ms.max(4.0));
            r.js.timers.push(Timer { id, due: now_ms() + ms, interval });
            Ret::Num(id as f64)
        }
        20 => {
            let id = arg(0).int() as u32;
            r.js.timers.retain(|t| t.id != id);
            Ret::Undef
        }
        65 => return crate::webstd::elements_from_point(p, arg(0).num(), arg(1).num(), arg(2).int() != 0),
        // scrollIntoView (node, block, inline, behavior), alignments 0 start, 1 center, 2 end,
        // 3 nearest. Both ops take a ScrollBehavior (0 auto, 1 instant, 2 smooth) and return the
        // ids of the smooth scrolls to wait for, if any (input::scroll_steps drives them).
        67 => {
            crate::webstd::fresh(doc);
            if let Some(id) = node_ok(doc, 0) {
                use blitz_dom::ScrollLogicalPosition as P;
                let at = |v: i64| match v { 0 => P::Start, 1 => P::Center, 2 => P::End, _ => P::Nearest };
                doc.sarko_take_scroll_waiting();
                doc.scroll_into_view(id, scroll_behavior(arg(3).int()), at(arg(1).int()), at(arg(2).int()));
                r.scroll = doc.viewport_scroll().y;
                r.js.dirty = true;
                return scroll_waiting(doc);
            }
            Ret::Undef
        }
        66 => {
            // scroll (node or -1 for the viewport, x, y, by, behavior): CSSOM View scroll() /
            // scrollTo() / scrollBy() and the scrollTop / scrollLeft setters. A NaN coordinate
            // keeps the current offset (a ScrollToOptions member that was not given).
            // https://drafts.csswg.org/cssom-view/#dom-window-scroll
            crate::webstd::fresh(doc);
            let target = if arg(0).int() < 0 { doc.try_root_element().map(|e| e.id) } else { node_ok(doc, 0) };
            if let Some(id) = target {
                let (x, y, by) = (arg(1).num(), arg(2).num(), arg(3).int() != 0);
                let is_root = doc.try_root_element().is_some_and(|e| e.id == id);
                let cur = if is_root { doc.viewport_scroll() } else { doc.get_node(id).map_or(blitz_dom::Point::ZERO, |n| *n.scroll_offset()) };
                let pick = |v: f64, c: f64| if v.is_nan() { if by { 0.0 } else { c } } else { v };
                let (x, y) = (pick(x, cur.x), pick(y, cur.y));
                let behavior = scroll_behavior(arg(4).int());
                doc.sarko_take_scroll_waiting();
                if by { doc.scroll_by(id, x, y, behavior) } else { doc.scroll_to(id, x, y, behavior) }
                r.scroll = doc.viewport_scroll().y;
                r.js.dirty = true; // element scrolls move IntersectionObserver targets too
                return scroll_waiting(doc);
            }
            Ret::Undef
        }
        64 => {
            // pointerCapture (node, DOM pointerId, mode): 0 set, 1 release, 2 has. Blitz retargets
            // captured pointer events and fires got/lostpointercapture itself.
            // https://w3c.github.io/pointerevents/#dom-element-setpointercapture
            // Result: 1 ok / true, 0 false, -1 no such active pointer (NotFoundError), -2 not
            // connected (InvalidStateError).
            let (Some(n), Some(pid)) = (node_ok(doc, 0), blitz_traits::events::BlitzPointerId::from_i32(arg(1).int() as i32 - 1)) else {
                return Ret::Num(-1.0);
            };
            Ret::Num(match arg(2).int() {
                0 if !doc.get_node(n).is_some_and(|x| x.flags.is_in_document()) => -2.0,
                0 => doc.set_pointer_capture(n, pid) as i32 as f64,
                1 => {
                    doc.release_pointer_capture(pid, Some(n));
                    1.0
                }
                _ => doc.has_pointer_capture(n, pid) as i32 as f64,
            })
        }
        63 => Ret::Str(
            // namespaceURI of an element ("" for other nodes; the binding maps "" to null).
            node_ok(doc, 0).and_then(|n| doc.get_node(n)?.element_data().map(|e| e.name.ns.to_string())).unwrap_or_default(),
        ),
        62 => match node_ok(doc, 0) {
            // svgGeometry: SVGGeometryElement getTotalLength / getPointAtLength (webstd/svg.rs).
            Some(n) => {
                if arg(1).int() >= 2 {
                    crate::webstd::fresh_for(doc, Some(n)); // boxes and transforms need styles and layout
                }
                crate::webstd::svg::geometry(doc, n, arg(1).int(), arg(2).num())
            }
            None => Ret::Null,
        },
        61 => {
            // imageState: [naturalWidth, naturalHeight, state] (state: 0 no request, 1 loading,
            // 2 completely available, 3 broken) for HTMLImageElement complete / naturalWidth.
            let Some(n) = node_ok(doc, 0) else { return Ret::List(vec![0.0, 0.0, 0.0]) };
            let (w, h, st) = doc.sarko_image_state(n);
            Ret::List(vec![w as f64, h as f64, st as f64])
        }
        60 => {
            r.js.want_frame = true;
            Ret::Undef
        }
        58 => {
            r.js.want_observe = true;
            r.js.dirty = true;
            Ret::Undef
        }
        52..=59 => crate::webstd::native(p, op, a),
        21 => Ret::Num(Dom::new(r).node_type(jid(0)) as f64),
        // The document's tree change counter (blitz-dom tree_gen, detached subtrees included):
        // live HTMLCollections (platform.js) recompute their items only when it moved.
        920 => Ret::Num(doc.tree_gen as f64),
        921 => Ret::Num(doc.sarko_named_gen as f64), // window named access cache key (webstd/dom.js)
        926 => Ret::Num(doc.sarko_base_key()), // document.baseURI cache key (platform.js)
        922 => Ret::Bool(doc.sarko_inline_handlers), // any on* content attribute so far (prelude.js dispatch)
        // Inline style setProperty on the element's parsed block (blitz-dom
        // sarko_inline_style_set; webstd/dom.js): id, property, value, important.
        924 => match node_ok(doc, 0) {
            Some(n) => match doc.sarko_inline_style_set(n, arg(1).str(), arg(2).str(), arg(3).int() != 0) {
                Some(Some(css)) => {
                    set_attr(r, n, "style", &css);
                    r.doc.sarko_next_style_block = None;
                    Ret::Str(css)
                }
                Some(None) => Ret::Bool(false),
                None => Ret::Null,
            },
            None => Ret::Null,
        },
        // (node): script now holds a live childNodes/children list of `node` (platform.js):
        // changes of its child list are recorded for `flush_kids`.
        925 => {
            if let Some(n) = node_ok(doc, 0).and_then(|n| doc.get_node_mut(n)) {
                n.flags.insert(blitz_dom::node::NodeFlags::SARKO_LIVE_KIDS);
            }
            Ret::Undef
        }
        22 => {
            let id = match arg(0).int() {
                1 => doc.query_selector("body").ok().flatten(),
                2 => doc.query_selector("head").ok().flatten(),
                3 => doc.try_root_element().map(|n| n.id),
                _ => None,
            };
            num(id)
        }
        23 => Ret::Str(document_title(doc)),
        24 => {
            // HTML document.title setter: with no title element, one is created in the head.
            let t = doc.query_selector("title").ok().flatten().or_else(|| {
                let head = doc.query_selector("head").ok().flatten()?;
                let mut m = doc.mutate();
                let t = m.create_element(QualName::new(None, ns!(html), LocalName::from("title")), Vec::new());
                m.append_children(head, &[t]);
                Some(t)
            });
            if let Some(t) = t {
                let kids = doc.get_node(t).unwrap().children.to_vec();
                let mut m = doc.mutate();
                for k in kids {
                    m.remove_and_drop_node(k);
                }
                let tn = m.create_text_node(arg(0).str());
                m.append_children(t, &[tn]);
            }
            Ret::Undef
        }
        25 => Ret::Str(doc.url().to_string()),
        26 => {
            let target = doc.url().join(arg(0).str()).map(|u| u.to_string()).unwrap_or_else(|_| arg(0).string());
            r.js.nav = Some(target);
            Ret::Undef
        }
        27 => {
            // The style attribute is the single source of truth (readable back by op 28);
            // Blitz re-parses it when the attribute changes.
            if let Some(n) = node_ok(doc, 0).filter(|&n| is_element(doc, n)) {
                let (prop, value) = (arg(1).str().trim().to_ascii_lowercase(), arg(2).str().trim().to_string());
                let old = doc.get_node(n).unwrap().attr(local_name!("style")).unwrap_or("").to_string();
                let mut decls: Vec<String> = old
                    .split(';')
                    .filter(|d| d.split_once(':').is_some_and(|(k, _)| !k.trim().eq_ignore_ascii_case(&prop)))
                    .map(|d| d.trim().to_string())
                    .filter(|d| !d.is_empty())
                    .collect();
                if !value.is_empty() {
                    decls.push(format!("{prop}: {value}"));
                }
                doc.mutate().set_attribute(n, QualName::new(None, ns!(), local_name!("style")), &decls.join("; "));
                r.js.dirty = true;
            }
            Ret::Undef
        }
        28 => {
            let prop = arg(1).str().trim().to_ascii_lowercase();
            let style = node_ok(doc, 0).and_then(|n| doc.get_node(n)?.attr(local_name!("style")).map(str::to_string)).unwrap_or_default();
            let v = style
                .split(';')
                .filter_map(|d| d.split_once(':'))
                .filter(|(k, _)| k.trim().eq_ignore_ascii_case(&prop))
                .map(|(_, v)| v.trim().to_string())
                .next_back()
                .unwrap_or_default();
            Ret::Str(v)
        }
        29 => Ret::Str(node_ok(doc, 0).map(|n| sh.html(doc, n, false, false, &[])).unwrap_or_default()), // HTML fragment serialization (shadow/html.rs)
        32 => {
            let vp = doc.viewport();
            Ret::Num(match arg(0).int() {
                // CSS pixels: window_size is device pixels. CSSOM View: whole numbers (YouTube
                // refuses its own requests, e.g. comments, when the height is fractional).
                0 => (vp.window_size.0 as f64 / vp.scale_f64()).round(),
                1 => (vp.window_size.1 as f64 / vp.scale_f64()).round(),
                3 => doc.viewport_scroll().x,
                4 => vp.scale_f64(), // devicePixelRatio
                _ => r.scroll,
            })
        }
        34 => Ret::Str(
            node_ok(doc, 0)
                .and_then(|n| doc.get_node(n)?.element_data().map(|e| e.attrs.iter().map(|a| qualified(&a.name)).collect::<Vec<_>>().join("\u{1f}")))
                .unwrap_or_default(),
        ),
        // Namespaced attributes (platform.js, *AttributeNS): (node, mode, ns, local, value,
        // prefix). Modes: 0 value, 1 set, 2 remove, 3 "ns\x1fprefix\x1flocal" of the
        // attribute with the qualified name `local`, 4 the qualified name of (ns, local).
        930 => {
            let Some(n) = node_ok(doc, 0) else { return Ret::Undef };
            let (mode, ns, local) = (arg(1).int(), arg(2).string(), arg(3).string());
            if mode == 3 {
                return qualified_attr(doc, n, &local).map_or(Ret::Undef, |a| Ret::Str(format!("{}\u{1f}{}\u{1f}{}", &*a.name.ns, a.name.prefix.as_deref().unwrap_or(""), &*a.name.local)));
            }
            let found = doc.get_node(n).and_then(|x| x.element_data()).and_then(|e| e.attrs.iter().find(|a| *a.name.ns == *ns && *a.name.local == *local)).map(|a| (a.name.clone(), a.value.to_string()));
            match (mode, found) {
                (0, Some((_, value))) => Ret::Str(value),
                (4, Some((name, _))) => Ret::Str(qualified(&name)),
                (1, found) => {
                    let name = found.map(|f| f.0).unwrap_or_else(|| {
                        let prefix = arg(5).string();
                        QualName::new((!prefix.is_empty()).then(|| blitz_dom::Prefix::from(prefix.as_str())), blitz_dom::Namespace::from(ns.as_str()), LocalName::from(local.as_str()))
                    });
                    doc.mutate().set_attribute(n, name, &arg(4).string());
                    r.js.dirty = true;
                    Ret::Undef
                }
                (2, Some((name, _))) => {
                    doc.mutate().clear_attribute(n, name);
                    r.js.dirty = true;
                    Ret::Undef
                }
                _ => Ret::Undef,
            }
        }
        35 => {
            let id = node_ok(doc, 0);
            crate::webstd::fresh_for(doc, id); // forced layout: the rect must reflect DOM changes so far
            // (node, all): the bounding box, or with `all` every fragment (getClientRects);
            // four numbers each, zeros for no box.
            let mut rects = match id {
                Some(n) if arg(1).int() != 0 => doc.sarko_client_rects(n),
                _ => id.and_then(|n| doc.get_client_bounding_rect(n)).into_iter().collect(),
            };
            if rects.is_empty() {
                rects.push(blitz_dom::BoundingRect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 });
            }
            Ret::List(rects.iter().flat_map(|b| [b.x, b.y, b.width, b.height]).collect())
        }
        39 => {
            cancel_fetch(p, arg(0).int() as u32);
            Ret::Undef
        }
        40 => {
            let url = doc.url().join(arg(0).str()).map(|u| u.to_string()).unwrap_or_else(|_| arg(0).string());
            Ret::Num(queue_fetch(p, url, a, 0) as f64)
        }
        51 => {
            // UTF-8 decode of a binary string (one char per byte): TextDecoder and
            // Response.text() without a per-character JS loop.
            let bytes: Vec<u8> = arg(0).str().chars().map(|c| c as u32 as u8).collect();
            Ret::Str(String::from_utf8_lossy(&bytes).into_owned())
        }
        41 => {
            // Custom-element candidates (tag contains '-') in the subtree of arg0, tree order,
            // shadow-including (fallback content counts, also while nodes are assigned to its
            // slot); empty if arg1 and the node is not connected.
            let Some(n) = node_ok(doc, 0) else { return Ret::List(Vec::new()) };
            if arg(1).int() != 0 && !sh.connected(doc, n) {
                return Ret::List(Vec::new());
            }
            let mut out = Vec::new();
            let mut stack = vec![n];
            while let Some(x) = stack.pop() {
                let Some(node) = doc.get_node(x) else { continue };
                let tag = arg(2).str();
                // Candidates: autonomous names, or elements with an is attribute (customized built-ins).
                if if tag.is_empty() { is_custom_candidate(node) } else { node.element_data().is_some_and(|e| e.name.local.as_ref() as &str == tag) } {
                    out.push(x);
                }
                sh.push_children(doc, x, &mut stack);
            }
            list(out)
        }
        // createComment(data), createProcessingInstruction(data, target)
        42 => num(Some(match a.get(1) {
            Some(t) => doc.mutate().create_pi_node(t.str(), arg(0).str()),
            None => doc.mutate().create_comment_node(arg(0).str()),
        })),
        43 => match node_ok(doc, 0) {
            // With shadow roots around, clone the logical tree (shadow-dom: shadow/html.rs).
            Some(n) if sh.active() => num(sh.clone_node(doc, n, arg(1).int() != 0)),
            Some(n) if arg(1).int() != 0 => {
                let c = clone_deep(doc, n);
                copy_started(r, n, c); // wpt-html: clones keep "already started"
                num(Some(c))
            }
            Some(n) => {
                let c = doc.mutate().deep_clone_node(n);
                doc.mutate().remove_and_drop_all_children(c);
                num(Some(c))
            }
            None => Ret::Num(-1.0),
        },
        44 => match node_ok(doc, 0).filter(|&n| is_element(doc, n)) {
            Some(n) => num(Some(doc.mutate().template_contents(n))),
            None => Ret::Num(-1.0),
        },
        45 => match node_ok(doc, 0).filter(|&n| is_element(doc, n)) {
            Some(n) => {
                let root = sh.attach(doc, n);
                sh.distribute(doc, n.as_u64());
                r.js.dirty = true;
                num(Some(root))
            }
            None => Ret::Throw("attachShadow: not an element".into()),
        },
        46 => {
            // arg1 == 0: host of shadow root arg0; 1: shadow root of host arg0.
            let k = node_ok(doc, 0).map_or(0, |n| n.as_u64());
            let m = if arg(1).int() == 0 { &sh.hosts } else { &sh.roots };
            num(m.get(&k).map(|&x| nid(x)))
        }
        30 => {
            // HTML custom element state of arg0 became "custom" (arg1 = 1): `:defined`.
            if let Some(n) = node_ok(doc, 0) {
                doc.set_defined(n, arg(1).int() != 0);
            }
            Ret::Undef
        }
        47 => {
            // isConnected, through shadow roots.
            Ret::Bool(node_ok(doc, 0).is_some_and(|n| sh.connected(doc, n)))
        }
        48 => {
            // Logical tree navigation: 0 next sibling, 1 previous sibling, 2 first child, 3 last child.
            let mut d = Dom::new(r);
            let res = match arg(1).int() {
                0 => d.next_sibling(jid(0)),
                1 => d.previous_sibling(jid(0)),
                2 => d.first_child(jid(0)),
                _ => d.last_child(jid(0)),
            };
            res.map_or(Ret::Num(-1.0), Ret::Num)
        }
        49 => {
            // Composed event path: native ancestors (the native tree is the composed tree).
            let mut out = Vec::new();
            let mut c = node_ok(doc, 0);
            while let Some(x) = c {
                out.push(x);
                c = doc.get_node(x).and_then(|n| n.parent);
            }
            list(out)
        }
        50 => {
            // Inert: inside a <template>'s contents (or a clone of them, before insertion).
            let mut c = node_ok(doc, 0);
            let mut top = None;
            while let Some(x) = c {
                top = Some(x);
                c = doc.get_node(x).and_then(|n| n.parent);
            }
            Ret::Bool(top.and_then(|t| doc.get_node(t)?.element_data()).is_some_and(|e| e.name.local.as_ref() as &str == "#document-fragment"))
        }
        200..=299 => crate::media::native(p, op, a),
        300..=399 => crate::web::native(p, op, a),
        // iframes: a frame's navigation/history/popup ops act on the frame (src/frames).
        400..=499 => crate::frames::forms_op(p, op, a).unwrap_or_else(|| crate::forms::native(p, op, a)),
        700..=799 => crate::frames::native(p, op, a),
        800..=819 => crate::dnd::native(p, op, a),
        820..=839 => crate::webstd::observe::native(p, op, a), // observers: clock, IO/RO geometry
        840..=849 => crate::webstd::encoding::native(p, op, a), // encoding: TextDecoder/Encoder, characterSet
        850..=899 => crate::editing::native(p, op, a), // editing: Range, Selection, execCommand
        900..=919 => crate::shadow::native(p, op, a), // shadow-dom: attachShadow, getHTML, DSD
        960..=1099 => crate::gpu::native(p, op, a), // gpu-apis: WebGPU, WebGL (src/gpu)
        1100..=1119 => crate::webstd::cssom::native(p, op, a), // cssom: declarations, CSS.supports, style sheets
        1120..=1139 => crate::devtools::native(p, op, a), // devtools: page.js replies, bindings (src/devtools)
        1140..=1149 => crate::webstd::fonts::native(p, op, a), // sitefix: CSS Font Loading (FontFace, document.fonts)
        1150..=1159 => crate::webstd::compress::native(p, op, a), // Compression Streams (webstd/compression.js)
        1160..=1169 => crate::anim::native(p, op, a), // animations: Web Animations keyframes and sampling
        1170..=1179 => crate::input::focus_native(p, op, a), // input: synchronous focus()/blur()
        1180..=1199 => crate::html::native(p, op, a), // wpt-html: popover/dialog state (src/html)
        1200..=1209 => crate::webstd::fullscreen(p, op, a), // youtube: Fullscreen API flag (webstd/fullscreen.js)
        1210 => crate::webstd::inner_text::native(p, op, a), // recaptcha: innerText (rendered text)
        1211..=1219 => crate::webstd::device::native(p, op, a), // recaptcha: battery, storage estimate
        1220..=1229 => crate::webstd::crypto::native(op, a), // instagram: Web Crypto ciphers (webstd/crypto.js)
        1230..=1239 => crate::session::native(op, a), // session: page state capture (webstd/pagestate.js)
        1240..=1249 => crate::webstd::xpath::native(p, op, a), // XPath 1.0 (webstd/xpath.js)
        1250..=1269 => crate::webstd::webaudio::native(p, op, a), // Web Audio (webstd/webaudio.js)
        _ => Ret::Throw(format!("unknown native op {op}")),
    }
}

