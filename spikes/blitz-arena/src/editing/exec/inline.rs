//! Inline formatting commands: effective/specified command values, clearing, pushing down
//! and forcing values, "set the selection's value", and the commands built on them (bold,
//! italic, underline, strikethrough, sub/superscript, fontName, fontSize, foreColor,
//! backColor, hiliteColor, createLink, unlink, removeFormat).
//! https://w3c.github.io/editing/docs/execCommand/#inline-formatting-commands

use super::super::dom::{self, Kind, N};
use super::super::range::bp;
use super::super::selection;
use super::util::*;
use super::{V, active, set_active};
pub use super::values::*;
use crate::engine::Root;

// ---------------------------------------------------------------------------------------
// Assorted inline formatting algorithms.

/// https://w3c.github.io/editing/docs/execCommand/#reorder-modifiable-descendants
pub fn reorder_modifiable_descendants(r: &mut Root, node: O, cmd: &str, new: &V) {
    let Some(node) = node else { return };
    let mut cand = node;
    loop {
        let fc = dom::first_child(r, cand);
        if !(is_modifiable_element(r, Some(cand)) && dom::child_count(r, cand) == 1 && is_modifiable_element(r, fc)) {
            break;
        }
        let sv = specified_value(r, cand, cmd);
        if is_simple_modifiable_element(r, Some(cand)) && equivalent(r, cmd, &sv, new) {
            break;
        }
        cand = fc.unwrap();
    }
    if cand == node || !is_simple_modifiable_element(r, Some(cand)) {
        return;
    }
    let sv = specified_value(r, cand, cmd);
    if !equivalent(r, cmd, &sv, new) {
        return;
    }
    let ev = effective_value(r, cand, cmd);
    if !loosely_equivalent(r, cmd, &ev, new) {
        return;
    }
    while let Some(c) = dom::first_child(r, cand) {
        let p = dom::parent(r, cand).unwrap();
        let i = dom::index(r, cand);
        move_preserving_ranges(r, c, p, Some(i));
    }
    let Some(np) = dom::parent(r, node) else { return };
    let next = dom::next_sibling(r, node);
    dom::insert_before(r, np, cand, next);
    move_preserving_ranges(r, node, cand, None);
}

pub const RECORDED: [&str; 9] = ["subscript", "bold", "fontname", "fontsize", "forecolor", "hilitecolor", "italic", "strikethrough", "underline"];

/// https://w3c.github.io/editing/docs/execCommand/#record-the-values
pub fn record_values(r: &mut Root, list: &[N]) -> Vec<(N, &'static str, V)> {
    let mut out = Vec::new();
    for &node in list {
        for cmd in RECORDED {
            let mut a = Some(node);
            if !is_el(r, a) {
                a = dom::parent(r, node);
            }
            let mut v = None;
            while let Some(x) = a.filter(|&x| is_el(r, Some(x))) {
                v = specified_value(r, x, cmd);
                if v.is_some() {
                    break;
                }
                a = dom::parent(r, x);
            }
            out.push((node, cmd, v));
        }
    }
    out
}

