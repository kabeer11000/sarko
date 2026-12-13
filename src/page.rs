//! A page: everything a tab knows about its document. A `Page` and all it owns are
//! allocated inside the tab's arena (callers run these functions inside `Arena::enter`),
//! so hibernating the arena hibernates the page, its layout and its JS heap together.
//!
//! Functions that may call into JS take `*mut Page`: native callbacks re-borrow the page
//! from the JS context, so no `&mut Page` is held across a JS call.

use crate::css;
use crate::dom::{Dom, Kind, NodeId, DOCUMENT, NONE};
use crate::fonts::Fonts;
use crate::html;
use crate::js::{self, Arg, Ret};
use crate::layout::{self, Layout};
use crate::net::Response;
use crate::style::{self, Env, Style};

pub enum ReqKind {
    Document,
    Style(usize),
    Script(usize),
}

pub struct Request {
    pub id: u32,
    pub url: String,
    kind: ReqKind,
}

struct Script {
    name: String,
    code: Option<String>,
}

struct Timer {
    id: u32,
    due: f64,
    interval: Option<f64>,
}

pub struct Page {
    pub url: String,
    pub title: String,
    pub dom: Dom,
    sheets: Vec<(u8, css::Sheet)>, // [0] is the UA sheet, then author sheets in document order
    pub styles: Vec<Style>,
    pub layout: Option<Layout>,
    pub scroll: f32,
    pub vw: f32,
    pub vh: f32,
    js: *mut js::Context,
    timers: Vec<Timer>,
    next_timer: u32,
    pub requests: Vec<Request>,
    next_req: u32,
    scripts: Vec<Script>,
    next_script: usize,
    loaded: bool,
    pub dirty: bool,
    pub nav: Option<String>,
    pub js_errors: u32,
    pub revives: u32,
}

pub fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

impl Page {
    pub fn new(url: &str, vw: f32, vh: f32) -> Page {
        Page {
            url: url.to_string(),
            title: String::new(),
            dom: html::parse(""),
            sheets: vec![(0, css::parse_sheet(style::UA_CSS))],
            styles: Vec::new(),
            layout: None,
            scroll: 0.0,
            vw,
            vh,
            js: std::ptr::null_mut(),
            timers: Vec::new(),
            next_timer: 1,
            requests: vec![Request { id: 1, url: url.to_string(), kind: ReqKind::Document }],
            next_req: 2,
            scripts: Vec::new(),
            next_script: 0,
            loaded: false,
            dirty: true,
            nav: None,
            js_errors: 0,
            revives: 0,
        }
    }

    pub fn loading(&self) -> bool {
        !self.requests.is_empty()
    }

    pub fn resolve(&self, href: &str) -> String {
        let href = href.trim();
        let base = self
            .dom
            .descendants(DOCUMENT)
            .into_iter()
            .find(|&n| self.dom.is_tag(n, "base"))
            .and_then(|b| self.dom.attr(b, "href"))
            .and_then(|h| url::Url::parse(&self.url).ok()?.join(h).ok())
            .or_else(|| url::Url::parse(&self.url).ok());
        match base.and_then(|b| b.join(href).ok()) {
            Some(u) => u.to_string(),
            None => href.to_string(),
        }
    }

    fn request(&mut self, url: String, kind: ReqKind) {
        self.requests.push(Request { id: self.next_req, url, kind });
        self.next_req += 1;
    }

