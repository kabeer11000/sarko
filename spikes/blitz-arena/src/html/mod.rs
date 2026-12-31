//! HTML semantics that need engine state (stream wpt-html, tasks/wpt-html.md): the popover
//! and dialog state bits behind `:popover-open` / `:modal`, and the DOM hooks (removal,
//! attribute changes) that run the HTML "removing steps" / "attribute change steps" of
//! showing popovers and open dialogs. The algorithms themselves (show popover, hide popover,
//! show a modal dialog, close watchers, light dismiss) are in `html/popover.js`: they fire
//! synchronous, cancelable events between their steps, and events are built in page JS.
//!
//! `forms.rs`: the form control value model (ops 1182-1194); `dates.rs`: its microsyntaxes.
//!
//! Ops 1180..=1199 (CLAUDE.md "Shared registries").

mod dates;
pub(crate) use dates::civil_from_days; // history page day labels (chrome/pages.rs)
pub(crate) mod forms;

use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use blitz_dom::{local_name, NodeId};

/// Per-document state, in the tab arena (jsdom `JsState::html`).
#[derive(Default)]
pub struct State {
    /// Elements popover.js watches (showing popovers, open dialogs). While zero, the DOM
    /// hooks below cost one comparison.
    watched: u32,
    /// Script changed a control since the states were last computed (`sync_states`).
    states_stale: bool,
    /// `change_gen` at the last `sync_states` of the rendering step.
    states_gen: u64,
    /// document.write is inserting its markup (op 1195): scripts it inserts are parser-inserted.
    pub(crate) writing: bool,
    /// The next innerHTML parse is setHTMLUnsafe with runScripts (op 1196): its scripts run.
    pub(crate) run_scripts: bool,
}

pub(crate) fn root<'a>(p: *mut Root) -> &'a mut Root {
    // SAFETY: `p` is the live Root of the document whose op is running (jsdom::native).
    unsafe { &mut *p }
}

/// Ops: 1180 (node, which, on) sets a state bit (0 :popover-open, 1 :modal);
/// 1181 (count) sets how many elements popover.js watches; 1182-1194 forms.rs;
/// 1195 (on) document.write in progress (prelude.js); 1196 (on) setHTMLUnsafe runScripts
/// for the next innerHTML parse (webstd/shadow.js); 1197 (node) marks the scripts under node
/// "already started" (parsed with scripting disabled: Document.parseHTMLUnsafe, platform.js);
/// 1198 (node) an <img>'s currentSrc (blitz-dom sarko_srcset); 1199 (node, bits) form-control
/// pseudo-class states, or (no node) they are stale.
pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let r = root(p);
    match op {
        1180 => {
            if let Some(n) = a.first().and_then(crate::jsdom::id_of) {
                let which = a.get(1).map_or(0, |x| x.int()) as u8;
                r.doc.sarko_set_state(n, which, a.get(2).is_some_and(|x| x.int() != 0));
                r.js.dirty = true;
            }
            Ret::Undef
        }
        1181 => {
            r.js.html.watched = a.first().map_or(0, |x| x.int().max(0)) as u32;
            Ret::Undef
        }
        1182..=1194 => {
            r.js.html.states_stale |= matches!(op, 1183 | 1188 | 1189 | 1191 | 1194);
            forms::native(p, op, a)
        }
        1199 => {
            match a.first().and_then(crate::jsdom::id_of) {
                Some(n) => r.doc.sarko_set_control_states(n, a.get(1).map_or(0, |x| x.int()) as u32),
                None => r.js.html.states_stale = true,
            }
            r.js.dirty = true;
            Ret::Undef
        }
        1195 => {
            r.js.html.writing = a.first().is_some_and(|x| x.int() != 0);
            Ret::Undef
        }
        1196 => {
            r.js.html.run_scripts = a.first().is_some_and(|x| x.int() != 0);
            Ret::Undef
        }
        1197 => {
            if let Some(n) = a.first().and_then(crate::jsdom::id_of) {
                crate::jsdom::mark_scripts_started(r, n);
            }
            Ret::Undef
        }
        1198 => Ret::Str(a.first().and_then(crate::jsdom::id_of).map_or_else(String::new, |n| r.doc.sarko_current_src(n).to_string())),
        _ => Ret::Undef,
    }
}

