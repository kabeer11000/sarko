//! iframes: every frame of a tab is a full `Root` (document + JS state) owned by the iframe
//! element of its parent document (Blitz's sub-document slot), so it lives in the tab arena
//! and hibernates with the tab. Each frame gets its own JS realm (global) on the tab's runtime,
//! created lazily: on its first script, or when another frame asks for its window. Design and status: tasks/iframes.md.
//!
//! - `Provider` makes Blitz build `Frame` documents for iframes (srcdoc, src, about:blank).
//! - `Link` (Root.frame) places a document in the tree: frame id (0 = top), parent, iframe
//!   element. Per-frame data that must survive the frame's navigation (id, name, history)
//!   lives in the parent's `Kid` records.
//! - Same-origin access hands out the other realm's global (`Ret::Global`); cross-origin
//!   frames only see a WindowProxy stub built in frames.js whose few allowed operations
//!   (postMessage, location, frames, parent, top, closed) are ops on frame ids. That narrow
//!   surface is what an out-of-process frame will need over IPC.
//! - `tick` runs from `App::tick_js`: frame scripts and fetches (network through the tab's
//!   fetcher, responses routed back by `response`), timers, posted messages, load events,
//!   script-initiated frame navigations.
//!
//! Native ops 700..=799 (`OPS`, handed to frames.js as `OP`). Hooks in shared files are one
//! line each, marked "iframes".

mod origin;
pub mod selftest;

pub(crate) use origin::origin_str;
use origin::same_origin;

use crate::engine::{App, Root};
use crate::js::{self, Arg, Ret};
use crate::{arena, jsdom};
use blitz_dom::{DocGuard, DocGuardMut, Document, DocumentConfig, DocumentMutator, HtmlParserProvider, NodeId, local_name};
use blitz_html::HtmlDocument;
use blitz_traits::events::UiEvent;
use std::any::Any;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;

pub const OPS: &[(&str, i32)] = &[
    ("info", 700),
    ("window", 701),
    ("frameOf", 702),
    ("children", 703),
    ("post", 704),
    ("navigate", 705),
    ("frameElement", 706),
    ("byName", 707),
    ("exists", 708),
    ("rel", 709),
    ("setName", 710),
    ("portPair", 711),
    ("portPost", 712),
];

fn op(name: &str) -> i32 {
    OPS.iter().find(|(n, _)| *n == name).map_or(-1, |(_, v)| *v)
}

/// Sandbox flags (iframe `sandbox` attribute); a sandboxed frame lacks every flag not listed.
pub const SCRIPTS: u32 = 1;
pub const SAME_ORIGIN: u32 = 2;
pub const FORMS: u32 = 4;
pub const POPUPS: u32 = 8;
pub const TOP_NAV: u32 = 16;
const ALL: u32 = u32::MAX;

/// A posted message waiting for delivery to a frame's realm: to its window (`port` 0) or to
/// one of its entangled MessagePorts. `ports`: transferred port ids (MessageEvent.ports).
pub struct Msg {
    from: u32,
    origin: String,
    data: String,
    port: u32,
    ports: Vec<u32>,
}

/// One end of a MessageChannel whose ends live in different realms (top document only, id =
/// index + 1). Both ends send through the engine, like window messages; a port that stays in
/// its realm never gets an id. ponytail: entries are never freed (a few per frame).
struct Port {
    /// Frame id of the realm holding this end (moves with each transfer).
    owner: u32,
    peer: u32,
}

/// What a parent document keeps about one of its iframes, across the frame's navigations.
pub struct Kid {
    node: u64,
    id: u32,
    name: String,
    /// Session history of the frame (URLs) and the current index.
    hist: Vec<String>,
    at: usize,
    /// The next document comes from a history traversal / a replace: do not push it.
    traverse: bool,
}

/// A document's place in its tab's frame tree (Root.frame). Default = top document.
pub struct Link {
    /// 0 for the top document.
    pub id: u32,
    /// Parent document (`*mut Root`), 0 for the top document or a frame not adopted yet.
    pub parent: usize,
    /// The iframe element in the parent document.
    pub node: u64,
    /// Effective sandbox flags (ALL = not sandboxed).
    pub sandbox: u32,
    started: bool,
    load_fired: bool,
    /// Top document only: last frame id handed out.
    next: u32,
    kids: Vec<Kid>,
    inbox: Vec<Msg>,
    /// Top document only: frame documents dropped since the last safe point (Frame::drop).
    graveyard: Vec<Grave>,
    /// Top document only: window.name (HTML "browsing context name"; a frame's lives in its
    /// parent's Kid so it survives the frame's navigations).
    name: String,
    /// This document's iframe elements (document order) as of DOM change `iframes_gen`
    /// (BaseDocument::change_gen): `children` runs several times per frame per tick, and
    /// each query walked the whole document (70% of a scroll frame on mdn).
    iframes: Vec<NodeId>,
    iframes_gen: u64,
    /// Top document only: cross-realm MessagePort ends.
    ports: Vec<Port>,
}

