//! Block formatting command actions: formatBlock, indent, outdent, insertOrderedList,
//! insertUnorderedList, justify*, and their algorithms (fix disallowed ancestors, normalize
//! sublists, indent/outdent nodes, toggle lists, justify the selection).
//! https://w3c.github.io/editing/docs/execCommand/#block-formatting-commands

use super::super::dom::{self, Kind, N};
use super::block::*;
use super::inline::{record_values, restore_values};
use super::util::*;
use super::active;
use crate::engine::Root;

/// https://w3c.github.io/editing/docs/execCommand/#fix-disallowed-ancestors
pub fn fix_disallowed_ancestors(r: &mut Root, node: O) {
    let Some(mut node) = node else { return };
    if !is_editable(r, Some(node)) {
        return;
    }
    let mut anc = dom::parent(r, node);
    let mut any_ok = false;
    while let Some(a) = anc {
        if in_same_editing_host(r, Some(node), Some(a)) && is_allowed_child(r, C::Node(node), C::Node(a)) {
            any_ok = true;
            break;
        }
        anc = dom::parent(r, a);
    }
    if !any_ok {
        if is_html_in(r, Some(node), &["dd", "dt"]) {
            wrap(r, vec![node], &mut |r, s| is_tag(r, Some(s), "dl") && dom::attr_count(r, s) == 0, &mut |r| Some(dom::create_element(r, "dl")));
            return;
        }
        let host = editing_host_of(r, Some(node));
        if !host.is_some_and(|h| is_allowed_child(r, C::Name("p"), C::Node(h))) {
            return;
        }
        if !is_prohibited_paragraph_child(r, Some(node)) {
            return;
        }
        let sep = r.js.editing.exec.sep;
        node = set_tag_name(r, node, sep);
        fix_disallowed_ancestors(r, Some(node));
        for c in dom::kids(r, node) {
            if is_prohibited_paragraph_child(r, Some(c)) {
                let v = record_values(r, &[c]);
                split_parent(r, &[c]);
                restore_values(r, v);
            }
        }
        return;
    }
    let v = record_values(r, &[node]);
    while let Some(p) = dom::parent(r, node) {
        if is_allowed_child(r, C::Node(node), C::Node(p)) {
            break;
        }
        let before = dom::parent(r, node);
        split_parent(r, &[node]);
        if dom::parent(r, node) == before {
            break; // could not split further (not editable)
        }
    }
    restore_values(r, v);
}

