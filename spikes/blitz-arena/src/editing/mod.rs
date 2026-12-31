//! Editing stream (tasks/editing.md): DOM ranges, the Selection API and the Editing APIs
//! (execCommand / queryCommand*), natively over the tab's Blitz document. All state lives in
//! `JsState::editing`, inside the tab arena, so it hibernates with the page.
//!
//! Native ops 850..=899 (JS side: webstd/selection.js). Node ids are JS ids (0 = document);
//! DOMException results are codes <= -100 (dom::DomErr).
//!   850 range new            851 range release (JS object gone)   852 range get -> [sn,so,en,eo]
//!   853 setStart/End(id, end?, node, off)   854 set{Start,End}{Before,After}(id, mode, node)
//!   855 collapse(id, toStart) 856 selectNode[Contents](id, node, contents)
//!   857 compareBoundaryPoints(id, how, other)  858 comparePoint  859 isPointInRange
//!   860 intersectsNode       861 toString     862 deleteContents  863 extractContents
//!   864 cloneContents        865 insertNode   866 surroundContents 867 cloneRange
//!   868 mark JS-owned (a Range object for a native slot)
//!   869 substringData(node, off, count)  870 replaceData(node, off, count, data)
//!   871 splitText(node, off) 872 normalize(node)
//!   873 selection get -> [range id or -1, dir, version]   874 addRange  875 removeRange
//!   876 removeAllRanges      877 collapse(node|-1, off)   878 extend(node, off)
//!   879 setBaseAndExtent     880 selectAllChildren   881 deleteFromDocument
//!   882 modify(alter, dir, granularity)  883 toString  884 collapseToStart/End(end?)
//!   885 containsNode(node, partial)
//!   890 execCommand(cmd, value) 891 queryCommandEnabled 892 Indeterm 893 State
//!   894 Supported 895 Value
//!   898 mutation log(mode, i): 0 start, 1 -> [kind,target,node,prev,next]*, 2 old value i,
//!       3 attribute name i, 4 stop
//!   896 clipboard read(script?, origin) -> text or null  897 clipboard write(script?, origin, text)
//!   899 designMode(on?)

pub mod caret;
pub mod dom;
pub mod exec;
pub mod history;
pub mod hooks;
pub mod range;
pub mod selection;

use crate::engine::Root;
use crate::js::{Arg, Ret};
use dom::{DomErr, N, Res};
use blitz_dom::NodeId;

#[derive(Default)]
pub struct State {
    pub ranges: range::Ranges,
    pub sel: selection::Selection,
    /// Bumped whenever the selection (or a live range boundary) changes: selectionchange.
    pub sel_version: u64,
    pub exec: exec::ExecState,
    /// The selection version and focus Blitz's highlight/caret last mirrored (caret.rs).
    pub painted: u64,
    pub painted_focus: Option<NodeId>,
    /// Mutations of the native edit in progress, for MutationObservers (op 898).
    pub log: Option<Vec<hooks::Record>>,
    pub history: history::History,
}

fn root<'a>(p: *mut Root) -> &'a mut Root {
    // SAFETY: p is the live root of the arena the calling page runs in (engine contract).
    unsafe { &mut *p }
}

fn node(r: &Root, a: &Arg) -> Option<N> {
    let n = match a {
        Arg::Num(n) if *n == 0.0 => r.doc.root_node().id,
        Arg::Num(n) if *n > 0.0 => NodeId::from_u64(*n as u64),
        _ => return None,
    };
    dom::exists(r, n).then_some(n)
}

/// Op 896: the system clipboard's text (user paste, or `script` reads asking the policy:
/// "clipboard-read", default deny). The clipboard is outside the arena; the text is copied in.
// ponytail: the policy is asked with tab 0 (no tab id reaches native ops); origin decides.
fn clipboard_read(script: bool, origin: &str) -> Ret {
    if script && crate::api::policy::permission(0, origin, "clipboard-read") != Some(true) {
        return Ret::Null;
    }
    match crate::arena::outside(crate::input::clip_get) {
        Some(t) => Ret::Str(String::from(t.as_str())),
        None => Ret::Null,
    }
}

