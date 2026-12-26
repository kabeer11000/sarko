//! ES module graphs: one per document (jsdom.rs `JsState`) and per worker (web/worker.rs). The
//! engine loads modules synchronously, so the host fetches a whole static graph first: sources
//! are scanned for imports as they arrive, `take_wanted` names the URLs to fetch next. import()
//! calls are parked until their graph is here. The js::ModuleHost hooks pick the graph of the
//! realm whose code is running.

use crate::engine::Root;
use crate::js;
use crate::jsdom::mime_essence;
use std::collections::{HashMap, HashSet};

/// One module, keyed by resolved URL.
#[derive(Default)]
struct Module {
    src: Option<String>,
    deps: Vec<String>,
    /// The response's Content-Type ("" for sources made here).
    mime: String,
    /// Fetched, or failed (`src` is None then; also once the engine took it).
    here: bool,
}

/// A parked import() call.
struct Import {
    id: i32,
    base: String,
    spec: String,
    url: String,
}

#[derive(Default)]
pub struct Graph {
    mods: HashMap<String, Module>,
    imports: Vec<Import>,
    next_import: i32,
    wanted: Vec<String>,
}

impl Graph {
    /// Make sure `url` is in the graph (wanted if new).
    pub fn need(&mut self, url: &str) {
        if !self.mods.contains_key(url) {
            self.mods.insert(url.to_string(), Module::default());
            self.wanted.push(url.to_string());
        }
    }

    /// URLs to fetch, each once; their answers go to `arrived`.
    pub fn take_wanted(&mut self) -> Vec<String> {
        std::mem::take(&mut self.wanted)
    }

    /// Module `url` arrived (None: failed); `resolve` maps its import specifiers to URLs.
    pub fn arrived(&mut self, url: &str, code: Option<String>, mime: &str, resolve: impl Fn(&str) -> Option<String>) {
        let deps: Vec<String> = code.as_deref().map(|c| scan_imports(c).iter().filter_map(|d| resolve(d)).collect()).unwrap_or_default();
        deps.iter().for_each(|d| self.need(d));
        self.mods.insert(url.to_string(), Module { src: code, deps, mime: mime.to_string(), here: true });
    }

    /// Every module reachable from `url` has been fetched (or has failed).
    pub fn ready(&self, url: &str) -> bool {
        let mut seen = HashSet::new();
        let mut stack = vec![url];
        while let Some(u) = stack.pop() {
            if !seen.insert(u) {
                continue;
            }
            match self.mods.get(u) {
                Some(m) if m.here => stack.extend(m.deps.iter().map(String::as_str)),
                _ => return false,
            }
        }
        true
    }

    /// The source of `name` for an import of `kind`, handed out once (js::ModuleHost).
    fn source(&mut self, name: &str, kind: u32) -> Option<String> {
        self.mods.get_mut(name).filter(|m| module_mime_ok(&m.mime, kind))?.src.take()
    }

    /// Park an import() of `url`: its id.
    fn park(&mut self, base: &str, spec: &str, url: String) -> i32 {
        self.need(&url);
        self.next_import = self.next_import.max(0) + 1;
        self.imports.push(Import { id: self.next_import, base: base.to_string(), spec: spec.to_string(), url });
        self.next_import
    }

    /// Parked import() calls.
    pub fn importing(&self) -> usize {
        self.imports.len()
    }

    pub fn import_ready(&self) -> bool {
        self.imports.iter().any(|i| self.ready(&i.url))
    }

    /// Something to do now: a URL to fetch, an import() to settle.
    pub fn due(&self) -> bool {
        !self.wanted.is_empty() || self.import_ready()
    }

    /// The newest import() call: `settle` up to it, then let the tab go on.
    pub fn last_import(&self) -> i32 {
        self.next_import
    }

    /// Settle one import() up to call `last` whose graph is complete, in its realm; false: none is.
    pub fn settle(graph: *mut Graph, ctx: *mut js::Context, last: i32) -> bool {
        // SAFETY: the graph lives in its realm's state in the tab arena. The borrow ends before
        // the engine runs code, which reaches the graph again through `of`.
        let next = unsafe { &mut *graph };
        let Some(i) = next.imports.iter().position(|i| i.id <= last && next.ready(&i.url)) else { return false };
        let i = next.imports.remove(i);
        js::finish_import(ctx, i.id, &i.base, &i.spec);
        true
    }
}

