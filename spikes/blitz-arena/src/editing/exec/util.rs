//! Editing APIs "Common definitions" and "Assorted common algorithms": node predicates
//! (editable, editing host, block/inline, visible, collapsed whitespace...), moving nodes
//! while preserving ranges, setTagName, wrap, allowed children.
//! https://w3c.github.io/editing/docs/execCommand/#common-definitions

use super::super::dom::{self, Kind, N};
use super::super::range::{self, Bp, bp};
use crate::engine::Root;
use std::cmp::Ordering;

pub type O = Option<N>;

pub fn is_html(r: &Root, n: O) -> bool {
    n.is_some_and(|n| dom::kind(r, n) == Kind::Element && dom::is_html(r, n))
}

/// An HTML element with one of the local names in `tags`.
pub fn is_html_in(r: &Root, n: O, tags: &[&str]) -> bool {
    n.is_some_and(|n| is_html(r, Some(n)) && tags.contains(&dom::name(r, n)))
}

pub fn is_tag(r: &Root, n: O, tag: &str) -> bool {
    is_html_in(r, n, &[tag])
}

pub fn is_el(r: &Root, n: O) -> bool {
    n.is_some_and(|n| dom::kind(r, n) == Kind::Element)
}

pub fn is_text(r: &Root, n: O) -> bool {
    n.is_some_and(|n| dom::is_text(r, n))
}

pub fn parent(r: &Root, n: O) -> O {
    dom::parent(r, n?)
}

pub const PROHIBITED_PARAGRAPH_CHILD: &[&str] = &[
    "address", "article", "aside", "blockquote", "caption", "center", "col", "colgroup", "dd", "details", "dir", "div", "dl", "dt", "fieldset", "figcaption", "figure", "footer", "form", "h1", "h2",
    "h3", "h4", "h5", "h6", "header", "hgroup", "hr", "li", "listing", "menu", "nav", "ol", "p", "plaintext", "pre", "section", "summary", "table", "tbody", "td", "tfoot", "th", "thead", "tr",
    "ul", "xmp",
];

pub fn is_prohibited_paragraph_child(r: &Root, n: O) -> bool {
    is_html_in(r, n, PROHIBITED_PARAGRAPH_CHILD)
}

pub fn display(r: &mut Root, n: N) -> String {
    dom::computed(r, n, "display")
}

/// https://w3c.github.io/editing/docs/execCommand/#block-node
pub fn is_block(r: &mut Root, n: O) -> bool {
    let Some(n) = n else { return false };
    match dom::kind(r, n) {
        Kind::Document | Kind::Fragment => true,
        Kind::Element => !matches!(display(r, n).as_str(), "inline" | "inline-block" | "inline-table" | "none" | ""),
        _ => false,
    }
}

pub fn is_inline(r: &mut Root, n: O) -> bool {
    n.is_some() && !is_block(r, n)
}

/// https://w3c.github.io/editing/docs/execCommand/#editing-host
pub fn is_editing_host(r: &Root, n: O) -> bool {
    let Some(n) = n else { return false };
    if !is_html(r, Some(n)) {
        return false;
    }
    if let Some(v) = dom::attr(r, n, "contenteditable") {
        let v = v.to_ascii_lowercase();
        if v.is_empty() || v == "true" || v == "plaintext-only" {
            return true;
        }
        if v == "false" {
            return false;
        }
    }
    // designMode: the document element of a document in design mode.
    r.js.editing.exec.design_mode && dom::parent(r, n).is_some_and(|p| dom::kind(r, p) == Kind::Document)
}

/// https://w3c.github.io/editing/docs/execCommand/#editable
pub fn is_editable(r: &Root, n: O) -> bool {
    let Some(n) = n else { return false };
    if is_editing_host(r, Some(n)) {
        return false;
    }
    if dom::kind(r, n) == Kind::Element && dom::attr(r, n, "contenteditable").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        return false;
    }
    let p = dom::parent(r, n);
    if !(is_editing_host(r, p) || is_editable(r, p)) {
        return false;
    }
    if is_html(r, Some(n)) {
        return true;
    }
    if dom::kind(r, n) == Kind::Element {
        let e = r.doc.get_node(n).and_then(|x| x.element_data());
        return e.is_some_and(|e| (&*e.name.local == "svg" && e.name.ns == blitz_dom::ns!(svg)) || (&*e.name.local == "math" && e.name.ns == blitz_dom::ns!(mathml)));
    }
    is_html(r, p)
}

