//! Forms, files and navigation: form submission (GET, POST urlencoded / multipart /
//! text/plain, submitter name/value, formaction/formmethod/formenctype/formtarget), the
//! `submit` event, implicit submission, validation, FormData / Blob / File / FileReader,
//! <input type=file> with the native dialog, history (pushState / replaceState / popstate,
//! same-document fragment navigation, hashchange), location assign/replace/reload,
//! window.open and target=_blank, meta refresh, HTTP auth prompts, downloads in the
//! browser shell. JS side: forms.js; native ops 400..=499 (`OPS`).
//!
//! State split (hibernation invariants):
//! - Per document `FormsState` lives in the tab arena (user word 2): the history entries the
//!   document owns, the files chosen for its file inputs (bytes copied in), and requests
//!   from page JS waiting for the engine. It hibernates and revives with the page, so form
//!   files, history.state and same-document entries survive a cross-process revive.
//! - The engine side (nav.rs) runs outside arenas from `App::tick_js`: it applies queued
//!   requests to the tab (history list, navigations, new tabs), runs file dialogs on their
//!   own thread, reads files and copies them in on the main thread.
//!
//! Engine hook points (each one commented line): engine.rs `load` (same_document),
//! `document_arrived` (document_created), `tick_js` (tick); jsdom.rs `ensure_ctx`
//! (capture, install) and `native` (400..=499); input.rs `Nav::navigate_to`
//! (blitz_navigation, for pages without a JS context).

mod filedlg;
mod nav;
pub mod selftest;
pub mod submit;
pub(crate) mod textsel;

pub(crate) use nav::mime_of; // dnd: types of dropped files
pub use nav::{answer_auth, blitz_navigation, download_interceptor, downloads_dir, note_download, same_document, set_auth_responder, set_picked_file_reader, set_test_files, take_auth_prompt, tick};
pub(crate) use nav::{open_tab, pick_files, save_download};

use crate::arena;
use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use blitz_dom::{local_name, BaseDocument, NodeId};
use std::collections::HashMap;

/// Arena user word holding `*mut FormsState` (0: atoms, 1: id counters, 3: web state).
const WORD: usize = 2;

/// Native op table: the single source of truth, handed to forms.js as `OP`.
pub const OPS: &[(&str, i32)] = &[
    ("submit", 400),
    ("entries", 401),
    ("navigate", 402),
    ("pushState", 403),
    ("histInfo", 404),
    ("go", 405),
    ("open", 406),
    ("pickFiles", 407),
    ("files", 408),
    ("fileBytes", 409),
    ("clearFiles", 410),
    ("setFiles", 426),
    ("opener", 411),
    ("winState", 430),
    ("winPost", 431),
    ("winNav", 432),
    ("winClose", 433),
    ("winFocus", 434),
    ("docBase", 435),
    ("origin", 436),
    ("close", 419),
    ("selected", 412),
    ("setSelected", 437),
    ("selectNone", 438),
    ("download", 413),
    ("encode", 414),
    ("value", 415),
    ("checked", 416),
    ("location", 417),
    ("setValue", 418),
    ("userEdited", 420),
    ("selection", 421),
    ("setSelection", 422),
    ("rangeText", 423),
    ("tcEdit", 424),
    ("tcCan", 425),
];

/// A file chosen for an <input type=file>, bytes copied into the tab arena.
pub struct FileRec {
    pub name: String,
    pub mime: String,
    /// Unix milliseconds.
    pub modified: f64,
    pub bytes: Vec<u8>,
}

/// A navigation the engine should perform for the page.
#[derive(Clone, Debug, Default)]
pub struct NavRequest {
    pub url: String,
    pub method: String,
    pub body: Option<Vec<u8>>,
    pub content_type: Option<String>,
    /// Replace the current history entry instead of pushing one.
    pub replace: bool,
    /// Browsing context name: "" / _self / _top / _parent = this tab, _blank (or any other
    /// name) = a new tab.
    pub target: String,
    /// Save the response instead of showing it (<a download>).
    pub download: bool,
    /// A form submission (GET ones go through the shell like Blitz's own: input.rs NAV).
    pub form: bool,
}