/// https://w3c.github.io/editing/docs/execCommand/#restore-the-values
pub fn restore_values(r: &mut Root, values: Vec<(N, &'static str, V)>) {
    for (node, cmd, value) in values {
        let mut a = Some(node);
        if !is_el(r, a) {
            a = dom::parent(r, node);
        }
        let mut found = None;
        while let Some(x) = a.filter(|&x| is_el(r, Some(x))) {
            let v = specified_value(r, x, cmd);
            if v.is_some() {
                found = Some(v);
                break;
            }
            a = dom::parent(r, x);
        }
        match found {
            Some(_) if value.is_none() => push_down_values(r, node, cmd, &None),
            Some(sv) if !equivalent(r, cmd, &sv, &value) => force_value(r, node, cmd, &value),
            None if value.is_some() => force_value(r, node, cmd, &value),
            _ => {}
        }
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#clear-the-value
pub fn clear_value(r: &mut Root, el: N, cmd: &str) -> Vec<N> {
    if !is_editable(r, Some(el)) || specified_value(r, el, cmd).is_none() {
        return Vec::new();
    }
    if is_simple_modifiable_element(r, Some(el)) {
        let kids = dom::kids(r, el);
        for &c in &kids {
            let p = dom::parent(r, el).unwrap();
            let i = dom::index(r, el);
            move_preserving_ranges(r, c, p, Some(i));
        }
        dom::remove(r, el);
        return kids;
    }
    for (c, want) in [("strikethrough", "line-through"), ("underline", "underline")] {
        let td = text_decoration(r, el);
        if cmd == c && td.contains(want) {
            let nv = if td == want { String::new() } else { td.replacen(want, "", 1).trim().to_string() };
            dom::style_set(r, el, "text-decoration", &nv);
            if dom::attr(r, el, "style") == Some("") {
                dom::remove_attr(r, el, "style");
            }
        }
    }
    if let Some(p) = relevant_css(cmd) {
        dom::style_set(r, el, p, "");
        if dom::attr(r, el, "style") == Some("") {
            dom::remove_attr(r, el, "style");
        }
    }
    if is_tag(r, Some(el), "font") {
        match cmd {
            "forecolor" => dom::remove_attr(r, el, "color"),
            "fontname" => dom::remove_attr(r, el, "face"),
            "fontsize" => dom::remove_attr(r, el, "size"),
            _ => {}
        }
    }
    if is_tag(r, Some(el), "a") && (cmd == "createlink" || cmd == "unlink") {
        dom::remove_attr(r, el, "href");
    }
    if specified_value(r, el, cmd).is_none() {
        return Vec::new();
    }
    vec![set_tag_name(r, el, "span")]
}

/// https://w3c.github.io/editing/docs/execCommand/#push-down-values
pub fn push_down_values(r: &mut Root, node: N, cmd: &str, new: &V) {
    if !dom::parent(r, node).is_some_and(|p| dom::kind(r, p) == Kind::Element) {
        return;
    }
    let ev = effective_value(r, node, cmd);
    if loosely_equivalent(r, cmd, &ev, new) {
        return;
    }
    let mut cur = dom::parent(r, node);
    let mut list = Vec::new();
    while let Some(c) = cur.filter(|&c| is_editable(r, Some(c)) && dom::kind(r, c) == Kind::Element) {
        let ev = effective_value(r, c, cmd);
        if loosely_equivalent(r, cmd, &ev, new) {
            break;
        }
        list.push(c);
        cur = dom::parent(r, c);
    }
    let Some(&last) = list.last() else { return };
    let mut propagated = specified_value(r, last, cmd);
    if propagated.is_none() && propagated != *new {
        return;
    }
    if new.is_some() {
        let pe = dom::parent(r, last).and_then(|p| effective_value(r, p, cmd));
        if !loosely_equivalent(r, cmd, &pe, new) {
            return;
        }
    }
    while let Some(cur) = list.pop() {
        let sv = specified_value(r, cur, cmd);
        if sv.is_some() {
            propagated = sv.clone();
        }
        let kids = dom::kids(r, cur);
        if sv.is_some() {
            clear_value(r, cur, cmd);
        }
        for child in kids {
            if child == node {
                continue;
            }
            if dom::kind(r, child) == Kind::Element {
                let csv = specified_value(r, child, cmd);
                if csv.is_some() && !equivalent(r, cmd, &propagated, &csv) {
                    continue;
                }
            }
            if list.last() == Some(&child) {
                continue;
            }
            force_value(r, child, cmd, &propagated);
        }
    }
}

/// Children of `node` whose specified value does not conflict with `new`.
fn compatible_children(r: &mut Root, node: N, cmd: &str, new: &V) -> Vec<N> {
    let mut out = Vec::new();
    for c in dom::kids(r, node) {
        if dom::kind(r, c) == Kind::Element {
            let sv = specified_value(r, c, cmd);
            if sv.is_some() && !equivalent(r, cmd, new, &sv) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// https://w3c.github.io/editing/docs/execCommand/#force-the-value
pub fn force_value(r: &mut Root, node: N, cmd: &str, new: &V) {
    if dom::parent(r, node).is_none() || new.is_none() {
        return;
    }
    let newv = new.clone().unwrap();
    if is_allowed_child(r, C::Node(node), C::Name("span")) {
        let (p, n) = (dom::prev_sibling(r, node), dom::next_sibling(r, node));
        reorder_modifiable_descendants(r, p, cmd, new);
        reorder_modifiable_descendants(r, n, cmd, new);
        let cmd_s = cmd.to_string();
        let newc = new.clone();
        wrap(
            r,
            vec![node],
            &mut |r, s| {
                if !is_simple_modifiable_element(r, Some(s)) {
                    return false;
                }
                let sv = specified_value(r, s, &cmd_s);
                if !equivalent(r, &cmd_s, &sv, &newc) {
                    return false;
                }
                let ev = effective_value(r, s, &cmd_s);
                loosely_equivalent(r, &cmd_s, &ev, &newc)
            },
            &mut |_| None,
        );
    }
    if !dom::exists(r, node) || is_invisible(r, Some(node)) {
        return;
    }
    let ev = effective_value(r, node, cmd);
    if loosely_equivalent(r, cmd, &ev, new) {
        return;
    }
    if !is_allowed_child(r, C::Node(node), C::Name("span")) {
        for c in compatible_children(r, node, cmd, new) {
            force_value(r, c, cmd, new);
        }
        return;
    }
    let css = r.js.editing.exec.css;
    let mut np: Option<N> = None;
    if !css {
        match cmd {
            "bold" if newv == "bold" || newv == "700" => np = Some(dom::create_element(r, "b")),
            "italic" if newv == "italic" => np = Some(dom::create_element(r, "i")),
            "strikethrough" if newv == "line-through" => np = Some(dom::create_element(r, "s")),
            "underline" if newv == "underline" => np = Some(dom::create_element(r, "u")),
            "forecolor" => {
                if let Some(c) = parse_simple_color(r, &newv) {
                    let f = dom::create_element(r, "font");
                    dom::set_attr(r, f, "color", &c);
                    np = Some(f);
                }
            }
            "fontname" => {
                let f = dom::create_element(r, "font");
                dom::set_attr(r, f, "face", &newv);
                np = Some(f);
            }
            _ => {}
        }
    }
    if cmd == "createlink" || cmd == "unlink" {
        let a = dom::create_element(r, "a");
        dom::set_attr(r, a, "href", &newv);
        np = Some(a);
        let mut anc = dom::parent(r, node);
        while let Some(x) = anc {
            let x = if is_tag(r, Some(x), "a") { set_tag_name(r, x, "span") } else { x };
            anc = dom::parent(r, x);
        }
    }
    if cmd == "fontsize" && LEGACY_KEYWORDS.contains(&newv.as_str()) && (!css || newv == "xxx-large") {
        let f = dom::create_element(r, "font");
        let k = LEGACY_KEYWORDS.iter().position(|&k| k == newv).unwrap() + 1;
        dom::set_attr(r, f, "size", &k.to_string());
        np = Some(f);
    }
    if cmd == "subscript" || cmd == "superscript" {
        if newv == "subscript" {
            np = Some(dom::create_element(r, "sub"));
        }
        if newv == "superscript" {
            np = Some(dom::create_element(r, "sup"));
        }
    }
    let np = match np {
        Some(x) => x,
        None => dom::create_element(r, "span"),
    };
    let Some(p) = dom::parent(r, node) else { return };
    dom::insert_before(r, p, np, Some(node));
    if let Some(prop) = relevant_css(cmd) {
        let ev = effective_value(r, np, cmd);
        if !loosely_equivalent(r, cmd, &ev, new) {
            dom::style_set(r, np, prop, &newv);
        }
    }
    if cmd == "strikethrough" && newv == "line-through" && effective_value(r, np, "strikethrough").as_deref() != Some("line-through") {
        dom::style_set(r, np, "text-decoration", "line-through");
    }
    if cmd == "underline" && newv == "underline" && effective_value(r, np, "underline").as_deref() != Some("underline") {
        dom::style_set(r, np, "text-decoration", "underline");
    }
    move_preserving_ranges(r, node, np, None);
    if dom::kind(r, node) == Kind::Element {
        let ev = effective_value(r, node, cmd);
        if !equivalent(r, cmd, &ev, new) {
            let pp = dom::parent(r, np).unwrap();
            let i = dom::index(r, np);
            move_preserving_ranges(r, node, pp, Some(i));
            dom::remove(r, np);
            for c in compatible_children(r, node, cmd, new) {
                force_value(r, c, cmd, new);
            }
        }
    }
}

/// Split the active range's start (and end) Text nodes so formatting applies to whole nodes.
fn split_active_text(r: &mut Root, update_selection: bool) {
    let Some((s, e)) = active(r) else { return };
    if is_editable(r, Some(s.node)) && dom::is_text(r, s.node) && s.off != 0 && s.off != dom::length(r, s.node) {
        let same = s.node == e.node;
        let new_end = e.off.wrapping_sub(s.off);
        let Ok(nn) = dom::split_text(r, s.node, s.off) else { return };
        let (_, e2) = active(r).unwrap();
        let end = if same { bp(nn, new_end) } else { e2 };
        if update_selection {
            selection::set_points(r, bp(nn, 0), if same { bp(nn, new_end) } else { e2 }, 1);
        }
        set_active(r, bp(nn, 0), end);
    }
    let Some((s, e)) = active(r) else { return };
    if is_editable(r, Some(e.node)) && dom::is_text(r, e.node) && e.off != 0 && e.off != dom::length(r, e.node) {
        let _ = dom::split_text(r, e.node, e.off);
        set_active(r, s, e);
        if update_selection {
            selection::set_points(r, s, e, 1);
        }
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#set-the-selection's-value
pub fn set_selection_value(r: &mut Root, cmd: &'static str, new: V) {
    let Some((s, e)) = active(r) else { return };
    let any_formattable = !all_effectively_contained_nodes(r, s, e, &mut |r, n| is_formattable_node(r, n)).is_empty();
    if !any_formattable {
        if let Some(a) = activated(cmd) {
            let on = new.as_deref().is_some_and(|v| a.contains(&v));
            super::set_state_override(r, cmd, on);
        }
        if cmd == "subscript" {
            super::unset_state_override(r, "superscript");
        }
        if cmd == "superscript" {
            super::unset_state_override(r, "subscript");
        }
        match &new {
            None => super::unset_value_override(r, cmd),
            Some(v) if cmd == "createlink" || matches!(cmd, "backcolor" | "fontname" | "fontsize" | "forecolor" | "hilitecolor") => super::set_value_override(r, cmd, v),
            _ => {}
        }
        return;
    }
    split_active_text(r, true);
    let (s, e) = active(r).unwrap();
    let els = all_effectively_contained_nodes(r, s, e, &mut |r, n| is_editable(r, Some(n)) && dom::kind(r, n) == Kind::Element);
    for el in els {
        if dom::exists(r, el) {
            clear_value(r, el, cmd);
        }
    }
    let (s, e) = active(r).unwrap();
    let nodes = all_effectively_contained_nodes(r, s, e, &mut |r, n| is_editable(r, Some(n)));
    for n in nodes {
        if !dom::exists(r, n) {
            continue;
        }
        push_down_values(r, n, cmd, &new);
        if is_allowed_child(r, C::Node(n), C::Name("span")) {
            force_value(r, n, cmd, &new);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Commands.

fn color_arg(r: &mut Root, value: &str) -> Option<String> {
    let v = if (value.len() == 3 || value.len() == 6) && value.chars().all(|c| c.is_ascii_hexdigit()) { format!("#{value}") } else { value.to_string() };
    let functional = ["rgb(", "rgba(", "hsl(", "hsla("].iter().any(|p| v.starts_with(p)) && v.ends_with(')');
    if !functional && parse_simple_color(r, &v).is_none() && !v.eq_ignore_ascii_case("transparent") {
        return None;
    }
    Some(v)
}

/// https://w3c.github.io/editing/docs/execCommand/#normalize-font-size (the legacy keyword)
pub fn normalize_font_size(value: &str) -> V {
    let v = value.trim_matches(|c: char| c.is_ascii_whitespace());
    let ok = {
        let b = v.strip_prefix(['+', '-']).unwrap_or(v);
        let (mant, exp) = match b.find(['e', 'E']) {
            Some(i) => (&b[..i], Some(&b[i + 1..])),
            None => (b, None),
        };
        let mut parts = mant.splitn(2, '.');
        let int = parts.next().unwrap_or("");
        let frac = parts.next();
        !int.is_empty()
            && int.bytes().all(|c| c.is_ascii_digit())
            && frac.is_none_or(|f| !f.is_empty() && f.bytes().all(|c| c.is_ascii_digit()))
            && exp.is_none_or(|e| {
                let e = e.strip_prefix(['+', '-']).unwrap_or(e);
                !e.is_empty() && e.bytes().all(|c| c.is_ascii_digit())
            })
    };
    if !ok {
        return None;
    }
    let (mode, rest) = match v.as_bytes()[0] {
        b'+' => (1, &v[1..]),
        b'-' => (-1, &v[1..]),
        _ => (0, v),
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let mut n: i64 = digits.parse().unwrap_or(0);
    if mode == 1 {
        n += 3;
    }
    if mode == -1 {
        n = 3 - n;
    }
    Some(LEGACY_KEYWORDS[n.clamp(1, 7) as usize - 1].to_string())
}

/// https://w3c.github.io/editing/docs/execCommand/#legacy-font-size-for
pub fn legacy_font_size(size: &str) -> V {
    if let Some(k) = normalize_font_size(size) {
        return Some((LEGACY_KEYWORDS.iter().position(|&x| x == k).unwrap() + 1).to_string());
    }
    let px: f64 = if let Some(p) = keyword_px(size) {
        p.trim_end_matches("px").parse().unwrap_or(16.0)
    } else {
        let unit_at = size.find(|c: char| c.is_ascii_alphabetic())?;
        let (num, unit) = size.split_at(unit_at);
        let ok = !num.is_empty() && num.bytes().all(|c| c.is_ascii_digit() || c == b'.') && !num.starts_with('.') && !num.ends_with('.');
        if !ok {
            return None;
        }
        let v: f64 = num.parse().ok()?;
        match unit {
            "px" => v,
            "pt" => v * 4.0 / 3.0,
            "pc" => v * 16.0,
            "in" => v * 96.0,
            "cm" => v * 96.0 / 2.54,
            "mm" => v * 96.0 / 25.4,
            _ => return None,
        }
    };
    let px = px.trunc();
    let bounds = [10.0, 13.0, 16.0, 18.0, 24.0, 32.0, 48.0];
    for i in 0..6 {
        if px < (bounds[i] + bounds[i + 1]) / 2.0 {
            return Some((i + 1).to_string());
        }
    }
    Some("7".into())
}

/// The action of an inline command; None when `cmd` is not one.
pub fn action(r: &mut Root, cmd: &'static str, value: &str) -> Option<bool> {
    Some(match cmd {
        "backcolor" | "forecolor" | "hilitecolor" => match color_arg(r, value) {
            Some(v) => {
                set_selection_value(r, cmd, Some(v));
                true
            }
            None => false,
        },
        "bold" | "italic" => {
            let on = super::state_inner(r, cmd);
            let v = if on { "normal" } else if cmd == "bold" { "bold" } else { "italic" };
            set_selection_value(r, cmd, Some(v.into()));
            true
        }
        "strikethrough" | "underline" => {
            let on = super::state_inner(r, cmd);
            let v = if on { None } else if cmd == "underline" { Some("underline".into()) } else { Some("line-through".into()) };
            set_selection_value(r, cmd, v);
            true
        }
        "subscript" | "superscript" => {
            let on = super::state_inner(r, cmd);
            set_selection_value(r, cmd, None);
            if !on {
                set_selection_value(r, cmd, Some(cmd.into()));
            }
            true
        }
        "createlink" => {
            if value.is_empty() {
                return Some(false);
            }
            let (s, e) = active(r)?;
            for n in all_effectively_contained_nodes(r, s, e, &mut yes) {
                let mut a = dom::parent(r, n);
                while let Some(x) = a {
                    if is_editable(r, Some(x)) && is_tag(r, Some(x), "a") && dom::attr(r, x, "href").is_some() {
                        dom::set_attr(r, x, "href", value);
                    }
                    a = dom::parent(r, x);
                }
            }
            set_selection_value(r, "createlink", Some(value.into()));
            true
        }
        "fontname" => {
            set_selection_value(r, "fontname", Some(value.into()));
            true
        }
        "fontsize" => match normalize_font_size(value) {
            Some(v) => {
                set_selection_value(r, "fontsize", Some(v));
                true
            }
            None => false,
        },
        "removeformat" => {
            remove_format(r);
            true
        }
        "unlink" => {
            unlink(r);
            true
        }
        _ => return None,
    })
}

const REMOVE_FORMAT: &[&str] = &[
    "abbr", "acronym", "b", "bdi", "bdo", "big", "blink", "cite", "code", "dfn", "em", "font", "i", "ins", "kbd", "mark", "nobr", "q", "s", "samp", "small", "span", "strike", "strong", "sub",
    "sup", "tt", "u", "var",
];

fn is_remove_format_candidate(r: &Root, n: O) -> bool {
    is_editable(r, n) && is_html_in(r, n, REMOVE_FORMAT)
}

fn remove_format(r: &mut Root) {
    let Some((s, e)) = active(r) else { return };
    let els = all_effectively_contained_nodes(r, s, e, &mut |r, n| is_remove_format_candidate(r, Some(n)));
    for el in els {
        while let Some(c) = dom::first_child(r, el) {
            let p = dom::parent(r, el).unwrap();
            let i = dom::index(r, el);
            move_preserving_ranges(r, c, p, Some(i));
        }
        dom::remove(r, el);
    }
    let Some((s, e)) = active(r) else { return };
    if is_editable(r, Some(s.node)) && dom::is_text(r, s.node) && s.off != 0 && s.off != dom::length(r, s.node) {
        if s.node == e.node {
            let ne = e.off - s.off;
            if let Ok(nn) = dom::split_text(r, s.node, s.off) {
                set_active(r, bp(nn, 0), bp(nn, ne));
            }
        } else if let Ok(nn) = dom::split_text(r, s.node, s.off) {
            let (_, e2) = active(r).unwrap();
            set_active(r, bp(nn, 0), e2);
        }
    }
    let Some((s, e)) = active(r) else { return };
    if is_editable(r, Some(e.node)) && dom::is_text(r, e.node) && e.off != 0 && e.off != dom::length(r, e.node) {
        let _ = dom::split_text(r, e.node, e.off);
        set_active(r, s, e);
    }
    let (s, e) = active(r).unwrap();
    for n in all_effectively_contained_nodes(r, s, e, &mut |r, n| is_editable(r, Some(n))) {
        loop {
            let p = dom::parent(r, n);
            if !(is_remove_format_candidate(r, p) && in_same_editing_host(r, p, Some(n))) {
                break;
            }
            super::block::split_parent(r, &[n]);
        }
    }
    for cmd in RECORDED {
        set_selection_value(r, cmd, None);
    }
}

fn unlink(r: &mut Root) {
    let Some((s, e)) = active(r) else { return };
    let mut links = Vec::new();
    let mut n = Some(s.node);
    while let Some(x) = n {
        if is_tag(r, Some(x), "a") && dom::attr(r, x, "href").is_some() {
            links.insert(0, x);
        }
        n = dom::parent(r, x);
    }
    let stop = dom::following(r, e.node, true);
    let mut n = Some(s.node);
    while let Some(x) = n.filter(|&x| Some(x) != stop) {
        if is_tag(r, Some(x), "a") && dom::attr(r, x, "href").is_some() && (is_contained(r, x, s, e) || dom::is_ancestor(r, x, e.node) || x == e.node) {
            links.push(x);
        }
        n = dom::following(r, x, false);
    }
    for l in links {
        if dom::exists(r, l) {
            clear_value(r, l, "unlink");
        }
    }
}

// ---------------------------------------------------------------------------------------
// Queries.

fn formattable(r: &mut Root) -> Option<Vec<N>> {
    let (s, e) = active(r)?;
    Some(all_effectively_contained_nodes(r, s, e, &mut |r, n| is_formattable_node(r, n)))
}

pub fn indeterm(r: &mut Root, cmd: &str) -> Option<bool> {
    let distinct = |vals: Vec<V>| {
        let mut seen: Vec<V> = Vec::new();
        for v in vals {
            if !seen.contains(&v) {
                seen.push(v);
            }
        }
        seen.len()
    };
    Some(match cmd {
        "fontsize" => {
            let Some(nodes) = formattable(r) else { return Some(false) };
            let vals: Vec<V> = nodes.into_iter().map(|n| effective_value(r, n, "fontsize")).collect();
            distinct(vals) >= 2
        }
        "hilitecolor" => {
            let Some((s, e)) = active(r) else { return Some(false) };
            let nodes = all_effectively_contained_nodes(r, s, e, &mut |r, n| is_editable(r, Some(n)) && dom::is_text(r, n));
            let vals: Vec<V> = nodes.into_iter().map(|n| effective_value(r, n, "hilitecolor")).collect();
            distinct(vals) >= 2
        }
        "subscript" | "superscript" => {
            let Some(nodes) = formattable(r) else { return Some(false) };
            let vals: Vec<V> = nodes.into_iter().map(|n| effective_value(r, n, cmd)).collect();
            let is = |v: &V| v.as_deref() == Some(cmd);
            (vals.iter().any(is) && vals.iter().any(|v| !is(v))) || vals.iter().any(|v| v.as_deref() == Some("mixed"))
        }
        _ if activated(cmd).is_some() => {
            let Some(nodes) = formattable(r) else { return Some(false) };
            let vals: Vec<V> = nodes.into_iter().map(|n| effective_value(r, n, cmd)).collect();
            let m = vals.iter().filter(|v| is_act(cmd, v)).count();
            m >= 1 && vals.len() - m >= 1
        }
        _ if standard_value(cmd) => {
            let Some(nodes) = formattable(r) else { return Some(false) };
            let vals: Vec<V> = nodes.into_iter().map(|n| effective_value(r, n, cmd)).collect();
            vals.windows(2).any(|w| w[0] != w[1])
        }
        _ => return None,
    })
}

pub fn state(r: &mut Root, cmd: &str) -> Option<bool> {
    activated(cmd)?;
    let Some((s, _)) = active(r) else { return Some(false) };
    let nodes = formattable(r).unwrap_or_default();
    if nodes.is_empty() {
        let v = effective_value(r, s.node, cmd);
        return Some(is_act(cmd, &v));
    }
    Some(nodes.into_iter().all(|n| {
        let v = effective_value(r, n, cmd);
        is_act(cmd, &v)
    }))
}

pub fn value(r: &mut Root, cmd: &str) -> Option<String> {
    if cmd != "fontsize" && !standard_value(cmd) {
        return None;
    }
    let Some((s, _)) = active(r) else { return Some(String::new()) };
    let node = formattable(r).unwrap_or_default().first().copied().unwrap_or(s.node);
    let v = effective_value(r, node, cmd);
    if cmd == "fontsize" {
        return Some(v.and_then(|v| legacy_font_size(&v)).unwrap_or_default());
    }
    Some(v.unwrap_or_default())
}