impl Default for Link {
    fn default() -> Self {
        Link { id: 0, parent: 0, node: 0, sandbox: ALL, started: false, load_fired: false, next: 0, kids: Vec::new(), inbox: Vec::new(), graveyard: Vec::new(), name: String::new(), iframes: Vec::new(), iframes_gen: u64::MAX, ports: Vec::new() }
    }
}

fn root<'a>(p: *mut Root) -> &'a mut Root {
    // Safety: roots are tab roots or frames inside their parent's document, alive while the
    // engine runs code for them (frames are looked up by id again after any JS ran).
    unsafe { &mut *p }
}

// ---------------------------------------------------------------------------------------
// Frame documents.

/// The document of an iframe: a Root of its own (document, JS state, link). The Root is
/// boxed so that dropping the Frame (iframe removed or navigated, possibly from inside a
/// script of this very frame or of an ancestor) can hand it to the top document's graveyard:
/// engine code up the stack may still hold `*mut Root` pointers to it, so its memory and
/// realm are released only at the next safe point (`bury` / `reap`).
pub struct Frame {
    pub root: std::mem::ManuallyDrop<Box<Root>>,
}

/// A frame document waiting to be released (Link.graveyard of the top document).
pub struct Grave(Box<Root>);

impl Drop for Grave {
    fn drop(&mut self) {
        // This document becomes its own top: its child frames, dropped with its `doc` right
        // after this, go to its own graveyard (released with it) instead of the real top's
        // graveyard, which may be the Vec being dropped right now.
        self.0.frame.parent = 0;
        crate::web::realm_gone(&mut *self.0); // its sockets, streams and workers
        // Teardown: the realm loses its host (later native calls throw) and is released.
        if self.0.js.ctx != 0 {
            js::free_realm(self.0.js.ctx as *mut js::Context);
            self.0.js.ctx = 0;
        }
    }
}

/// Release the frame documents dropped since the last safe point (no page code on the
/// stack: tick start, freeze). Releasing a frame can bury its own child frames: loop.
fn reap(top: *mut Root) {
    while !root(top).frame.graveyard.is_empty() {
        drop(std::mem::take(&mut root(top).frame.graveyard));
    }
}

impl Document for Frame {
    fn inner(&self) -> DocGuard<'_> {
        self.root.doc.inner()
    }
    fn inner_mut(&mut self) -> DocGuardMut<'_> {
        self.root.doc.inner_mut()
    }
    fn handle_ui_event(&mut self, event: UiEvent) {
        crate::input::frame_event(&mut **self.root, event);
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: the Root is taken exactly once, here; the Frame is not used afterwards.
        let r = Grave(unsafe { std::mem::ManuallyDrop::take(&mut self.root) });
        // A frame never adopted has no parent and no pointers to it outside: release now.
        // Otherwise the top document outlives it (while the top drops, its `doc` field goes
        // before its `frame` field, so the graveyard is still there and is dropped after).
        if r.0.frame.parent != 0 {
            let top = top_of(r.0.frame.parent as *mut Root);
            root(top).frame.graveyard.push(r);
        }
    }
}

/// Blitz's HTML parser, building `Frame` documents for iframes.
pub struct Provider;

impl HtmlParserProvider for Provider {
    fn parse_inner_html<'m, 'doc>(&self, mutr: &'m mut DocumentMutator<'doc>, element_id: NodeId, html: &str) {
        blitz_html::HtmlProvider.parse_inner_html(mutr, element_id, html);
    }
    fn parse_document(&self, html: &str, config: DocumentConfig) -> Box<dyn Document> {
        let doc = HtmlDocument::from_html(html, config);
        Box::new(Frame { root: std::mem::ManuallyDrop::new(Box::new(Root { doc, scroll: 0.0, statics_fp: 0, js: Default::default(), anim: Default::default(), frame: Default::default() })) })
    }
}

pub fn is_frame(p: *mut Root) -> bool {
    root(p).frame.parent != 0
}

/// jsdom::ensure_ctx for a frame: a realm on the parent's runtime.
pub fn new_realm(p: *mut Root) -> *mut js::Context {
    let parent = root(p).frame.parent as *mut Root;
    let pctx = jsdom::ensure_ctx(parent);
    if pctx.is_null() {
        return std::ptr::null_mut();
    }
    js::new_realm(pctx, p as *mut c_void)
}

/// jsdom::ensure_ctx, before prelude.js (which deletes `__n`): keep a native handle.
pub fn capture(ctx: *mut js::Context) {
    js::eval(ctx, "globalThis.__sarko_frames_native = globalThis.__n;", "sarko:frames-boot");
}

/// jsdom::ensure_ctx: frames.js in every realm.
pub fn install(ctx: *mut js::Context) {
    let ops: Vec<String> = OPS.iter().map(|(n, v)| format!("{n}:{v}")).collect();
    let src = format!(
        "(function (N, OP, C) {{\n{}\n}})(globalThis.__sarko_frames_native, {{{}}}, (function () {{ {} }})());\ndelete globalThis.__sarko_frames_native;",
        boot_js!("frames.js"),
        ops.join(","),
        boot_js!("web/clone.js")
    );
    js::eval(ctx, &src, "sarko:frames");
}

// ---------------------------------------------------------------------------------------
// The frame tree.