impl NavRequest {
    pub fn get(url: &str) -> NavRequest {
        NavRequest { url: url.into(), method: "GET".into(), ..Default::default() }
    }
    /// Body and Content-Type of a POST.
    pub(crate) fn post(&self) -> Option<(Vec<u8>, String)> {
        (self.method == "POST").then(|| (self.body.clone().unwrap_or_default(), self.content_type.clone().unwrap_or_default()))
    }

    fn new_tab(&self) -> bool {
        !matches!(self.target.to_ascii_lowercase().as_str(), "" | "_self" | "_top" | "_parent")
    }
}

/// Requests from page JS, applied by `tick` in order.
pub(crate) enum Op {
    Push(String),
    Replace(String),
    Go(i64),
    Nav(NavRequest),
    /// window.open / target=_blank: (request, window id or 0 for noopener; src/popups).
    Open(NavRequest, u32),
    /// window.close() in a tab a page opened.
    Close,
    /// File dialog for an input: (node, multiple).
    Pick(u64, bool),
}

pub struct FormsState {
    /// Tab history index of the entry the document shows.
    pub(crate) cur: usize,
    /// Tab history length as far as the document knows.
    pub(crate) len: usize,
    /// History entries this document owns: (tab history index, URL).
    pub(crate) entries: Vec<(usize, String)>,
    pub(crate) ops: Vec<Op>,
    pub files: HashMap<u64, Vec<FileRec>>,
    /// <meta http-equiv=refresh>: (due, unix ms; URL).
    pub(crate) refresh: Option<(f64, String)>,
    pub(crate) opener: bool,
    /// Id of the tab showing the document (refreshed by `tick`: ids change across processes).
    pub(crate) tab: u64,
    /// Text controls with a collapsed "backward" selection: node -> caret byte index
    /// (textsel.rs; parley selections carry no direction when collapsed).
    pub(crate) back: HashMap<u64, usize>,
    /// Text control undo / redo stacks of execCommand edits (textsel.rs `edit`).
    pub(crate) undo: HashMap<u64, (Vec<textsel::Snap>, Vec<textsel::Snap>)>,
}

fn root<'a>(p: *mut Root) -> &'a mut Root {
    // SAFETY: p is the live root of the arena we are running in (engine contract).
    unsafe { &mut *p }
}

pub(crate) fn peek<'a>(p: *mut Root) -> Option<&'a mut FormsState> {
    let slot = arena::slot_of(p as usize)?;
    let cell = *arena::user_word(slot, WORD);
    // SAFETY: zero in a fresh arena; only ever set by `state` to a FormsState allocated in
    // this arena; saved and revived with it.
    (cell != 0).then(|| unsafe { &mut *(cell as *mut FormsState) })
}

/// The document's forms state, created on first use (inside the tab arena).
pub(crate) fn state<'a>(p: *mut Root) -> &'a mut FormsState {
    if let Some(s) = peek(p) {
        return s;
    }
    let slot = arena::slot_of(p as usize).expect("roots live in arenas");
    let url = root(p).doc.url().to_string();
    let s = arena::with_slot(slot, || {
        Box::into_raw(Box::new(FormsState { cur: 0, len: 1, entries: vec![(0, url)], ops: Vec::new(), files: HashMap::new(), refresh: None, opener: false, tab: 0, back: HashMap::new(), undo: HashMap::new() }))
    });
    *arena::user_word(slot, WORD) = s as usize;
    // SAFETY: just allocated, lives as long as the arena.
    unsafe { &mut *s }
}

