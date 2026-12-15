//! Deleting the selection, canonical whitespace, and the commands that delete or insert
//! content: delete, forwardDelete, insertText, insertParagraph, insertLineBreak, insertHTML,
//! insertImage, insertHorizontalRule (with autolinking).
//! https://w3c.github.io/editing/docs/execCommand/#deleting-the-selection

use super::super::dom::{self, Kind, N};
use super::super::range::{self, Bp, bp};
use super::block::*;
use super::blockcmd::{fix_disallowed_ancestors, normalize_sublists, outdent_node};
use super::inline::{record_values, restore_values};
use super::util::*;
use super::{active, active_slot, collapse_both, set_active, set_both};
use crate::engine::Root;
use std::cmp::Ordering;

const NBSP: char = '\u{a0}';

/// The UTF-16 unit at `off` in a Text node, as a char (None past the end).
fn ch(r: &Root, n: N, off: usize) -> Option<char> {
    let d = dom::data(r, n);
    d[dom::byte_of(d, off)..].chars().next()
}

fn pre(r: &mut Root, text: N) -> bool {
    let p = dom::parent(r, text);
    p.is_some_and(|p| matches!(dom::computed(r, p, "white-space").as_str(), "pre" | "pre-wrap"))
}

/// https://w3c.github.io/editing/docs/execCommand/#canonical-space-sequence
fn canonical_space_sequence(mut n: usize, nb_start: bool, nb_end: bool) -> String {
    if n == 0 {
        return String::new();
    }
    if n == 1 {
        return if !nb_start && !nb_end { " ".into() } else { "\u{a0}".into() };
    }
    let mut buf = String::new();
    let pair = if nb_start { "\u{a0} " } else { " \u{a0}" };
    while n > 3 {
        buf.push_str(pair);
        n -= 2;
    }
    buf.push_str(match (n == 3, nb_start, nb_end) {
        (true, false, false) => " \u{a0} ",
        (true, true, false) => "\u{a0}\u{a0} ",
        (true, false, true) => " \u{a0}\u{a0}",
        (true, true, true) => "\u{a0} \u{a0}",
        (false, false, false) => "\u{a0} ",
        (false, true, false) => "\u{a0} ",
        (false, false, true) => " \u{a0}",
        (false, true, true) => "\u{a0}\u{a0}",
    });
    buf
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
    block_merging: bool,
    strip_wrappers: bool,
    forward: bool,
}

pub const DEFAULT: Flags = Flags { block_merging: true, strip_wrappers: true, forward: true };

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