pub fn has_editable_descendants(r: &Root, n: N) -> bool {
    dom::kids(r, n).into_iter().any(|c| is_editable(r, Some(c)) || has_editable_descendants(r, c))
}

pub fn editing_host_of(r: &Root, n: O) -> O {
    let n = n?;
    if is_editing_host(r, Some(n)) {
        return Some(n);
    }
    if !is_editable(r, Some(n)) {
        return None;
    }
    let mut a = dom::parent(r, n);
    while let Some(x) = a {
        if is_editing_host(r, Some(x)) {
            return Some(x);
        }
        a = dom::parent(r, x);
    }
    None
}

pub fn in_same_editing_host(r: &Root, a: O, b: O) -> bool {
    let h = editing_host_of(r, a);
    h.is_some() && h == editing_host_of(r, b)
}

/// Border-box height of `n` after a forced layout.
fn height(r: &mut Root, n: N) -> f64 {
    crate::webstd::fresh(&mut r.doc);
    r.doc.get_client_bounding_rect(n).map_or(0.0, |b| b.height)
}

/// The nearest non-inline ancestor-or-self used as the measuring reference, with its height
/// constraints lifted (restored by the returned closure data).
fn measure_ref(r: &mut Root, br: N) -> Option<(N, Option<String>)> {
    let mut rf = dom::parent(r, br)?;
    while display(r, rf) == "inline" {
        rf = dom::parent(r, rf)?;
    }
    if !dom::is_element(r, rf) {
        return None;
    }
    let old = dom::attr(r, rf, "style").map(str::to_string);
    dom::style_set(r, rf, "height", "auto");
    dom::style_set(r, rf, "max-height", "none");
    dom::style_set(r, rf, "min-height", "0");
    Some((rf, old))
}