/// engine.rs `document_arrived`, inside the new arena before page scripts run: the entry
/// this document starts at, opener flag, meta refresh.
pub fn document_created(p: *mut Root, tab: u64, hist: usize, len: usize) {
    let url = root(p).doc.url().to_string();
    let refresh = meta_refresh(&root(p).doc);
    let s = state(p);
    s.cur = hist;
    s.len = len;
    s.entries = vec![(hist, url)];
    s.refresh = refresh;
    s.opener = crate::popups::opener_of(tab) != 0;
    s.tab = tab;
}

/// A form or link into a new window. `_blank` implies noopener; a named target keeps the
/// opener, and reuses the window of that name.
fn open_op(p: *mut Root, tab: u64, req: NavRequest) -> Op {
    let mut id = 0;
    if !req.target.eq_ignore_ascii_case("_blank") {
        let origin = crate::frames::origin_str(p);
        let opener = crate::popups::address(tab, root(p).frame.id, &origin);
        id = crate::popups::open(opener, &req.target, &origin).0;
    }
    Op::Open(req, id)
}

/// `<meta http-equiv=refresh content="5; url=...">` -> (due, target URL).
fn meta_refresh(doc: &BaseDocument) -> Option<(f64, String)> {
    let ids = doc.query_selector_all("meta[http-equiv]").ok()?;
    for id in ids.iter() {
        let e = doc.get_node(*id)?.element_data()?;
        if !submit::at(e, "http-equiv").is_some_and(|v| v.trim().eq_ignore_ascii_case("refresh")) {
            continue;
        }
        let content = submit::at(e, "content").unwrap_or("").trim();
        let (secs, rest) = content.split_once([';', ',']).unwrap_or((content, ""));
        let Ok(secs) = secs.trim().parse::<f64>() else { continue };
        let rest = rest.trim();
        let target = match rest.get(..4) {
            Some(k) if k.eq_ignore_ascii_case("url=") => rest[4..].trim().trim_matches(['"', '\'']),
            _ => rest.trim_matches(['"', '\'']),
        };
        let url = if target.is_empty() { doc.url().clone() } else { doc.url().join(target).ok()? };
        return Some((crate::jsdom::now_ms() + secs.max(0.0) * 1000.0, url.to_string()));
    }
    None
}

// ---------------------------------------------------------------------------------------
// JS side.

/// jsdom::ensure_ctx, right after the boot line: keep the native dispatcher for forms.js
/// (prelude.js and platform.js delete theirs).
pub fn capture(ctx: *mut js::Context) {
    js::eval(ctx, "globalThis.__sarko_forms_native = globalThis.__n;", "sarko:forms-boot");
}

/// jsdom::ensure_ctx, after platform.js and the web module.
pub fn install(ctx: *mut js::Context) {
    let ops: Vec<String> = OPS.iter().map(|(n, v)| format!("{n}:{v}")).collect();
    let src = format!(
        "(function (N, OP) {{\n{}\n{}\n}})(globalThis.__sarko_forms_native, {{{}}});\ndelete globalThis.__sarko_forms_native;",
        boot_js!("forms.js"),
        boot_js!("popups.js"),
        ops.join(",")
    );
    js::eval(ctx, &src, "sarko:forms");
}

/// Call `__sarko_forms(code, payload)` in the page (1 popstate, 2 files chosen, 3 hashchange,
/// 4 file dialog cancelled).
pub(crate) fn to_page(p: *mut Root, code: u32, payload: &str) {
    let r = root(p);
    if r.js.has_ctx() {
        js::call(r.js.ctx as *mut js::Context, "__sarko_forms", code as f64, Some(payload));
        r.js.dirty = true;
    }
}