fn top_of(mut p: *mut Root) -> *mut Root {
    while root(p).frame.parent != 0 {
        p = root(p).frame.parent as *mut Root;
    }
    p
}

fn frame_of_node(p: *mut Root, node: NodeId) -> Option<*mut Root> {
    let sub = root(p).doc.get_node_mut(node)?.subdoc_mut()?;
    let any: &mut dyn Any = sub;
    any.downcast_mut::<Frame>().map(|f| &mut **f.root as *mut Root)
}

/// Child frames of `p` in document order, adopted (ids assigned). Forgets removed iframes.
fn children(p: *mut Root) -> Vec<*mut Root> {
    let ids = iframes(p);
    let mut out = Vec::new();
    for id in &ids {
        if let Some(c) = frame_of_node(p, *id) {
            adopt(p, *id, c);
            out.push(c);
        }
    }
    let doc = &root(p).doc;
    root(p).frame.kids.retain(|k| ids.iter().any(|i| i.as_u64() == k.node) && doc.get_node(NodeId::from_u64(k.node)).is_some_and(|n| n.flags.is_in_document()));
    out
}

/// The iframe elements of `p`'s document, in document order (cached per DOM change).
fn iframes(p: *mut Root) -> Vec<NodeId> {
    let r = root(p);
    let changes = r.doc.sarko_iframe_gen;
    // The cache lives in the tab arena: only refill it while allocating there (busy() and
    // count() also run outside any arena; they read a fresh cache or query).
    if r.frame.iframes_gen != changes && arena::current_slot() != arena::slot_of(p as usize) {
        return r.doc.query_selector_all("iframe").map(|v| v.to_vec()).unwrap_or_default();
    }
    if r.frame.iframes_gen != changes {
        r.frame.iframes = r.doc.query_selector_all("iframe").map(|v| v.to_vec()).unwrap_or_default();
        r.frame.iframes_gen = changes;
    }
    r.frame.iframes.clone()
}

/// Every frame below `p` (depth first, document order), not including `p`.
/// Every frame document below `top` (not `top` itself), depth first.
pub fn all(top: *mut Root) -> Vec<*mut Root> {
    let mut out = Vec::new();
    descendants(top, &mut out);
    out
}

fn descendants(p: *mut Root, out: &mut Vec<*mut Root>) {
    for c in children(p) {
        out.push(c);
        descendants(c, out);
    }
}

pub(crate) fn find(top: *mut Root, id: u32) -> Option<*mut Root> {
    if id == 0 {
        return Some(top);
    }
    let mut all = Vec::new();
    descendants(top, &mut all);
    all.into_iter().find(|&f| root(f).frame.id == id)
}

fn attr(p: *mut Root, node: NodeId, name: &str) -> Option<String> {
    root(p).doc.get_node(node)?.attr(blitz_dom::LocalName::from(name)).map(|s| s.to_string())
}

fn sandbox_flags(v: &str) -> u32 {
    v.split_ascii_whitespace().fold(0, |f, t| {
        f | match t.to_ascii_lowercase().as_str() {
            "allow-scripts" => SCRIPTS,
            "allow-same-origin" => SAME_ORIGIN,
            "allow-forms" => FORMS,
            "allow-popups" => POPUPS,
            "allow-top-navigation" | "allow-top-navigation-by-user-activation" => TOP_NAV,
            _ => 0,
        }
    })
}

/// Link a frame document to its parent (once per document): frame id and name kept per
/// iframe element across navigations, sandbox flags read now (as at navigation time),
/// frame history updated.
fn adopt(parent: *mut Root, node: NodeId, c: *mut Root) {
    if root(c).frame.parent != 0 {
        return;
    }
    let url = root(c).doc.url().to_string();
    let n = node.as_u64();
    let kid = match root(parent).frame.kids.iter().position(|k| k.node == n) {
        Some(i) => i,
        None => {
            let top = top_of(parent);
            root(top).frame.next += 1;
            let id = root(top).frame.next;
            let name = attr(parent, node, "name").unwrap_or_default();
            root(parent).frame.kids.push(Kid { node: n, id, name, hist: Vec::new(), at: 0, traverse: false });
            root(parent).frame.kids.len() - 1
        }
    };
    let k = &mut root(parent).frame.kids[kid];
    if k.traverse {
        k.traverse = false;
        if let Some(h) = k.hist.get_mut(k.at) {
            *h = url;
        }
    } else if k.hist.get(k.at) != Some(&url) {
        if !k.hist.is_empty() {
            k.hist.truncate(k.at + 1);
            k.at += 1;
        }
        k.hist.push(url);
    }
    let id = k.id;
    let own = attr(parent, node, "sandbox").map_or(ALL, |v| sandbox_flags(&v));
    let l = &mut root(c).frame;
    l.id = id;
    l.parent = parent as usize;
    l.node = n;
    l.sandbox = own & root(parent).frame.sandbox;
}

