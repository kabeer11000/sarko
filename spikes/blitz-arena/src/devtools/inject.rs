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
}
