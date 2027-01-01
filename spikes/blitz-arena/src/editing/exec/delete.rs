//! Deleting the selection, canonical whitespace, and the delete/forwardDelete commands.
//! Insertion commands live in insert.rs.
//! https://w3c.github.io/editing/docs/execCommand/#deleting-the-selection

use super::super::dom::{self, Kind, N};
use super::super::range::{self, bp};
use super::block::*;
use super::blockcmd::{fix_disallowed_ancestors, normalize_sublists, outdent_node};
use super::inline::{record_values, restore_values};
use super::util::*;
use super::join;
use super::{active, collapse_both, set_both};
use crate::engine::Root;
use std::cmp::Ordering;

const NBSP: char = '\u{a0}';

/// The UTF-16 unit at `off` in a Text node, as a char (None past the end).
fn ch(r: &Root, n: N, off: usize) -> Option<char> {
    let d = dom::data(r, n);
    d[dom::byte_of(d, off)..].chars().next()
}

pub(super) fn pre(r: &mut Root, text: N) -> bool {
    let p = dom::parent(r, text);
    // The values that keep spaces (pre-line collapses them).
    p.is_some_and(|p| matches!(dom::computed(r, p, "white-space").as_str(), "pre" | "pre-wrap" | "break-spaces"))
}

/// https://w3c.github.io/editing/docs/execCommand/#canonical-space-sequence, as Blink and
/// Gecko generate it rather than the spec's table: NBSP and space alternate starting with an
/// NBSP, a lone space between visible characters stays ASCII, and a sequence that ends a line
/// ends with an NBSP (WPT editing/whitespaces/chrome-compat; editing/run/ accepts both forms).
fn canonical_space_sequence(n: usize, nb_start: bool, nb_end: bool) -> String {
    if n == 1 && !nb_start && !nb_end {
        return " ".into();
    }
    let mut v: Vec<char> = (0..n).map(|i| if i % 2 == 0 { NBSP } else { ' ' }).collect();
    if nb_end && v.last() == Some(&' ') {
        *v.last_mut().unwrap() = NBSP;
    }
    v.into_iter().collect()
}