/// https://w3c.github.io/editing/docs/execCommand/#normalize-sublists
pub fn normalize_sublists(r: &mut Root, item: N) {
    if !is_tag(r, Some(item), "li") || !is_editable(r, Some(item)) || !is_editable(r, dom::parent(r, item)) {
        return;
    }
    let mut new_item: O = None;
    while dom::kids(r, item).into_iter().any(|c| is_html_in(r, Some(c), &["ol", "ul"])) {
        let child = dom::last_child(r, item).unwrap();
        let ws = dom::is_text(r, child) && dom::data(r, child).chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r'));
        if is_html_in(r, Some(child), &["ol", "ul"]) || (new_item.is_none() && ws) {
            new_item = None;
            let p = dom::parent(r, item).unwrap();
            let i = 1 + dom::index(r, item);
            move_preserving_ranges(r, child, p, Some(i));
        } else {
            let ni = match new_item {
                Some(x) => x,
                None => {
                    let x = dom::create_element(r, "li");
                    let p = dom::parent(r, item).unwrap();
                    let nx = dom::next_sibling(r, item);
                    dom::insert_before(r, p, x, nx);
                    new_item = Some(x);
                    x
                }
            };
            move_preserving_ranges(r, child, ni, Some(0));
        }
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#indent
pub fn indent_nodes(r: &mut Root, list: Vec<N>) {
    let Some(&first) = list.first() else { return };
    let p = dom::parent(r, first);
    if is_html_in(r, p, &["ol", "ul"]) {
        let tag = dom::name(r, p.unwrap()).to_string();
        let t2 = tag.clone();
        wrap(r, list, &mut |r, n| is_tag(r, Some(n), &tag), &mut |r| Some(dom::create_element(r, &t2)));
        return;
    }
    let np = wrap(r, list, &mut |r, n| is_simple_indentation_element(r, Some(n)), &mut |r| Some(dom::create_element(r, "blockquote")));
    fix_disallowed_ancestors(r, np);
}

/// https://w3c.github.io/editing/docs/execCommand/#outdent
pub fn outdent_node(r: &mut Root, node: N) {
    if !is_editable(r, Some(node)) {
        return;
    }
    if is_simple_indentation_element(r, Some(node)) {
        remove_preserving_descendants(r, node);
        return;
    }
    if is_indentation_element(r, Some(node)) {
        dom::remove_attr(r, node, "dir");
        for p in ["margin", "padding", "border"] {
            dom::style_set(r, node, p, "");
        }
        if dom::attr(r, node, "style") == Some("") {
            dom::remove_attr(r, node, "style");
        }
        set_tag_name(r, node, "div");
        return;
    }
    let collect = |r: &mut Root, simple: bool| {
        let mut cur = dom::parent(r, node);
        let mut list = Vec::new();
        while let Some(c) = cur {
            let stop = if simple { is_simple_indentation_element(r, Some(c)) } else { is_indentation_element(r, Some(c)) };
            if !(is_editable(r, Some(c)) && dom::kind(r, c) == Kind::Element && !stop && !is_html_in(r, Some(c), &["ol", "ul"])) {
                break;
            }
            list.push(c);
            cur = dom::parent(r, c);
        }
        (cur, list)
    };
    let (mut cur, mut list) = collect(r, true);
    if !is_editable(r, cur) || !is_simple_indentation_element(r, cur) {
        (cur, list) = collect(r, false);
    }
    if is_html_in(r, Some(node), &["ol", "ul"]) && (!is_editable(r, cur) || !is_indentation_element(r, cur)) {
        for a in ["reversed", "start", "type"] {
            dom::remove_attr(r, node, a);
        }
        let kids = dom::kids(r, node);
        if dom::attr_count(r, node) > 0 && !is_html_in(r, dom::parent(r, node), &["ol", "ul"]) {
            set_tag_name(r, node, "div");
        } else {
            let v = record_values(r, &kids);
            remove_preserving_descendants(r, node);
            restore_values(r, v);
        }
        for c in kids {
            fix_disallowed_ancestors(r, Some(c));
        }
        return;
    }
    if !is_editable(r, cur) || !is_indentation_element(r, cur) {
        return;
    }
    let cur = cur.unwrap();
    list.push(cur);
    let original = cur;
    while let Some(ca) = list.pop() {
        let target = if dom::parent(r, node) == Some(ca) { node } else { match list.last() { Some(&t) => t, None => break } };
        if is_inline(r, Some(target)) && !is_tag(r, Some(target), "br") && is_tag(r, dom::next_sibling(r, target), "br") {
            let b = dom::next_sibling(r, target).unwrap();
            dom::remove(r, b);
        }
        let kids = dom::kids(r, ca);
        let i = dom::index(r, target);
        let pre: Vec<N> = kids[..i.min(kids.len())].to_vec();
        let post: Vec<N> = kids.get(i + 1..).map(|s| s.to_vec()).unwrap_or_default();
        indent_nodes(r, pre);
        indent_nodes(r, post);
    }
    outdent_node(r, original);
}

/// Every li ancestor of the range's end (up to the common ancestor) and start.
fn li_items(r: &Root, all_from_ca: bool) -> Vec<N> {
    let Some((s, e)) = active(r) else { return Vec::new() };
    let ca = super::super::range::common_ancestor(r, s, e);
    let mut items = Vec::new();
    let mut n = Some(e.node);
    while let Some(x) = n.filter(|&x| x != ca) {
        if is_tag(r, Some(x), "li") {
            items.insert(0, x);
        }
        n = dom::parent(r, x);
    }
    let mut n = Some(s.node);
    while let Some(x) = n {
        if !all_from_ca && x == ca {
            break;
        }
        if is_tag(r, Some(x), "li") {
            items.insert(0, x);
        }
        n = dom::parent(r, x);
    }
    if !all_from_ca {
        let mut n = Some(ca);
        while let Some(x) = n {
            if is_tag(r, Some(x), "li") {
                items.insert(0, x);
            }
            n = dom::parent(r, x);
        }
    }
    items
}

fn indent(r: &mut Root) {
    for i in li_items(r, false) {
        normalize_sublists(r, i);
    }
    let Some((s, e)) = active(r) else { return };
    let (s, e) = block_extend(r, s, e);
    let mut list = contained_nodes(r, s, e, &mut |r, n| is_editable(r, Some(n)) && (is_allowed_child(r, C::Node(n), C::Name("div")) || is_allowed_child(r, C::Node(n), C::Name("ol"))));
    let first_vis = list.iter().copied().find(|&n| is_visible(r, Some(n)));
    if is_tag(r, first_vis, "li") && is_html_in(r, parent(r, first_vis), &["ol", "ul"]) {
        let mut sib = dom::prev_sibling(r, first_vis.unwrap());
        while is_invisible(r, sib) {
            sib = sib.and_then(|x| dom::prev_sibling(r, x));
        }
        if let Some(sb) = sib.filter(|&x| is_tag(r, Some(x), "li")) {
            normalize_sublists(r, sb);
        }
    }
    while !list.is_empty() {
        let mut sub = vec![list.remove(0)];
        while !list.is_empty() && Some(list[0]) == dom::next_sibling(r, *sub.last().unwrap()) {
            sub.push(list.remove(0));
        }
        indent_nodes(r, sub);
    }
}

fn outdent(r: &mut Root) {
    for i in li_items(r, true) {
        normalize_sublists(r, i);
    }
    let Some((s, e)) = active(r) else { return };
    let (s, e) = block_extend(r, s, e);
    let mut list = contained_nodes(r, s, e, &mut |r, n| {
        is_editable(r, Some(n))
            && (!dom::descendants(r, n).into_iter().skip(1).any(|d| is_editable(r, Some(d))) || is_html_in(r, Some(n), &["ol", "ul"]) || (is_tag(r, Some(n), "li") && is_html_in(r, dom::parent(r, n), &["ol", "ul"])))
    });
    while !list.is_empty() {
        while !list.is_empty() && (is_html_in(r, Some(list[0]), &["ol", "ul"]) || !is_html_in(r, dom::parent(r, list[0]), &["ol", "ul"])) {
            let n = list.remove(0);
            outdent_node(r, n);
        }
        if list.is_empty() {
            break;
        }
        let mut sub = vec![list.remove(0)];
        while !list.is_empty() && Some(list[0]) == dom::next_sibling(r, *sub.last().unwrap()) && !is_html_in(r, Some(list[0]), &["ol", "ul"]) {
            sub.push(list.remove(0));
        }
        let v = record_values(r, &sub);
        split_parent(r, &sub);
        for &n in &sub {
            fix_disallowed_ancestors(r, Some(n));
        }
        restore_values(r, v);
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#toggle-lists
fn toggle_lists(r: &mut Root, tag: &'static str) {
    let enable = selection_list_state(r) != tag;
    let other: &'static str = if tag == "ol" { "ul" } else { "ol" };
    for i in li_items(r, true) {
        normalize_sublists(r, i);
    }
    let Some((s, e)) = active(r) else { return };
    let (s, e) = block_extend(r, s, e);
    if enable {
        let lists = all_contained(r, s, e, &mut |r, n| is_editable(r, Some(n)) && is_tag(r, Some(n), other));
        for list in lists {
            if !dom::exists(r, list) {
                continue;
            }
            let (p, nx) = (dom::prev_sibling(r, list), dom::next_sibling(r, list));
            if (is_editable(r, p) && is_tag(r, p, tag)) || (is_editable(r, nx) && is_tag(r, nx, tag)) {
                let kids = dom::kids(r, list);
                let v = record_values(r, &kids);
                split_parent(r, &kids);
                wrap(r, kids, &mut |r, n| is_tag(r, Some(n), tag), &mut |_| None);
                restore_values(r, v);
            } else {
                set_tag_name(r, list, tag);
            }
        }
    }
    let Some((s, e)) = active(r) else { return };
    let (s, e) = block_extend(r, s, e);
    let mut list = contained_nodes(r, s, e, &mut |r, n| {
        let p = dom::parent(r, n);
        is_editable(r, Some(n)) && !is_indentation_element(r, Some(n)) && (is_html_in(r, Some(n), &["ol", "ul"]) || is_html_in(r, p, &["ol", "ul"]) || is_allowed_child(r, C::Node(n), C::Name("li")))
    });
    if enable {
        list.retain(|&n| !is_html_in(r, Some(n), &["ol", "ul"]) || is_html_in(r, dom::parent(r, n), &["ol", "ul"]));
    }
    if !enable {
        while !list.is_empty() {
            let mut sub = vec![list.remove(0)];
            if is_tag(r, Some(sub[0]), tag) {
                outdent_node(r, sub[0]);
                continue;
            }
            while !list.is_empty() && Some(list[0]) == dom::next_sibling(r, *sub.last().unwrap()) && !is_tag(r, Some(list[0]), tag) {
                sub.push(list.remove(0));
            }
            let v = record_values(r, &sub);
            split_parent(r, &sub);
            for &n in &sub {
                fix_disallowed_ancestors(r, Some(n));
            }
            restore_values(r, v);
        }
        return;
    }
    while !list.is_empty() {
        let mut sub: Vec<N> = Vec::new();
        while sub.is_empty() || (!list.is_empty() && Some(list[0]) == sub.last().and_then(|&l| dom::next_sibling(r, l))) {
            if is_html_in(r, Some(list[0]), &["p", "div"]) {
                let n = list.remove(0);
                sub.push(set_tag_name(r, n, "li"));
            } else if is_html_in(r, Some(list[0]), &["li", "ol", "ul"]) {
                sub.push(list.remove(0));
            } else {
                let mut to_wrap = vec![list.remove(0)];
                while !list.is_empty() && Some(list[0]) == dom::next_sibling(r, *to_wrap.last().unwrap()) && is_inline(r, Some(list[0])) && is_inline(r, to_wrap.last().copied()) && !is_tag(r, to_wrap.last().copied(), "br") {
                    to_wrap.push(list.remove(0));
                }
                match wrap(r, to_wrap, &mut |_, _| false, &mut |r| Some(dom::create_element(r, "li"))) {
                    Some(li) => sub.push(li),
                    None => break,
                }
            }
            if list.is_empty() {
                break;
            }
        }
        if sub.is_empty() {
            continue;
        }
        let p0 = dom::parent(r, sub[0]);
        if is_tag(r, p0, tag) || sub.iter().all(|&n| is_html_in(r, Some(n), &["ol", "ul"])) {
            continue;
        }
        if is_tag(r, p0, other) {
            let v = record_values(r, &sub);
            split_parent(r, &sub);
            wrap(r, sub, &mut |r, n| is_tag(r, Some(n), tag), &mut |r| Some(dom::create_element(r, tag)));
            restore_values(r, v);
            continue;
        }
        let first = sub[0];
        let np = wrap(r, sub, &mut |r, n| is_tag(r, Some(n), tag), &mut |r| {
            let p = dom::parent(r, first);
            let pp = p.and_then(|p| dom::prev_sibling(r, p));
            if !is_editable(r, p) || !is_simple_indentation_element(r, p) || !is_editable(r, pp) || !is_tag(r, pp, tag) {
                return Some(dom::create_element(r, tag));
            }
            let l = pp.unwrap();
            if let Some(lc) = dom::last_child(r, l) {
                normalize_sublists(r, lc);
            }
            let lc = dom::last_child(r, l);
            if !is_editable(r, lc) || !is_tag(r, lc, tag) {
                let x = dom::create_element(r, tag);
                dom::append(r, l, x);
            }
            dom::last_child(r, l)
        });
        fix_disallowed_ancestors(r, np);
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#justify-the-selection
fn justify(r: &mut Root, align: &'static str) {
    let Some((s, e)) = active(r) else { return };
    let (s, e) = block_extend(r, s, e);
    let els = all_contained(r, s, e, &mut |r, n| dom::kind(r, n) == Kind::Element && is_editable(r, Some(n)) && (dom::attr(r, n, "align").is_some() || !dom::style_get(r, n, "text-align").is_empty() || is_tag(r, Some(n), "center")));
    for el in els {
        if !dom::exists(r, el) {
            continue;
        }
        dom::remove_attr(r, el, "align");
        dom::style_set(r, el, "text-align", "");
        if dom::attr(r, el, "style") == Some("") {
            dom::remove_attr(r, el, "style");
        }
        if is_html_in(r, Some(el), &["div", "span", "center"]) && dom::attr_count(r, el) == 0 {
            remove_preserving_descendants(r, el);
        }
        if dom::exists(r, el) && is_tag(r, Some(el), "center") && dom::attr_count(r, el) > 0 {
            set_tag_name(r, el, "div");
        }
    }
    let Some((s, e)) = active(r) else { return };
    let (s, e) = block_extend(r, s, e);
    let mut list = contained_nodes(r, s, e, &mut |r, n| is_editable(r, Some(n)) && is_allowed_child(r, C::Node(n), C::Name("div")) && alignment_value(r, n) != align);
    while !list.is_empty() {
        let mut sub = vec![list.remove(0)];
        while !list.is_empty() && Some(list[0]) == dom::next_sibling(r, *sub.last().unwrap()) {
            sub.push(list.remove(0));
        }
        wrap(
            r,
            sub,
            &mut |r, n| {
                is_tag(r, Some(n), "div")
                    && dom::attr_names(r, n).iter().all(|a| {
                        (a == "align" && dom::attr(r, n, "align").is_some_and(|v| v.eq_ignore_ascii_case(align))) || (a == "style" && dom::style_decls(r, n).len() == 1 && dom::style_get(r, n, "text-align") == align)
                    })
            },
            &mut |r| {
                let d = dom::create_element(r, "div");
                dom::set_attr(r, d, "style", &format!("text-align: {align};"));
                Some(d)
            },
        );
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#the-formatblock-command
fn format_block(r: &mut Root, value: &str) -> bool {
    let v = if value.starts_with('<') && value.ends_with('>') && value.len() >= 2 { &value[1..value.len() - 1] } else { value };
    let v = v.to_ascii_lowercase();
    let Some(&value) = FORMATTABLE_BLOCK.iter().find(|&&t| t == v) else { return false };
    let Some((s, e)) = active(r) else { return true };
    let (s, e) = block_extend(r, s, e);
    let no_prohibited = |r: &Root, n: N| !dom::descendants(r, n).into_iter().skip(1).any(|d| is_prohibited_paragraph_child(r, Some(d)));
    let mut list = contained_nodes(r, s, e, &mut |r, n| {
        is_editable(r, Some(n)) && (is_non_list_single_line_container(r, Some(n)) || is_allowed_child(r, C::Node(n), C::Name("p")) || is_html_in(r, Some(n), &["dd", "dt"])) && no_prohibited(r, n)
    });
    let v = record_values(r, &list);
    for &node in &list {
        loop {
            let mut a = dom::parent(r, node);
            let mut found = false;
            while let Some(x) = a {
                if is_editable(r, Some(x)) && in_same_editing_host(r, Some(x), Some(node)) && is_html_in(r, Some(x), FORMATTABLE_BLOCK) && no_prohibited(r, x) {
                    found = true;
                    break;
                }
                a = dom::parent(r, x);
            }
            if !found {
                break;
            }
            let before = dom::parent(r, node);
            split_parent(r, &[node]);
            if dom::parent(r, node) == before {
                break;
            }
        }
    }
    restore_values(r, v);
    while !list.is_empty() {
        let sub: Vec<N> = if is_single_line_container(r, Some(list[0])) {
            let first = list.remove(0);
            let kids = dom::kids(r, first);
            let v = record_values(r, &kids);
            remove_preserving_descendants(r, first);
            restore_values(r, v);
            kids
        } else {
            let mut sub = vec![list.remove(0)];
            while !list.is_empty() && Some(list[0]) == dom::next_sibling(r, *sub.last().unwrap()) && !is_single_line_container(r, Some(list[0])) && !is_tag(r, sub.last().copied(), "br") {
                sub.push(list.remove(0));
            }
            sub
        };
        let plain = value == "div" || value == "p";
        let np = wrap(r, sub, &mut |r, n| !plain && is_tag(r, Some(n), value) && dom::attr_count(r, n) == 0, &mut |r| Some(dom::create_element(r, value)));
        fix_disallowed_ancestors(r, np);
    }
    true
}

pub fn action(r: &mut Root, cmd: &'static str, value: &str) -> Option<bool> {
    Some(match cmd {
        "formatblock" => format_block(r, value),
        "indent" => {
            indent(r);
            true
        }
        "outdent" => {
            outdent(r);
            true
        }
        "insertorderedlist" => {
            toggle_lists(r, "ol");
            true
        }
        "insertunorderedlist" => {
            toggle_lists(r, "ul");
            true
        }
        "justifycenter" | "justifyfull" | "justifyleft" | "justifyright" => {
            let a = match cmd {
                "justifycenter" => "center",
                "justifyfull" => "justify",
                "justifyleft" => "left",
                _ => "right",
            };
            justify(r, a);
            true
        }
        _ => return super::insert::action(r, cmd, value),
    })
}