    fn load_document(&mut self, res: &Result<Response, String>) {
        let src = match res {
            Ok(r) => {
                self.url = r.url.clone();
                let ct = r.content_type.to_ascii_lowercase();
                let text = String::from_utf8_lossy(&r.body).into_owned();
                if ct.contains("html") || ct.contains("xml") || ct.is_empty() {
                    text
                } else if ct.starts_with("text/") || ct.contains("json") || ct.contains("javascript") {
                    format!("<pre>{}</pre>", escape(&text))
                } else {
                    format!("<h1>Cannot display this file</h1><p>{} ({} bytes)</p>", escape(&ct), r.body.len())
                }
            }
            Err(e) => format!(
                "<title>Problem loading page</title><h1>Problem loading page</h1><p>{}</p><p><code>{}</code></p>",
                escape(e),
                escape(&self.url)
            ),
        };
        self.dom = html::parse(&src);
        let t = self.dom.find_tag(DOCUMENT, "title");
        self.title = if t == NONE { String::new() } else { self.dom.text_content(t).split_whitespace().collect::<Vec<_>>().join(" ") };
        for n in self.dom.descendants(DOCUMENT) {
            match self.dom.tag(n) {
                Some("link") => {
                    let rel = self.dom.attr(n, "rel").unwrap_or("").to_ascii_lowercase();
                    let media = self.dom.attr(n, "media").unwrap_or("all").to_ascii_lowercase();
                    if rel.split_whitespace().any(|r| r == "stylesheet") && !rel.contains("alternate") && media != "print" {
                        if let Some(href) = self.dom.attr(n, "href") {
                            let url = self.resolve(href);
                            self.sheets.push((2, css::Sheet { rules: Vec::new() }));
                            self.request(url, ReqKind::Style(self.sheets.len() - 1));
                        }
                    }
                }
                Some("style") => {
                    let sheet = css::parse_sheet(&self.dom.text_content(n));
                    self.sheets.push((2, sheet));
                }
                Some("script") => {
                    let ty = self.dom.attr(n, "type").unwrap_or("").to_ascii_lowercase();
                    if !(ty.is_empty() || ty.contains("javascript") || ty.contains("ecmascript")) {
                        continue;
                    }
                    if let Some(src) = self.dom.attr(n, "src") {
                        let url = self.resolve(src);
                        self.scripts.push(Script { name: url.clone(), code: None });
                        self.request(url, ReqKind::Script(self.scripts.len() - 1));
                    } else {
                        let code = self.dom.text_content(n);
                        self.scripts.push(Script { name: format!("{} (inline)", self.url), code: Some(code) });
                    }
                }
                _ => {}
            }
        }
        self.dirty = true;
    }

    pub fn relayout(&mut self, fonts: &Fonts) {
        self.styles = style::compute(&self.dom, &self.sheets, &Env { vw: self.vw, vh: self.vh });
        self.layout = Some(layout::layout(&self.dom, &self.styles, fonts, self.vw));
        self.dirty = false;
        self.clamp_scroll();
    }

    pub fn clamp_scroll(&mut self) {
        let h = self.layout.as_ref().map_or(0.0, |l| l.height);
        self.scroll = self.scroll.min(h - self.vh).max(0.0);
    }

    pub fn resize(&mut self, vw: f32, vh: f32) {
        if vw != self.vw || vh != self.vh {
            self.vw = vw;
            self.vh = vh;
            self.dirty = true;
        }
    }

    pub fn link_at(&self, x: f32, y: f32) -> Option<String> {
        let mut n = self.layout.as_ref()?.hit(x, y);
        while n != NONE {
            if self.dom.is_tag(n, "a") {
                return self.dom.attr(n, "href").map(|h| self.resolve(h));
            }
            n = self.dom.parent(n);
        }
        None
    }

    pub fn js_heap(&self) -> usize {
        if self.js.is_null() { 0 } else { js::heap_size(self.js) }
    }

    fn find_tag_under(&self, root: NodeId, tag: &str) -> NodeId {
        self.dom.element_children(root).find(|&c| self.dom.is_tag(c, tag)).unwrap_or(NONE)
    }
}

/// Register this engine as the process's JS host (idempotent). Needed before creating a
/// context and before running JS in a revived arena (a new process starts unregistered).
fn install_js_host() {
    js::set_host(|h, op, args| native(h as *mut Page, op, args), js_log);
}