/// https://w3c.github.io/editing/docs/execCommand/#canonicalize-whitespace
pub fn canonicalize_whitespace(r: &mut Root, node: N, offset: usize, fix_collapsed: bool) {
    if !is_editable(r, Some(node)) && !is_editing_host(r, Some(node)) {
        return;
    }
    let (mut sn, mut so) = (node, offset);
    loop {
        let prev = so.checked_sub(1).and_then(|i| dom::child_at(r, sn, i));
        if prev.is_some() && in_same_editing_host(r, Some(sn), prev) {
            sn = prev.unwrap();
            so = dom::length(r, sn);
        } else if so == 0 && !follows_line_break(r, sn) && in_same_editing_host(r, Some(sn), dom::parent(r, sn)) {
            so = dom::index(r, sn);
            sn = dom::parent(r, sn).unwrap();
        } else if dom::is_text(r, sn) && !pre(r, sn) && so != 0 && matches!(ch(r, sn, so - 1), Some(' ' | NBSP)) {
            so -= 1;
        } else {
            break;
        }
    }
    let (mut en, mut eo) = (sn, so);
    let mut length = 0usize;
    let mut collapse_spaces = so == 0 && follows_line_break(r, sn);
    loop {
        let next = dom::child_at(r, en, eo);
        if next.is_some() && in_same_editing_host(r, Some(en), next) {
            en = next.unwrap();
            eo = 0;
        } else if eo == dom::length(r, en) && !precedes_line_break(r, en) && in_same_editing_host(r, Some(en), dom::parent(r, en)) {
            eo = 1 + dom::index(r, en);
            en = dom::parent(r, en).unwrap();
        } else if dom::is_text(r, en) && !pre(r, en) && eo != dom::length(r, en) && matches!(ch(r, en, eo), Some(' ' | NBSP)) {
            if fix_collapsed && collapse_spaces && ch(r, en, eo) == Some(' ') {
                let _ = dom::replace_data(r, en, eo, 1, "");
                continue;
            }
            collapse_spaces = ch(r, en, eo) == Some(' ');
            eo += 1;
            length += 1;
        } else {
            break;
        }
    }
    if fix_collapsed {
        while range::cmp(r, bp(sn, so), bp(en, eo)) == Ordering::Less {
            let prev = eo.checked_sub(1).and_then(|i| dom::child_at(r, en, i));
            if prev.is_some() && in_same_editing_host(r, Some(en), prev) {
                en = prev.unwrap();
                eo = dom::length(r, en);
            } else if eo == 0 && in_same_editing_host(r, Some(en), dom::parent(r, en)) {
                eo = dom::index(r, en);
                en = dom::parent(r, en).unwrap();
            } else if dom::is_text(r, en) && !pre(r, en) && eo == dom::length(r, en) && dom::data(r, en).ends_with(' ') && precedes_line_break(r, en) {
                eo -= 1;
                length = length.saturating_sub(1);
                let _ = dom::replace_data(r, en, eo, 1, "");
            } else {
                break;
            }
        }
    }
    let nb_start = so == 0 && follows_line_break(r, sn);
    let nb_end = eo == dom::length(r, en) && precedes_line_break(r, en);
    let mut repl: Vec<char> = canonical_space_sequence(length, nb_start, nb_end).chars().collect();
    let mut guard = 0;
    while range::cmp(r, bp(sn, so), bp(en, eo)) == Ordering::Less {
        guard += 1;
        if guard > 100_000 {
            break;
        }
        if so < dom::child_count(r, sn) {
            sn = dom::child_at(r, sn, so).unwrap();
            so = 0;
        } else if !dom::is_text(r, sn) || so == dom::length(r, sn) {
            let Some(p) = dom::parent(r, sn) else { break };
            so = 1 + dom::index(r, sn);
            sn = p;
        } else {
            if repl.is_empty() {
                break;
            }
            let el = repl.remove(0);
            if Some(el) != ch(r, sn, so) {
                let mut b = [0u8; 4];
                let _ = dom::replace_data(r, sn, so, 0, el.encode_utf8(&mut b));
                let _ = dom::replace_data(r, sn, so + 1, 1, "");
            }
            so += 1;
        }
    }
}

#[derive(Clone, Copy)]
pub struct Flags {
    pub block_merging: bool,
    pub strip_wrappers: bool,
    pub forward: bool,
    /// The range was made from a collapsed caret by delete/forwardDelete (not the user's
    /// selection): a child block's first line is still joined.
    pub caret: bool,
}

pub const DEFAULT: Flags = Flags { block_merging: true, strip_wrappers: true, forward: true, caret: false };

fn collapse_dir(r: &mut Root, forward: bool) {
    collapse_both(r, forward);
}

fn block_of(r: &mut Root, n: N) -> O {
    let mut b = n;
    while let Some(p) = dom::parent(r, b) {
        if !(in_same_editing_host(r, Some(b), Some(p)) && is_inline(r, Some(b))) {
            break;
        }
        b = p;
    }
    if (!is_block(r, Some(b)) && !is_editing_host(r, Some(b))) || !is_allowed_child(r, C::Name("span"), C::Node(b)) || is_html_in(r, Some(b), &["td", "th"]) {
        return None;
    }
    Some(b)
}

/// A boundary inside a <select>, moved after it (a range's start) or before it (its end).
fn outside_select(r: &Root, b: range::Bp, start: bool) -> range::Bp {
    let mut n = Some(b.node);
    while let Some(x) = n {
        if is_tag(r, Some(x), "select") {
            let Some(p) = dom::parent(r, x) else { break };
            return bp(p, dom::index(r, x) + usize::from(start));
        }
        n = dom::parent(r, x);
    }
    b
}