/// A same-document entry in a frame's session history (fragment navigation, pushState):
/// pushed after the current one, or replacing it.
fn same_document_entry(c: *mut Root, url: &str, push: bool) {
    let Some(k) = kid(c) else { return };
    if push && !k.hist.is_empty() {
        k.hist.truncate(k.at + 1);
        k.at += 1;
        k.hist.push(url.to_string());
    } else if let Some(h) = k.hist.get_mut(k.at) {
        *h = url.to_string();
    } else {
        k.hist.push(url.to_string());
    }
}

fn kid<'a>(c: *mut Root) -> Option<&'a mut Kid> {
    let l = &root(c).frame;
    if l.parent == 0 {
        return None;
    }
    let node = l.node;
    root(l.parent as *mut Root).frame.kids.iter_mut().find(|k| k.node == node)
}

fn jstr(s: &str) -> String {
    serde_json::Value::String(s.to_string()).to_string()
}

// ---------------------------------------------------------------------------------------
// Native ops.

/// Frame navigation (by id) requested by document `from`: resolved against its URL.
fn navigate(from: *mut Root, target: *mut Root, url: &str, replace: bool) -> Ret {
    let Ok(u) = root(from).doc.url().join(url.trim()) else { return Ret::Throw(format!("SyntaxError: invalid URL '{url}'")) };
    if u.scheme() == "javascript" {
        return Ret::Undef;
    }
    let t = root(target);
    if t.frame.parent == 0 {
        // The tab itself: the forms stream's navigation (history entry, same-document rules).
        if from != target && root(from).frame.sandbox & TOP_NAV == 0 {
            return Ret::Undef;
        }
        return crate::forms::native(target, crate::forms::OPS.iter().find(|(n, _)| *n == "navigate").map_or(402, |(_, v)| *v), &[Arg::Str(u.to_string()), Arg::Num(replace as i32 as f64), Arg::Str(String::new())]);
    }
    if replace {
        if let Some(k) = kid(target) {
            k.traverse = true;
        }
    }
    let (parent, node) = (t.frame.parent as *mut Root, NodeId::from_u64(t.frame.node));
    root(parent).doc.sarko_navigate_iframe(node, u);
    Ret::Undef
}

/// A target name (form or link) naming a frame of `p`'s tab: navigate that frame to `url`.
/// False when no frame has that name (the caller opens a new tab).
pub fn navigate_named(p: *mut Root, name: &str, url: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let top = top_of(p);
    let mut docs = vec![top];
    descendants(top, &mut docs);
    // An inserted iframe has its about:blank document at once (HTML); ours is made lazily.
    for d in docs {
        for id in iframes(d) {
            if attr(d, id, "name").as_deref() == Some(name) && frame_of_node(d, id).is_none() {
                root(d).doc.sarko_blank_iframe(id);
                // Its load event belonged to the insertion, long past: only the navigation's fires.
                if let Some(f) = frame_of_node(d, id) {
                    root(f).frame.load_fired = true;
                }
            }
        }
    }
    let mut all = Vec::new();
    descendants(top, &mut all);
    let Some(f) = all.into_iter().find(|&f| kid(f).is_some_and(|k| k.name == name)) else { return false };
    navigate(p, f, url, false);
    true
}

