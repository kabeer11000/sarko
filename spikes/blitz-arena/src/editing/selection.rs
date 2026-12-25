//! The document's selection (Selection API): at most one live range plus a direction.
//! https://w3c.github.io/selection-api/#selection-interface

use super::dom::{self, DomErr, Kind, N, Res};
use super::range::{self, Bp, bp};
use crate::engine::Root;
use std::cmp::Ordering;

#[derive(Default, Clone, Copy)]
pub struct Selection {
    /// Live range slot, if the selection is not empty.
    pub range: Option<usize>,
    /// 0 directionless, 1 forwards, 2 backwards.
    pub dir: u8,
}

pub fn range_of(r: &Root) -> Option<(Bp, Bp)> {
    range::get(r, r.js.editing.sel.range?)
}

/// (anchor, focus).
pub fn anchor_focus(r: &Root) -> Option<(Bp, Bp)> {
    let (s, e) = range_of(r)?;
    Some(if r.js.editing.sel.dir == 2 { (e, s) } else { (s, e) })
}

fn doc_root(r: &Root) -> N {
    r.doc.root_node().id
}

/// The node is in this document's tree (selections only hold ranges rooted at the document).
pub fn in_doc(r: &Root, n: N) -> bool {
    // Shadow-including (Selection API): a caret inside a shadow tree is in the document.
    // Without the host walk collapse() there silently did nothing (code editors in components).
    let mut top = dom::root_of(r, n);
    while let Some(&host) = r.js.shadow.hosts.get(&top.as_u64()) {
        top = dom::root_of(r, blitz_dom::NodeId::from_u64(host));
    }
    top == doc_root(r)
}

/// Make `id` (an existing slot) the selection's range.
pub fn set_range(r: &mut Root, id: Option<usize>, dir: u8) {
    let old = r.js.editing.sel.range;
    if let Some(i) = id {
        if let Some(l) = r.js.editing.ranges.get_mut(i) {
            l.sel = true;
        }
    }
    if let Some(o) = old.filter(|&o| Some(o) != id) {
        if let Some(l) = r.js.editing.ranges.get_mut(o) {
            l.sel = false;
        }
        r.js.editing.ranges.release(o);
    }
    r.js.editing.sel = Selection { range: id, dir };
    r.js.editing.sel_version += 1;
}

/// Replace the selection with a new range (s, e).
pub fn set_points(r: &mut Root, s: Bp, e: Bp, dir: u8) {
    // Same points and direction: a new range object per spec, but no selectionchange.
    let same = range_of(r) == Some((s, e)) && r.js.editing.sel.dir == dir;
    let v = r.js.editing.sel_version;
    let id = r.js.editing.ranges.add(s, e);
    set_range(r, Some(id), dir);
    if same {
        r.js.editing.sel_version = v;
    }
}

/// A live range change moved the selection's range out of the document: the selection
/// drops it (https://w3c.github.io/selection-api/#selection-interface, "associated").
pub fn check_root(r: &mut Root, id: usize) {
    if r.js.editing.sel.range == Some(id) && range::get(r, id).is_some_and(|(s, e)| !in_doc(r, s.node) || !in_doc(r, e.node)) {
        set_range(r, None, 0);
    }
}

pub fn collapse(r: &mut Root, node: Option<N>, off: usize) -> Res<()> {
    let Some(node) = node else {
        set_range(r, None, 0);
        return Ok(());
    };
    if off > dom::length(r, node) {
        return Err(DomErr::IndexSize);
    }
    if !in_doc(r, node) {
        return Ok(());
    }
    set_points(r, bp(node, off), bp(node, off), 1);
    Ok(())
}

pub fn collapse_to(r: &mut Root, end: bool) -> Res<()> {
    let (s, e) = range_of(r).ok_or(DomErr::InvalidState)?;
    let p = if end { e } else { s };
    set_points(r, p, p, 1);
    Ok(())
}

pub fn extend(r: &mut Root, node: N, off: usize) -> Res<()> {
    if !in_doc(r, node) {
        return Ok(());
    }
    let (anchor, _) = anchor_focus(r).ok_or(DomErr::InvalidState)?;
    if off > dom::length(r, node) {
        return Err(DomErr::IndexSize);
    }
    let focus = bp(node, off);
    if dom::root_of(r, node) != dom::root_of(r, anchor.node) {
        set_points(r, focus, focus, 1);
        return Ok(());
    }
    if range::cmp(r, anchor, focus) != Ordering::Greater {
        set_points(r, anchor, focus, 1);
    } else {
        set_points(r, focus, anchor, 2);
    }
    Ok(())
}

pub fn set_base_and_extent(r: &mut Root, a: N, ao: usize, f: N, fo: usize) -> Res<()> {
    if ao > dom::length(r, a) || fo > dom::length(r, f) {
        return Err(DomErr::IndexSize);
    }
    if !in_doc(r, a) || !in_doc(r, f) {
        return Ok(());
    }
    let (anchor, focus) = (bp(a, ao), bp(f, fo));
    if range::cmp(r, anchor, focus) == Ordering::Greater {
        set_points(r, focus, anchor, 2);
    } else {
        set_points(r, anchor, focus, 1);
    }
    Ok(())
}