/// Whether `n` is, or is inside, a metadata element that is a child of `<head>`.
pub(super) fn is_head_metadata(r: &Root, mut n: N) -> bool {
    loop {
        let Some(p) = dom::parent(r, n) else { return false };
        if is_tag(r, Some(p), "head") {
            return is_html_in(r, Some(n), &["base", "link", "meta", "script", "style", "template", "title"]);
        }
        n = p;
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#delete-the-selection
pub fn delete_selection(r: &mut Root, f: Flags) {
    let Some((s, e)) = active(r) else { return };
    // A <select> is one object: a range never deletes part of its options.
    let (s2, e2) = (outside_select(r, s, true), outside_select(r, e, false));
    if (s2, e2) != (s, e) {
        set_both(r, s2, e2);
    }
    let (s, e) = (s2, e2);
    canonicalize_whitespace(r, s.node, s.off, true);
    let (_, e) = active(r).unwrap_or((s, e));
    canonicalize_whitespace(r, e.node, e.off, true);
    let (s, e) = active(r).unwrap_or((s, e));
    let start = last_equivalent_point(r, s);
    let end = first_equivalent_point(r, e);
    let (mut sn, mut so, mut en, mut eo) = (start.node, start.off, end.node, end.off);
    if range::cmp(r, bp(en, eo), bp(sn, so)) != Ordering::Greater {
        collapse_dir(r, f.forward);
        return;
    }
    if dom::is_text(r, sn) && so == 0 {
        so = dom::index(r, sn);
        sn = dom::parent(r, sn).unwrap_or(sn);
    }
    if dom::is_text(r, en) && eo == dom::length(r, en) {
        eo = 1 + dom::index(r, en);
        en = dom::parent(r, en).unwrap_or(en);
    }
    set_both(r, bp(sn, so), bp(en, eo));
    let (s, e) = active(r).unwrap();
    let start_block = block_of(r, s.node);
    let end_block = block_of(r, e.node);
    let overrides = record_current_states_and_values(r);
    if sn == en && is_editable(r, Some(sn)) && dom::is_text(r, sn) {
        let _ = dom::replace_data(r, sn, so, eo - so, "");
        canonicalize_whitespace(r, sn, so, false);
        collapse_dir(r, f.forward);
        restore_states_and_values(r, overrides);
        return;
    }
    // Whether the deletion removes content, not only a block boundary (see the merge below).
    let mut removed_content = false;
    if is_editable(r, Some(sn)) && dom::is_text(r, sn) {
        let len = dom::length(r, sn);
        removed_content |= len > so;
        let _ = dom::replace_data(r, sn, so, len - so, "");
    }
    let (s, e) = active(r).unwrap();
    // A deletion that reaches across <head> (designMode) keeps it and its metadata.
    let list = contained_nodes(r, s, e, &mut |r, n| is_editable(r, Some(n)) && !is_html_in(r, Some(n), &["head", "thead", "tbody", "tfoot", "tr", "th", "td"]) && !is_head_metadata(r, n));
    removed_content |= dom::is_text(r, en) && eo > 0;
    for &n in &list {
        removed_content = removed_content || is_visible(r, Some(n));
    }
    for node in list {
        let Some(mut parent) = dom::parent(r, node) else { continue };
        dom::remove(r, node);
        let bn = block_node_of(r, Some(parent));
        let any_visible = bn.is_some_and(|b| dom::kids(r, b).into_iter().any(|c| is_visible(r, Some(c))));
        if !any_visible && (is_editable(r, Some(parent)) || is_editing_host(r, Some(parent))) {
            let br = dom::create_element(r, "br");
            dom::append(r, parent, br);
        }
        if f.strip_wrappers || (!dom::is_ancestor(r, parent, sn) && parent != sn) {
            while is_editable(r, Some(parent)) && is_inline(r, Some(parent)) && dom::length(r, parent) == 0 {
                let Some(gp) = dom::parent(r, parent) else { break };
                dom::remove(r, parent);
                parent = gp;
            }
        }
    }
    if dom::exists(r, en) && is_editable(r, Some(en)) && dom::is_text(r, en) {
        let _ = dom::replace_data(r, en, 0, eo, "");
    }
    let (s, e) = active(r).unwrap();
    canonicalize_whitespace(r, s.node, s.off, false);
    let (_, e2) = active(r).unwrap_or((s, e));
    canonicalize_whitespace(r, e2.node, e2.off, false);
    let (Some(sb), Some(eb)) = (start_block, end_block) else {
        collapse_dir(r, f.forward);
        restore_states_and_values(r, overrides);
        return;
    };
    // A shown <title>, <style> or <script> of the head joins nothing.
    if !f.block_merging || !in_same_editing_host(r, Some(sb), Some(eb)) || sb == eb || is_head_metadata(r, sb) || is_head_metadata(r, eb) {
        collapse_dir(r, f.forward);
        restore_states_and_values(r, overrides);
        return;
    }
    let element_kids: Vec<N> = dom::kids(r, sb).into_iter().filter(|&c| dom::kind(r, c) == Kind::Element).collect();
    if element_kids.len() == 1 && is_collapsed_block_prop(r, dom::first_child(r, sb)) {
        let fc = dom::first_child(r, sb).unwrap();
        dom::remove(r, fc);
    }
    let values;
    if dom::is_ancestor(r, sb, eb) {
        // Blink and Gecko delete only the content before a child block and keep its first line
        // in it (editing/other/delete-without-unwrapping-first-line-of-child-block.html).
        let rest_visible = dom::kids(r, eb).into_iter().any(|c| !is_tag(r, Some(c), "br") && is_visible(r, Some(c)));
        if removed_content && !f.caret && rest_visible {
            collapse_both(r, false);
            restore_states_and_values(r, overrides);
            return;
        }
        let mut refn = eb;
        while dom::parent(r, refn) != Some(sb) {
            refn = dom::parent(r, refn).unwrap();
        }
        let i = dom::index(r, refn);
        set_both(r, bp(sb, i), bp(sb, i));
        if dom::child_count(r, eb) == 0 {
            let mut eb2 = eb;
            while is_editable(r, Some(eb2)) && dom::parent(r, eb2).is_some_and(|p| dom::child_count(r, p) == 1 && p != sb) {
                let p = dom::parent(r, eb2).unwrap();
                dom::remove(r, eb2);
                eb2 = p;
            }
            let (pv, nx) = (dom::prev_sibling(r, eb2), dom::next_sibling(r, eb2));
            if is_editable(r, Some(eb2)) && !is_inline(r, Some(eb2)) && is_inline(r, pv) && is_inline(r, nx) {
                let br = dom::create_element(r, "br");
                let p = dom::parent(r, eb2).unwrap();
                dom::insert_before(r, p, br, nx);
            }
            if is_editable(r, Some(eb2)) {
                dom::remove(r, eb2);
            }
            restore_states_and_values(r, overrides);
            return;
        }
        if !is_inline(r, dom::first_child(r, eb)) {
            restore_states_and_values(r, overrides);
            return;
        }
        let fc = dom::first_child(r, eb).unwrap();
        let pv = dom::prev_sibling(r, refn);
        if let Some(v) = join::move_first_line(r, fc, sb, Some(refn)) {
            values = v;
            let mut x = eb;
            while x != sb && dom::child_count(r, x) == 0 && is_editable(r, Some(x)) {
                let Some(p) = dom::parent(r, x) else { break };
                dom::remove(r, x);
                x = p;
            }
            if is_editable(r, pv) && is_tag(r, pv, "br") {
                dom::remove(r, pv.unwrap());
            }
        } else {
        let mut children = vec![fc];
        loop {
            let last = *children.last().unwrap();
            let nx = dom::next_sibling(r, last);
            if is_tag(r, Some(last), "br") || !is_inline(r, nx) {
                break;
            }
            children.push(nx.unwrap());
        }
        values = record_values(r, &children);
        while dom::parent(r, children[0]) != Some(sb) {
            let before = dom::parent(r, children[0]);
            split_parent(r, &children);
            if dom::parent(r, children[0]) == before {
                break;
            }
        }
        let pv = dom::prev_sibling(r, children[0]);
        if is_editable(r, pv) && is_tag(r, pv, "br") {
            dom::remove(r, pv.unwrap());
        }
        }
    } else if dom::is_ancestor(r, eb, sb) {
        let len = dom::length(r, sb);
        set_both(r, bp(sb, len), bp(sb, len));
        let mut refn = sb;
        while dom::parent(r, refn) != Some(eb) {
            refn = dom::parent(r, refn).unwrap();
        }
        if is_inline(r, dom::next_sibling(r, refn)) && is_tag(r, dom::last_child(r, sb), "br") {
            let l = dom::last_child(r, sb).unwrap();
            dom::remove(r, l);
        }
        let nx = dom::next_sibling(r, refn).filter(|&x| !is_block(r, Some(x)));
        if let Some(v) = nx.and_then(|nx| join::move_first_line(r, nx, sb, None)) {
            values = v;
        } else {
        let mut to_move = Vec::new();
        if let Some(nx) = nx {
            to_move.push(nx);
        }
        if let Some(&last) = to_move.last() {
            if !is_tag(r, Some(last), "br") {
                if let Some(nx) = dom::next_sibling(r, last).filter(|&x| !is_block(r, Some(x))) {
                    to_move.push(nx);
                }
            }
        }
        values = record_values(r, &to_move);
        for n in to_move {
            move_preserving_ranges(r, n, sb, None);
        }
        }
    } else {
        let len = dom::length(r, sb);
        set_both(r, bp(sb, len), bp(sb, len));
        if is_inline(r, dom::first_child(r, eb)) && is_tag(r, dom::last_child(r, sb), "br") {
            let l = dom::last_child(r, sb).unwrap();
            dom::remove(r, l);
        }
        if let Some(v) = dom::first_child(r, eb).and_then(|fc| join::move_first_line(r, fc, sb, None)) {
            values = v;
        } else {
            let kids = dom::kids(r, eb);
            values = record_values(r, &kids);
            while let Some(c) = dom::first_child(r, eb) {
                move_preserving_ranges(r, c, sb, None);
            }
        }
        let mut eb = eb;
        while dom::child_count(r, eb) == 0 {
            let Some(p) = dom::parent(r, eb) else { break };
            dom::remove(r, eb);
            eb = p;
        }
    }
    // Merge adjacent lists of the same type around the start block.
    let mut ancestor = sb;
    loop {
        let mut found = None;
        let mut a = Some(ancestor);
        while let Some(x) = a {
            let nx = dom::next_sibling(r, x);
            if in_same_editing_host(r, Some(ancestor), Some(x)) && ((is_tag(r, Some(x), "ol") && is_tag(r, nx, "ol")) || (is_tag(r, Some(x), "ul") && is_tag(r, nx, "ul"))) && in_same_editing_host(r, Some(ancestor), nx) {
                found = Some(x);
                break;
            }
            a = dom::parent(r, x);
        }
        let Some(x) = found else { break };
        ancestor = x;
        let nx = dom::next_sibling(r, ancestor).unwrap();
        while let Some(c) = dom::first_child(r, nx) {
            move_preserving_ranges(r, c, ancestor, None);
        }
        dom::remove(r, nx);
    }
    restore_values(r, values);
    if dom::child_count(r, sb) == 0 {
        let br = dom::create_element(r, "br");
        dom::append(r, sb, br);
    }
    remove_extraneous_line_breaks_at_end(r, sb);
    restore_states_and_values(r, overrides);
}

// ---------------------------------------------------------------------------------------
// Commands.

pub(super) fn child(r: &Root, n: N, i: Option<usize>) -> O {
    dom::child_at(r, n, i?)
}

pub(super) fn delete_cmd(r: &mut Root) -> bool {
    let caret = active(r).is_some_and(|(s, e)| s == e);
    let done = delete_backward(r);
    if caret {
        caret_into_text(r);
    }
    pad_empty_inline_host(r);
    done
}

/// An inline editing host emptied on a line of its own keeps that line with a <br>
/// (WPT editing/other/trailing-linebreak-of-inline-editing-host).
fn pad_empty_inline_host(r: &mut Root) {
    let Some((s, _)) = active(r) else { return };
    let Some(h) = editing_host_of(r, Some(s.node)) else { return };
    if !dom::is_element(r, h) || display(r, h) != "inline" {
        return;
    }
    if dom::kids(r, h).into_iter().any(|c| is_tag(r, Some(c), "br") || is_visible(r, Some(c))) {
        return;
    }
    let blank = |r: &mut Root, n: N| dom::is_chardata(r, n) && !is_visible(r, Some(n));
    let mut before = dom::prev_sibling(r, h);
    while let Some(x) = before.filter(|&x| blank(r, x)) {
        before = dom::prev_sibling(r, x);
    }
    let mut after = dom::next_sibling(r, h);
    while let Some(x) = after.filter(|&x| blank(r, x)) {
        after = dom::next_sibling(r, x);
    }
    let line_start = before.is_none_or(|x| is_tag(r, Some(x), "br") || is_block(r, Some(x)));
    if line_start && after.is_none_or(|x| is_block(r, Some(x))) {
        let br = dom::create_element(r, "br");
        dom::append(r, h, br);
        set_both(r, bp(h, 0), bp(h, 0));
    }
}

/// Chrome and Firefox leave the caret a deletion collapsed inside the adjacent text node, not
/// between nodes (WPT editing/whitespaces/chrome-compat).
fn caret_into_text(r: &mut Root) {
    let Some((s, e)) = active(r) else { return };
    if s != e || dom::is_text(r, s.node) {
        return;
    }
    let text = |r: &Root, i: Option<usize>| child(r, s.node, i).filter(|&c| dom::is_text(r, c));
    let at = match (text(r, Some(s.off)), text(r, s.off.checked_sub(1))) {
        (Some(t), _) => bp(t, 0),
        (None, Some(t)) => bp(t, dom::length(r, t)),
        _ => return,
    };
    if is_editable(r, Some(at.node)) {
        set_both(r, at, at);
    }
}

fn delete_backward(r: &mut Root) -> bool {
    let Some((s, e)) = active(r) else { return true };
    if s != e {
        delete_selection(r, DEFAULT);
        return true;
    }
    canonicalize_whitespace(r, s.node, s.off, true);
    let (s, _) = active(r).unwrap();
    let (mut node, mut offset) = (s.node, s.off);
    loop {
        let prev_sib = dom::prev_sibling(r, node);
        let before = child(r, node, offset.checked_sub(1));
        if offset == 0 && is_editable(r, prev_sib) && is_invisible(r, prev_sib) {
            dom::remove(r, prev_sib.unwrap());
        } else if before.is_some() && is_editable(r, before) && is_invisible(r, before) {
            dom::remove(r, before.unwrap());
            offset -= 1;
        } else if (offset == 0 && is_inline(r, Some(node))) || is_invisible(r, Some(node)) {
            let Some(p) = dom::parent(r, node) else { break };
            offset = dom::index(r, node);
            node = p;
        } else if before.is_some() && is_editable(r, before) && is_tag(r, before, "a") {
            remove_preserving_descendants(r, before.unwrap());
            return true;
        } else if before.is_some() && !is_block(r, before) && !is_html_in(r, before, &["br", "img"]) {
            node = before.unwrap();
            offset = dom::length(r, node);
        } else {
            break;
        }
    }
    let before = child(r, node, offset.checked_sub(1));
    if (dom::is_text(r, node) && offset != 0) || (is_block(r, Some(node)) && is_html_in(r, before, &["br", "hr", "img"])) {
        set_both(r, bp(node, offset - 1), bp(node, offset));
        selection_backwards(r);
        delete_selection(r, DEFAULT);
        return true;
    }
    if is_inline(r, Some(node)) {
        return true;
    }
    if is_html_in(r, Some(node), &["li", "dt", "dd"]) && dom::parent(r, node).and_then(|p| dom::first_child(r, p)) == Some(node) && offset == 0 {
        let mut items = Vec::new();
        let mut a = dom::parent(r, node);
        while let Some(x) = a {
            if is_tag(r, Some(x), "li") {
                items.insert(0, x);
            }
            a = dom::parent(r, x);
        }
        for i in items {
            normalize_sublists(r, i);
        }
        let v = record_values(r, &[node]);
        split_parent(r, &[node]);
        restore_values(r, v);
        let mut node = node;
        if is_html_in(r, Some(node), &["dd", "dt"]) && !any_allowed_ancestor(r, node) {
            let sep = r.js.editing.exec.sep;
            node = set_tag_name(r, node, sep);
        }
        fix_disallowed_ancestors(r, Some(node));
        return true;
    }
    let (mut sn, mut so) = (node, offset);
    loop {
        let b = child(r, sn, so.checked_sub(1));
        if so == 0 {
            let Some(p) = dom::parent(r, sn) else { break };
            so = dom::index(r, sn);
            sn = p;
        } else if b.is_some() && is_editable(r, b) && is_invisible(r, b) {
            dom::remove(r, b.unwrap());
            so -= 1;
        } else if is_tag(r, b, "head") {
            return true; // designMode: nothing joins <head>
        } else {
            break;
        }
    }
    if offset == 0 {
        let mut a = Some(node);
        let mut indented = false;
        while let Some(x) = a {
            if is_editable(r, Some(x)) && in_same_editing_host(r, Some(x), Some(node)) && is_indentation_element(r, Some(x)) {
                indented = true;
                break;
            }
            a = dom::parent(r, x);
        }
        if indented {
            let (s2, e2) = block_extend(r, bp(node, 0), bp(node, 0));
            let list = contained_nodes(r, s2, e2, &mut |r, n| is_editable(r, Some(n)) && !has_editable_descendants(r, n));
            for n in list {
                outdent_node(r, n);
            }
            return true;
        }
    }
    if is_tag(r, child(r, sn, Some(so)), "table") {
        return true;
    }
    let b = child(r, sn, so.checked_sub(1));
    if is_tag(r, b, "table") {
        set_both(r, bp(sn, so - 1), bp(sn, so));
        return true;
    }
    let bprev = b.and_then(|x| dom::prev_sibling(r, x));
    if offset == 0 && (is_tag(r, b, "hr") || (is_tag(r, b, "br") && (is_tag(r, bprev, "br") || !is_inline(r, bprev)))) {
        set_both(r, bp(sn, so - 1), bp(sn, so));
        delete_selection(r, DEFAULT);
        set_both(r, bp(node, offset), bp(node, offset));
        return true;
    }
    let at = child(r, sn, Some(so));
    if is_html_in(r, at, &["li", "dt", "dd"]) && is_inline(r, at.and_then(|x| dom::first_child(r, x))) && so != 0 {
        let prev_item = dom::child_at(r, sn, so - 1).unwrap();
        if is_inline(r, dom::last_child(r, prev_item)) && !is_tag(r, dom::last_child(r, prev_item), "br") {
            let br = dom::create_element(r, "br");
            dom::append(r, prev_item, br);
        }
        if is_inline(r, dom::last_child(r, prev_item)) {
            let br = dom::create_element(r, "br");
            dom::append(r, prev_item, br);
        }
    }
    let at = child(r, sn, Some(so));
    if is_html_in(r, at, &["li", "dt", "dd"]) && is_html_in(r, at.and_then(|x| dom::prev_sibling(r, x)), &["li", "dt", "dd"]) {
        let (os, oe) = active(r).unwrap();
        let keep = range::new_native(r, os, oe);
        let snode = dom::child_at(r, sn, so - 1).unwrap();
        let soff = dom::length(r, snode);
        let n2 = dom::next_sibling(r, snode).unwrap();
        set_both(r, bp(snode, soff), bp(n2, 0));
        delete_selection(r, DEFAULT);
        if let Some((a, b)) = range::get(r, keep) {
            set_both(r, a, b);
        }
        range::drop_native(r, keep);
        return true;
    }
    while let Some(c) = child(r, sn, so.checked_sub(1)) {
        if is_editable(r, Some(c)) && is_invisible(r, Some(c)) {
            dom::remove(r, c);
            so -= 1;
        } else {
            sn = c;
            so = dom::length(r, sn);
        }
    }
    set_both(r, bp(sn, so), bp(node, offset));
    delete_selection(r, Flags { forward: false, caret: true, ..DEFAULT });
    true
}

/// The reference collapses to the later point and extends backwards; record a backwards
/// selection direction for parity.
fn selection_backwards(r: &mut Root) {
    if let Some(s) = r.js.editing.sel.range {
        let _ = s;
        r.js.editing.sel.dir = 2;
    }
}

pub(super) fn any_allowed_ancestor(r: &Root, node: N) -> bool {
    let mut a = dom::parent(r, node);
    while let Some(x) = a {
        if in_same_editing_host(r, Some(node), Some(x)) && is_allowed_child(r, C::Node(node), C::Node(x)) {
            return true;
        }
        a = dom::parent(r, x);
    }
    false
}

fn is_combining(c: char) -> bool {
    matches!(c as u32, 0x300..=0x36f | 0x591..=0x5bd | 0x5c1 | 0x5c2)
}

pub(super) fn forward_delete(r: &mut Root) -> bool {
    let caret = active(r).is_some_and(|(s, e)| s == e);
    let done = delete_forward(r);
    if caret {
        caret_into_text(r);
    }
    pad_empty_inline_host(r);
    done
}

fn delete_forward(r: &mut Root) -> bool {
    let Some((s, e)) = active(r) else { return true };
    if s != e {
        delete_selection(r, DEFAULT);
        return true;
    }
    canonicalize_whitespace(r, s.node, s.off, true);
    let (s, _) = active(r).unwrap();
    let (mut node, mut offset) = (s.node, s.off);
    loop {
        let nx = dom::next_sibling(r, node);
        let at = child(r, node, Some(offset));
        if offset == dom::length(r, node) && is_editable(r, nx) && is_invisible(r, nx) {
            dom::remove(r, nx.unwrap());
        } else if at.is_some() && is_editable(r, at) && is_invisible(r, at) {
            dom::remove(r, at.unwrap());
        } else if (offset == dom::length(r, node) && is_inline(r, Some(node))) || is_invisible(r, Some(node)) {
            let Some(p) = dom::parent(r, node) else { break };
            offset = 1 + dom::index(r, node);
            node = p;
        } else if at.is_some() && !is_block(r, at) && !is_html_in(r, at, &["br", "img"]) && !is_collapsed_block_prop(r, at) {
            node = at.unwrap();
            offset = 0;
        } else {
            break;
        }
    }
    if dom::is_text(r, node) && offset != dom::length(r, node) {
        let c0 = ch(r, node, offset).map_or(1, char::len_utf16);
        let mut end = offset + c0;
        while end < dom::length(r, node) && ch(r, node, end).is_some_and(is_combining) {
            end += 1;
        }
        set_both(r, bp(node, offset), bp(node, end));
        delete_selection(r, DEFAULT);
        return true;
    }
    if is_inline(r, Some(node)) {
        return true;
    }
    let at = child(r, node, Some(offset));
    if is_html_in(r, at, &["br", "hr", "img"]) && !is_collapsed_block_prop(r, at) {
        set_both(r, bp(node, offset), bp(node, offset + 1));
        delete_selection(r, DEFAULT);
        return true;
    }
    let (mut en, mut eo) = (node, offset);
    if is_collapsed_block_prop(r, child(r, en, Some(eo))) {
        eo += 1;
    }
    loop {
        let at = child(r, en, Some(eo));
        if eo == dom::length(r, en) {
            let Some(p) = dom::parent(r, en) else { break };
            eo = 1 + dom::index(r, en);
            en = p;
        } else if at.is_some() && is_editable(r, at) && is_invisible(r, at) {
            dom::remove(r, at.unwrap());
        } else {
            break;
        }
    }
    if is_tag(r, child(r, en, eo.checked_sub(1)), "table") {
        return true;
    }
    if is_tag(r, child(r, en, Some(eo)), "table") {
        set_both(r, bp(en, eo), bp(en, eo + 1));
        return true;
    }
    if offset == dom::length(r, node) && is_html_in(r, child(r, en, Some(eo)), &["br", "hr"]) {
        set_both(r, bp(en, eo), bp(en, eo + 1));
        delete_selection(r, DEFAULT);
        set_both(r, bp(node, offset), bp(node, offset));
        return true;
    }
    while let Some(c) = child(r, en, Some(eo)) {
        if is_editable(r, Some(c)) && is_invisible(r, Some(c)) {
            dom::remove(r, c);
        } else {
            en = c;
            eo = 0;
        }
    }
    set_both(r, bp(node, offset), bp(en, eo));
    delete_selection(r, Flags { caret: true, ..DEFAULT });
    true
}
