//! Block formatting: definitions, block-extend, list state, alignment, split the parent,
//! recording/restoring overrides, and the block commands' queries.
//! https://w3c.github.io/editing/docs/execCommand/#block-formatting-commands

use super::super::dom::{self, Kind, N};
use super::super::range::{Bp, bp};
use super::inline::{self, effective_value};
use super::util::*;
use super::{V, active};
use crate::engine::Root;

pub const FORMATTABLE_BLOCK: &[&str] = &["address", "dd", "div", "dt", "h1", "h2", "h3", "h4", "h5", "h6", "p", "pre"];

/// https://w3c.github.io/editing/docs/execCommand/#indentation-element
pub fn is_indentation_element(r: &Root, n: O) -> bool {
    if !is_html(r, n) {
        return false;
    }
    let n = n.unwrap();
    match dom::name(r, n) {
        "blockquote" => true,
        "div" => dom::style_decls(r, n).iter().any(|(k, _)| is_margin(k)),
        _ => false,
    }
}

fn strip_vendor(k: &str) -> &str {
    if let Some(rest) = k.strip_prefix('-') {
        if let Some(i) = rest.find('-') {
            return &rest[i + 1..];
        }
    }
    k
}

fn is_margin(k: &str) -> bool {
    strip_vendor(k).starts_with("margin")
}

/// https://w3c.github.io/editing/docs/execCommand/#simple-indentation-element
pub fn is_simple_indentation_element(r: &Root, n: O) -> bool {
    if !is_indentation_element(r, n) {
        return false;
    }
    let n = n.unwrap();
    dom::attr_names(r, n).iter().all(|a| a == "style" || a == "dir") && dom::style_decls(r, n).iter().all(|(k, _)| ["margin", "border", "padding"].iter().any(|p| strip_vendor(k).starts_with(p)))
}

pub fn is_non_list_single_line_container(r: &Root, n: O) -> bool {
    is_html_in(r, n, &["address", "div", "h1", "h2", "h3", "h4", "h5", "h6", "listing", "p", "pre", "xmp"])
}

pub fn is_single_line_container(r: &Root, n: O) -> bool {
    is_non_list_single_line_container(r, n) || is_html_in(r, n, &["li", "dt", "dd"])
}

pub fn block_node_of(r: &mut Root, mut n: O) -> O {
    while is_inline(r, n) {
        n = parent(r, n);
    }
    n
}

// ---------------------------------------------------------------------------------------
// Equivalent points and block-extend.

fn next_equivalent_point(r: &mut Root, n: N, off: usize) -> Option<Bp> {
    if dom::length(r, n) == 0 {
        return None;
    }
    if off == dom::length(r, n) && dom::parent(r, n).is_some() && is_inline(r, Some(n)) {
        return Some(bp(dom::parent(r, n)?, 1 + dom::index(r, n)));
    }
    let c = dom::child_at(r, n, off)?;
    if dom::length(r, c) != 0 && is_inline(r, Some(c)) {
        return Some(bp(c, 0));
    }
    None
}

fn previous_equivalent_point(r: &mut Root, n: N, off: usize) -> Option<Bp> {
    if dom::length(r, n) == 0 {
        return None;
    }
    if off == 0 && dom::parent(r, n).is_some() && is_inline(r, Some(n)) {
        return Some(bp(dom::parent(r, n)?, dom::index(r, n)));
    }
    let c = dom::child_at(r, n, off.checked_sub(1)?)?;
    if dom::length(r, c) != 0 && is_inline(r, Some(c)) {
        return Some(bp(c, dom::length(r, c)));
    }
    None
}

pub fn first_equivalent_point(r: &mut Root, mut p: Bp) -> Bp {
    while let Some(q) = previous_equivalent_point(r, p.node, p.off) {
        p = q;
    }
    p
}

pub fn last_equivalent_point(r: &mut Root, mut p: Bp) -> Bp {
    while let Some(q) = next_equivalent_point(r, p.node, p.off) {
        p = q;
    }
    p
}