/// Form-control pseudo-class states (:valid, :in-range, :placeholder-shown, ...) are computed
/// by forms.js (`__sarko_states`) on demand: here, for every control of the document and, when
/// `node` is detached, of its tree.
pub(crate) fn sync_states(r: &mut Root, node: Option<NodeId>) {
    if r.js.has_ctx() {
        let id = node.map_or(-1.0, |n| crate::jsdom::to_js(n));
        js::call(r.js.ctx as *mut js::Context, "__sarko_html_hook", id, Some("states"));
    }
}

/// Before a selector is matched: sync the states if it can see them.
pub(crate) fn before_selector(r: &mut Root, selectors: &str, node: NodeId) {
    if ["valid", "-range", "indeterminate", "placeholder-shown"].iter().any(|k| selectors.contains(k)) {
        sync_states(r, Some(node));
    }
}

/// Before computed style and in the rendering step: sync the states if a style rule uses them
/// and something changed since the last time.
pub(crate) fn before_style(r: &mut Root) {
    if !r.doc.sarko_styles_use_control_states() || !(r.js.html.states_stale || r.js.html.states_gen != r.doc.change_gen()) {
        return;
    }
    r.js.html.states_stale = false;
    sync_states(r, None);
    r.js.html.states_gen = r.doc.change_gen();
}

/// After a node left or entered the tree (jsdom::remove_child / insert_children): popover.js
/// runs the removing steps of watched elements that are no longer connected and the insertion
/// steps of open dialogs that are connected again.
pub(crate) fn tree_changed(r: &mut Root) {
    if r.js.html.watched > 0 && r.js.has_ctx() {
        js::call(r.js.ctx as *mut js::Context, "__sarko_html_hook", 0.0, None);
    }
}

/// What `before_attr` saw before an attribute change, for `attr_changed`.
pub(crate) enum Pending {
    /// popover.js runs the steps; whether the attribute existed before.
    Js(bool),
    /// An input's type changes: its type state before (forms.rs runs the type change steps).
    Type(&'static str),
}

/// Before attribute `name` of element `n` changes (set or removed): what the change needs,
/// if anything: popover.js for the popover attribute of a watched element, `open` of a
/// dialog or details and `name` of a details; forms.rs for `type` of an input. Pass the
/// result to `attr_changed` after the change. One length comparison for other attributes.
pub(crate) fn before_attr(r: &Root, n: NodeId, name: &str) -> Option<Pending> {
    let tag = || r.doc.get_node(n).and_then(|x| x.element_data()).map(|e| e.name.local.clone());
    let js = match name.len() {
        7 if name.eq_ignore_ascii_case("popover") => r.js.html.watched > 0,
        4 if name.eq_ignore_ascii_case("type") => {
            let e = r.doc.get_node(n).and_then(|x| x.element_data()).filter(|e| e.name.local == local_name!("input"))?;
            return Some(Pending::Type(forms::input_type(e)));
        }
        4 if name.eq_ignore_ascii_case("open") || name.eq_ignore_ascii_case("name") => {
            matches!(tag(), Some(t) if t == local_name!("details") || (t == local_name!("dialog") && name.eq_ignore_ascii_case("open")))
        }
        _ => false,
    };
    (js && r.js.has_ctx()).then(|| Pending::Js(crate::jsdom::find_attr(&r.doc, n, name).is_some()))
}

/// After the change `before_attr` saw.
pub(crate) fn attr_changed(r: &mut Root, n: NodeId, name: &str, pending: Option<Pending>) {
    if name.eq_ignore_ascii_case("width") || name.eq_ignore_ascii_case("height") {
        crate::gpu::size_changed(r);
    }
    match pending {
        None => {}
        Some(Pending::Type(old)) => forms::type_changed(r, n, old),
        Some(Pending::Js(had)) => {
            let arg = format!("{}:{}", name.to_ascii_lowercase(), had as u8);
            js::call(r.js.ctx as *mut js::Context, "__sarko_html_hook", n.as_u64() as f64, Some(&arg));
        }
    }
}