/// https://w3c.github.io/editing/docs/execCommand/#delete-the-selection
pub fn delete_selection(r: &mut Root, f: Flags) {
    let Some((s, e)) = active(r) else { return };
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
    if is_editable(r, Some(sn)) && dom::is_text(r, sn) {
        let len = dom::length(r, sn);
        let _ = dom::replace_data(r, sn, so, len - so, "");
    }
    let (s, e) = active(r).unwrap();
    let list = contained_nodes(r, s, e, &mut |r, n| is_editable(r, Some(n)) && !is_html_in(r, Some(n), &["thead", "tbody", "tfoot", "tr", "th", "td"]));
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
    if !f.block_merging || !in_same_editing_host(r, Some(sb), Some(eb)) || sb == eb {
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
        let mut children = vec![dom::first_child(r, eb).unwrap()];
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
        let mut to_move = Vec::new();
        if let Some(nx) = dom::next_sibling(r, refn).filter(|&x| !is_block(r, Some(x))) {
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
    } else {
        let len = dom::length(r, sb);
        set_both(r, bp(sb, len), bp(sb, len));
        if is_inline(r, dom::first_child(r, eb)) && is_tag(r, dom::last_child(r, sb), "br") {
            let l = dom::last_child(r, sb).unwrap();
            dom::remove(r, l);
        }
        let kids = dom::kids(r, eb);
        values = record_values(r, &kids);
        while let Some(c) = dom::first_child(r, eb) {
            move_preserving_ranges(r, c, sb, None);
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

fn child(r: &Root, n: N, i: Option<usize>) -> O {
    dom::child_at(r, n, i?)
}

fn delete_cmd(r: &mut Root) -> bool {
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
    delete_selection(r, Flags { forward: false, ..DEFAULT });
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

fn any_allowed_ancestor(r: &Root, node: N) -> bool {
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

fn forward_delete(r: &mut Root) -> bool {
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
    delete_selection(r, DEFAULT);
    true
}

fn start_editable(r: &Root) -> bool {
    active(r).is_some_and(|(s, _)| is_editable(r, Some(s.node)) || is_editing_host(r, Some(s.node)))
}

/// Move a collapsed active range out of the start/end of its Text node.
fn hop_out_of_text(r: &mut Root) {
    let Some((s, _)) = active(r) else { return };
    if dom::is_text(r, s.node) && s.off == 0 {
        let p = dom::parent(r, s.node).unwrap();
        let i = dom::index(r, s.node);
        set_both(r, bp(p, i), bp(p, i));
    }
    let Some((s, _)) = active(r) else { return };
    if dom::is_text(r, s.node) && s.off == dom::length(r, s.node) {
        let p = dom::parent(r, s.node).unwrap();
        let i = 1 + dom::index(r, s.node);
        set_both(r, bp(p, i), bp(p, i));
    }
}

fn insert_at_active(r: &mut Root, n: N) {
    if let Some(a) = active_slot(r) {
        let _ = range::insert_node(r, a, n);
    }
}

fn after(r: &Root, n: N) -> Bp {
    bp(dom::parent(r, n).unwrap_or(n), 1 + dom::index(r, n))
}

fn insert_hr(r: &mut Root) -> bool {
    let Some((s, e)) = active(r) else { return true };
    let (mut sn, mut so, mut en, mut eo) = (s.node, s.off, e.node, e.off);
    while so == 0 {
        let Some(p) = dom::parent(r, sn) else { break };
        so = dom::index(r, sn);
        sn = p;
    }
    while eo == dom::length(r, en) {
        let Some(p) = dom::parent(r, en) else { break };
        eo = 1 + dom::index(r, en);
        en = p;
    }
    set_both(r, bp(sn, so), bp(en, eo));
    delete_selection(r, Flags { block_merging: false, ..DEFAULT });
    if !start_editable(r) {
        return true;
    }
    hop_out_of_text(r);
    let hr = dom::create_element(r, "hr");
    insert_at_active(r, hr);
    fix_disallowed_ancestors(r, Some(hr));
    let a = after(r, hr);
    set_both(r, a, a);
    true
}

fn insert_html(r: &mut Root, value: &str) -> bool {
    delete_selection(r, DEFAULT);
    if !start_editable(r) {
        return true;
    }
    let frag = dom::create_fragment(r);
    let tmp = dom::create_element(r, "div");
    r.doc.mutate().set_inner_html(tmp, value);
    for c in dom::kids(r, tmp) {
        dom::append(r, frag, c);
    }
    let Some(last) = dom::last_child(r, frag) else { return true };
    let descendants: Vec<N> = dom::descendants(r, frag).into_iter().skip(1).collect();
    let (s, _) = active(r).unwrap();
    if is_block(r, Some(s.node)) {
        for c in dom::kids(r, s.node) {
            if is_editable(r, Some(c)) && is_collapsed_block_prop(r, Some(c)) && dom::index(r, c) >= s.off {
                dom::remove(r, c);
            }
        }
    }
    insert_at_active(r, frag);
    let (s, _) = active(r).unwrap();
    if is_block(r, Some(s.node)) && !dom::kids(r, s.node).into_iter().any(|c| is_visible(r, Some(c))) {
        let br = dom::create_element(r, "br");
        dom::append(r, s.node, br);
    }
    let a = after(r, last);
    set_active(r, a, a);
    for d in descendants {
        fix_disallowed_ancestors(r, Some(d));
    }
    true
}

fn insert_image(r: &mut Root, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    delete_selection(r, Flags { strip_wrappers: false, ..DEFAULT });
    if !start_editable(r) {
        return true;
    }
    let (s, _) = active(r).unwrap();
    if is_block(r, Some(s.node)) && dom::child_count(r, s.node) == 1 && is_tag(r, dom::first_child(r, s.node), "br") && s.off == 0 {
        let c = dom::first_child(r, s.node).unwrap();
        dom::remove(r, c);
    }
    let img = dom::create_element(r, "img");
    dom::set_attr(r, img, "src", value);
    insert_at_active(r, img);
    let a = after(r, img);
    set_both(r, a, a);
    true
}

fn insert_line_break(r: &mut Root) -> bool {
    delete_selection(r, Flags { strip_wrappers: false, ..DEFAULT });
    if !start_editable(r) {
        return true;
    }
    let (s, _) = active(r).unwrap();
    let host = if dom::kind(r, s.node) == Kind::Element { Some(s.node) } else { dom::parent(r, s.node) };
    if !host.is_some_and(|h| is_allowed_child(r, C::Name("br"), C::Node(h))) {
        return true;
    }
    // Browsers insert a linefeed where white-space preserves it (pre, pre-wrap, pre-line);
    // a trailing linefeed gets a padding <br> so the new line is visible.
    let el = host.unwrap();
    if matches!(dom::computed(r, el, "white-space").as_str(), "pre" | "pre-wrap" | "pre-line" | "break-spaces") {
        let (s, _) = active(r).unwrap();
        let t = if dom::is_text(r, s.node) {
            let _ = dom::replace_data(r, s.node, s.off, 0, "\n");
            set_both(r, bp(s.node, s.off + 1), bp(s.node, s.off + 1));
            s.node
        } else {
            let t = dom::create_text(r, "\n");
            insert_at_active(r, t);
            set_both(r, bp(t, 1), bp(t, 1));
            t
        };
        let (s, _) = active(r).unwrap();
        if s.node == t && s.off == dom::length(r, t) && precedes_line_break(r, t) && !is_tag(r, dom::next_sibling(r, t), "br") {
            let br = dom::create_element(r, "br");
            let (p, nx) = (dom::parent(r, t).unwrap(), dom::next_sibling(r, t));
            dom::insert_before(r, p, br, nx);
        }
        return true;
    }
    hop_out_of_text(r);
    let br = dom::create_element(r, "br");
    insert_at_active(r, br);
    let a = after(r, br);
    set_both(r, a, a);
    if is_collapsed_line_break(r, Some(br)) {
        let br2 = dom::create_element(r, "br");
        insert_at_active(r, br2);
        let a = after(r, br);
        set_both(r, a, a);
    }
    true
}

fn insert_paragraph(r: &mut Root) -> bool {
    delete_selection(r, DEFAULT);
    if !start_editable(r) {
        return true;
    }
    // Browsers insert a line break instead when the editing host is inline (it cannot hold
    // paragraphs).
    let (s, _) = active(r).unwrap();
    if let Some(h) = editing_host_of(r, Some(s.node)).filter(|&h| dom::is_element(r, h) && matches!(display(r, h).as_str(), "inline" | "inline-block")) {
        // ... unless a block inside the host holds the insertion point.
        let mut b = if dom::is_text(r, s.node) { dom::parent(r, s.node) } else { Some(s.node) };
        while let Some(x) = b.filter(|&x| x != h && is_inline(r, Some(x))) {
            b = dom::parent(r, x);
        }
        if b == Some(h) {
            return insert_line_break(r);
        }
    }
    let (s, _) = active(r).unwrap();
    let (mut node, mut offset) = (s.node, s.off);
    if dom::is_text(r, node) && offset != 0 && offset != dom::length(r, node) {
        let _ = dom::split_text(r, node, offset);
    }
    if dom::is_text(r, node) && offset == dom::length(r, node) {
        offset = 1 + dom::index(r, node);
        node = dom::parent(r, node).unwrap();
    }
    if dom::is_chardata(r, node) {
        offset = dom::index(r, node);
        node = dom::parent(r, node).unwrap();
    }
    set_both(r, bp(node, offset), bp(node, offset));
    let mut container = node;
    while !is_single_line_container(r, Some(container)) && is_editable(r, dom::parent(r, container)) && in_same_editing_host(r, Some(node), dom::parent(r, container)) {
        container = dom::parent(r, container).unwrap();
    }
    if is_editable(r, Some(container)) && is_single_line_container(r, Some(container)) && in_same_editing_host(r, Some(node), dom::parent(r, container)) && is_html_in(r, Some(container), &["p", "div"]) {
        let mut outer = container;
        while !is_html_in(r, Some(outer), &["dd", "dt", "li"]) && is_editable(r, dom::parent(r, outer)) {
            outer = dom::parent(r, outer).unwrap();
        }
        if is_html_in(r, Some(outer), &["dd", "dt", "li"]) {
            container = outer;
        }
    }
    if !is_editable(r, Some(container)) || !in_same_editing_host(r, Some(container), Some(node)) || !is_single_line_container(r, Some(container)) {
        let tag = r.js.editing.exec.sep;
        let (s, e) = active(r).unwrap();
        let (bs, be) = block_extend(r, s, e);
        let mut list: Vec<N> = contained_nodes(r, bs, be, &mut |r, n| is_allowed_child(r, C::Node(n), C::Name("p"))).into_iter().take(1).collect();
        if list.is_empty() {
            let (s, _) = active(r).unwrap();
            if !is_allowed_child(r, C::Name(tag), C::Node(s.node)) {
                return true;
            }
            let c = dom::create_element(r, tag);
            insert_at_active(r, c);
            let br = dom::create_element(r, "br");
            dom::append(r, c, br);
            set_both(r, bp(c, 0), bp(c, 0));
            return true;
        }
        while let Some(nx) = dom::next_sibling(r, *list.last().unwrap()).filter(|&x| is_allowed_child(r, C::Node(x), C::Name("p"))) {
            list.push(nx);
        }
        match wrap(r, list, &mut |_, _| false, &mut |r| Some(dom::create_element(r, tag))) {
            Some(c) => container = c,
            None => return true,
        }
    }
    let cname = dom::name(r, container).to_string();
    if matches!(cname.as_str(), "address" | "listing" | "pre") {
        let br = dom::create_element(r, "br");
        insert_at_active(r, br);
        set_both(r, bp(node, offset + 1), bp(node, offset + 1));
        let nn = dom::following(r, br, false);
        if !nn.is_some_and(|x| dom::is_ancestor(r, container, x)) {
            let br2 = dom::create_element(r, "br");
            insert_at_active(r, br2);
            set_both(r, bp(node, offset + 1), bp(node, offset + 1));
        }
        return true;
    }
    if matches!(cname.as_str(), "li" | "dt" | "dd") && (dom::child_count(r, container) == 0 || (dom::child_count(r, container) == 1 && is_tag(r, dom::first_child(r, container), "br"))) {
        split_parent(r, &[container]);
        if dom::child_count(r, container) == 0 {
            let br = dom::create_element(r, "br");
            dom::append(r, container, br);
        }
        if is_html_in(r, Some(container), &["dd", "dt"]) && !any_allowed_ancestor(r, container) {
            let sep = r.js.editing.exec.sep;
            container = set_tag_name(r, container, sep);
        }
        fix_disallowed_ancestors(r, Some(container));
        return true;
    }
    let (s, _) = active(r).unwrap();
    // Inline style elements around the split point, outermost first: browsers carry them
    // into an empty new paragraph (`<p><b>foo[]</b></p>` -> `...<p><b><br></b></p>`).
    let mut chain = Vec::new();
    let mut a = if dom::is_text(r, s.node) { dom::parent(r, s.node) } else { Some(s.node) };
    while let Some(x) = a.filter(|&x| x != container && dom::is_ancestor(r, container, x)) {
        if is_html_in(r, Some(x), &["b", "i", "u", "s", "strike", "strong", "em", "font", "span", "sub", "sup", "code", "tt", "big", "small"]) {
            chain.insert(0, x);
        }
        a = dom::parent(r, x);
    }
    let clen = dom::length(r, container);
    let nl = range::new_native(r, s, s);
    let _ = range::set_bp(r, nl, false, container, clen);
    loop {
        let (ns, _) = range::get(r, nl).unwrap();
        if ns.off == 0 && !is_prohibited_paragraph_child(r, Some(ns.node)) {
            let Some(p) = dom::parent(r, ns.node) else { break };
            let i = dom::index(r, ns.node);
            let _ = range::set_bp(r, nl, true, p, i);
        } else {
            break;
        }
    }
    loop {
        let (ns, _) = range::get(r, nl).unwrap();
        if ns.off == dom::length(r, ns.node) && !is_prohibited_paragraph_child(r, Some(ns.node)) {
            let Some(p) = dom::parent(r, ns.node) else { break };
            let i = 1 + dom::index(r, ns.node);
            let _ = range::set_bp(r, nl, true, p, i);
        } else {
            break;
        }
    }
    let (ns, ne) = range::get(r, nl).unwrap();
    let contained = contained_nodes(r, ns, ne, &mut yes);
    let end_of_line = contained.is_empty() || (contained.len() == 1 && is_tag(r, Some(contained[0]), "br"));
    let heading = cname.len() == 2 && cname.starts_with('h') && (b'1'..=b'6').contains(&cname.as_bytes()[1]);
    let new_name: String = if heading && end_of_line {
        r.js.editing.exec.sep.to_string()
    } else if cname == "dt" && end_of_line {
        "dd".into()
    } else if cname == "dd" && end_of_line {
        "dt".into()
    } else {
        cname.clone()
    };
    let mut nc = dom::create_element(r, &new_name);
    for a in dom::attr_names(r, container) {
        let v = dom::attr(r, container, &a).unwrap_or("").to_string();
        dom::set_attr(r, nc, &a, &v);
    }
    dom::remove_attr(r, nc, "id");
    let (p, nx) = (dom::parent(r, container).unwrap(), dom::next_sibling(r, container));
    dom::insert_before(r, p, nc, nx);
    let all = super::block::all_contained(r, ns, ne, &mut yes);
    let frag = range::extract(r, nl, false).unwrap_or_else(|_| dom::create_fragment(r));
    range::drop_native(r, nl);
    for d in dom::descendants(r, frag).into_iter().skip(1) {
        if dom::kind(r, d) == Kind::Element && !all.contains(&d) {
            dom::remove_attr(r, d, "id");
        }
    }
    dom::append(r, nc, frag);
    while is_prohibited_paragraph_child(r, dom::last_child(r, container)) {
        container = dom::last_child(r, container).unwrap();
    }
    while is_prohibited_paragraph_child(r, dom::last_child(r, nc)) {
        nc = dom::last_child(r, nc).unwrap();
    }
    if !dom::kids(r, container).into_iter().any(|c| is_visible(r, Some(c))) {
        let br = dom::create_element(r, "br");
        dom::append(r, container, br);
    }
    let mut caret = nc;
    if !dom::kids(r, nc).into_iter().any(|c| is_visible(r, Some(c))) {
        if end_of_line && dom::child_count(r, nc) == 0 {
            for &el in &chain {
                if dom::exists(r, el) {
                    let c = dom::clone_shallow(r, el);
                    dom::append(r, caret, c);
                    caret = c;
                }
            }
        }
        let br = dom::create_element(r, "br");
        dom::append(r, caret, br);
    }
    set_both(r, bp(caret, 0), bp(caret, 0));
    true
}

fn insert_text(r: &mut Root, value: &str) -> bool {
    delete_selection(r, Flags { strip_wrappers: false, ..DEFAULT });
    if !start_editable(r) {
        return true;
    }
    // Per character (the reference iterates code units; a surrogate pair stays whole here).
    if value.chars().count() > 1 {
        for c in value.chars() {
            let mut b = [0u8; 4];
            insert_text(r, c.encode_utf8(&mut b));
        }
        return true;
    }
    if value.is_empty() {
        return true;
    }
    if value == "\n" {
        insert_paragraph(r);
        return true;
    }
    let (s, _) = active(r).unwrap();
    let (mut node, mut offset) = (s.node, s.off);
    if let Some(c) = child(r, node, offset.checked_sub(1)).filter(|&c| dom::is_text(r, c)) {
        node = c;
        offset = dom::length(r, c);
    }
    if let Some(c) = child(r, node, Some(offset)).filter(|&c| dom::is_text(r, c)) {
        node = c;
        offset = 0;
    }
    let overrides = record_current_overrides(r);
    set_both(r, bp(node, offset), bp(node, offset));
    canonicalize_whitespace(r, node, offset, true);
    let (s, _) = active(r).unwrap();
    let (node, offset) = (s.node, s.off);
    if dom::is_text(r, node) {
        let _ = dom::replace_data(r, node, offset, 0, value);
        set_both(r, bp(node, offset), bp(node, offset + 1));
    } else {
        if dom::child_count(r, node) == 1 && is_collapsed_line_break(r, dom::first_child(r, node)) {
            let c = dom::first_child(r, node).unwrap();
            dom::remove(r, c);
        }
        let t = dom::create_text(r, value);
        insert_at_active(r, t);
        set_both(r, bp(t, 0), bp(t, 1));
    }
    restore_states_and_values(r, overrides);
    let (s, e) = active(r).unwrap();
    canonicalize_whitespace(r, s.node, s.off, false);
    let (_, e2) = active(r).unwrap_or((s, e));
    canonicalize_whitespace(r, e2.node, e2.off, false);
    if matches!(value, " " | "\t" | "\n" | "\x0c" | "\r") {
        let (s, _) = active(r).unwrap();
        autolink(r, s.node, s.off);
    }
    collapse_both(r, false);
    true
}

fn is_url_tail_char(c: char) -> bool {
    !"!\"'(),-.:;<>[]`{}".contains(c)
}

/// The start of an autolinkable URL ending exactly at the end of `s`, if any.
fn url_start(s: &[char]) -> Option<usize> {
    if s.last().is_none_or(|&c| !is_url_tail_char(c) || c.is_ascii_whitespace()) {
        return None;
    }
    // The match is the shortest suffix starting at a scheme start: scan candidates left to right
    // and take the first whose prefix is a valid scheme ("x://" or "mailto:") with no space.
    for i in 0..s.len() {
        let rest = &s[i..];
        if rest.iter().any(|c| matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r')) {
            continue;
        }
        let txt: String = rest.iter().collect();
        if let Some(p) = txt.find("://") {
            let scheme = &txt[..p];
            if !scheme.is_empty() && scheme.chars().next().unwrap().is_ascii_alphabetic() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) && txt.len() > p + 3 {
                return Some(i);
            }
        }
        if txt.starts_with("mailto:") && txt.len() > 7 {
            return Some(i);
        }
    }
    None
}

fn email_start(s: &[char]) -> Option<usize> {
    let local = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-/=?^_`{|}~.".contains(c);
    let dom_c = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.';
    let at = s.iter().rposition(|&c| c == '@')?;
    let d = &s[at + 1..];
    if d.is_empty() || !d.iter().all(|&c| dom_c(c)) || d[0] == '.' || *d.last().unwrap() == '.' {
        return None;
    }
    let mut i = at;
    while i > 0 && local(s[i - 1]) {
        i -= 1;
    }
    (i < at).then_some(i)
}

/// https://w3c.github.io/editing/docs/execCommand/#autolink
fn autolink(r: &mut Root, node: N, end: usize) {
    let mut p = bp(node, end);
    loop {
        let q = first_equivalent_point(r, p);
        if q == p {
            break;
        }
        p = q;
    }
    let (node, mut end) = (p.node, p.off);
    if !dom::is_text(r, node) {
        return;
    }
    let mut a = dom::parent(r, node);
    while let Some(x) = a {
        if is_tag(r, Some(x), "a") {
            return;
        }
        a = dom::parent(r, x);
    }
    let text: Vec<char> = dom::sub16(dom::data(r, node), 0, end).chars().collect();
    let ws_start = text.iter().rposition(|c| matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r')).map_or(0, |i| i + 1);
    let search = &text[ws_start..];
    let u16at = |chars: &[char], i: usize| chars[..i].iter().map(|c| c.len_utf16()).sum::<usize>();
    let (start, href) = if search.iter().collect::<String>().contains("://") || search.iter().collect::<String>().contains("mailto:") {
        let mut t = text.clone();
        let st = loop {
            if t.is_empty() {
                return;
            }
            if let Some(i) = url_start(&t) {
                break i;
            }
            t.pop();
        };
        end = u16at(&text, t.len());
        let st16 = u16at(&text, st);
        (st16, dom::sub16(dom::data(r, node), st16, end).to_string())
    } else if search.contains(&'@') {
        let mut t = text.clone();
        let st = loop {
            if t.is_empty() {
                return;
            }
            if let Some(i) = email_start(&t) {
                break i;
            }
            t.pop();
        };
        end = u16at(&text, t.len());
        let st16 = u16at(&text, st);
        (st16, format!("mailto:{}", dom::sub16(dom::data(r, node), st16, end)))
    } else {
        return;
    };
    let orig = active(r);
    let keep = orig.map(|(s, e)| range::new_native(r, s, e));
    set_both(r, bp(node, start), bp(node, end));
    super::inline::action(r, "createlink", &href);
    if let Some(k) = keep {
        if let Some((s, e)) = range::get(r, k) {
            set_both(r, s, e);
        }
        range::drop_native(r, k);
    }
}

pub fn action(r: &mut Root, cmd: &'static str, value: &str) -> Option<bool> {
    Some(match cmd {
        "delete" => delete_cmd(r),
        "forwarddelete" => forward_delete(r),
        "inserthorizontalrule" => insert_hr(r),
        "inserthtml" => insert_html(r, value),
        "insertimage" => insert_image(r, value),
        "insertlinebreak" => insert_line_break(r),
        "insertparagraph" => insert_paragraph(r),
        "inserttext" => insert_text(r, value),
        _ => return None,
    })
}