pub fn native(p: *mut Root, opn: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let name = OPS.iter().find(|(_, v)| *v == opn).map_or("", |(n, _)| *n);
    let top = top_of(p);
    let by_id = |v: &Arg| if v.is_none() || v.num() < 0.0 { None } else { find(top, v.num() as u32) };
    match name {
        "info" => {
            let l = &root(p).frame;
            let parent = if l.parent == 0 { -1 } else { root(l.parent as *mut Root).frame.id as i64 };
            let name = kid(p).map_or_else(|| l.name.clone(), |k| k.name.clone());
            Ret::Str(format!("{{\"id\":{},\"parent\":{parent},\"name\":{},\"origin\":{},\"sandbox\":{}}}", l.id, jstr(&name), jstr(&origin_str(p)), l.sandbox))
        }
        "window" => {
            // Same origin: the frame's global; cross-origin: 0 (frames.js builds the stub).
            let Some(f) = by_id(arg(0)) else { return Ret::Null };
            if f == p {
                return Ret::Global(jsdom::ensure_ctx(p));
            }
            if !same_origin(p, f) {
                return Ret::Num(0.0);
            }
            let ctx = jsdom::ensure_ctx(f);
            // A frame document with nothing to load (the initial about:blank, a script-less
            // srcdoc) is complete as soon as script can see it (HTML "completely finish
            // loading"): readyState "complete", not "loading" until the next tick.
            if !ctx.is_null() && !root(f).frame.started && root(f).doc.sarko_pending_sheets.is_empty() && root(f).doc.query_selector_all("script").map_or(true, |v| v.is_empty()) {
                root(f).frame.started = true;
                let _ = jsdom::collect_scripts(f);
                jsdom::run_scripts(f);
            }
            if ctx.is_null() { Ret::Null } else { Ret::Global(ctx) }
        }
        "frameOf" => {
            // An iframe element of this document -> its frame id (an about:blank document
            // is made for an iframe that has none yet), -1 if it has no frame.
            let id = NodeId::from_u64(arg(0).num() as u64);
            if frame_of_node(p, id).is_none() {
                root(p).doc.sarko_blank_iframe(id);
            }
            match frame_of_node(p, id) {
                Some(c) => {
                    adopt(p, id, c);
                    Ret::Num(root(c).frame.id as f64)
                }
                None => Ret::Num(-1.0),
            }
        }
        "children" => match by_id(arg(0)) {
            Some(f) => Ret::List(children(f).into_iter().map(|c| root(c).frame.id as f64).collect()),
            None => Ret::List(Vec::new()),
        },
        "post" => {
            let Some(f) = by_id(arg(0)) else { return Ret::Undef };
            let target = arg(2).string();
            let ok = match target.as_str() {
                "*" => true,
                "/" => same_origin(p, f),
                t => url::Url::parse(t).map_or(false, |u| u.origin().ascii_serialization() == origin_str(f)),
            };
            if !ok {
                if target != "/" && url::Url::parse(&target).is_err() {
                    return Ret::Throw(format!("SyntaxError: Invalid target origin '{target}' in a call to 'postMessage'."));
                }
                return Ret::Undef;
            }
            let ports = transfer(top, arg(3), root(f).frame.id);
            let msg = Msg { from: root(p).frame.id, origin: origin_str(p), data: arg(1).string(), port: 0, ports };
            root(f).frame.inbox.push(msg);
            Ret::Undef
        }
        "portPair" => {
            // A new entangled pair, both ends held by the caller's realm: [a, b].
            let (me, t) = (root(p).frame.id, &mut root(top).frame.ports);
            let a = t.len() as u32 + 1;
            t.push(Port { owner: me, peer: a + 1 });
            t.push(Port { owner: me, peer: a });
            Ret::List(vec![a as f64, (a + 1) as f64])
        }
        "portPost" => {
            // (port, data, transferred ports, to_self): a message to the port's peer, or with
            // to_self to the port itself (a moved port's queued messages follow it).
            let port = arg(0).int() as u32;
            let Some(rec) = port.checked_sub(1).and_then(|i| root(top).frame.ports.get(i as usize)) else { return Ret::Undef };
            // mode 0: to the peer; 1: to the port itself; 2: forwarded by a realm that got a
            // message for an end it no longer holds.
            let mode = arg(3).int();
            let to = if mode != 0 { port } else { rec.peer };
            let owner = root(top).frame.ports[to as usize - 1].owner;
            // Forwarding to itself: the end left this realm without arriving anywhere (it was
            // sent in a postMessage whose target origin did not match). The message is lost.
            if mode == 2 && owner == root(p).frame.id {
                return Ret::Undef;
            }
            // The holder's document is gone (frame removed or navigated): the message is lost.
            let Some(f) = find(top, owner) else { return Ret::Undef };
            let ports = transfer(top, arg(2), owner);
            let msg = Msg { from: root(p).frame.id, origin: String::new(), data: arg(1).string(), port: to, ports };
            root(f).frame.inbox.push(msg);
            Ret::Undef
        }
        "navigate" => match by_id(arg(0)) {
            Some(f) => navigate(p, f, arg(1).str(), arg(2).int() != 0),
            None => Ret::Undef,
        },
        "frameElement" => {
            let l = &root(p).frame;
            if l.parent == 0 || !same_origin(p, l.parent as *mut Root) {
                return Ret::Num(-1.0);
            }
            Ret::Num(l.node as f64)
        }
        "byName" => {
            // (name) -> the first frame of the tab with that name; (name, frame) -> the first
            // child frame of `frame` with it (window named access). -1 = none.
            let want = arg(0).string();
            let mut all = Vec::new();
            if !arg(1).is_none() {
                let hit = by_id(arg(1)).and_then(|f| children(f).into_iter().find(|&c| kid(c).is_some_and(|k| k.name == want)));
                return Ret::Num(hit.map_or(-1.0, |f| root(f).frame.id as f64));
            }
            descendants(top, &mut all);
            let hit = all.into_iter().find(|&f| kid(f).is_some_and(|k| k.name == want));
            Ret::Num(hit.map_or(-1.0, |f| root(f).frame.id as f64))
        }
        "exists" => Ret::Bool(by_id(arg(0)).is_some()),
        "rel" => {
            // (frame, 0) -> its parent's id, (frame, 1) -> top (0); -1 = none.
            let Some(f) = by_id(arg(0)) else { return Ret::Num(-1.0) };
            let l = &root(f).frame;
            match (arg(1).int(), l.parent) {
                (_, 0) => Ret::Num(-1.0),
                (0, par) => Ret::Num(root(par as *mut Root).frame.id as f64),
                _ => Ret::Num(0.0),
            }
        }
        "setName" => {
            match kid(p) {
                Some(k) => k.name = arg(0).string(),
                None => root(p).frame.name = arg(0).string(),
            }
            Ret::Undef
        }
        _ => Ret::Throw(format!("unknown frames op {opn}")),
    }
}

/// Transferred port ids ("3,4") of a message to frame `owner`: they now belong to its realm.
fn transfer(top: *mut Root, a: &Arg, owner: u32) -> Vec<u32> {
    let t = &mut root(top).frame.ports;
    let ids: Vec<u32> = a.str().split(',').filter_map(|s| s.parse().ok()).filter(|&i: &u32| i >= 1 && i as usize <= t.len()).collect();
    for &i in &ids {
        t[i as usize - 1].owner = owner;
    }
    ids
}

