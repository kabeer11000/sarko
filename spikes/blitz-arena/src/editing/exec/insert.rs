//! The insertion commands: insertText (with autolinking), insertParagraph,
//! insertLineBreak, insertHTML, insertImage, insertHorizontalRule.
//! https://w3c.github.io/editing/docs/execCommand/#inserthorizontalrule

use super::super::dom::{self, Kind, N};
use super::super::range::{self, Bp, bp};
use super::block::*;
use super::blockcmd::fix_disallowed_ancestors;
use super::delete::{DEFAULT, Flags, any_allowed_ancestor, canonicalize_whitespace, child, delete_selection, pre};
use super::util::*;
use super::{active, active_slot, collapse_both, set_both};
use crate::engine::Root;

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

/// A collapsed active range inside a void element (script can put it there) moves to just
/// before the element, as Blink does (WPT editing/other/insert-text-in-void-element).
fn out_of_void(r: &mut Root) {
    let Some((s, e)) = active(r) else { return };
    if s == e && is_html_in(r, Some(s.node), &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"]) {
        if let Some(p) = dom::parent(r, s.node) {
            let i = dom::index(r, s.node);
            set_both(r, bp(p, i), bp(p, i));
        }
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
    // "Call collapse() on the context object's Selection" (the reference sets its range).
    let a = after(r, last);
    set_both(r, a, a);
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
        // The end of an inline editing host ends its last line too, whatever follows it.
        let host_end = editing_host_of(r, Some(t)).is_some_and(|h| !dom::following(r, t, true).is_some_and(|f| dom::is_ancestor(r, h, f)));
        if s.node == t && s.off == dom::length(r, t) && (host_end || precedes_line_break(r, t)) && !is_tag(r, dom::next_sibling(r, t), "br") {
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
    let host_end = editing_host_of(r, Some(br)).is_some_and(|h| !dom::following(r, br, true).is_some_and(|f| dom::is_ancestor(r, h, f)));
    if host_end || is_collapsed_line_break(r, Some(br)) {
        let br2 = dom::create_element(r, "br");
        insert_at_active(r, br2);
        let a = after(r, br);
        set_both(r, a, a);
    }
    true
}

fn insert_paragraph(r: &mut Root) -> bool {
    out_of_void(r);
    delete_selection(r, DEFAULT);
    if !start_editable(r) {
        return true;
    }
    // Browsers insert a line break instead when the editing host cannot hold paragraphs: it
    // is inline, or its element cannot contain the paragraph separator (<span>, <p>).
    let (s, _) = active(r).unwrap();
    if super::delete::is_head_metadata(r, s.node) {
        return true; // a shown <script> or <title> of the head is not split
    }
    let sep = r.js.editing.exec.sep;
    if let Some(h) = editing_host_of(r, Some(s.node)).filter(|&h| dom::is_element(r, h) && (matches!(display(r, h).as_str(), "inline" | "inline-block") || !is_allowed_child(r, C::Name(sep), C::Node(h)))) {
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
    // A paragraph styled inline does not look split by a second one beside it: each half gets
    // its own <div> (WPT editing/other/insertparagraph-with-white-space-style).
    let styled_inline = matches!(cname.as_str(), "p" | "div") && matches!(display(r, container).as_str(), "inline" | "inline-block");
    let old_paragraph = container;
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
    if styled_inline {
        wrap_halves(r, old_paragraph, nc);
    }
    // The split may cut a white-space sequence: a space now ending the first paragraph would
    // be invisible. Browsers normalize both new edges.
    let end = dom::length(r, container);
    canonicalize_whitespace(r, container, end, false);
    canonicalize_whitespace(r, nc, 0, false);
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

/// Put `first` and the paragraph `second` split off it into separate <div>s. A bare <div>
/// already wrapping `first` alone is reused.
fn wrap_halves(r: &mut Root, first: N, second: N) {
    let Some(p) = dom::parent(r, first) else { return };
    let wrapped = is_tag(r, Some(p), "div") && dom::attr_names(r, p).is_empty() && dom::child_count(r, p) == 2 && is_editable(r, Some(p));
    if !wrapped && !is_allowed_child(r, C::Name("div"), C::Node(p)) {
        return;
    }
    let outer = if wrapped {
        p
    } else {
        let d = dom::create_element(r, "div");
        dom::insert_before(r, p, d, Some(first));
        move_preserving_ranges(r, first, d, None);
        d
    };
    let Some(parent) = dom::parent(r, outer) else { return };
    let d = dom::create_element(r, "div");
    let next = dom::next_sibling(r, outer);
    dom::insert_before(r, parent, d, next);
    move_preserving_ranges(r, second, d, None);
}

/// Before a typed character, and before the overrides are recorded around the command.
pub(super) fn before_typing(r: &mut Root) {
    if let Some((s, e)) = active(r) {
        if r.js.editing.exec.user && s == e && r.js.editing.exec.typed != Some((s.node, s.off)) {
            leave_link(r, s.node, s.off);
        }
    }
}

/// Text typed at a caret on the edge of a link goes outside it, as browsers do
/// (WPT editing/other/typing-around-link-element-*).
fn leave_link(r: &mut Root, node: N, off: usize) {
    for at_end in [true, false] {
        let edge = |r: &Root, n: N| if at_end { off == dom::length(r, n) } else { off == 0 };
        if !edge(r, node) {
            continue;
        }
        let mut n = node;
        while let Some(p) = dom::parent(r, n) {
            if !is_editable(r, Some(n)) {
                break;
            }
            if is_tag(r, Some(n), "a") && dom::attr(r, n, "href").is_some() {
                outside_link(r, n, at_end);
                // Nor is the link re-made around what is typed next.
                r.js.editing.exec.drop_value_override("createlink");
                return;
            }
            let sibling = if at_end { dom::next_sibling(r, n) } else { dom::prev_sibling(r, n) };
            if sibling.is_some() {
                break;
            }
            n = p;
        }
    }
}

/// Put the caret beside `link`, keeping the formatting that wraps its whole content: a link
/// alone in its parent moves inside that formatting (`<a><b>x</b></a>` -> `<b><a>x</a></b>`,
/// as WPT typing-around-link-element expects); beside other content the typed text gets copies of it.
fn outside_link(r: &mut Root, link: N, at_end: bool) {
    let Some(mut p) = dom::parent(r, link) else { return };
    let mut wraps = Vec::new();
    let mut x = link;
    while dom::child_count(r, x) == 1 && is_html_in(r, dom::first_child(r, x), &["b", "i", "u", "s", "strike", "strong", "em", "font", "sub", "sup", "code", "tt", "big", "small"]) {
        x = dom::first_child(r, x).unwrap();
        wraps.push(x);
    }
    let alone = dom::kids(r, p).into_iter().all(|c| c == link || is_tag(r, Some(c), "br") || !is_visible(r, Some(c)));
    if alone {
        for &w in &wraps {
            let i = dom::index(r, link);
            move_preserving_ranges(r, w, p, Some(i));
            while let Some(c) = dom::first_child(r, w) {
                move_preserving_ranges(r, c, link, None);
            }
            move_preserving_ranges(r, link, w, None);
            p = w;
        }
    }
    let mut at = bp(p, dom::index(r, link) + usize::from(at_end));
    if !alone {
        for &w in &wraps {
            let c = dom::clone_shallow(r, w);
            dom::remove_attr(r, c, "id");
            let next = dom::child_at(r, at.node, at.off);
            dom::insert_before(r, at.node, c, next);
            at = bp(c, 0);
        }
    }
    set_both(r, at, at);
}

fn insert_text(r: &mut Root, value: &str) -> bool {
    out_of_void(r);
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
    if value == " " {
        keep_last_space(r);
    }
    if matches!(value, " " | "\t" | "\n" | "\x0c" | "\r") {
        let (s, _) = active(r).unwrap();
        autolink(r, s.node, s.off);
    }
    collapse_both(r, false);
    true
}

/// A typed space that ends its text node is an NBSP, as Chrome inserts it: the node after may
/// not show it otherwise (WPT editing/whitespaces/chrome-compat).
fn keep_last_space(r: &mut Root) {
    // The typed text is still selected here; its end is what matters.
    let Some((s, e)) = active(r) else { return };
    let (mut node, mut offset) = (e.node, e.off);
    if let Some(c) = child(r, node, offset.checked_sub(1)).filter(|&c| dom::is_text(r, c)) {
        (node, offset) = (c, dom::length(r, c));
    }
    if !dom::is_text(r, node) || offset == 0 || offset != dom::length(r, node) || !dom::data(r, node).ends_with(' ') {
        return;
    }
    if !pre(r, node) {
        let _ = dom::replace_data(r, node, offset - 1, 1, "\u{a0}");
        set_both(r, s, e); // replacing the character moved boundaries around it
    }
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
        "delete" => super::delete::delete_cmd(r),
        "forwarddelete" => super::delete::forward_delete(r),
        "inserthorizontalrule" => insert_hr(r),
        "inserthtml" => insert_html(r, value),
        "insertimage" => insert_image(r, value),
        "insertlinebreak" => insert_line_break(r),
        "insertparagraph" => insert_paragraph(r),
        "inserttext" => {
            let done = insert_text(r, value);
            r.js.editing.exec.typed = active(r).map(|(s, _)| (s.node, s.off));
            done
        }
        _ => return None,
    })
}
