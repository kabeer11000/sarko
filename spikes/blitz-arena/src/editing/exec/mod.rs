//! Editing APIs: document.execCommand and queryCommand* natively, following the W3C Editing
//! APIs draft (https://w3c.github.io/editing/docs/execCommand/) step by step; structure and
//! names mirror its reference implementation (WPT editing/include/implementation.js) so
//! fixes can be compared side by side.
//!
//! The active range is a live range slot: the selection's range when the outermost command
//! starts (kept alive while the command runs, even if the selection moves on).

pub mod block;
pub mod blockcmd;
pub mod delete;
pub mod insert;
pub mod join;
pub mod inline;
pub mod util;
pub mod values;

use super::dom::{DomErr, N};
use super::range::{self, Bp};
use super::selection;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use std::collections::HashMap;

pub type V = Option<String>;

pub struct ExecState {
    /// The CSS styling flag (styleWithCSS).
    pub css: bool,
    /// The default single-line container name (defaultParagraphSeparator).
    pub sep: &'static str,
    pub design_mode: bool,
    /// The active range slot while a command runs (the reference's globalRange).
    pub active: Option<usize>,
    depth: u32,
    /// The running command is user input (typing), not execCommand.
    pub user: bool,
    /// Where the last insertText left the caret: typing on there stays inside a link.
    typed: Option<(super::dom::N, usize)>,
    state_ov: Vec<(&'static str, bool)>,
    value_ov: Vec<(&'static str, String)>,
    ov_range: Option<(Bp, Bp)>,
    /// normalizeColor results (computed `color` of a specified color).
    pub colors: HashMap<String, V>,
}

impl ExecState {
    pub fn drop_value_override(&mut self, command: &str) {
        self.value_ov.retain(|o| o.0 != command);
    }
}

impl Default for ExecState {
    fn default() -> Self {
        ExecState { css: false, sep: "div", design_mode: false, active: None, depth: 0, user: false, typed: None, state_ov: Vec::new(), value_ov: Vec::new(), ov_range: None, colors: HashMap::new() }
    }
}

/// Every supported command (lowercase).
pub const COMMANDS: &[&str] = &[
    "backcolor", "bold", "createlink", "delete", "defaultparagraphseparator", "fontname", "fontsize", "forecolor", "formatblock", "forwarddelete", "hilitecolor", "indent",
    "inserthorizontalrule", "inserthtml", "insertimage", "insertlinebreak", "insertorderedlist", "insertparagraph", "inserttext", "insertunorderedlist", "italic", "justifycenter",
    "justifyfull", "justifyleft", "justifyright", "outdent", "removeformat", "selectall", "strikethrough", "stylewithcss", "subscript", "superscript", "underline", "unlink", "usecss", "undo", "redo",
];

fn canon(cmd: &str) -> Option<&'static str> {
    let c = cmd.to_ascii_lowercase();
    COMMANDS.iter().copied().find(|&x| x == c)
}

const PRESERVES_OVERRIDES: &[&str] = &[
    "delete", "formatblock", "forwarddelete", "indent", "inserthorizontalrule", "inserthtml", "insertimage", "insertlinebreak", "insertorderedlist", "insertparagraph", "inserttext",
    "insertunorderedlist", "justifycenter", "justifyfull", "justifyleft", "justifyright", "outdent",
];

pub fn active_slot(r: &Root) -> Option<usize> {
    r.js.editing.exec.active.filter(|&a| r.js.editing.ranges.get(a).is_some()).or(r.js.editing.sel.range)
}

/// The active range's boundary points.
pub fn active(r: &Root) -> Option<(Bp, Bp)> {
    range::get(r, active_slot(r)?)
}

pub fn set_active(r: &mut Root, s: Bp, e: Bp) {
    if let Some(a) = active_slot(r) {
        range::set(r, a, s, e);
    }
}

/// Set the selection (collapse to `s`, extend to `e`) and the active range to (s, e).
pub fn set_both(r: &mut Root, s: Bp, e: Bp) {
    if range::cmp(r, s, e) == std::cmp::Ordering::Greater {
        selection::set_points(r, e, s, 2);
        set_active(r, e, s);
    } else {
        selection::set_points(r, s, e, 1);
        set_active(r, s, e);
    }
}

/// Collapse the selection and the active range to the active range's start or end.
pub fn collapse_both(r: &mut Root, to_start: bool) {
    let Some((s, e)) = active(r) else { return };
    let p = if to_start { s } else { e };
    set_both(r, p, p);
}

// ---------------------------------------------------------------------------------------
// State and value overrides: unset whenever the active range moved.

fn reset_overrides(r: &mut Root) {
    let cur = active(r);
    let x = &mut r.js.editing.exec;
    if x.ov_range != cur || cur.is_none() {
        x.state_ov.clear();
        x.value_ov.clear();
        x.ov_range = cur;
    }
}

pub fn state_override(r: &mut Root, cmd: &str) -> Option<bool> {
    reset_overrides(r);
    r.js.editing.exec.state_ov.iter().find(|(c, _)| *c == cmd).map(|x| x.1)
}

pub fn set_state_override(r: &mut Root, cmd: &'static str, v: bool) {
    reset_overrides(r);
    let o = &mut r.js.editing.exec.state_ov;
    o.retain(|(c, _)| *c != cmd);
    o.push((cmd, v));
}

pub fn unset_state_override(r: &mut Root, cmd: &str) {
    reset_overrides(r);
    r.js.editing.exec.state_ov.retain(|(c, _)| *c != cmd);
}

pub fn value_override(r: &mut Root, cmd: &str) -> V {
    reset_overrides(r);
    r.js.editing.exec.value_ov.iter().find(|(c, _)| *c == cmd).map(|x| x.1.clone())
}

pub fn set_value_override(r: &mut Root, cmd: &'static str, v: &str) {
    reset_overrides(r);
    let o = &mut r.js.editing.exec.value_ov;
    let both: &[&'static str] = match cmd {
        "backcolor" | "hilitecolor" => &["backcolor", "hilitecolor"],
        _ => &[],
    };
    o.retain(|(c, _)| *c != cmd && !both.contains(c));
    o.push((cmd, v.to_string()));
    for &b in both {
        if b != cmd {
            o.push((b, v.to_string()));
        }
    }
}

pub fn unset_value_override(r: &mut Root, cmd: &str) {
    reset_overrides(r);
    let both = matches!(cmd, "backcolor" | "hilitecolor");
    r.js.editing.exec.value_ov.retain(|(c, _)| *c != cmd && !(both && matches!(*c, "backcolor" | "hilitecolor")));
}

// ---------------------------------------------------------------------------------------
// The document methods.

/// Run `f` with the active range set up (outermost call: the selection's range).
fn with_active<T>(r: &mut Root, f: impl FnOnce(&mut Root) -> T) -> T {
    let outer = r.js.editing.exec.depth == 0;
    if outer {
        let a = r.js.editing.sel.range;
        if let Some(a) = a {
            if let Some(l) = r.js.editing.ranges.get_mut(a) {
                l.native = true;
            }
        }
        r.js.editing.exec.active = a;
    }
    r.js.editing.exec.depth += 1;
    let out = f(r);
    r.js.editing.exec.depth -= 1;
    if outer {
        if let Some(a) = r.js.editing.exec.active.take() {
            range::drop_native(r, a);
        }
    }
    out
}

/// https://w3c.github.io/editing/docs/execCommand/#dom-document-querycommandenabled
pub fn enabled(r: &mut Root, cmd: &str) -> bool {
    let Some(c) = canon(cmd) else { return false };
    with_active(r, |r| enabled_inner(r, c))
}

fn enabled_inner(r: &mut Root, c: &str) -> bool {
    if ["copy", "defaultparagraphseparator", "selectall", "stylewithcss", "usecss"].contains(&c) {
        return true;
    }
    if matches!(c, "undo" | "redo") {
        return r.js.editing.history.can(c == "redo");
    }
    let Some((s, e)) = active(r) else { return false };
    let ok = |r: &Root, n: N| util::is_editable(r, Some(n)) || util::is_editing_host(r, Some(n));
    if !ok(r, s.node) || !ok(r, e.node) {
        return false;
    }
    // Nothing under a <select> is edited (browsers do not let users select there; script can).
    let in_select = |r: &Root, mut n: Option<N>| {
        while let Some(x) = n {
            if util::is_tag(r, Some(x), "select") {
                return true;
            }
            n = super::dom::parent(r, x);
        }
        false
    };
    if in_select(r, Some(s.node)) || in_select(r, Some(e.node)) {
        return false;
    }
    let mut a = Some(range::common_ancestor(r, s, e));
    while let Some(x) = a {
        if util::is_editing_host(r, Some(x)) {
            // A plaintext-only editing host takes no rich text formatting.
            // https://w3c.github.io/editing/docs/execCommand/ (plaintext-only, HTML 6.8.1)
            // designMode ignores contenteditable (editing/plaintext-only/plaintext-only-in-designMode).
            // The outermost host of the chain decides (a nested one does not change the mode).
            let mut host = util::editing_host_of(r, Some(s.node));
            while let Some(outer) = host.and_then(|h| util::editing_host_of(r, super::dom::parent(r, h))) {
                host = Some(outer);
            }
            let plain = !r.js.editing.exec.design_mode && host.and_then(|h| super::dom::attr(r, h, "contenteditable")).is_some_and(|v| v.eq_ignore_ascii_case("plaintext-only"));
            return !(plain && !PLAINTEXT_OK.contains(&c));
        }
        a = super::dom::parent(r, x);
    }
    false
}

/// Commands that stay enabled in a plaintext-only editing host.
const PLAINTEXT_OK: &[&str] = &["delete", "forwarddelete", "inserthtml", "insertlinebreak", "insertparagraph", "inserttext"];

/// https://w3c.github.io/editing/docs/execCommand/#execcommand()
pub fn exec(r: &mut Root, cmd: &str, value: &str) -> bool {
    let Some(c) = canon(cmd) else { return false };
    with_active(r, |r| {
        if !enabled_inner(r, c) {
            return false;
        }
        match c {
            "undo" | "redo" => super::history::step(r, c == "redo"),
            // Settings are not edits.
            "defaultparagraphseparator" | "selectall" | "stylewithcss" | "usecss" => action(r, c, value),
            _ => {
                let typing = c == "inserttext" && r.js.editing.exec.user && !value.trim().is_empty();
                super::history::record(r, typing, |r| action(r, c, value))
            }
        }
    })
}

/// A command's action, with the preservesOverrides wrapper.
pub fn action(r: &mut Root, c: &'static str, value: &str) -> bool {
    if c == "inserttext" {
        insert::before_typing(r);
    }
    if PRESERVES_OVERRIDES.contains(&c) {
        let ov = block::record_current_overrides(r);
        let ret = raw_action(r, c, value);
        if active(r).is_some_and(|(s, e)| s == e) {
            block::restore_states_and_values(r, ov);
        }
        return ret;
    }
    raw_action(r, c, value)
}

fn raw_action(r: &mut Root, c: &'static str, value: &str) -> bool {
    match c {
        "defaultparagraphseparator" => {
            let v = value.to_ascii_lowercase();
            r.js.editing.exec.sep = match v.as_str() {
                "p" => "p",
                "div" => "div",
                _ => return false,
            };
            true
        }
        "selectall" => {
            let body = r.doc.query_selector("body").ok().flatten().or_else(|| r.doc.try_root_element().map(|e| e.id));
            match body {
                Some(b) => {
                    let _ = selection::select_all_children(r, b);
                }
                None => selection::set_range(r, None, 0),
            }
            true
        }
        "stylewithcss" => {
            r.js.editing.exec.css = !value.eq_ignore_ascii_case("false");
            true
        }
        "usecss" => {
            r.js.editing.exec.css = value.eq_ignore_ascii_case("false");
            true
        }
        _ => inline::action(r, c, value).or_else(|| blockcmd::action(r, c, value)).or_else(|| insert::action(r, c, value)).unwrap_or(false),
    }
}

pub fn indeterm(r: &mut Root, cmd: &str) -> bool {
    let Some(c) = canon(cmd) else { return false };
    with_active(r, |r| inline::indeterm(r, c).or_else(|| block::indeterm(r, c)).unwrap_or(false))
}

pub fn state(r: &mut Root, cmd: &str) -> bool {
    let Some(c) = canon(cmd) else { return false };
    with_active(r, |r| state_inner(r, c))
}

pub fn state_inner(r: &mut Root, c: &str) -> bool {
    if c == "stylewithcss" {
        return r.js.editing.exec.css;
    }
    let has_state = inline::activated(c).is_some() || matches!(c, "insertorderedlist" | "insertunorderedlist" | "justifycenter" | "justifyfull" | "justifyleft" | "justifyright");
    if !has_state {
        return false;
    }
    if let Some(v) = state_override(r, c) {
        return v;
    }
    inline::state(r, c).or_else(|| block::state(r, c)).unwrap_or(false)
}

pub fn value(r: &mut Root, cmd: &str) -> String {
    let Some(c) = canon(cmd) else { return String::new() };
    with_active(r, |r| value_inner(r, c))
}

pub fn value_inner(r: &mut Root, c: &str) -> String {
    if c == "defaultparagraphseparator" {
        return r.js.editing.exec.sep.to_string();
    }
    let has_value = matches!(c, "backcolor" | "fontname" | "fontsize" | "forecolor" | "hilitecolor" | "formatblock" | "justifycenter" | "justifyfull" | "justifyleft" | "justifyright");
    if !has_value {
        return String::new();
    }
    if c == "fontsize" {
        if let Some(v) = value_override(r, "fontsize") {
            return inline::legacy_font_size(&v).unwrap_or_default();
        }
    }
    if let Some(v) = value_override(r, c) {
        return v;
    }
    inline::value(r, c).or_else(|| block::value(r, c)).unwrap_or_default()
}

/// Ops 890..=895 (src/editing/mod.rs). Entered only from JS, so no command is running: a
/// panic in an earlier command (a bug) must not leave a stale active range behind.
pub fn native(r: &mut Root, op: i32, cmd: &str, v: &Arg) -> Ret {
    if r.js.editing.exec.depth != 0 {
        r.js.editing.exec.depth = 0;
        r.js.editing.log = None;
        if let Some(a) = r.js.editing.exec.active.take() {
            range::drop_native(r, a);
        }
    }
    let p = r as *mut Root;
    let cmd = cmd.to_string();
    let v = v.str().to_string();
    // SAFETY: p is `r`, only used inside this call; AssertUnwindSafe because a caught panic
    // only leaves the editing state, which the check above resets on the next call.
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(unsafe { &mut *p }, op, &cmd, &v)));
    match res {
        Ok(ret) => ret,
        Err(e) => {
            let msg = e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_default();
            crate::arena::outside(|| log::error!(target: "editing", "{cmd} panicked: {msg}"));
            Ret::Bool(false)
        }
    }
}

fn run(r: &mut Root, op: i32, cmd: &str, v: &str) -> Ret {
    let v = &Arg::Str(v.to_string());
    match op {
        890 => Ret::Bool(exec(r, cmd, v.str())),
        891 => Ret::Bool(enabled(r, cmd)),
        892 => Ret::Bool(indeterm(r, cmd)),
        893 => Ret::Bool(state(r, cmd)),
        894 => Ret::Bool(canon(cmd).is_some()),
        895 => Ret::Str(value(r, cmd)),
        _ => Ret::Num(DomErr::NotSupported as i32 as f64),
    }
}