/// Forms-stream ops called from a frame's realm that must act on the frame, not the tab:
/// location changes, history, popups and form submission. None = not a frame / not ours.
pub fn forms_op(p: *mut Root, opn: i32, a: &[Arg]) -> Option<Ret> {
    if !is_frame(p) {
        return None;
    }
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let name = crate::forms::OPS.iter().find(|(_, v)| *v == opn).map_or("", |(n, _)| *n);
    let sandbox = root(p).frame.sandbox;
    Some(match name {
        "navigate" => {
            let replace = arg(1).int() != 0;
            let cur = root(p).doc.url().clone();
            let target = cur.join(arg(0).str().trim()).ok();
            match target.as_ref().and_then(|u| crate::forms::same_document_fragment(&cur, u).map(|f| (u.to_string(), f))) {
                // A fragment navigation stays in the document (HTML "navigate to a fragment"):
                // reloading the frame instead made hash routers (history's createHashHistory)
                // reload it forever.
                Some((new, frag)) => {
                    let old = cur.to_string();
                    let push = !replace && old != new;
                    same_document_entry(p, &new, push);
                    crate::forms::enter_fragment(p, &new, &frag);
                    let i = kid(p).map_or(0, |k| k.at);
                    Ret::Str(format!("{{\"old\":{},\"new\":{},\"i\":{i},\"push\":{push}}}", jstr(&old), jstr(&new)))
                }
                None => navigate(p, p, arg(0).str(), replace),
            }
        }
        "histInfo" => {
            let (at, len) = kid(p).map_or((0, 1), |k| (k.at, k.hist.len().max(1)));
            Ret::List(vec![at as f64, len as f64])
        }
        "go" => {
            let n = arg(0).int();
            let Some(k) = kid(p) else { return Some(Ret::Undef) };
            let to = k.at as i64 + n;
            if n == 0 {
                let url = k.hist.get(k.at).cloned().unwrap_or_default();
                return Some(navigate(p, p, &url, true));
            }
            if to < 0 || to as usize >= k.hist.len() {
                return Some(Ret::Undef);
            }
            k.at = to as usize;
            k.traverse = true;
            let url = k.hist[k.at].clone();
            let (parent, node) = (root(p).frame.parent as *mut Root, NodeId::from_u64(root(p).frame.node));
            if let Ok(u) = url::Url::parse(&url) {
                root(parent).doc.sarko_navigate_iframe(node, u);
            }
            Ret::Undef
        }
        // ponytail: traversing back to an entry pushState made reloads the frame at that URL
        // (no per-frame same-document traversal or popstate yet).
        "pushState" => match crate::forms::state_url(p, arg(0).str()) {
            Ok(new) => {
                same_document_entry(p, &new, arg(1).int() == 0);
                Ret::Num(kid(p).map_or(0, |k| k.at) as f64)
            }
            Err(e) => e,
        },
        "open" if sandbox & POPUPS == 0 => Ret::Undef,
        "submit" if sandbox & FORMS == 0 => Ret::Bool(true),
        "submit" => {
            // A frame's form navigates the frame. ponytail: GET only; POST into a frame is dropped.
            let r = root(p);
            let doc: &blitz_dom::BaseDocument = &r.doc;
            let (Some(form), sub) = (node_arg(doc, arg(0)), node_arg(doc, arg(1))) else { return Some(Ret::Bool(false)) };
            match crate::forms::submit::submission(doc, r.js.text.encoding(), &HashMap::new(), form, sub) {
                Some(req) if req.method == "GET" => {
                    let url = req.url.clone();
                    navigate(p, p, &url, false);
                    Ret::Bool(true)
                }
                Some(_) => Ret::Bool(true),
                None => Ret::Bool(false),
            }
        }
        _ => return None,
    })
}

fn node_arg(doc: &blitz_dom::BaseDocument, a: &Arg) -> Option<NodeId> {
    if a.is_none() || a.num() < 0.0 {
        return None;
    }
    let id = NodeId::from_u64(a.num() as u64);
    doc.get_node(id).map(|_| id)
}

// ---------------------------------------------------------------------------------------
// Engine side.

#[derive(Clone, Copy)]
enum Want {
    Script(usize),
    Fetch(u32),
}

/// Requests made for frame documents: request id -> (tab id, frame id, what). System heap.
static REQS: Mutex<Vec<(u32, u64, u32, Want)>> = Mutex::new(Vec::new());

/// Some frame still runs scripts or waits for its network: the tab must not hibernate.
pub fn busy(top: &Root) -> bool {
    let p = top as *const Root as *mut Root;
    let mut all = Vec::new();
    descendants(p, &mut all);
    all.iter().any(|&f| root(f).js.blocks_sleep() || !root(f).frame.started)
}

/// The page and every frame below it (`App::drop_requests`).
pub fn roots(top: *mut Root) -> Vec<*mut Root> {
    let mut all = vec![top];
    descendants(top, &mut all);
    all
}