fn restore_style(r: &mut Root, n: N, old: Option<String>) {
    match old {
        Some(s) => dom::set_attr(r, n, "style", &s),
        None => dom::remove_attr(r, n, "style"),
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#collapsed-line-break (measured like the
/// reference implementation: does a zero-width space after it make the block taller?)
pub fn is_collapsed_line_break(r: &mut Root, br: O) -> bool {
    let Some(br) = br.filter(|&b| is_tag(r, Some(b), "br")) else { return false };
    let Some((rf, old)) = measure_ref(r, br) else { return false };
    let h0 = height(r, rf);
    let p = dom::parent(r, br).unwrap();
    let zw = dom::create_text(r, "\u{200b}");
    let next = dom::next_sibling(r, br);
    raw_insert(r, p, zw, next);
    let h1 = height(r, rf);
    raw_remove(r, zw);
    restore_style(r, rf, old);
    h0 > 0.0 && h0 < h1 - 5.0
}

/// https://w3c.github.io/editing/docs/execCommand/#extraneous-line-break
pub fn is_extraneous_line_break(r: &mut Root, br: O) -> bool {
    let Some(br) = br.filter(|&b| is_tag(r, Some(b), "br")) else { return false };
    let p = dom::parent(r, br);
    if is_tag(r, p, "li") && p.is_some_and(|p| dom::child_count(r, p) == 1) {
        return false;
    }
    let Some((rf, old)) = measure_ref(r, br) else { return false };
    let br_style = dom::attr(r, br, "style").map(str::to_string);
    let h0 = height(r, rf);
    dom::set_attr(r, br, "style", "display:none");
    let h1 = height(r, rf);
    restore_style(r, rf, old);
    restore_style(r, br, br_style);
    h0 == h1
}

/// Tree insert/remove without live range updates (measurement probes).
fn raw_insert(r: &mut Root, parent: N, node: N, before: O) {
    let mut m = r.doc.mutate();
    match before {
        Some(b) => m.insert_nodes_before(b, &[node]),
        None => m.append_children(parent, &[node]),
    }
}

fn raw_remove(r: &mut Root, node: N) {
    r.doc.mutate().remove_and_drop_node(node);
}

fn white_space(r: &mut Root, n: N) -> String {
    dom::computed(r, n, "white-space")
}

/// https://w3c.github.io/editing/docs/execCommand/#whitespace-node
pub fn is_whitespace_node(r: &mut Root, n: O) -> bool {
    let Some(n) = n.filter(|&n| dom::is_text(r, n)) else { return false };
    let d = dom::data(r, n);
    if d.is_empty() {
        return true;
    }
    let all = |set: &[char]| d.chars().all(|c| set.contains(&c));
    let (a, b) = (all(&['\t', '\n', '\r', ' ']), all(&['\t', '\r', ' ']));
    let Some(p) = dom::parent(r, n).filter(|&p| dom::is_element(r, p)) else { return false };
    if !a && !b {
        return false;
    }
    let ws = white_space(r, p);
    (a && matches!(ws.as_str(), "normal" | "nowrap")) || (b && ws == "pre-line")
}

/// https://w3c.github.io/editing/docs/execCommand/#collapsed-whitespace-node
pub fn is_collapsed_whitespace_node(r: &mut Root, n: O) -> bool {
    if !is_whitespace_node(r, n) {
        return false;
    }
    let n = n.unwrap();
    if dom::data(r, n).is_empty() {
        return true;
    }
    let Some(mut ancestor) = dom::parent(r, n) else { return true };
    let mut a = Some(ancestor);
    while let Some(x) = a {
        if dom::is_element(r, x) && display(r, x) == "none" {
            return true;
        }
        a = dom::parent(r, x);
    }
    while !is_block(r, Some(ancestor)) {
        match dom::parent(r, ancestor) {
            Some(p) => ancestor = p,
            None => break,
        }
    }
    let mut reference = n;
    while reference != ancestor {
        let Some(p) = dom::preceding(r, reference) else { break };
        reference = p;
        if is_block(r, Some(reference)) || is_tag(r, Some(reference), "br") {
            return true;
        }
        if (dom::is_text(r, reference) && !is_whitespace_node(r, Some(reference))) || is_tag(r, Some(reference), "img") {
            break;
        }
    }
    let stop = dom::following(r, ancestor, true);
    let mut reference = Some(n);
    while reference != stop {
        reference = reference.and_then(|x| dom::following(r, x, false));
        if is_block(r, reference) || is_tag(r, reference, "br") {
            return true;
        }
        if (is_text(r, reference) && !is_whitespace_node(r, reference)) || is_tag(r, reference, "img") {
            break;
        }
    }
    false
}

/// https://w3c.github.io/editing/docs/execCommand/#visible
pub fn is_visible(r: &mut Root, n: O) -> bool {
    let Some(n) = n else { return false };
    let mut a = Some(n);
    while let Some(x) = a {
        if dom::is_element(r, x) && display(r, x) == "none" {
            return false;
        }
        a = dom::parent(r, x);
    }
    if is_block(r, Some(n)) || (dom::is_text(r, n) && !is_collapsed_whitespace_node(r, Some(n))) || is_tag(r, Some(n), "img") || (is_tag(r, Some(n), "br") && !is_extraneous_line_break(r, Some(n))) {
        return true;
    }
    dom::kids(r, n).into_iter().any(|c| is_visible(r, Some(c)))
}

pub fn is_invisible(r: &mut Root, n: O) -> bool {
    // <head> renders nothing but a deletion must not sweep it away (designMode).
    n.is_some() && !is_tag(r, n, "head") && !is_visible(r, n)
}

/// https://w3c.github.io/editing/docs/execCommand/#collapsed-block-prop
pub fn is_collapsed_block_prop(r: &mut Root, n: O) -> bool {
    if is_collapsed_line_break(r, n) && !is_extraneous_line_break(r, n) {
        return true;
    }
    if !is_inline(r, n) || !is_el(r, n) {
        return false;
    }
    let mut has = false;
    for c in dom::kids(r, n.unwrap()) {
        let prop = is_collapsed_block_prop(r, Some(c));
        if !is_invisible(r, Some(c)) && !prop {
            return false;
        }
        has |= prop;
    }
    has
}

// ---------------------------------------------------------------------------------------
// Moving nodes.

/// https://w3c.github.io/editing/docs/execCommand/#preserving-ranges: move `node` to
/// `new_parent` at `new_index` (None = append), adjusting every live range like the spec
/// adjusts the selection's and the active range.
pub fn move_preserving_ranges(r: &mut Root, node: N, new_parent: N, new_index: Option<usize>) {
    let new_index = new_index.unwrap_or_else(|| dom::child_count(r, new_parent));
    let old_parent = dom::parent(r, node);
    let old_index = dom::index(r, node);
    let fix = |p: &mut Bp| {
        if p.node == new_parent && p.off > new_index {
            p.off += 1;
        }
        if Some(p.node) == old_parent && (p.off == old_index || p.off == old_index + 1) {
            p.node = new_parent;
            p.off = p.off + new_index - old_index;
        } else if Some(p.node) == old_parent && p.off > old_index + 1 {
            p.off -= 1;
        }
    };
    let saved: Vec<(usize, Bp, Bp)> = r
        .js
        .editing
        .ranges
        .slots
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let l = (*l)?;
            let (mut s, mut e) = (l.start, l.end);
            fix(&mut s);
            fix(&mut e);
            Some((i, s, e))
        })
        .collect();
    // new_index counts children before the move; the node itself may sit before it.
    let mut before = dom::child_at(r, new_parent, new_index);
    if before == Some(node) {
        before = dom::next_sibling(r, node);
    }
    dom::insert_before(r, new_parent, node, before);
    for (i, s, e) in saved {
        range::set(r, i, s, e);
    }
    r.js.editing.sel_version += 1;
}