fn node(doc: &BaseDocument, a: &Arg) -> Option<NodeId> {
    match a {
        Arg::Num(n) if *n > 0.0 => Some(NodeId::from_u64(*n as u64)).filter(|&id| doc.get_node(id).is_some()),
        _ => None,
    }
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

fn unlatin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

fn jstr(s: &str) -> String {
    serde_json::Value::String(s.to_string()).to_string()
}

/// Same-document fragment navigation to `url` (only the fragment differs from the current
/// URL): update the entry list, the document URL and the scroll position. Returns
/// (old URL, new URL, pushed) or None if `url` is another document.
pub(crate) fn fragment_nav(p: *mut Root, url: &url::Url, replace: bool) -> Option<(String, String, bool)> {
    let r = root(p);
    let cur = r.doc.url().clone();
    let frag = same_document_fragment(&cur, url)?;
    let (old, new) = (cur.to_string(), url.to_string());
    let s = state(p);
    let push = !replace && old != new;
    if push {
        let at = s.cur + 1;
        s.entries.retain(|e| e.0 < at);
        s.entries.push((at, new.clone()));
        s.cur = at;
        s.len = at + 1;
        s.ops.push(Op::Push(new.clone()));
    } else {
        let c = s.cur;
        if let Some(e) = s.entries.iter_mut().find(|e| e.0 == c) {
            e.1 = new.clone();
        }
        s.ops.push(Op::Replace(new.clone()));
    }
    enter_fragment(p, &new, &frag);
    Some((old, new, push))
}

/// When navigating from `cur` to `url` is a same-document fragment navigation (`url` has a
/// fragment and differs from `cur` in nothing else): the fragment, percent-decoded.
pub(crate) fn same_document_fragment(cur: &url::Url, url: &url::Url) -> Option<String> {
    let frag = url.fragment()?;
    let (mut a, mut b) = (cur.clone(), url.clone());
    a.set_fragment(None);
    b.set_fragment(None);
    (a == b).then(|| percent_encoding_decode(frag))
}

/// The document side of a fragment navigation: the new URL, then scroll to the fragment.
pub(crate) fn enter_fragment(p: *mut Root, new: &str, frag: &str) {
    let r = root(p);
    let doc = &mut r.doc;
    doc.set_base_url(new);
    doc.resolve_at_time_origin();
    doc.scroll_to_fragment(frag);
    r.scroll = r.doc.viewport_scroll().y;
    r.js.dirty = true;
}

/// pushState / replaceState: the entry's URL, `arg` resolved against the document URL (empty:
/// the document URL); a SecurityError for an invalid URL or another origin. The document
/// takes the new URL.
pub(crate) fn state_url(p: *mut Root, arg: &str) -> Result<String, Ret> {
    let r = root(p);
    let cur = r.doc.url().clone();
    let url = if arg.is_empty() {
        cur.clone()
    } else {
        cur.join(arg).map_err(|_| Ret::Throw(format!("SecurityError: invalid URL '{arg}'")))?
    };
    if !can_rewrite(&cur, &url) {
        return Err(Ret::Throw(format!("SecurityError: cannot use {url} in a history entry of {cur}")));
    }
    let new = url.to_string();
    if new != cur.as_str() {
        r.doc.set_base_url(&new);
    }
    Ok(new)
}

/// HTML "can have its URL rewritten": how far a history entry's URL may move from the
/// document's. Only http(s) may change the path; `file:` the query; others the fragment.
fn can_rewrite(cur: &url::Url, to: &url::Url) -> bool {
    let authority = |u: &url::Url| (u.scheme().to_owned(), u.username().to_owned(), u.password().map(str::to_owned), u.host_str().map(str::to_owned), u.port_or_known_default());
    if authority(cur) != authority(to) {
        return false;
    }
    match cur.scheme() {
        "http" | "https" => true,
        "file" => cur.path() == to.path(),
        _ => cur.path() == to.path() && cur.query() == to.query(),
    }
}

fn percent_encoding_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default()
}

/// A FormData's list from JS: [[name, text] | [name, {name, type, data(latin1)}]].
pub(crate) fn parts(json: &str) -> Option<Vec<submit::Entry>> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(json) else { return None };
    let entry = |it: &serde_json::Value| {
        let name = it.get(0)?.as_str()?.to_string();
        let v = it.get(1)?;
        let value = match v.as_str() {
            Some(t) => submit::Value::Text(t.to_string()),
            None => submit::Value::File {
                name: v.get("name").and_then(|x| x.as_str()).unwrap_or("blob").to_string(),
                mime: v.get("type").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                bytes: unlatin1(v.get("data").and_then(|x| x.as_str()).unwrap_or("")),
            },
        };
        Some(submit::Entry { name, value })
    };
    Some(items.iter().filter_map(entry).collect())
}