pub fn on_freeze(top: *mut Root) {
    reap(top);
    let mut all = Vec::new();
    descendants(top, &mut all);
    for f in all {
        jsdom::on_freeze(f);
    }
}

pub fn on_revive(top: *mut Root, hidden: bool) {
    let mut all = Vec::new();
    descendants(top, &mut all);
    for f in all {
        jsdom::on_revive(f, hidden);
    }
}

/// Messages wait for document `p`, or a frame's fetch of an object URL started by the answer to
/// another one (engine.rs `next_js_due`).
pub fn has_mail(p: *mut Root) -> bool {
    let r = root(p);
    !r.frame.inbox.is_empty() || (r.frame.id != 0 && r.js.fetches.iter().any(|x| !x.issued && x.url.starts_with("blob:")))
}

/// Deliver posted messages queued for document `p`.
fn deliver(p: *mut Root) {
    if root(p).frame.inbox.is_empty() {
        return;
    }
    let msgs = std::mem::take(&mut root(p).frame.inbox);
    let ctx = jsdom::ensure_ctx(p);
    if ctx.is_null() {
        return;
    }
    for m in msgs {
        let ports: Vec<String> = m.ports.iter().map(|i| i.to_string()).collect();
        js::call(ctx, "__sarko_frames_msg", m.from as f64, Some(&format!("{}\n{}\n{}\n{}", m.origin, m.port, ports.join(","), m.data)));
    }
    root(p).js.dirty = true;
}

/// Per tick, for one frame (inside the tab arena): start it, run timers and messages, fire
/// its load event, collect network work. Returns (scripts, fetches) to start.
/// Any JS run here (this frame's or, through the load event, its parent's) may remove or
/// navigate this frame: its Root then stays readable until `reap`, but it is dead, so the
/// frame is looked up again after each step and its leftover work is dropped.
fn step(top: *mut Root, id: u32, js_on: bool, active: bool, hidden: bool, now: f64) -> (Vec<(usize, String)>, Vec<(u32, String, String, Vec<u8>, Vec<(String, String)>, String)>) {
    let none = || (Vec::new(), Vec::new());
    let Some(f) = find(top, id) else { return none() };
    let alive = || find(top, id) == Some(f);
    jsdom::set_hidden(f, hidden); // Page Visibility: a frame follows its tab (before its scripts)
    root(f).doc.handle_messages();
    // A frame's style sheets arrive through handle_messages above, not engine.rs's
    // resource_done (top document only): resume the scripts (and the load event) they blocked.
    if root(f).frame.started && !root(f).js.loaded() {
        jsdom::run_scripts(f);
    }
    let mut scripts = Vec::new();
    if !root(f).frame.started {
        root(f).frame.started = true;
        if js_on && root(f).frame.sandbox & SCRIPTS != 0 {
            scripts = jsdom::collect_scripts(f);
        }
        jsdom::run_scripts(f);
    }
    if alive() {
        jsdom::run_timers(f, now);
    }
    // The frame's requestAnimationFrame callbacks and observers, like the top document's in
    // engine.rs tick_js (visible tab only).
    if alive() && active {
        jsdom::run_frame(f, now);
    }
    if alive() {
        deliver(f);
    }
    if alive() && root(f).js.load_fired() && !root(f).frame.load_fired {
        root(f).frame.load_fired = true;
        let (parent, node) = (root(f).frame.parent as *mut Root, root(f).frame.node);
        if root(parent).js.has_ctx() {
            js::call(root(parent).js.ctx as *mut js::Context, "__sarko_node_event", node as f64, Some("load"));
            root(parent).js.dirty = true;
        }
    }
    if !alive() {
        root(top).js.dirty = true;
        return none();
    }
    if let Some(nav) = root(f).js.nav.take() {
        navigate(f, f, &nav, false);
    }
    if std::mem::take(&mut root(f).js.dirty) {
        root(top).js.dirty = true;
    }
    if std::mem::take(&mut root(f).js.repaint) {
        root(top).js.repaint = true;
    }
    scripts.extend(jsdom::pending_script_urls(f));
    // Object URLs are answered here, from the tab's own bytes (also for the frame's workers).
    let blobs: Vec<(u32, String)> = root(f).js.fetches.iter_mut().filter(|x| !x.issued && x.url.starts_with("blob:")).map(|x| (x.id, { x.issued = true; x.url.clone() })).collect();
    for (id, url) in blobs {
        if alive() {
            crate::web::fetch_blob(f, id, &url);
        }
    }
    if !alive() {
        return none();
    }
    let url = root(f).doc.url().to_string();
    let mut fetches = Vec::new();
    // Frame fetches arrive whole (not streamed): nothing to stop.
    root(f).js.cancels.clear();
    // An object URL asked for by the answers above waits for the next step, not the network.
    for x in root(f).js.fetches.iter_mut().filter(|x| !x.issued && !x.url.starts_with("blob:")) {
        x.issued = true;
        fetches.push((x.id, x.url.clone(), x.method.clone(), x.body.clone(), x.headers.clone(), url.clone()));
    }
    let out = arena::outside(|| (scripts.iter().map(|(k, u)| (*k, u.clone())).collect(), fetches.iter().map(|(i, u, m, b, h, r)| (*i, u.clone(), m.clone(), b.clone(), h.clone(), r.clone())).collect()));
    drop((scripts, fetches)); // arena strings dropped inside
    out
}