/// Op 897: write text to the system clipboard (script writes unless the policy denies
/// "clipboard-write").
fn clipboard_write(script: bool, origin: &str, text: &str) -> bool {
    if script && crate::api::policy::permission(0, origin, "clipboard-write") == Some(false) {
        return false;
    }
    crate::arena::outside(|| crate::input::clip_set(text));
    true
}

pub fn jid(r: &Root, n: N) -> f64 {
    if n == r.doc.root_node().id { 0.0 } else { n.as_u64() as f64 }
}

fn unit(v: Res<()>) -> Ret {
    match v {
        Ok(()) => Ret::Num(0.0),
        Err(e) => Ret::Num(e as i32 as f64),
    }
}

fn num(v: Res<f64>) -> Ret {
    match v {
        Ok(x) => Ret::Num(x),
        Err(e) => Ret::Num(e as i32 as f64),
    }
}

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let out = dispatch(p, op, a);
    if matches!(op, 853..=856) {
        let id = a.first().map_or(0, |x| x.int().max(0) as usize);
        selection::check_root(root(p), id);
    }
    out
}

fn dispatch(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let r = root(p);
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let id = arg(0).int().max(0) as usize;
    let has = |r: &Root| r.js.editing.ranges.get(id).is_some();
    let off = |i: usize| arg(i).num().max(0.0) as usize;
    match op {
        850 => {
            let d = range::bp(r.doc.root_node().id, 0);
            let id = r.js.editing.ranges.add(d, d);
            r.js.editing.ranges.get_mut(id).unwrap().js = true;
            Ret::Num(id as f64)
        }
        851 => {
            if let Some(l) = r.js.editing.ranges.get_mut(id) {
                l.js = false;
            }
            r.js.editing.ranges.release(id);
            Ret::Undef
        }
        852 => match range::get(r, id) {
            Some((s, e)) => Ret::List(vec![jid(r, s.node), s.off as f64, jid(r, e.node), e.off as f64]),
            None => Ret::List(vec![0.0; 4]),
        },
        853 => match node(r, arg(2)) {
            Some(n) if has(r) => unit(range::set_bp(r, id, arg(1).int() == 0, n, off(3))),
            _ => Ret::Num(DomErr::InvalidNodeType as i32 as f64),
        },
        854 => match node(r, arg(2)) {
            Some(n) if has(r) => unit(range::set_around(r, id, arg(1).int(), n)),
            _ => Ret::Num(DomErr::InvalidNodeType as i32 as f64),
        },
        855 => {
            if has(r) {
                range::collapse(r, id, arg(1).int() != 0);
            }
            Ret::Undef
        }
        856 => match node(r, arg(1)) {
            Some(n) if has(r) => unit(range::select(r, id, n, arg(2).int() != 0)),
            _ => Ret::Num(DomErr::InvalidNodeType as i32 as f64),
        },
        857 => num(range::compare_points(r, id, arg(1).int(), arg(2).int().max(0) as usize).map(|v| v as f64)),
        858 => match node(r, arg(1)) {
            Some(n) => num(range::compare_point(r, id, n, off(2)).map(|v| v as f64)),
            None => Ret::Num(DomErr::WrongDocument as i32 as f64),
        },
        859 => match node(r, arg(1)) {
            Some(n) => num(range::is_point_in(r, id, n, off(2)).map(|v| v as i32 as f64)),
            None => Ret::Num(0.0),
        },
        860 => Ret::Bool(node(r, arg(1)).is_some_and(|n| range::intersects(r, id, n))),
        861 => match range::get(r, id) {
            Some((s, e)) => Ret::Str(range::to_string(r, s, e)),
            None => Ret::Str(String::new()),
        },
        862 => unit(range::delete_contents(r, id)),
        863 | 864 => num(range::extract(r, id, op == 864).map(|f| jid(r, f))),
        865 => match node(r, arg(1)) {
            Some(n) => unit(range::insert_node(r, id, n)),
            None => Ret::Num(DomErr::HierarchyRequest as i32 as f64),
        },
        866 => match node(r, arg(1)) {
            Some(n) => unit(range::surround(r, id, n)),
            None => Ret::Num(DomErr::InvalidNodeType as i32 as f64),
        },
        867 => {
            let (s, e) = range::get(r, id).unwrap_or((range::bp(r.doc.root_node().id, 0), range::bp(r.doc.root_node().id, 0)));
            let c = r.js.editing.ranges.add(s, e);
            r.js.editing.ranges.get_mut(c).unwrap().js = true;
            Ret::Num(c as f64)
        }
        868 => {
            if let Some(l) = r.js.editing.ranges.get_mut(id) {
                l.js = true;
            }
            Ret::Undef
        }
        869 => match node(r, arg(0)) {
            Some(n) => {
                let len = dom::length(r, n);
                let o = off(1);
                if o > len {
                    return Ret::Num(DomErr::IndexSize as i32 as f64);
                }
                let end = o.saturating_add(off(2)).min(len);
                Ret::Str(dom::sub16(dom::data(r, n), o, end).to_string())
            }
            None => Ret::Str(String::new()),
        },
        870 => match node(r, arg(0)) {
            Some(n) => unit(dom::replace_data(r, n, off(1), off(2), arg(3).str())),
            None => Ret::Num(0.0),
        },
        871 => match node(r, arg(0)) {
            Some(n) => num(dom::split_text(r, n, off(1)).map(|t| jid(r, t))),
            None => Ret::Num(-1.0),
        },
        872 => {
            if let Some(n) = node(r, arg(0)) {
                dom::normalize(r, n);
            }
            Ret::Undef
        }
        873 => {
            let s = r.js.editing.sel;
            Ret::List(vec![s.range.map_or(-1.0, |i| i as f64), s.dir as f64, r.js.editing.sel_version as f64])
        }
        874 => {
            if has(r) {
                selection::add_range(r, id);
            }
            Ret::Num(0.0)
        }
        875 => unit(selection::remove_range(r, id)),
        876 => {
            selection::set_range(r, None, 0);
            Ret::Num(0.0)
        }
        877 => match node(r, arg(0)) {
            Some(n) => unit(selection::collapse(r, Some(n), off(1))),
            None if arg(0).num() < 0.0 => unit(selection::collapse(r, None, 0)),
            None => Ret::Num(0.0),
        },
        878 => match node(r, arg(0)) {
            Some(n) => unit(selection::extend(r, n, off(1))),
            None => Ret::Num(0.0),
        },
        879 => match (node(r, arg(0)), node(r, arg(2))) {
            (Some(an), Some(f)) => unit(selection::set_base_and_extent(r, an, off(1), f, off(3))),
            _ => Ret::Num(0.0),
        },
        880 => match node(r, arg(0)) {
            Some(n) => unit(selection::select_all_children(r, n)),
            None => Ret::Num(0.0),
        },
        881 => unit(selection::delete_from_document(r)),
        882 => {
            selection::modify(r, arg(0).str(), arg(1).str(), arg(2).str());
            Ret::Num(0.0)
        }
        883 => Ret::Str(selection::range_of(r).map(|(s, e)| range::to_string(r, s, e)).unwrap_or_default()),
        884 => unit(selection::collapse_to(r, arg(0).int() != 0)),
        885 => Ret::Bool(node(r, arg(0)).is_some_and(|n| selection::contains_node(r, n, arg(1).int() != 0))),
        890..=895 => {
            // A key press (selection.js userEdit), not a script's execCommand.
            r.js.editing.exec.user = op == 890 && arg(2).num() == 1.0;
            exec::native(r, op, arg(0).str(), arg(1))
        }
        896 => clipboard_read(arg(0).num() == 1.0, arg(1).str()),
        897 => Ret::Bool(clipboard_write(arg(0).num() == 1.0, arg(1).str(), arg(2).str())),
        898 => hooks::log_op(r, arg(0).int() as i32, arg(1).int().max(0) as usize),
        899 => {
            r.js.editing.exec.design_mode = arg(0).num() == 1.0;
            Ret::Num(0.0)
        }
        _ => Ret::Throw(format!("unknown native op {op}")),
    }
}