pub fn is_block_start_point(r: &mut Root, n: N, off: usize) -> bool {
    if dom::parent(r, n).is_none() && off == 0 {
        return true;
    }
    let Some(c) = off.checked_sub(1).and_then(|i| dom::child_at(r, n, i)) else { return false };
    is_visible(r, Some(c)) && (is_block(r, Some(c)) || is_tag(r, Some(c), "br"))
}

pub fn is_block_end_point(r: &mut Root, n: N, off: usize) -> bool {
    if dom::parent(r, n).is_none() && off == dom::length(r, n) {
        return true;
    }
    let Some(c) = dom::child_at(r, n, off) else { return false };
    is_visible(r, Some(c)) && is_block(r, Some(c))
}

pub fn is_block_boundary_point(r: &mut Root, n: N, off: usize) -> bool {
    is_block_start_point(r, n, off) || is_block_end_point(r, n, off)
}

fn last_li(r: &Root, n: N) -> O {
    let mut a = Some(n);
    while let Some(x) = a {
        if is_tag(r, Some(x), "li") {
            return Some(x);
        }
        a = dom::parent(r, x);
    }
    None
}

/// https://w3c.github.io/editing/docs/execCommand/#block-extend
pub fn block_extend(r: &mut Root, s: Bp, e: Bp) -> (Bp, Bp) {
    let (mut sn, mut so, mut en, mut eo) = (s.node, s.off, e.node, e.off);
    if let Some(li) = last_li(r, sn) {
        so = dom::index(r, li);
        sn = dom::parent(r, li).unwrap_or(li);
    }
    if !is_block_start_point(r, sn, so) {
        loop {
            if so == 0 {
                match dom::parent(r, sn) {
                    Some(p) => {
                        so = dom::index(r, sn);
                        sn = p;
                    }
                    None => break,
                }
            } else {
                so -= 1;
            }
            if is_block_boundary_point(r, sn, so) {
                break;
            }
        }
    }
    while so == 0 {
        match dom::parent(r, sn) {
            Some(p) => {
                so = dom::index(r, sn);
                sn = p;
            }
            None => break,
        }
    }
    if let Some(li) = last_li(r, en) {
        eo = 1 + dom::index(r, li);
        en = dom::parent(r, li).unwrap_or(li);
    }
    if !is_block_end_point(r, en, eo) {
        loop {
            if eo == dom::length(r, en) {
                match dom::parent(r, en) {
                    Some(p) => {
                        eo = 1 + dom::index(r, en);
                        en = p;
                    }
                    None => break,
                }
            } else {
                eo += 1;
            }
            if is_block_boundary_point(r, en, eo) {
                break;
            }
        }
    }
    while eo == dom::length(r, en) {
        match dom::parent(r, en) {
            Some(p) => {
                eo = 1 + dom::index(r, en);
                en = p;
            }
            None => break,
        }
    }
    (bp(sn, so), bp(en, eo))
}

/// https://w3c.github.io/editing/docs/execCommand/#follows-a-line-break
pub fn follows_line_break(r: &mut Root, mut n: N) -> bool {
    let mut off = 0;
    while !is_block_boundary_point(r, n, off) {
        if let Some(c) = off.checked_sub(1).and_then(|i| dom::child_at(r, n, i)) {
            if is_visible(r, Some(c)) {
                return false;
            }
        }
        if off == 0 || dom::child_count(r, n) == 0 {
            match dom::parent(r, n) {
                Some(p) => {
                    off = dom::index(r, n);
                    n = p;
                }
                None => return true,
            }
        } else {
            n = dom::child_at(r, n, off - 1).unwrap();
            off = dom::length(r, n);
        }
    }
    true
}