/// The graph of the running realm: a worker's, else the document's.
fn of<'a>(p: *mut Root) -> &'a mut Graph {
    // SAFETY: `p` is the live host of the running code (js.rs contract), used within one hook.
    crate::web::worker_own(p).map(|w| &mut w.modules).unwrap_or_else(|| unsafe { &mut (*p).js.modules })
}

/// The specifier resolved for the running realm: a worker has no import map (HTML 8.1.5.3).
fn resolve(p: *mut Root, base: &str, spec: &str) -> Option<String> {
    if crate::web::calling_worker(p) != 0 { resolve_url(base, spec) } else { crate::jsdom::resolve_module(p, base, spec) }
}

/// A URL-like specifier against its module's URL.
pub fn resolve_url(base: &str, spec: &str) -> Option<String> {
    let base = url::Url::parse(base).ok()?;
    crate::webstd::import_map::State::default().resolve(spec, &base).ok().map(String::from)
}

/// The engine's module hooks (jsdom::install_host).
pub fn host() -> js::ModuleHost {
    js::ModuleHost {
        resolve: |h, base, spec| resolve(h as *mut Root, base, spec),
        source: |h, name, kind| of(h as *mut Root).source(name, kind),
        dynamic: |h, base, spec| {
            let p = h as *mut Root;
            resolve(p, base, spec).map_or(0, |url| of(p).park(base, spec, url))
        },
    }
}

/// Literal specifiers of static imports and re-exports. A cheap token scan, not a parser:
/// matches inside strings/comments only cause extra prefetches. `import(...)` calls are not
/// listed: they fetch when they run (prefetching them pulled whole lazy graphs, 1300 chunks
/// on x.com).
fn scan_imports(src: &str) -> Vec<String> {
    let b = src.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 < b.len() {
        let kw = if b[i..].starts_with(b"import") { 6 } else if b[i..].starts_with(b"from") { 4 } else { 0 };
        if kw == 0 || (i > 0 && (ident(b[i - 1]) || b[i - 1] == b'.')) || b.get(i + kw).is_some_and(|&c| ident(c)) {
            i += 1;
            continue;
        }
        let mut j = i + kw;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        if let Some(&q) = b.get(j).filter(|&&q| q == b'"' || q == b'\'' || q == b'`') {
            if let Some(len) = b[j + 1..].iter().take(2048).position(|&c| c == q || c == b'\n') {
                if b[j + 1 + len] == q {
                    let s = &src[j + 1..j + 1 + len];
                    if !s.contains("${") {
                        out.push(s.to_string());
                    }
                }
            }
        }
        i = j.max(i + 1);
    }
    out
}

pub const JS_MIME: &[&str] = &[
    "application/ecmascript", "application/javascript", "application/x-ecmascript", "application/x-javascript", "text/ecmascript",
    "text/javascript", "text/javascript1.0", "text/javascript1.1", "text/javascript1.2", "text/javascript1.3", "text/javascript1.4",
    "text/javascript1.5", "text/jscript", "text/livescript", "text/x-ecmascript", "text/x-javascript",
];

/// Whether `content_type` is a JavaScript MIME type.
pub fn is_js(content_type: &str) -> bool {
    JS_MIME.contains(&mime_essence(content_type).as_str())
}

/// The MIME type a module of `kind` (SpiderMonkey ModuleType: 1 JavaScript, 2 JSON, 3 CSS,
/// 5 text) must have; sources made here have none and pass.
fn module_mime_ok(content_type: &str, kind: u32) -> bool {
    if content_type.is_empty() {
        return true;
    }
    let m = mime_essence(content_type);
    let token = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    let valid = m.split_once('/').is_some_and(|(a, b)| token(a) && token(b));
    match kind {
        2 => valid && (m == "application/json" || m == "text/json" || m.ends_with("+json")),
        3 => m == "text/css",
        5 => true,
        _ => JS_MIME.contains(&m.as_str()) || m == "application/wasm",
    }
}

#[test]
fn scan_imports_static_only() {
    let src = r#"import a from"./a.js";import"./b.js";export*from "./c.js";const d=()=>import("./d.js");import ('./e.js')"#;
    assert_eq!(scan_imports(src), ["./a.js", "./b.js", "./c.js"]);
}
