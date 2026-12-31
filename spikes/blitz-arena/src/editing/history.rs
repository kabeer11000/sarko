//! Undo / redo of contenteditable and designMode edits. A step is the mutation records of one
//! command (hooks::Record); undoing applies their inverses with the log on, and the records that
//! makes are the redo step. Text controls have their own history (forms).

use super::dom::{self, N};
use super::hooks::Record;
use super::range::Bp;
use super::selection;
use crate::engine::Root;

/// ponytail: a fixed number of steps; removed nodes and old text stay in the tab until then.
const MAX: usize = 200;

/// The selection's boundary points and direction.
type Sel = Option<(Bp, Bp, u8)>;

struct Step {
    records: Vec<Record>,
    before: Sel,
    after: Sel,
    /// User typing: the next character typed where this one ended joins the step.
    typing: bool,
}

#[derive(Default)]
pub struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
}

impl History {
    pub fn can(&self, redo: bool) -> bool {
        !if redo { &self.redo } else { &self.undo }.is_empty()
    }
}

fn sel(r: &Root) -> Sel {
    selection::range_of(r).map(|(s, e)| (s, e, r.js.editing.sel.dir))
}

/// Run `edit` as one undo step (nothing is recorded when it changes nothing). `typing`: a
/// typed character other than white space.
pub fn record<T>(r: &mut Root, typing: bool, edit: impl FnOnce(&mut Root) -> T) -> T {
    let before = sel(r);
    // A MutationObserver already logs (op 898): its log stays, this step copies its part.
    let observed = r.js.editing.log.is_some();
    let start = r.js.editing.log.get_or_insert_with(Vec::new).len();
    let out = edit(r);
    let records: Vec<Record> = match r.js.editing.log.as_mut() {
        Some(log) if observed => log[start.min(log.len())..].to_vec(),
        _ => r.js.editing.log.take().unwrap_or_default(),
    };
    if records.is_empty() {
        return out;
    }
    let after = sel(r);
    let h = &mut r.js.editing.history;
    h.redo.clear();
    match h.undo.last_mut() {
        Some(last) if typing && last.typing && last.after == before => {
            // The first old value of a text node is the one undo ends with: drop later ones.
            for c in records {
                if c.kind != 2 || !last.records.iter().any(|o| o.kind == 2 && o.target == c.target) {
                    last.records.push(c);
                }
            }
            last.after = after;
        }
        _ => {
            h.undo.push(Step { records, before, after, typing });
            if h.undo.len() > MAX {
                h.undo.remove(0);
            }
        }
    }
    out
}

/// Script replaced what the step made (an editor that re-rendered): undoing it would put old
/// nodes into the new content.
fn stale(r: &Root, s: &Step) -> bool {
    let live = |n: N| dom::exists(r, n) && selection::in_doc(r, n);
    let mut made = s.records.iter().filter_map(|c| match c.kind {
        1 => c.node,
        2 => Some(c.target),
        _ => None,
    });
    match made.next() {
        Some(n) => !live(n) && !made.any(live),
        None => !s.records.iter().any(|c| live(c.target)),
    }
}

/// Undo (or redo) the last step. False when there is none or it no longer applies.
pub fn step(r: &mut Root, redo: bool) -> bool {
    let h = &mut r.js.editing.history;
    let Some(s) = (if redo { h.redo.pop() } else { h.undo.pop() }) else { return false };
    if stale(r, &s) {
        return false;
    }
    let observed = r.js.editing.log.is_some();
    let start = r.js.editing.log.get_or_insert_with(Vec::new).len();
    for c in s.records.iter().rev() {
        revert(r, c);
    }
    let records: Vec<Record> = match r.js.editing.log.as_mut() {
        Some(log) if observed => log[start.min(log.len())..].to_vec(),
        _ => r.js.editing.log.take().unwrap_or_default(),
    };
    if let Some((a, b, dir)) = s.before {
        if valid(r, a) && valid(r, b) {
            selection::set_points(r, a, b, dir);
        }
    }
    let back = Step { records, before: s.after, after: s.before, typing: false };
    let h = &mut r.js.editing.history;
    if redo { &mut h.undo } else { &mut h.redo }.push(back);
    true
}

fn valid(r: &Root, p: Bp) -> bool {
    dom::exists(r, p.node) && selection::in_doc(r, p.node) && p.off <= dom::length(r, p.node)
}

/// Apply the inverse of one record. Script may have changed the tree since: a node that is gone
/// or has moved elsewhere is left alone.
fn revert(r: &mut Root, c: &Record) {
    let at = |r: &Root, n: Option<N>| n.filter(|&n| dom::exists(r, n) && dom::parent(r, n) == Some(c.target));
    if !dom::exists(r, c.target) {
        return;
    }
    match (c.kind, c.node) {
        (1, Some(n)) => {
            if at(r, Some(n)).is_some() {
                dom::remove(r, n);
            }
        }
        (0, Some(n)) => {
            if dom::exists(r, n) && !dom::is_inclusive_ancestor(r, n, c.target) {
                let next = at(r, c.next);
                dom::insert_before(r, c.target, n, next);
            }
        }
        (2, _) => {
            if let Some(old) = &c.old {
                dom::set_data(r, c.target, old);
            }
        }
        (3, _) => match &c.old {
            Some(v) => dom::set_attr(r, c.target, &c.text, v),
            None => dom::remove_attr(r, c.target, &c.text),
        },
        _ => {}
    }
}