/// App::tick_js, after the tabs ran: every frame of every live tab.
pub fn tick(app: &mut App) {
    let now = jsdom::now_ms();
    let js_on = app.js_enabled;
    let mut dirty_active = false;
    for i in 0..app.tabs.len() {
        let (Some(a), Some(r)) = (app.tabs[i].arena(), app.tabs[i].root()) else { continue };
        let top = r as *mut Root;
        let tab = app.tabs[i].id;
        // Hidden tabs' frames run timers on the throttled clock too (step uses `now` for
        // timers, and for animation frames only when active, i.e. never throttled).
        let now = jsdom::timer_clock(now, app.throttled(i));
        let focused = app.foreground(i);
        let hidden = !app.shown(i);
        let work = a.enter(|| {
            reap(top);
            deliver(top);
            let mut ids = Vec::new();
            let mut all = Vec::new();
            descendants(top, &mut all);
            ids.extend(all.iter().map(|&f| root(f).frame.id));
            let mut work = Vec::new();
            // step looks each frame up again: running one frame's JS may remove others.
            for id in ids {
                let (s, x) = step(top, id, js_on, focused, hidden, now);
                if !s.is_empty() || !x.is_empty() {
                    work.push((id, s, x));
                }
            }
            arena::outside(|| work.iter().map(|(i, s, x)| (*i, s.clone(), x.clone())).collect::<Vec<_>>())
        });
        if i == app.active && (root(top).js.dirty | std::mem::take(&mut root(top).js.repaint)) {
            dirty_active = true;
        }
        for (fid, scripts, fetches) in work {
            for (k, url) in scripts {
                let id = app.next_req;
                app.next_req += 1;
                REQS.lock().unwrap().push((id, tab, fid, Want::Script(k)));
                app.fetcher.start_kind(tab, id, url, "script");
            }
            for (xid, url, method, body, extra, referer) in fetches {
                let id = app.next_req;
                app.next_req += 1;
                REQS.lock().unwrap().push((id, tab, fid, Want::Fetch(xid)));
                let method = if method.is_empty() { "GET".to_string() } else { method.to_ascii_uppercase() };
                let body = (method != "GET" && method != "HEAD").then_some(body);
                let mut headers = if referer.starts_with("http") { vec![("referer".to_string(), referer)] } else { Vec::new() };
                headers.extend(extra.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).filter(|(k, _)| !matches!(k.as_str(), "host" | "content-length" | "connection" | "cookie" | "referer" | "accept-encoding")));
                app.fetcher.start_kind_with(tab, id, url, method, body, headers, "xhr");
            }
        }
    }
    if dirty_active {
        app.content_dirty = true;
    }
}

/// App::pump_network: a response for a frame's script or fetch(). True if it was one.
pub fn response(app: &mut App, tab: u64, req: u32, res: &Result<crate::net::Response, String>) -> bool {
    let hit = {
        let mut q = REQS.lock().unwrap();
        q.iter().position(|r| r.0 == req).map(|i| q.remove(i))
    };
    let Some((_, _, fid, want)) = hit else { return false };
    let Some(t) = app.tabs.iter().find(|t| t.id == tab) else { return true };
    let (Some(a), Some(r)) = (t.arena(), t.root()) else { return true };
    let top = r as *mut Root;
    a.enter(|| {
        let Some(f) = find(top, fid) else { return };
        match want {
            Want::Script(k) => {
                let code = match res {
                    Ok(r) if r.status < 400 => Some((crate::webstd::encoding::decode_script(&r.body, &r.content_type, root(f).js.text.encoding()), r.content_type.as_str())),
                    _ => None,
                };
                jsdom::script_arrived(f, k, code);
            }
            // ponytail: frame fetch() bodies arrive whole (no streaming as for the top document).
            Want::Fetch(x) => match res {
                Ok(r) => {
                    jsdom::fetch_head(f, x, r.status, &r.content_type, &r.url, &r.headers);
                    jsdom::fetch_chunk(f, x, &r.body);
                    jsdom::fetch_end(f, x, None);
                }
                Err(e) => jsdom::fetch_end(f, x, Some(e)),
            },
        }
    });
    app.content_dirty = true;
    true
}

/// Number of frames of a tab (diagnostics, selftest).
pub fn count(top: *mut Root) -> usize {
    let mut all = Vec::new();
    descendants(top, &mut all);
    all.len()
}

/// Run `src` in the realm of frame `id` of the tab whose top document is `top` (selftest).
pub fn eval_in(top: *mut Root, id: u32, src: &str) -> bool {
    let Some(f) = find(top, id) else { return false };
    let ctx = jsdom::ensure_ctx(f);
    !ctx.is_null() && js::eval(ctx, src, "frames-eval")
}

#[allow(dead_code)]
fn unused() {
    let _ = op;
    let _ = local_name!("iframe");
}