/// https://w3c.github.io/editing/docs/execCommand/#set-the-tag-name
pub fn set_tag_name(r: &mut Root, el: N, name: &str) -> N {
    if is_tag(r, Some(el), name) {
        return el;
    }
    let Some(p) = dom::parent(r, el) else { return el };
    let repl = dom::create_element(r, name);
    dom::insert_before(r, p, repl, Some(el));
    for a in dom::attr_names(r, el) {
        let v = dom::attr(r, el, &a).unwrap_or("").to_string();
        dom::set_attr(r, repl, &a, &v);
    }
    while let Some(c) = dom::first_child(r, el) {
        move_preserving_ranges(r, c, repl, None);
    }
    dom::remove(r, el);
    repl
}

/// https://w3c.github.io/editing/docs/execCommand/#remove-extraneous-line-breaks-before
pub fn remove_extraneous_line_breaks_before(r: &mut Root, node: N) {
    let Some(mut rf) = dom::prev_sibling(r, node) else { return };
    while let Some(l) = dom::last_child(r, rf) {
        rf = l;
    }
    while is_invisible(r, Some(rf)) && !is_extraneous_line_break(r, Some(rf)) && Some(rf) != dom::parent(r, node) {
        match dom::preceding(r, rf) {
            Some(p) => rf = p,
            None => return,
        }
    }
    if is_editable(r, Some(rf)) && is_extraneous_line_break(r, Some(rf)) {
        dom::remove(r, rf);
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#remove-extraneous-line-breaks-at-the-end-of
pub fn remove_extraneous_line_breaks_at_end(r: &mut Root, node: N) {
    let mut rf = node;
    while let Some(l) = dom::last_child(r, rf) {
        rf = l;
    }
    while is_invisible(r, Some(rf)) && !is_extraneous_line_break(r, Some(rf)) && rf != node {
        match dom::preceding(r, rf) {
            Some(p) => rf = p,
            None => return,
        }
    }
    if is_editable(r, Some(rf)) && is_extraneous_line_break(r, Some(rf)) {
        while let Some(p) = dom::parent(r, rf).filter(|&p| is_editable(r, Some(p)) && is_invisible(r, Some(p))) {
            rf = p;
        }
        dom::remove(r, rf);
    }
}

pub fn remove_extraneous_line_breaks_from(r: &mut Root, node: N) {
    remove_extraneous_line_breaks_before(r, node);
    remove_extraneous_line_breaks_at_end(r, node);
}

/// https://w3c.github.io/editing/docs/execCommand/#wrap
pub fn wrap(r: &mut Root, mut list: Vec<N>, sibling_ok: &mut dyn FnMut(&mut Root, N) -> bool, new_parent: &mut dyn FnMut(&mut Root) -> O) -> O {
    if list.is_empty() {
        return None;
    }
    let all_invisible = list.iter().all(|&n| is_invisible(r, Some(n)));
    if all_invisible && !list.iter().any(|&n| is_tag(r, Some(n), "br")) {
        return None;
    }
    dom::parent(r, list[0])?;
    let last = *list.last().unwrap();
    if is_inline(r, Some(last)) && !is_tag(r, Some(last), "br") {
        let nx = dom::next_sibling(r, last);
        if is_tag(r, nx, "br") {
            list.push(nx.unwrap());
        }
    }
    while let Some(p) = dom::prev_sibling(r, list[0]).filter(|&p| is_invisible(r, Some(p))) {
        list.insert(0, p);
    }
    while let Some(nx) = dom::next_sibling(r, *list.last().unwrap()).filter(|&x| is_invisible(r, Some(x))) {
        list.push(nx);
    }
    let first_prev = dom::prev_sibling(r, list[0]);
    let last_next = dom::next_sibling(r, *list.last().unwrap());
    let np = if first_prev.is_some_and(|p| is_editable(r, Some(p)) && sibling_ok(r, p)) {
        first_prev
    } else if last_next.is_some_and(|x| is_editable(r, Some(x)) && sibling_ok(r, x)) {
        last_next
    } else {
        new_parent(r)
    };
    let np = np?;
    let act = super::active_slot(r);
    if dom::parent(r, np).is_none() {
        let p = dom::parent(r, list[0]).unwrap();
        dom::insert_before(r, p, np, Some(list[0]));
        // The insertion already moved later boundary points of live ranges; the reference
        // implementation also moves points sitting exactly at the new parent's index.
        if let Some(a) = act {
            if let Some((mut s, mut e)) = range::get(r, a) {
                let i = dom::index(r, np);
                if s.node == p && s.off == i {
                    s.off += 1;
                }
                if e.node == p && e.off == i {
                    e.off += 1;
                }
                range::set(r, a, s, e);
            }
        }
    }
    let original_parent = dom::parent(r, list[0]);
    if dom::tree_order(r, np, list[0]) == Ordering::Less {
        let vis: Vec<N> = dom::kids(r, np).into_iter().filter(|&c| is_visible(r, Some(c))).collect();
        let first_vis = list.iter().copied().find(|&n| is_visible(r, Some(n)));
        if !is_inline(r, Some(np)) && is_inline(r, vis.last().copied()) && is_inline(r, first_vis) && !is_tag(r, dom::last_child(r, np), "br") {
            let br = dom::create_element(r, "br");
            dom::append(r, np, br);
        }
        for &n in &list {
            move_preserving_ranges(r, n, np, None);
        }
    } else {
        let vis: Vec<N> = dom::kids(r, np).into_iter().filter(|&c| is_visible(r, Some(c))).collect();
        let last_vis = list.iter().rev().copied().find(|&n| is_visible(r, Some(n)));
        if !is_inline(r, Some(np)) && is_inline(r, vis.first().copied()) && is_inline(r, last_vis) && !is_tag(r, list.last().copied(), "br") {
            let br = dom::create_element(r, "br");
            let f = dom::first_child(r, np);
            dom::insert_before(r, np, br, f);
        }
        for &n in list.iter().rev() {
            move_preserving_ranges(r, n, np, Some(0));
        }
    }
    if let Some(op) = original_parent {
        if is_editable(r, Some(op)) && dom::child_count(r, op) == 0 {
            dom::remove(r, op);
        }
    }
    if let Some(nx) = dom::next_sibling(r, np).filter(|&x| is_editable(r, Some(x)) && sibling_ok(r, x)) {
        if !is_inline(r, Some(np)) && is_inline(r, dom::last_child(r, np)) && is_inline(r, dom::first_child(r, nx)) && !is_tag(r, dom::last_child(r, np), "br") {
            let br = dom::create_element(r, "br");
            dom::append(r, np, br);
        }
        while let Some(c) = dom::first_child(r, nx) {
            move_preserving_ranges(r, c, np, None);
        }
        dom::remove(r, nx);
    }
    remove_extraneous_line_breaks_from(r, np);
    Some(np)
}

const INLINE_CONTENTS: &[&str] = &[
    "a", "abbr", "b", "bdi", "bdo", "cite", "code", "dfn", "em", "h1", "h2", "h3", "h4", "h5", "h6", "i", "kbd", "mark", "p", "pre", "q", "rp", "rt", "ruby", "s", "samp", "small", "span", "strong",
    "sub", "sup", "u", "var", "acronym", "listing", "strike", "xmp", "big", "blink", "font", "marquee", "nobr", "tt",
];

pub fn is_element_with_inline_contents(r: &Root, n: O) -> bool {
    is_html_in(r, n, INLINE_CONTENTS)
}

fn is_heading(s: &str) -> bool {
    s.len() == 2 && s.starts_with('h') && (b'1'..=b'6').contains(&s.as_bytes()[1])
}

/// A child or parent for `is_allowed_child`: a node, or an element name.
#[derive(Clone, Copy)]
pub enum C<'a> {
    Node(N),
    Name(&'a str),
}

/// https://w3c.github.io/editing/docs/execCommand/#allowed-child
pub fn is_allowed_child(r: &Root, child: C, parent: C) -> bool {
    let table_like = ["colgroup", "table", "tbody", "tfoot", "thead", "tr"];
    let pname: Option<&str> = match parent {
        C::Name(s) => Some(s),
        C::Node(p) if is_html(r, Some(p)) => Some(dom::name(r, p)),
        _ => None,
    };
    if let C::Node(c) = child {
        if dom::is_text(r, c) && pname.is_some_and(|p| table_like.contains(&p)) && !dom::data(r, c).chars().all(|ch| matches!(ch, ' ' | '\t' | '\n' | '\x0c' | '\r')) {
            return false;
        }
    }
    let child_is_text = matches!(child, C::Node(c) if dom::is_text(r, c));
    if pname.is_some_and(|p| ["script", "style", "plaintext", "xmp"].contains(&p)) && !child_is_text {
        return false;
    }
    if let C::Node(c) = child {
        if matches!(dom::kind(r, c), Kind::Document | Kind::Fragment) {
            return false;
        }
    }
    let child_name: &str = match child {
        C::Name(s) => s,
        C::Node(c) if is_html(r, Some(c)) => dom::name(r, c),
        C::Node(_) => return true,
    };
    let mut parent_name = match parent {
        C::Name(s) => s,
        C::Node(p) => {
            if is_html(r, Some(p)) {
                let mut a = Some(p);
                while let Some(x) = a {
                    if child_name == "a" && is_tag(r, Some(x), "a") {
                        return false;
                    }
                    if PROHIBITED_PARAGRAPH_CHILD.contains(&child_name) && is_element_with_inline_contents(r, Some(x)) {
                        return false;
                    }
                    if is_heading(child_name) && is_html(r, Some(x)) && is_heading(dom::name(r, x)) {
                        return false;
                    }
                    a = dom::parent(r, x);
                }
                dom::name(r, p)
            } else {
                return matches!(dom::kind(r, p), Kind::Element | Kind::Fragment);
            }
        }
    };
    if parent_name.is_empty() {
        parent_name = "";
    }
    match parent_name {
        "colgroup" => return child_name == "col",
        "table" => return ["caption", "col", "colgroup", "tbody", "td", "tfoot", "th", "thead", "tr"].contains(&child_name),
        "tbody" | "thead" | "tfoot" => return ["td", "th", "tr"].contains(&child_name),
        "tr" => return ["td", "th"].contains(&child_name),
        "dl" => return ["dt", "dd"].contains(&child_name),
        "dir" | "ol" | "ul" => return ["dir", "li", "ol", "ul"].contains(&child_name),
        "hgroup" => return is_heading(child_name),
        _ => {}
    }
    if ["body", "caption", "col", "colgroup", "frame", "frameset", "head", "html", "tbody", "td", "tfoot", "th", "thead", "tr"].contains(&child_name) {
        return false;
    }
    if ["dd", "dt"].contains(&child_name) && parent_name != "dl" {
        return false;
    }
    if child_name == "li" && parent_name != "ol" && parent_name != "ul" {
        return false;
    }
    let h: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];
    let table: [(&[&str], &[&str]); 7] = [
        (&["a"], &["a"]),
        (&["dd", "dt"], &["dd", "dt"]),
        (h, h),
        (&["li"], &["li"]),
        (&["nobr"], &["nobr"]),
        (INLINE_CONTENTS, PROHIBITED_PARAGRAPH_CHILD),
        (&["td", "th"], &["caption", "col", "colgroup", "tbody", "td", "tfoot", "th", "thead", "tr"]),
    ];
    !table.iter().any(|(ps, cs)| ps.contains(&parent_name) && cs.contains(&child_name))
}

// ---------------------------------------------------------------------------------------
// Range helpers over (start, end) pairs.

pub fn is_contained(r: &Root, n: N, s: Bp, e: Bp) -> bool {
    range::contained(r, n, s, e)
}

/// The node to start a contained-nodes walk from, and the node to stop at.
fn walk_bounds(r: &Root, s: Bp, e: Bp) -> (O, O) {
    let start = if dom::child_count(r, s.node) > 0 && s.off < dom::child_count(r, s.node) {
        dom::child_at(r, s.node, s.off)
    } else if s.off == dom::length(r, s.node) {
        dom::following(r, s.node, true)
    } else {
        dom::following(r, s.node, false)
    };
    let stop = if dom::child_count(r, e.node) > 0 && e.off < dom::child_count(r, e.node) { dom::child_at(r, e.node, e.off) } else { dom::following(r, e.node, true) };
    (start, stop)
}

fn before(r: &Root, a: N, stop: O) -> bool {
    match stop {
        None => true,
        Some(s) => dom::tree_order(r, a, s) == Ordering::Less,
    }
}

/// Contained nodes (omitting those with a returned ancestor) for which `cond` holds.
pub fn contained_nodes(r: &mut Root, s: Bp, e: Bp, cond: &mut dyn FnMut(&mut Root, N) -> bool) -> Vec<N> {
    let (mut node, stop) = walk_bounds(r, s, e);
    let mut out = Vec::new();
    while let Some(n) = node.filter(|&n| before(r, n, stop)) {
        if is_contained(r, n, s, e) && cond(r, n) {
            out.push(n);
            node = dom::following(r, n, true);
            continue;
        }
        node = dom::following(r, n, false);
    }
    out
}

/// https://w3c.github.io/editing/docs/execCommand/#effectively-contained
pub fn is_effectively_contained(r: &Root, n: O, s: Bp, e: Bp) -> bool {
    let Some(n) = n else { return false };
    if s == e {
        return false;
    }
    if is_contained(r, n, s, e) {
        return true;
    }
    if n == s.node && dom::is_text(r, n) && dom::length(r, n) != s.off {
        return true;
    }
    if n == e.node && dom::is_text(r, n) && e.off != 0 {
        return true;
    }
    let kids = dom::kids(r, n);
    !kids.is_empty()
        && kids.iter().all(|&c| is_effectively_contained(r, Some(c), s, e))
        && (!dom::is_ancestor(r, n, s.node) || !dom::is_text(r, s.node) || s.off == 0)
        && (!dom::is_ancestor(r, n, e.node) || !dom::is_text(r, e.node) || e.off == dom::length(r, e.node))
}

fn effective_walk(r: &mut Root, s: Bp, e: Bp, all: bool, cond: &mut dyn FnMut(&mut Root, N) -> bool) -> Vec<N> {
    let mut node = s.node;
    while let Some(p) = dom::parent(r, node).filter(|&p| is_effectively_contained(r, Some(p), s, e)) {
        node = p;
    }
    let stop = dom::following(r, e.node, true);
    let mut out = Vec::new();
    let mut cur = Some(node);
    while let Some(n) = cur.filter(|&n| before(r, n, stop)) {
        if is_effectively_contained(r, Some(n), s, e) && cond(r, n) {
            out.push(n);
            if !all {
                cur = dom::following(r, n, true);
                continue;
            }
        }
        cur = dom::following(r, n, false);
    }
    out
}

pub fn effectively_contained_nodes(r: &mut Root, s: Bp, e: Bp, cond: &mut dyn FnMut(&mut Root, N) -> bool) -> Vec<N> {
    effective_walk(r, s, e, false, cond)
}

pub fn all_effectively_contained_nodes(r: &mut Root, s: Bp, e: Bp, cond: &mut dyn FnMut(&mut Root, N) -> bool) -> Vec<N> {
    effective_walk(r, s, e, true, cond)
}

pub fn yes(_: &mut Root, _: N) -> bool {
    true
}

pub fn pos(r: &Root, a: Bp, b: Bp) -> Ordering {
    range::cmp(r, a, b)
}

pub fn bpo(n: N, o: usize) -> Bp {
    bp(n, o)
}
