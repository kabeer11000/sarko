//! Page.addScriptToEvaluateOnNewDocument and Runtime.addBinding. What CDP sessions registered
//! lives here, on the system heap, outside every tab arena: it ends with its session, as in
//! Chrome, and is never part of a snapshot. A document gets it when it is made (`new_document`)
//! or, for a binding, when it is added (`run`). A binding call is native op 1122 (page.js).
//! ponytail: there are no isolated worlds here (Page.createIsolatedWorld evaluates in the page's
//! own), so `worldName` scripts and bindings are in the page's world too; and calls from frames
//! report the tab's main context, the only frame the server announces.

use super::{enabled, mut_lock};
use crate::engine::Root;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

#[derive(Clone)]
pub(super) enum What {
    /// (identifier, source)
    Script(u64, String),
    Binding(String),
}

pub(super) struct Reg {
    pub conn: u32,
    pub session: String,
    pub tab: u64,
    pub what: What,
}

pub(super) static REGS: Mutex<Vec<Reg>> = Mutex::new(Vec::new());
/// Bumped on every change to `REGS`: content processes are told again (`sync`).
static GEN: AtomicU64 = AtomicU64::new(0);
/// The method that carries the registrations to a content process.
const SET: &str = "Sarko.setInjections";

pub(super) fn add(reg: Reg) {
    mut_lock(&REGS).push(reg);
    GEN.fetch_add(1, Ordering::Relaxed);
}

/// Broker: tell `c` what goes into the documents of the tab it shows, if that changed.
pub(crate) fn sync(c: &crate::ipc::broker::Content) {
    let tab = c.tab.load(Ordering::Relaxed);
    if tab == 0 {
        return; // a spare: it has no tab yet
    }
    let now = GEN.load(Ordering::Relaxed);
    if c.injected.swap(now, Ordering::Relaxed) == now {
        return;
    }
    let (mut scripts, mut bindings) = (Vec::new(), Vec::new());
    for r in mut_lock(&REGS).iter().filter(|r| r.tab == tab) {
        match &r.what {
            What::Script(_, s) => scripts.push(s.clone()),
            What::Binding(n) => bindings.push(n.clone()),
        }
    }
    let text = json!({ "method": SET, "params": { "scripts": scripts, "bindings": bindings } }).to_string();
    let _ = c.write_msg(&crate::ipc::Msg::Cdp { conn: super::remote::EVENTS, session: String::new(), text });
}

/// Content process: take the broker's registrations for its one tab. New bindings also go into
/// the document that is showing.
/// ponytail: `runImmediately` scripts do not run in a document that is already there.
pub(super) fn replace(app: &mut crate::engine::App, msg: &serde_json::Value) {
    if msg["method"] != SET {
        return;
    }
    let list = |key: &str| msg["params"][key].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect::<Vec<_>>();
    let (scripts, bindings) = (list("scripts"), list("bindings"));
    let tab = crate::ipc::content::TAB;
    let new: Vec<&String> = {
        let mut regs = mut_lock(&REGS);
        let new = bindings.iter().filter(|n| !regs.iter().any(|r| matches!(&r.what, What::Binding(o) if o == *n))).collect();
        regs.clear();
        let what = scripts.into_iter().map(|s| What::Script(0, s)).chain(bindings.iter().cloned().map(What::Binding));
        regs.extend(what.map(|what| Reg { conn: super::remote::EVENTS, session: String::new(), tab, what }));
        new
    };
    let Some(t) = app.tabs.first() else { return };
    if let (Some(a), Some(r)) = (t.arena(), t.root()) {
        let top = r as *mut Root;
        a.enter(|| {
            for f in crate::frames::documents(top) {
                run(f, new.iter().map(|n| n.as_str()), std::iter::empty());
            }
        });
    }
}

/// Binding calls not yet sent: (tab, name, payload).
pub(super) static CALLS: Mutex<Vec<(u64, String, String)>> = Mutex::new(Vec::new());

/// jsdom::collect_scripts: a new document (top or frame), inside its arena, before any of its
/// scripts.
pub fn new_document(p: *mut Root) {
    if !enabled() {
        return;
    }
    // SAFETY: p and the top of its frame tree are live roots of the entered arena.
    let tab = unsafe { &*crate::frames::top_of(p) }.js.tab;
    let regs: Vec<What> = crate::arena::outside(|| mut_lock(&REGS).iter().filter(|r| r.tab == tab).map(|r| r.what.clone()).collect());
    // Bindings first: init scripts may call them.
    let names = regs.iter().filter_map(|w| match w {
        What::Binding(n) => Some(n.as_str()),
        _ => None,
    });
    let sources = regs.iter().filter_map(|w| match w {
        What::Script(_, s) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    });
    run(p, names, sources);
    crate::arena::outside(|| drop(regs));
}

/// Define `bindings`, then evaluate `scripts`, in the document of `p` (inside its arena).
pub(super) fn run<'a>(p: *mut Root, bindings: impl Iterator<Item = &'a str>, scripts: impl Iterator<Item = &'a str>) {
    let (mut bindings, mut scripts) = (bindings.peekable(), scripts.peekable());
    if bindings.peek().is_none() && scripts.peek().is_none() {
        return;
    }
    let ctx = crate::jsdom::ensure_ctx(p);
    if ctx.is_null() {
        return;
    }
    for name in bindings {
        let req = json!({ "m": "Sarko.addBinding", "p": { "name": name } }).to_string();
        if crate::js::call(ctx, "__sarko_cdp", 0.0, Some(&req)) == 0.0 {
            super::install(ctx); // a context from a process without the server
            crate::js::call(ctx, "__sarko_cdp", 0.0, Some(&req));
        }
    }
    for source in scripts {
        crate::js::eval(ctx, source, "init-script");
    }
    // SAFETY: p is a live root of the entered arena.
    unsafe { (*p).js.dirty = true };
}

/// Op 1122, inside the calling document's arena. Calls of names no client asked for are dropped.
pub(super) fn called(p: *mut Root, name: &str, payload: &str) {
    // SAFETY: p and the top of its frame tree are live roots of the entered arena.
    let tab = unsafe { &*crate::frames::top_of(p) }.js.tab;
    crate::arena::outside(|| {
        if mut_lock(&REGS).iter().any(|r| r.tab == tab && matches!(&r.what, What::Binding(n) if n == name)) {
            mut_lock(&CALLS).push((tab, name.to_string(), payload.to_string()));
            super::wake();
        }
    });
}

/// Drop the registrations `gone` picks (session end, tab closed, remove commands).
pub(super) fn forget(gone: impl Fn(&Reg) -> bool) {
    mut_lock(&REGS).retain(|r| !gone(r));
    GEN.fetch_add(1, Ordering::Relaxed);
}