pub fn select_all_children(r: &mut Root, node: N) -> Res<()> {
    if !in_doc(r, node) {
        return Ok(());
    }
    let n = dom::child_count(r, node);
    set_points(r, bp(node, 0), bp(node, n), 1);
    Ok(())
}

pub fn add_range(r: &mut Root, id: usize) {
    if r.js.editing.sel.range.is_some() {
        return;
    }
    let Some((s, _)) = range::get(r, id) else { return };
    if !in_doc(r, s.node) {
        return;
    }
    set_range(r, Some(id), 1);
}

pub fn remove_range(r: &mut Root, id: usize) -> Res<()> {
    if r.js.editing.sel.range != Some(id) {
        return Err(DomErr::NotFound);
    }
    set_range(r, None, 0);
    Ok(())
}

pub fn contains_node(r: &Root, node: N, partial: bool) -> bool {
    let Some((s, e)) = range_of(r) else { return false };
    if !in_doc(r, node) {
        return false;
    }
    let (first, last) = (bp(node, 0), bp(node, dom::length(r, node)));
    if partial {
        range::cmp(r, s, last) != Ordering::Greater && range::cmp(r, e, first) != Ordering::Less
    } else {
        range::cmp(r, s, first) != Ordering::Greater && range::cmp(r, e, last) != Ordering::Less
    }
}

pub fn delete_from_document(r: &mut Root) -> Res<()> {
    match r.js.editing.sel.range {
        Some(id) => range::delete_contents(r, id),
        None => Ok(()),
    }
}

/// modify(alter, direction, granularity). Moves by characters (code points) or words over
/// the DOM text; other granularities act like their nearest DOM equivalent.
// ponytail: no layout-aware movement (lines, bidi, visual order); needs caret positions from
// Blitz's inline layout.
pub fn modify(r: &mut Root, alter: &str, direction: &str, gran: &str) {
    let Some((anchor, focus)) = anchor_focus(r) else { return };
    let (extend, fwd) = (alter.eq_ignore_ascii_case("extend"), matches!(direction.to_ascii_lowercase().as_str(), "forward" | "right"));
    if !extend && !alter.eq_ignore_ascii_case("move") {
        return;
    }
    let mut p = focus;
    match gran.to_ascii_lowercase().as_str() {
        "character" => p = step_char(r, p, fwd).unwrap_or(p),
        "word" => {
            // Skip non-word characters, then the word.
            let word = |c: char| c.is_alphanumeric() || c == '_';
            let mut seen = false;
            while let Some((q, c)) = char_at(r, p, fwd) {
                if word(c) {
                    seen = true;
                } else if seen {
                    break;
                }
                p = q;
            }
        }
        "lineboundary" | "line" | "paragraph" | "paragraphboundary" | "sentence" | "sentenceboundary" | "documentboundary" => {
            while let Some(q) = step_char(r, p, fwd) {
                p = q;
            }
        }
        _ => return,
    }
    if extend {
        let _ = set_base_and_extent(r, anchor.node, anchor.off, p.node, p.off);
    } else {
        set_points(r, p, p, 1);
    }
}

/// The text position one code point from `p` and the character crossed.
fn char_at(r: &Root, p: Bp, fwd: bool) -> Option<(Bp, char)> {
    let (t, off) = text_pos(r, p, fwd)?;
    let d = dom::data(r, t);
    if fwd {
        let c = d[dom::byte_of(d, off)..].chars().next()?;
        Some((bp(t, off + c.len_utf16()), c))
    } else {
        let c = d[..dom::byte_of(d, off)].chars().next_back()?;
        Some((bp(t, off - c.len_utf16()), c))
    }
}

fn step_char(r: &Root, p: Bp, fwd: bool) -> Option<Bp> {
    char_at(r, p, fwd).map(|(q, _)| q)
}

/// The text node and offset that has a character next to `p` in the given direction.
fn text_pos(r: &Root, p: Bp, fwd: bool) -> Option<(N, usize)> {
    if dom::is_text(r, p.node) {
        let len = dom::length(r, p.node);
        if (fwd && p.off < len) || (!fwd && p.off > 0) {
            return Some((p.node, p.off));
        }
    }
    // Walk text nodes in tree order from p.
    let mut n = if dom::is_text(r, p.node) || dom::kind(r, p.node) == Kind::Comment {
        p.node
    } else if fwd {
        match dom::child_at(r, p.node, p.off) {
            Some(c) => dom::preceding(r, c).unwrap_or(c),
            None => p.node,
        }
    } else {
        dom::child_at(r, p.node, p.off).unwrap_or_else(|| dom::following(r, p.node, true).unwrap_or(p.node))
    };
    let root = dom::root_of(r, p.node);
    loop {
        n = if fwd { dom::following(r, n, false)? } else { dom::preceding(r, n)? };
        if n == root {
            return None;
        }
        if dom::is_text(r, n) && dom::length(r, n) > 0 {
            return Some((n, if fwd { 0 } else { dom::length(r, n) }));
        }
    }
}
