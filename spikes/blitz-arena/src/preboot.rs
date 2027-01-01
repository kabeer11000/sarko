//! Script set-up during the wait for a document. The boot scripts (jsdom::ensure_ctx) take
//! ~45-80 ms per document and hardly depend on it: they used to run when the page's first script
//! did, blocking the page just after its response. Now they run in the new document's arena, on
//! an empty document of the requested URL, as soon as the request is on its way;
//! `document_arrived` takes the arena and puts the parsed document in (`attach`).
//!
//! A spare content process has no document to wait for yet: it sets scripts up while idle
//! (`warm`), and the first document of its tab takes that (`prepare`).
//!
//! What the boot scripts read of the document (every native call was traced, 2027-01-01): the
//! base URL for `isSecureContext`, the viewport, visibility, Navigation Timing, and the
//! prototypes of the root element and of one node they make; they write its doctype. So a secure page does not take what
//! was made for an insecure one, a viewport that changed meanwhile drops the prepared arena (one
//! boot wasted, off the critical path), and `attach` corrects the rest.

use crate::arena::{self, Arena};
use crate::engine::{App, Root, Tab};
use crate::js;
use blitz_dom::DocumentConfig;
use blitz_html::HtmlDocument;
use blitz_traits::shell::Viewport;
use std::sync::Arc;

/// An arena whose document is empty and whose scripts are set up.
pub struct Prepared {
    arena: Arena,
    secure: bool,
    vp: Viewport,
}

/// `isSecureContext` (webstd/dom.js) of a web page; None for other URLs, not prepared for.
fn secure(url: &str) -> Option<bool> {
    let u = url::Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    Some(u.scheme() == "https" || matches!(u.host_str(), Some("localhost" | "127.0.0.1")))
}

/// `SARKO_PREBOOT=0` sets scripts up when the first one runs (A/B).
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| arena::outside(|| std::env::var("SARKO_PREBOOT").as_deref() != Ok("0")))
}

/// Not with an embedder or service workers: both tie set-up to the document they are told of.
fn allowed(app: &App, tab: u64) -> bool {
    on() && !crate::loading::legacy() && !crate::embed::hooks::active() && !crate::sw::enabled() && app.js_enabled && crate::api::policy::javascript(tab)
}

/// Tab `i` just sent its document request for `url`.
pub fn prepare(app: &mut App, i: usize, url: &str) {
    app.tabs[i].load.prepared = None;
    let warm = app.warm.take();
    let Some(secure) = secure(url).filter(|_| allowed(app, app.tabs[i].id)) else { return };
    let vp = app.page_viewport(i);
    let (tab, hidden, started) = (app.tabs[i].id, !app.shown(i), app.tabs[i].load.started_ms());
    // `or_else` after `filter`: one that does not fit gives its slot back first.
    let p = warm.filter(|p| p.secure == secure && p.vp == vp).or_else(|| make(app, url, secure, vp, tab, hidden, started));
    app.tabs[i].load.prepared = p;
}

/// A content process without a tab, idle: set scripts up for the first document of its tab, an
/// https page of the current view most likely. Costs the spare process ~20 MB until then.
pub fn warm(app: &mut App) {
    let vp = app.page_viewport(0);
    if !allowed(app, app.next_tab) || app.warm.as_ref().is_some_and(|p| p.vp == vp) {
        return;
    }
    app.warm = None;
    app.warm = make(app, "https://sarko.invalid/", true, vp, app.next_tab, false, crate::jsdom::now_ms());
}

fn make(app: &App, url: &str, secure: bool, vp: Viewport, tab: u64, hidden: bool, started: f64) -> Option<Prepared> {
    if !arena::slot_free() {
        return None;
    }
    let arena = Arena::create().ok()?;
    let (files, fp) = (&app.files, app.statics_fp);
    arena.enter(|| {
        let config = DocumentConfig {
            viewport: Some(vp.clone()),
            base_url: Some(url.to_owned()),
            font_ctx: Some(crate::common::pack_font_ctx(files)),
            ..Default::default()
        };
        let doc = HtmlDocument::from_html("<!doctype html><html><head></head><body></body></html>", config);
        let mut js = crate::jsdom::JsState::default();
        (js.hidden, js.tab) = (hidden, tab);
        // The response's part comes with it (`attach`).
        js.nav_timing = Some([started, started, started, 0.0, 200.0]);
        let root = Box::into_raw(Box::new(Root { doc, scroll: 0.0, statics_fp: fp, js, anim: Default::default(), frame: Default::default() }));
        arena.set_root(root as usize);
        crate::jsdom::ensure_ctx(root);
    });
    Some(Prepared { arena, secure, vp })
}

/// The arena prepared for the document in `res`, if it fits. Nothing stays prepared after this.
/// A page without scripts does without: a script heap is 17 MB more to hold and to hibernate.
/// (One with only a handler attribute gets its heap later, as before.)
pub fn take(tab: &mut Tab, res: &crate::net::Response, vp: &Viewport) -> Option<Arena> {
    let p = tab.load.prepared.take()?;
    let scripts = res.body.windows(7).any(|w| w[0] == b'<' && w.eq_ignore_ascii_case(b"<script"));
    (scripts && secure(&res.url) == Some(p.secure) && p.vp == *vp).then_some(p.arena)
}
/// Inside a prepared arena: `doc` is its document from now on.
pub fn attach(p: *mut Root, doc: HtmlDocument, scroll: f64, hidden: bool, timing: &[f64; 5]) {
    // SAFETY: the live root of the entered arena; no script is running.
    let r = unsafe { &mut *p };
    let ctx = r.js.ctx();
    // Node ids repeat from one document to the next.
    js::forget_nodes(ctx);
    (r.doc, r.scroll) = (doc, scroll);
    crate::jsdom::set_hidden(p, hidden);
    let at = |ms: f64| ((ms - timing[0]).max(0.0) * 10.0).floor() / 10.0;
    let nav = serde_json::json!({
        "origin": timing[0], "name": r.doc.url().as_str(), "responseStart": at(timing[1]), "finalResponseHeadersStart": at(timing[1]), "responseEnd": at(timing[2]),
        "encodedBodySize": timing[3], "decodedBodySize": timing[3], "transferSize": timing[3] + 300.0, "responseStatus": timing[4],
    });
    js::call(ctx, "__sarko_nav_timing", 0.0, Some(&nav.to_string()));
    js::call(ctx, "__sarko_doctype", 0.0, None);
    js::call(ctx, "__sarko_wa_update", 0.0, None); // document.timeline follows the new time origin
}
