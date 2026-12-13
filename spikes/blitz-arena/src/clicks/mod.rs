//! Clicking UI controls like Chromium (stream: clicks, tasks/clicks.md). JS side: clicks.js
//! (`el.click()` activation behaviour, `.checked`, `<details>` toggle events, `<dialog>`
//! close/modal state, the popover API and `popovertarget`, `elementFromPoint`,
//! `scrollIntoView`); native ops 500..=599 (`OPS`). Real pointer clicks go through Blitz's
//! event driver (input.rs); the Blitz side (label activation firing a click at the control,
//! zero rects for boxless elements, `:modal` / `:popover-open`) is in vendor/blitz-dom,
//! marked `sarko patch`.
//!
//! Hibernation: no state of its own. Element state bits and checkedness live in the
//! document (tab arena); the ops run inside the arena like every jsdom op.
//!
//! Hook points (one commented line each): jsdom.rs `ensure_ctx` (capture, install) and
//! `native` (500..=599); browser.rs `--clicks` selftest; lib.rs.

pub mod selftest;

use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use blitz_dom::{BaseDocument, NodeId};
use stylo_dom::ElementState;

/// Native op table: the single source of truth, handed to clicks.js as `OP`.
pub const OPS: &[(&str, i32)] = &[("setChecked", 500), ("fromPoint", 501), ("scrollIntoView", 502), ("setState", 503)];

/// Element state bits clicks.js may set with `setState` (by name, so JS never sees raw bits).
fn state_bit(name: &str) -> Option<ElementState> {
    Some(match name {
        "modal" => ElementState::MODAL,
        "popover" => ElementState::POPOVER_OPEN,
        _ => return None,
    })
}

fn node(doc: &BaseDocument, a: &Arg) -> Option<NodeId> {
    match a {
        Arg::Num(n) if *n > 0.0 => Some(NodeId::from_u64(*n as u64)).filter(|&id| doc.get_node(id).is_some()),
        _ => None,
    }
}

/// jsdom::ensure_ctx, right after the boot line: keep the native dispatcher for clicks.js
/// (prelude.js and platform.js delete theirs).
pub fn capture(ctx: *mut js::Context) {
    js::eval(ctx, "globalThis.__sarko_clicks_native = globalThis.__n;", "sarko:clicks-boot");
}

/// jsdom::ensure_ctx, after forms.js (clicks.js wraps the `checked` accessor forms.js defines).
pub fn install(ctx: *mut js::Context) {
    let ops: Vec<String> = OPS.iter().map(|(n, v)| format!("{n}:{v}")).collect();
    let src = format!(
        "(function (N, OP) {{\n{}\n}})(globalThis.__sarko_clicks_native, {{{}}});\ndelete globalThis.__sarko_clicks_native;",
        include_str!("../clicks.js"),
        ops.join(",")
    );
    js::eval(ctx, &src, "sarko:clicks");
}

/// Native ops 500..=599 (jsdom::native). Runs inside the tab arena.
pub fn native(p: *mut Root, opn: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    // SAFETY: jsdom::native hands us the live root of the tab whose JS is running.
    let r = unsafe { &mut *p };
    let name = OPS.iter().find(|(_, v)| *v == opn).map_or("", |(n, _)| *n);
    match name {
        // (id, checked) -> previous checkedness, null if the element has no checkbox state.
        // Sets checkedness, not the attribute (HTML: the `checked` IDL attribute), and
        // invalidates :checked selectors.
        "setChecked" => {
            let doc: &mut BaseDocument = &mut r.doc;
            let Some(id) = node(doc, arg(0)) else { return Ret::Null };
            let v = arg(1).num() != 0.0;
            let Some(prev) = doc.get_node(id).and_then(|n| n.element_data()?.checkbox_input_checked()) else { return Ret::Null };
            if prev != v {
                doc.snapshot_node_and(id, ElementState::CHECKED, |n| {
                    if let Some(e) = n.element_data_mut() {
                        e.set_checkbox_input_checked(v);
                    }
                    n.mark_ancestors_dirty();
                });
                r.js.dirty = true;
            }
            Ret::Bool(prev)
        }
        // (id, name, on): element state bits behind :modal / :popover-open.
        "setState" => {
            let doc: &mut BaseDocument = &mut r.doc;
            let (Some(id), Some(bit)) = (node(doc, arg(0)), state_bit(arg(1).str())) else { return Ret::Undef };
            let on = arg(2).num() != 0.0;
            doc.snapshot_node_and(id, bit, |n| {
                if let Some(e) = n.element_data_mut() {
                    e.element_state.set(bit, on);
                }
                n.mark_ancestors_dirty();
            });
            r.js.dirty = true;
            Ret::Undef
        }
        // (x, y) client coordinates -> topmost element id, -1 outside the viewport.
        "fromPoint" => {
            let doc: &mut BaseDocument = &mut r.doc;
            doc.resolve_at_time_origin(); // forced layout: hit testing must see DOM changes so far
            match doc.element_from_point(arg(0).num() as f32, arg(1).num() as f32) {
                Some(id) => Ret::Num(id.as_u64() as f64),
                None => Ret::Num(-1.0),
            }
        }
        // (id, block: "start" | "center" | "end" | "nearest"): scroll the viewport.
        // ponytail: only the viewport scrolls; nested overflow boxes stay put (Blitz's
        // scroll_into_view is viewport-only). Upgrade: walk scroll containers up from the node.
        "scrollIntoView" => {
            use blitz_dom::{ScrollBehavior, ScrollLogicalPosition as P};
            let doc: &mut BaseDocument = &mut r.doc;
            let Some(id) = node(doc, arg(0)) else { return Ret::Undef };
            doc.resolve_at_time_origin();
            let block = match arg(1).str() {
                "center" => P::Center,
                "end" => P::End,
                "nearest" => P::Nearest,
                _ => P::Start,
            };
            doc.scroll_into_view(id, ScrollBehavior::Instant, block, P::Nearest);
            r.scroll = r.doc.viewport_scroll().y;
            r.js.dirty = true;
            Ret::Undef
        }
        _ => Ret::Throw(format!("unknown clicks op {opn}")),
    }
}