fn js_log(host: *mut std::ffi::c_void, level: i32, msg: &str) {
    if level >= 2 {
        page(host as *mut Page).js_errors += 1;
    }
    let tag = ["log", "warn", "error"][level.clamp(0, 2) as usize];
    crate::arena::outside(|| eprintln!("[js {tag}] {msg}"));
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn page<'a>(p: *mut Page) -> &'a mut Page {
    unsafe { &mut *p }
}

pub fn on_response(p: *mut Page, id: u32, res: &Result<Response, String>) {
    let pg = page(p);
    let Some(pos) = pg.requests.iter().position(|r| r.id == id) else { return };
    let req = pg.requests.remove(pos);
    match req.kind {
        ReqKind::Document => pg.load_document(res),
        ReqKind::Style(i) => {
            if let Ok(r) = res {
                if r.status < 400 {
                    pg.sheets[i].1 = css::parse_sheet(&String::from_utf8_lossy(&r.body));
                    pg.dirty = true;
                }
            }
        }
        ReqKind::Script(i) => {
            let code = match res {
                Ok(r) if r.status < 400 => String::from_utf8_lossy(&r.body).into_owned(),
                _ => String::new(),
            };
            pg.scripts[i].code = Some(code);
        }
    }
    run_scripts(p);
}

fn ensure_js(p: *mut Page) -> *mut js::Context {
    let pg = page(p);
    if pg.js.is_null() {
        let slot = crate::arena::slot_of(p as usize).expect("pages live in arenas");
        install_js_host();
        let ctx = js::new_context(slot, p as *mut std::ffi::c_void);
        if ctx.is_null() {
            return ctx;
        }
        page(p).js = ctx;
        js::eval(ctx, include_str!("prelude.js"), "sarko:prelude");
    }
    page(p).js
}

/// Run scripts in document order as their code arrives, then fire load events.
fn run_scripts(p: *mut Page) {
    loop {
        let pg = page(p);
        if pg.next_script >= pg.scripts.len() {
            break;
        }
        let Some(code) = pg.scripts[pg.next_script].code.take() else { return };
        let name = pg.scripts[pg.next_script].name.clone();
        pg.next_script += 1;
        let ctx = ensure_js(p);
        if !ctx.is_null() && !code.trim().is_empty() {
            js::eval(ctx, &code, &name);
        }
    }
    let pg = page(p);
    let doc_pending = pg.requests.iter().any(|r| matches!(r.kind, ReqKind::Document));
    if !pg.loaded && !doc_pending {
        pg.loaded = true;
        let ctx = pg.js;
        if !ctx.is_null() {
            js::call(ctx, "__sarko_lifecycle", 0.0, Some("DOMContentLoaded"));
            js::call(ctx, "__sarko_lifecycle", 0.0, Some("load"));
        }
    }
}

/// Fire due timers. Returns true if any fired.
pub fn run_timers(p: *mut Page, now: f64) -> bool {
    let due: Vec<u32> = page(p).timers.iter().filter(|t| t.due <= now).map(|t| t.id).collect();
    for &id in &due {
        let pg = page(p);
        let Some(i) = pg.timers.iter().position(|t| t.id == id) else { continue };
        match pg.timers[i].interval {
            Some(iv) => {
                let t = &mut pg.timers[i];
                // After a long hibernation, fire once and resume the cadence from now.
                t.due = if t.due + iv < now { now + iv } else { t.due + iv };
            }
            None => {
                pg.timers.remove(i);
            }
        }
        if !pg.js.is_null() {
            js::call(pg.js, "__sarko_fire", id as f64, None);
        }
    }
    !due.is_empty()
}

/// Click at page coordinates. Returns a URL to navigate to, if any.
pub fn click(p: *mut Page, x: f32, y: f32) -> Option<String> {
    let pg = page(p);
    let node = pg.layout.as_ref()?.hit(x, y);
    if node == NONE {
        return None;
    }
    let prevented = !pg.js.is_null() && js::call(pg.js, "__sarko_event", node as f64, Some("click")) != 0.0;
    let pg = page(p);
    if let Some(nav) = pg.nav.take() {
        return Some(nav);
    }
    if prevented {
        return None;
    }
    let mut n = node;
    while n != NONE {
        match pg.dom.tag(n) {
            Some("a") => {
                if let Some(h) = pg.dom.attr(n, "href") {
                    let h = h.trim();
                    if !h.is_empty() && !h.starts_with('#') && !h.to_ascii_lowercase().starts_with("javascript:") {
                        return Some(pg.resolve(h));
                    }
                }
                return None;
            }
            Some("summary") => {
                let d = pg.dom.parent(n);
                if pg.dom.is_tag(d, "details") {
                    if pg.dom.attr(d, "open").is_some() {
                        pg.dom.remove_attr(d, "open");
                    } else {
                        pg.dom.set_attr(d, "open", "");
                    }
                    pg.dirty = true;
                }
                return None;
            }
            Some("input") => {
                let t = pg.dom.attr(n, "type").unwrap_or("").to_ascii_lowercase();
                if t == "checkbox" {
                    if pg.dom.attr(n, "checked").is_some() {
                        pg.dom.remove_attr(n, "checked");
                    } else {
                        pg.dom.set_attr(n, "checked", "");
                    }
                    pg.dirty = true;
                }
                return None;
            }
            _ => n = pg.dom.parent(n),
        }
    }
    None
}

pub fn lifecycle(p: *mut Page, event: &str) {
    let ctx = page(p).js;
    if !ctx.is_null() {
        js::call(ctx, "__sarko_lifecycle", 0.0, Some(event));
    }
}

/// Called right after the arena was mapped back in (possibly in a new process).
pub fn on_revive(p: *mut Page) {
    let pg = page(p);
    pg.revives += 1;
    install_js_host();
    if !pg.js.is_null() {
        js::revived(pg.js);
    }
    lifecycle(p, "resume");
}

fn node_arg(pg: &Page, a: Option<&Arg>) -> NodeId {
    let id = a.map_or(-1, |a| a.int());
    if id >= 0 && pg.dom.valid(id as NodeId) { id as NodeId } else { NONE }
}

fn set_style_prop(pg: &mut Page, n: NodeId, prop: &str, value: &str) {
    let prop = prop.trim().to_ascii_lowercase();
    let mut decls: Vec<(String, String)> = pg
        .dom
        .attr(n, "style")
        .map(css::parse_decls)
        .unwrap_or_default()
        .into_iter()
        .map(|d| (d.name, d.value))
        .filter(|(k, _)| *k != prop)
        .collect();
    if !value.trim().is_empty() {
        decls.push((prop, value.trim().to_string()));
    }
    let text: Vec<String> = decls.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    pg.dom.set_attr(n, "style", &text.join("; "));
}

/// Native side of the JS DOM API (`__n(op, ...)` in prelude.js).
pub fn native(p: *mut Page, op: i32, a: &[Arg]) -> Ret {
    let pg = page(p);
    let arg = |i: usize| a.get(i).unwrap_or(&Arg::None);
    let node = |i: usize| node_arg(pg, a.get(i));
    let is_el = |n: NodeId| pg.dom.tag(n).is_some();
    match op {
        1 => {
            let level = arg(0).int().clamp(0, 2) as usize;
            if level == 2 {
                pg.js_errors += 1;
            }
            let msg = arg(1).string();
            crate::arena::outside(|| eprintln!("[js {}] {msg}", ["log", "warn", "error"][level]));
            Ret::Undef
        }
        2 => {
            let id = arg(0).str();
            let found = pg.dom.descendants(DOCUMENT).into_iter().find(|&n| pg.dom.attr(n, "id") == Some(id));
            Ret::Num(found.map_or(-1.0, |n| n as f64))
        }
        3 | 31 => {
            let scope = node(0);
            if scope == NONE {
                return Ret::List(Vec::new());
            }
            let sels = css::parse_selector_list(arg(1).str());
            if sels.is_empty() {
                return Ret::Throw(format!("'{}' is not a valid selector", arg(1).str()));
            }
            if op == 31 {
                return Ret::Bool(css::matches_list(&pg.dom, scope, &sels));
            }
            let found: Vec<f64> = pg
                .dom
                .descendants(scope)
                .into_iter()
                .filter(|&n| css::matches_list(&pg.dom, n, &sels))
                .map(|n| n as f64)
                .collect();
            Ret::List(found)
        }
        4 => Ret::Str(pg.dom.tag(node(0)).unwrap_or("").to_string()),
        5 => match pg.dom.attr(node(0), arg(1).str()) {
            Some(v) => Ret::Str(v.to_string()),
            None => Ret::Null,
        },
        6 => {
            let n = node(0);
            pg.dom.set_attr(n, arg(1).str(), &arg(2).string());
            pg.dirty = true;
            Ret::Undef
        }
        7 => {
            pg.dom.remove_attr(node(0), arg(1).str());
            pg.dirty = true;
            Ret::Undef
        }
        8 => {
            let n = node(0);
            Ret::Str(if n == NONE { String::new() } else { pg.dom.text_content(n) })
        }
        9 => {
            let n = node(0);
            if n != NONE {
                pg.dom.set_text_content(n, arg(1).str());
                if pg.dom.is_tag(n, "title") {
                    pg.title = arg(1).string();
                }
                pg.dirty = true;
            }
            Ret::Undef
        }
        10 => {
            let n = node(0);
            if is_el(n) {
                html::parse_fragment(&mut pg.dom, n, arg(1).str());
                pg.dirty = true;
            }
            Ret::Undef
        }
        11 => {
            let n = node(0);
            Ret::Num(if n == NONE || pg.dom.parent(n) == NONE { -1.0 } else { pg.dom.parent(n) as f64 })
        }
        12 => {
            let n = node(0);
            Ret::List(if n == NONE { Vec::new() } else { pg.dom.element_children(n).map(|c| c as f64).collect() })
        }
        13 => {
            let n = node(0);
            Ret::List(if n == NONE { Vec::new() } else { pg.dom.node(n).children.iter().map(|&c| c as f64).collect() })
        }
        14 => {
            let tag = arg(0).str().to_ascii_lowercase();
            if tag.is_empty() || tag.contains(|c: char| c.is_whitespace() || c == '<' || c == '>') {
                return Ret::Throw(format!("invalid tag name '{tag}'"));
            }
            Ret::Num(pg.dom.element(&tag, Vec::new()) as f64)
        }
        15 => Ret::Num(pg.dom.create(Kind::Text(arg(0).string())) as f64),
        16 => {
            let (parent, child) = (node(0), node(1));
            if parent == NONE || child == NONE {
                return Ret::Bool(false);
            }
            let before = node(2);
            let ok = pg.dom.insert(parent, child, before);
            pg.dirty = true;
            Ret::Bool(ok)
        }
        17 => {
            let (parent, child) = (node(0), node(1));
            if child != NONE && pg.dom.parent(child) == parent {
                pg.dom.detach(child);
                pg.dirty = true;
            }
            Ret::Undef
        }
        19 => {
            let id = pg.next_timer;
            pg.next_timer += 1;
            let ms = arg(0).num().max(0.0);
            let interval = (arg(1).int() != 0).then_some(ms.max(4.0));
            pg.timers.push(Timer { id, due: now_ms() + ms, interval });
            Ret::Num(id as f64)
        }
        20 => {
            let id = arg(0).int() as u32;
            pg.timers.retain(|t| t.id != id);
            Ret::Undef
        }
        21 => {
            let n = node(0);
            Ret::Num(match pg.dom.nodes.get(n as usize).map(|x| &x.kind) {
                Some(Kind::Document) => 9.0,
                Some(Kind::Element { .. }) => 1.0,
                Some(Kind::Text(_)) => 3.0,
                None => 0.0,
            })
        }
        22 => {
            let html = pg.find_tag_under(DOCUMENT, "html");
            let n = match arg(0).int() {
                1 if html != NONE => pg.find_tag_under(html, "body"),
                2 if html != NONE => pg.find_tag_under(html, "head"),
                3 => html,
                _ => NONE,
            };
            Ret::Num(if n == NONE { -1.0 } else { n as f64 })
        }
        23 => Ret::Str(pg.title.clone()),
        24 => {
            pg.title = arg(0).string();
            Ret::Undef
        }
        25 => Ret::Str(pg.url.clone()),
        26 => {
            let target = pg.resolve(arg(0).str());
            pg.nav = Some(target);
            Ret::Undef
        }
        27 => {
            let n = node(0);
            if is_el(n) {
                set_style_prop(pg, n, arg(1).str(), arg(2).str());
                pg.dirty = true;
            }
            Ret::Undef
        }
        28 => {
            let prop = arg(1).str().to_ascii_lowercase();
            let v = pg
                .dom
                .attr(node(0), "style")
                .map(css::parse_decls)
                .and_then(|d| d.into_iter().rev().find(|d| d.name == prop))
                .map(|d| d.value)
                .unwrap_or_default();
            Ret::Str(v)
        }
        29 => {
            let n = node(0);
            Ret::Str(if n == NONE { String::new() } else { pg.dom.inner_html(n) })
        }
        32 => Ret::Num(match arg(0).int() {
            0 => pg.vw,
            1 => pg.vh,
            _ => pg.scroll,
        } as f64),
        34 => {
            let names = match pg.dom.nodes.get(node(0) as usize).map(|n| &n.kind) {
                Some(Kind::Element { attrs, .. }) => attrs.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join("\u{1f}"),
                _ => String::new(),
            };
            // Returned as a string and split in JS would need another round trip; a list of
            // strings is not representable in the C ABI, so encode and let JS split.
            Ret::Str(names)
        }
        35 => {
            let n = node(0);
            let r = pg.layout.as_ref().and_then(|l| l.hits.iter().find(|h| h.node == n));
            Ret::List(match r {
                Some(h) => vec![h.x as f64, (h.y - pg.scroll) as f64, h.w as f64, h.h as f64],
                None => vec![0.0; 4],
            })
        }
        _ => Ret::Throw(format!("unknown native op {op}")),
    }
}