/// https://w3c.github.io/editing/docs/execCommand/#precedes-a-line-break
pub fn precedes_line_break(r: &mut Root, mut n: N) -> bool {
    let mut off = dom::length(r, n);
    while !is_block_boundary_point(r, n, off) {
        if let Some(c) = dom::child_at(r, n, off) {
            if is_visible(r, Some(c)) {
                return false;
            }
        }
        if off == dom::length(r, n) || dom::child_count(r, n) == 0 {
            match dom::parent(r, n) {
                Some(p) => {
                    off = 1 + dom::index(r, n);
                    n = p;
                }
                None => return true,
            }
        } else {
            n = dom::child_at(r, n, off).unwrap();
            off = 0;
        }
    }
    true
}

// ---------------------------------------------------------------------------------------
// Splitting the parent.

/// https://w3c.github.io/editing/docs/execCommand/#split-the-parent
pub fn split_parent(r: &mut Root, list: &[N]) {
    let Some(&first) = list.first() else { return };
    let last = *list.last().unwrap();
    let Some(op) = dom::parent(r, first) else { return };
    if !is_editable(r, Some(op)) || dom::parent(r, op).is_none() {
        return;
    }
    let has_first = dom::first_child(r, op).is_some_and(|c| list.contains(&c));
    let has_last = dom::last_child(r, op).is_some_and(|c| list.contains(&c));
    if has_first {
        remove_extraneous_line_breaks_before(r, op);
    }
    let follows = has_first && follows_line_break(r, op);
    let precedes = has_last && precedes_line_break(r, op);
    if !has_first && has_last {
        for &n in list.iter().rev() {
            let pp = dom::parent(r, op).unwrap();
            let i = 1 + dom::index(r, op);
            move_preserving_ranges(r, n, pp, Some(i));
        }
        if precedes && !precedes_line_break(r, last) {
            let br = dom::create_element(r, "br");
            let (p, nx) = (dom::parent(r, last).unwrap(), dom::next_sibling(r, last));
            dom::insert_before(r, p, br, nx);
        }
        remove_extraneous_line_breaks_at_end(r, op);
        return;
    }
    if !has_first {
        let cloned = dom::clone_shallow(r, op);
        dom::remove_attr(r, op, "id");
        let pp = dom::parent(r, op).unwrap();
        dom::insert_before(r, pp, cloned, Some(op));
        while dom::prev_sibling(r, first).is_some() {
            let c = dom::first_child(r, op).unwrap();
            move_preserving_ranges(r, c, cloned, None);
        }
    }
    for &n in list {
        let pp = dom::parent(r, op).unwrap();
        let i = dom::index(r, op);
        move_preserving_ranges(r, n, pp, Some(i));
    }
    if follows && !follows_line_break(r, first) {
        let br = dom::create_element(r, "br");
        let p = dom::parent(r, first).unwrap();
        dom::insert_before(r, p, br, Some(first));
    }
    if is_inline(r, Some(last)) && !is_tag(r, Some(last), "br") && is_tag(r, dom::first_child(r, op), "br") && !is_inline(r, Some(op)) {
        let c = dom::first_child(r, op).unwrap();
        dom::remove(r, c);
    }
    if dom::child_count(r, op) == 0 {
        dom::remove(r, op);
        if precedes && !precedes_line_break(r, last) {
            let br = dom::create_element(r, "br");
            let (p, nx) = (dom::parent(r, last).unwrap(), dom::next_sibling(r, last));
            dom::insert_before(r, p, br, nx);
        }
    } else {
        remove_extraneous_line_breaks_before(r, op);
    }
    if dom::next_sibling(r, last).is_none() {
        if let Some(p) = dom::parent(r, last) {
            remove_extraneous_line_breaks_at_end(r, p);
        }
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#remove-preserving-its-descendants
pub fn remove_preserving_descendants(r: &mut Root, n: N) {
    let kids = dom::kids(r, n);
    if kids.is_empty() {
        dom::remove(r, n);
    } else {
        split_parent(r, &kids);
    }
}

// ---------------------------------------------------------------------------------------
// Recording and restoring overrides.

pub enum Ov {
    B(&'static str, bool),
    S(&'static str, V),
}

const STATE_CMDS: [&str; 6] = ["bold", "italic", "strikethrough", "subscript", "superscript", "underline"];
const VALUE_CMDS: [&str; 4] = ["fontname", "fontsize", "forecolor", "hilitecolor"];

/// https://w3c.github.io/editing/docs/execCommand/#record-current-overrides
pub fn record_current_overrides(r: &mut Root) -> Vec<Ov> {
    let mut out = Vec::new();
    if let Some(v) = super::value_override(r, "createlink") {
        out.push(Ov::S("createlink", Some(v)));
    }
    for c in STATE_CMDS {
        if let Some(b) = super::state_override(r, c) {
            out.push(Ov::B(c, b));
        }
    }
    for c in VALUE_CMDS {
        if let Some(v) = super::value_override(r, c) {
            out.push(Ov::S(c, Some(v)));
        }
    }
    out
}

fn first_formattable(r: &mut Root) -> O {
    let (s, e) = active(r)?;
    all_effectively_contained_nodes(r, s, e, &mut yes).into_iter().find(|&n| inline::is_formattable_node(r, n))
}

/// https://w3c.github.io/editing/docs/execCommand/#record-current-states-and-values
pub fn record_current_states_and_values(r: &mut Root) -> Vec<Ov> {
    let mut out = Vec::new();
    let Some(node) = first_formattable(r) else { return out };
    out.push(Ov::S("createlink", effective_value(r, node, "createlink")));
    for c in STATE_CMDS {
        let v = effective_value(r, node, c);
        let on = inline::activated(c).is_some_and(|a| v.as_deref().is_some_and(|v| a.contains(&v)));
        out.push(Ov::B(c, on));
    }
    for c in VALUE_CMDS {
        out.push(Ov::S(c, Some(super::value_inner(r, c))));
    }
    out.push(Ov::S("fontsize", effective_value(r, node, "fontsize")));
    out
}

/// https://w3c.github.io/editing/docs/execCommand/#restore-states-and-values
pub fn restore_states_and_values(r: &mut Root, ov: Vec<Ov>) {
    let node = first_formattable(r);
    let Some(mut node) = node else {
        for o in ov {
            match o {
                Ov::B(c, b) => super::set_state_override(r, c, b),
                Ov::S(c, Some(v)) => super::set_value_override(r, c, &v),
                Ov::S(_, None) => {}
            }
        }
        return;
    };
    for o in ov {
        match o {
            Ov::B(c, b) => {
                if super::state_inner(r, c) == b {
                    continue;
                }
                super::action(r, c, "");
            }
            Ov::S(_, None) => continue,
            Ov::S(c, Some(v)) if c != "createlink" && c != "fontsize" => {
                let cur = Some(super::value_inner(r, c));
                if inline::equivalent(r, c, &cur, &Some(v.clone())) {
                    continue;
                }
                super::action(r, c, &v);
            }
            Ov::S("createlink", Some(v)) => {
                let differs = match super::value_override(r, "createlink") {
                    Some(o) => o != v,
                    None => effective_value(r, node, "createlink").as_deref() != Some(v.as_str()),
                };
                if !differs {
                    continue;
                }
                super::action(r, "createlink", &v);
            }
            Ov::S(c, Some(v)) => {
                let differs = match super::value_override(r, "fontsize") {
                    Some(o) => o != v,
                    None => {
                        let ev = effective_value(r, node, "fontsize");
                        !inline::loosely_equivalent(r, c, &ev, &Some(v.clone()))
                    }
                };
                if !differs {
                    continue;
                }
                let legacy = inline::legacy_font_size(&v).unwrap_or_default();
                super::action(r, "fontsize", &legacy);
            }
        }
        node = first_formattable(r).unwrap_or(node);
    }
}

// ---------------------------------------------------------------------------------------
// Queries.

/// Editable, visible leaves of the block-extended active range.
fn block_leaves(r: &mut Root) -> Option<Vec<N>> {
    let (s, e) = active(r)?;
    let (s, e) = block_extend(r, s, e);
    Some(all_contained(r, s, e, &mut |r, n| is_editable(r, Some(n)) && is_visible(r, Some(n)) && dom::child_count(r, n) == 0))
}

/// getAllContainedNodes: every contained node satisfying `cond` (descendants too).
pub fn all_contained(r: &mut Root, s: Bp, e: Bp, cond: &mut dyn FnMut(&mut Root, N) -> bool) -> Vec<N> {
    let ca = super::super::range::common_ancestor(r, s, e);
    let nodes = dom::descendants(r, ca);
    let mut out = Vec::new();
    for n in nodes {
        if is_contained(r, n, s, e) && cond(r, n) {
            out.push(n);
        }
    }
    out
}

fn directionality(r: &Root, mut n: N) -> &'static str {
    loop {
        if let Some(d) = dom::attr(r, n, "dir") {
            if d.eq_ignore_ascii_case("ltr") {
                return "ltr";
            }
            if d.eq_ignore_ascii_case("rtl") {
                return "rtl";
            }
        }
        match dom::parent(r, n).filter(|&p| is_html(r, Some(p))) {
            Some(p) => n = p,
            None => return "ltr",
        }
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#alignment-value
pub fn alignment_value(r: &mut Root, n: N) -> &'static str {
    let mut n = Some(n);
    while let Some(x) = n {
        if dom::kind(r, x) == Kind::Element && !matches!(display(r, x).as_str(), "inline" | "none") {
            break;
        }
        n = dom::parent(r, x);
    }
    let Some(n) = n.filter(|&x| dom::kind(r, x) == Kind::Element) else { return "left" };
    let v = dom::computed(r, n, "text-align");
    let v = strip_vendor(&v);
    let v = if v == "auto" { "start" } else { v };
    match v {
        "start" => if directionality(r, n) == "ltr" { "left" } else { "right" },
        "end" => if directionality(r, n) == "ltr" { "right" } else { "left" },
        "center" => "center",
        "justify" => "justify",
        "right" => "right",
        _ => "left",
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#selection's-list-state
pub fn selection_list_state(r: &mut Root) -> &'static str {
    let Some((s, e)) = active(r) else { return "none" };
    let (s, e) = block_extend(r, s, e);
    let list = contained_nodes(r, s, e, &mut |r, n| {
        let p = dom::parent(r, n);
        is_editable(r, Some(n)) && !is_indentation_element(r, Some(n)) && (is_html_in(r, Some(n), &["ol", "ul"]) || is_html_in(r, p, &["ol", "ul"]) || is_allowed_child(r, C::Node(n), C::Name("li")))
    });
    if list.is_empty() {
        return "none";
    }
    let has_desc = |r: &Root, n: N, t: &str| dom::descendants(r, n).into_iter().skip(1).any(|d| is_tag(r, Some(d), t));
    let in_list = |r: &Root, n: N, t: &str| {
        let p = dom::parent(r, n);
        is_tag(r, Some(n), t) || is_tag(r, p, t) || (is_tag(r, p, "li") && is_tag(r, parent(r, p), t))
    };
    if list.iter().all(|&n| in_list(r, n, "ol")) && !list.iter().any(|&n| is_tag(r, Some(n), "ul") || has_desc(r, n, "ul")) {
        return "ol";
    }
    if list.iter().all(|&n| in_list(r, n, "ul")) && !list.iter().any(|&n| is_tag(r, Some(n), "ol") || has_desc(r, n, "ol")) {
        return "ul";
    }
    let has_ol = list.iter().any(|&n| in_list(r, n, "ol") || has_desc(r, n, "ol"));
    let has_ul = list.iter().any(|&n| in_list(r, n, "ul") || has_desc(r, n, "ul"));
    match (has_ol, has_ul) {
        (true, true) => "mixed",
        (true, false) => "mixed ol",
        (false, true) => "mixed ul",
        _ => "none",
    }
}

fn justify_name(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "justifycenter" => "center",
        "justifyfull" => "justify",
        "justifyleft" => "left",
        "justifyright" => "right",
        _ => return None,
    })
}

/// The formattable block type of a leaf: its nearest formattable block ancestor's name.
fn block_type(r: &mut Root, n: N) -> &'static str {
    let mut node = n;
    while let Some(p) = dom::parent(r, node) {
        if !(is_editable(r, Some(p)) && in_same_editing_host(r, Some(node), Some(p)) && !is_html_in(r, Some(node), FORMATTABLE_BLOCK)) {
            break;
        }
        node = p;
    }
    if is_editable(r, Some(node)) && is_html_in(r, Some(node), FORMATTABLE_BLOCK) && !dom::descendants(r, node).into_iter().skip(1).any(|d| is_prohibited_paragraph_child(r, Some(d))) {
        return FORMATTABLE_BLOCK.iter().copied().find(|&t| t == dom::name(r, node)).unwrap_or("");
    }
    ""
}

pub fn indeterm(r: &mut Root, cmd: &str) -> Option<bool> {
    if let Some(a) = justify_name(cmd) {
        let Some(nodes) = block_leaves(r) else { return Some(false) };
        let vals: Vec<&str> = nodes.into_iter().map(|n| alignment_value(r, n)).collect();
        return Some(vals.contains(&a) && vals.iter().any(|&v| v != a));
    }
    Some(match cmd {
        "insertorderedlist" => matches!(selection_list_state(r), "mixed" | "mixed ol"),
        "insertunorderedlist" => matches!(selection_list_state(r), "mixed" | "mixed ul"),
        "formatblock" => {
            let Some(nodes) = active(r).map(|(s, e)| block_extend(r, s, e)).map(|(s, e)| all_contained(r, s, e, &mut |r, n| is_visible(r, Some(n)) && is_editable(r, Some(n)) && dom::child_count(r, n) == 0)) else {
                return Some(false);
            };
            let mut ty: Option<&str> = None;
            for n in nodes {
                let t = block_type(r, n);
                match ty {
                    None => ty = Some(t),
                    Some(x) if x != t => return Some(true),
                    _ => {}
                }
            }
            false
        }
        _ => return None,
    })
}

pub fn state(r: &mut Root, cmd: &str) -> Option<bool> {
    if let Some(a) = justify_name(cmd) {
        let Some(nodes) = block_leaves(r) else { return Some(false) };
        return Some(!nodes.is_empty() && nodes.into_iter().all(|n| alignment_value(r, n) == a));
    }
    Some(match cmd {
        "insertorderedlist" => selection_list_state(r) == "ol",
        "insertunorderedlist" => selection_list_state(r) == "ul",
        _ => return None,
    })
}

pub fn value(r: &mut Root, cmd: &str) -> Option<String> {
    if justify_name(cmd).is_some() {
        let Some(nodes) = block_leaves(r) else { return Some(String::new()) };
        return Some(nodes.first().map_or("left", |&n| alignment_value(r, n)).to_string());
    }
    if cmd == "formatblock" {
        let Some((s, e)) = active(r) else { return Some(String::new()) };
        let (s, e) = block_extend(r, s, e);
        let nodes = all_contained(r, s, e, &mut |r, n| is_visible(r, Some(n)) && is_editable(r, Some(n)) && dom::child_count(r, n) == 0);
        return Some(nodes.first().map_or("", |&n| block_type(r, n)).to_string());
    }
    None
}

/// Block command actions (implemented in later steps); None when `cmd` is not one here.
pub fn action(_r: &mut Root, _cmd: &'static str, _value: &str) -> Option<bool> {
    None
}