/// Native ops 400..=499 (jsdom::native). Runs inside the tab arena.
pub fn native(p: *mut Root, opn: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let r = root(p);
    let name = OPS.iter().find(|(_, v)| *v == opn).map_or("", |(n, _)| *n);
    match name {
        "submit" => {
            let doc: &BaseDocument = &r.doc;
            let Some(form) = node(doc, arg(0)) else { return Ret::Bool(false) };
            let sub = node(doc, arg(1));
            let s = state(p);
            match submit::submission(doc, r.js.text.encoding(), &s.files, form, sub, parts(arg(2).str())) {
                // iframes: a target naming a frame of this tab navigates it.
                Some(req) if req.new_tab() && crate::frames::navigate_named(p, &req.target, &req.url, req.post()) => Ret::Bool(true),
                // GET in the same tab: to the shell now, like Blitz's own submissions (input.rs).
                Some(req) if !req.new_tab() && req.method == "GET" && s.tab != 0 => {
                    let tab = s.tab;
                    arena::outside(|| crate::input::queue_navigation(tab, req.url.clone()));
                    Ret::Bool(true)
                }
                Some(req) => {
                    s.ops.push(if req.new_tab() { open_op(p, s.tab, req) } else { Op::Nav(req) });
                    Ret::Bool(true)
                }
                None => Ret::Bool(false),
            }
        }
        "entries" => {
            let doc: &BaseDocument = &r.doc;
            let Some(form) = node(doc, arg(0)) else { return Ret::Str("[]".into()) };
            let s = state(p);
            let list = submit::entries(doc, &s.files, form, node(doc, arg(1)), encoding_rs::UTF_8);
            // Files are referenced by (input, index) so FormData shares the input's File objects.
            let mut seen: HashMap<String, usize> = HashMap::new();
            let ids: Vec<u64> = submit::tree(doc, doc.root_node().id)
                .into_iter()
                .filter(|&n| doc.get_node(n).and_then(|x| x.element_data()).is_some_and(|e| &*e.name.local == "input" && submit::control_type(e) == "file") && submit::form_owner(doc, n) == Some(form))
                .map(|n| n.as_u64())
                .collect();
            let mut out = Vec::new();
            for e in &list {
                match &e.value {
                    submit::Value::Text(t) => out.push(format!("[{},{}]", jstr(&e.name), jstr(t))),
                    submit::Value::File { name, .. } => {
                        // The k-th file entry of this name maps to the input with that name.
                        let k = seen.entry(e.name.clone()).or_insert(0);
                        let input = ids.iter().copied().find(|&n| {
                            doc.get_node(NodeId::from_u64(n)).and_then(|x| x.element_data()).and_then(|el| submit::at(el, "name")) == Some(e.name.as_str())
                        });
                        let v = match (input, name.is_empty()) {
                            (Some(n), false) => format!("{{\"node\":{n},\"i\":{}}}", *k),
                            _ => "{\"empty\":1}".to_string(),
                        };
                        *k += 1;
                        out.push(format!("[{},{v}]", jstr(&e.name)));
                    }
                }
            }
            Ret::Str(format!("[{}]", out.join(",")))
        }
        "navigate" | "download" => {
            let Ok(url) = r.doc.url().join(arg(0).str().trim()) else { return Ret::Throw(format!("invalid URL '{}'", arg(0).str())) };
            if url.scheme() == "javascript" {
                return Ret::Str(String::new());
            }
            let mut req = NavRequest::get(url.as_str());
            req.replace = arg(1).int() != 0;
            req.target = arg(2).string();
            req.download = name == "download";
            if !req.download && !req.new_tab() {
                if let Some((old, new, push)) = fragment_nav(p, &url, req.replace) {
                    let s = state(p);
                    return Ret::Str(format!("{{\"old\":{},\"new\":{},\"i\":{},\"push\":{push}}}", jstr(&old), jstr(&new), s.cur));
                }
            }
            let s = state(p);
            s.ops.push(if req.new_tab() { open_op(p, s.tab, req) } else { Op::Nav(req) });
            Ret::Str(String::new())
        }
        "pushState" => {
            let replace = arg(1).int() != 0;
            let new = match state_url(p, arg(0).str()) {
                Ok(u) => u,
                Err(e) => return e,
            };
            let s = state(p);
            if replace {
                let c = s.cur;
                if let Some(e) = s.entries.iter_mut().find(|e| e.0 == c) {
                    e.1 = new.clone();
                }
                s.ops.push(Op::Replace(new.clone()));
            } else {
                let at = s.cur + 1;
                s.entries.retain(|e| e.0 < at);
                s.entries.push((at, new.clone()));
                s.cur = at;
                s.len = at + 1;
                s.ops.push(Op::Push(new));
            }
            Ret::Num(state(p).cur as f64)
        }
        "histInfo" => {
            let s = state(p);
            Ret::List(vec![s.cur as f64, s.len as f64])
        }
        "go" => {
            state(p).ops.push(Op::Go(arg(0).int()));
            Ret::Undef
        }
        "open" => {
            // (url or '' for about:blank, noopener, target name) -> window id (0: none).
            let u = arg(0).str().trim();
            let Ok(url) = r.doc.url().join(if u.is_empty() { "about:blank" } else { u }) else { return Ret::Throw(format!("invalid URL '{u}'")) };
            let req = NavRequest { target: "_blank".into(), ..NavRequest::get(url.as_str()) };
            let tab = state(p).tab;
            let mut id = 0;
            let mut new = true;
            if arg(1).int() == 0 {
                let origin = crate::frames::origin_str(p);
                let opener = crate::popups::address(tab, r.frame.id, &origin);
                (id, new) = crate::popups::open(opener, arg(2).str(), &origin);
            }
            // An existing window of that name: navigated if a URL was given.
            if new || !u.is_empty() {
                state(p).ops.push(Op::Open(req, id));
            }
            Ret::Num(id as f64)
        }
        "winState" => {
            let (closed, url) = crate::popups::state(arg(0).num() as u32, &crate::frames::origin_str(p));
            Ret::Str(serde_json::json!([closed, url]).to_string())
        }
        "winPost" => {
            // (id, target origin, data, bytes).
            let (origin, tab) = (crate::frames::origin_str(p), state(p).tab);
            let target = arg(1).str();
            let target = if target == "/" { origin.as_str() } else { target };
            let from = crate::popups::address(tab, r.frame.id, &origin);
            crate::popups::post(arg(0).num() as u32, from, &origin, target, arg(2).str(), arg(3).bytes());
            Ret::Undef
        }
        "winNav" => {
            crate::popups::navigate(arg(0).num() as u32, arg(1).str());
            Ret::Undef
        }
        "winClose" => {
            crate::popups::close(arg(0).num() as u32);
            Ret::Undef
        }
        "winFocus" => {
            crate::popups::focus(arg(0).num() as u32);
            Ret::Undef
        }
        "docBase" => Ret::Str(r.doc.url().to_string()),
        "origin" => Ret::Str(crate::frames::origin_str(p)),
        "pickFiles" => {
            let Some(n) = node(&r.doc, arg(0)) else { return Ret::Undef };
            state(p).ops.push(Op::Pick(n.as_u64(), arg(1).int() != 0));
            Ret::Undef
        }
        "files" => {
            let id = arg(0).int() as u64;
            let list = peek(p).and_then(|s| s.files.get(&id));
            let items: Vec<String> = list
                .map(|l| l.iter().map(|f| format!("{{\"name\":{},\"type\":{},\"size\":{},\"lastModified\":{}}}", jstr(&f.name), jstr(&f.mime), f.bytes.len(), f.modified)).collect())
                .unwrap_or_default();
            Ret::Str(format!("[{}]", items.join(",")))
        }
        "fileBytes" => {
            let f = peek(p).and_then(|s| s.files.get(&(arg(0).int() as u64))).and_then(|l| l.get(arg(1).int() as usize));
            Ret::Str(f.map(|f| latin1(&f.bytes)).unwrap_or_default())
        }
        "setFiles" => {
            let modified = crate::jsdom::now_ms();
            let files = parts(arg(1).str()).unwrap_or_default().into_iter().filter_map(|e| match e.value {
                submit::Value::File { name, mime, bytes } => Some(FileRec { name, mime, modified, bytes }),
                submit::Value::Text(_) => None,
            });
            state(p).files.insert(arg(0).int() as u64, files.collect());
            Ret::Undef
        }
        "clearFiles" => {
            if let Some(s) = peek(p) {
                s.files.remove(&(arg(0).int() as u64));
            }
            Ret::Undef
        }
        // Frames have no opener of their own.
        "opener" => Ret::Num(match peek(p) {
            Some(s) if s.opener && r.frame.id == 0 => crate::popups::opener_of(s.tab) as f64,
            _ => 0.0,
        }),
        // HTML "script-closable": only tabs a page opened (never one the user opened).
        "close" => {
            let s = state(p);
            if s.opener {
                s.ops.push(Op::Close);
            }
            Ret::Bool(s.opener)
        }
        "selected" => {
            let doc: &BaseDocument = &r.doc;
            match node(doc, arg(0)) {
                Some(n) => Ret::List(submit::selected_options(doc, n).into_iter().map(|o| o.as_u64() as f64).collect()),
                None => Ret::List(Vec::new()),
            }
        }
        "selectNone" => {
            if let Some(n) = node(&r.doc, arg(0)) {
                r.doc.sarko_empty_select(n);
                r.js.dirty = true;
            }
            Ret::Undef
        }
        // setSelected(option, on | -1 reset, dirty)
        "setSelected" => {
            if let Some(n) = node(&r.doc, arg(0)) {
                let on = arg(1).num();
                r.doc.sarko_set_selectedness(n, (on >= 0.0).then(|| (on != 0.0, arg(2).num() != 0.0)));
                r.js.dirty = true;
            }
            Ret::Undef
        }
        "encode" => {
            // FormData body for fetch/XHR: [[name, text] | [name, {name, type, data(latin1)}]].
            let Some(list) = parts(arg(0).str()) else { return Ret::Throw("bad FormData".into()) };
            let (body, ct) = submit::encode(&list, arg(1).str(), encoding_rs::UTF_8);
            Ret::Str(format!("{ct}\n{}", latin1(&body)))
        }
        "value" => match node(&r.doc, arg(0)) {
            Some(n) => {
                textsel::sync_textarea(&mut r.doc, n);
                Ret::Str(submit::text_value(&r.doc, n))
            }
            None => Ret::Str(String::new()),
        },
        "checked" => {
            let doc: &BaseDocument = &r.doc;
            Ret::Bool(node(doc, arg(0)).and_then(|n| doc.get_node(n)?.element_data().map(submit::checked)).unwrap_or(false))
        }
        "location" => Ret::Str(crate::frames::document_url(p)),
        // userEdited(id): the text control's value was last changed by a user edit.
        "userEdited" => Ret::Bool(node(&r.doc, arg(0)).and_then(|n| r.doc.get_node(n)?.element_data()?.text_input_data().map(|t| t.user_edited)).unwrap_or(false)),
        // Text control selection (textsel.rs). Offsets are UTF-16; forms.js clamps arguments
        // to u32 and checks applicability. selection: [start, end, backward] (creates the editor).
        "selection" => {
            let Some(n) = node(&r.doc, arg(0)) else { return Ret::Null };
            if !textsel::ensure(&mut r.doc, n) {
                return Ret::Null;
            }
            match textsel::get(&r.doc, peek(p).map(|s| &*s), n) {
                Some((a, b, back)) => Ret::List(vec![a as f64, b as f64, back as u8 as f64]),
                None => Ret::Null,
            }
        }
        // setSelection(node, start, end, backward) -> selection changed.
        "setSelection" => {
            let Some(n) = node(&r.doc, arg(0)) else { return Ret::Bool(false) };
            let changed = textsel::set(&mut r.doc, state(p), n, arg(1).num() as usize, arg(2).num() as usize, arg(3).int() != 0);
            r.js.dirty |= changed;
            Ret::Bool(changed)
        }
        // rangeText(node, text, start (-1: selection), end, mode 0 preserve/1 select/2 start/3 end).
        "rangeText" => {
            let Some(n) = node(&r.doc, arg(0)) else { return Ret::Bool(false) };
            let range = (arg(2).num() >= 0.0).then(|| (arg(2).num() as usize, arg(3).num() as usize));
            let mode = [textsel::Mode::Preserve, textsel::Mode::Select, textsel::Mode::Start, textsel::Mode::End][arg(4).int().clamp(0, 3) as usize];
            let changed = textsel::range_text(&mut r.doc, state(p), n, arg(1).str(), range, mode);
            r.js.dirty = true;
            Ret::Bool(changed)
        }
        // setValue(id, value, dirty): a text control's value IDL setter (dirty) or reset (not
        // dirty), without touching the value attribute. False: not a text control.
        "setValue" => match node(&r.doc, arg(0)) {
            Some(n) => Ret::Bool(textsel::set_value(&mut r.doc, state(p), n, arg(1).str(), arg(2).int() != 0)),
            None => Ret::Bool(false),
        },
        // tcEdit(node, command, text) -> null (no change) or [selection changed].
        "tcEdit" => {
            let Some(n) = node(&r.doc, arg(0)) else { return Ret::Null };
            match textsel::edit(&mut r.doc, state(p), n, arg(1).str(), arg(2).str()) {
                Some(sel) => {
                    r.js.dirty = true;
                    Ret::List(vec![sel as u8 as f64])
                }
                None => Ret::Null,
            }
        }
        // tcCan(node, redo) -> an undo (redo) step exists.
        "tcCan" => match node(&r.doc, arg(0)) {
            Some(n) => Ret::Bool(textsel::can(peek(p).map(|s| &*s), n, arg(1).int() != 0)),
            None => Ret::Bool(false),
        },
        _ => Ret::Throw(format!("unknown forms op {opn}")),
    }
}

/// After a file choice arrived for input `node`: Blitz's own file state and label (what the
/// input renders), then input/change events in the page. Inside the tab arena.
pub(crate) fn files_chosen(p: *mut Root, node_id: u64, files: Vec<FileRec>, paths: Vec<std::path::PathBuf>) {
    let r = root(p);
    let id = NodeId::from_u64(node_id);
    if r.doc.get_node(id).is_none() {
        return;
    }
    let label = match files.len() {
        0 => "No Files Selected".to_string(),
        1 => files[0].name.clone(),
        n => format!("{n} Files Selected"),
    };
    state(p).files.insert(node_id, files);
    let doc = &mut r.doc;
    if let Some(el) = doc.get_node_mut(id).and_then(|n| n.element_data_mut()) {
        if el.name.local == local_name!("input") {
            el.special_data = blitz_dom::node::SpecialElementData::FileInput(paths.into());
        }
    }
    // Blitz's file input renders its label as children[1] > text (see blitz-dom pointer.rs).
    let text = doc.get_node(id).and_then(|n| n.children.get(1).copied()).and_then(|l| doc.get_node(l)?.children.first().copied());
    if let Some(t) = text.and_then(|t| doc.get_node_mut(t)).and_then(|n| n.text_data_mut()) {
        t.content = label;
    }
    r.js.dirty = true;
    to_page(p, 2, &node_id.to_string());
}
