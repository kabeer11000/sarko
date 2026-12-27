//! DOM tree primitives for ranges, selection and editing, over the logical tree page JS sees
//! (shadow DOM: jsdom::Shadow). Offsets into Text/Comment data are UTF-16 code units, as in
//! the DOM; Blitz stores UTF-8, so conversions happen here.
//! https://dom.spec.whatwg.org/#trees

use crate::engine::Root;
use blitz_dom::{LocalName, NodeData, NodeId, QualName, ns};
use std::cmp::Ordering;

pub type N = NodeId;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Document,
    Element,
    Fragment,
    Text,
    Comment,
    Other,
}

/// DOMException names, crossed to JS as codes <= -100 (webstd/selection.js `ERR`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DomErr {
    IndexSize = -101,
    InvalidNodeType = -102,
    WrongDocument = -103,
    HierarchyRequest = -104,
    NotFound = -105,
    InvalidState = -106,
    NotSupported = -107,
    InvalidAccess = -108,
    Syntax = -109,
}

pub type Res<T> = Result<T, DomErr>;

pub fn kind(r: &Root, n: N) -> Kind {
    match r.doc.get_node(n).map(|x| &x.data) {
        Some(NodeData::Document(_)) => Kind::Document,
        Some(NodeData::Element(e)) => match e.name.local.as_ref() {
            "sarko-fragment" | "#document-fragment" | "sarko-shadow-root" => Kind::Fragment,
            _ => Kind::Element,
        },
        Some(NodeData::AnonymousBlock(_)) => Kind::Element,
        Some(NodeData::Text(_)) => Kind::Text,
        Some(NodeData::Comment { .. }) => Kind::Comment,
        None => Kind::Other,
    }
}

pub fn exists(r: &Root, n: N) -> bool {
    r.doc.get_node(n).is_some()
}

pub fn is_chardata(r: &Root, n: N) -> bool {
    matches!(kind(r, n), Kind::Text | Kind::Comment)
}

pub fn is_text(r: &Root, n: N) -> bool {
    kind(r, n) == Kind::Text
}

pub fn is_element(r: &Root, n: N) -> bool {
    kind(r, n) == Kind::Element
}

/// Local name of an element ("" otherwise).
pub fn name(r: &Root, n: N) -> &str {
    match r.doc.get_node(n).map(|x| &x.data) {
        Some(NodeData::Element(e)) if kind(r, n) == Kind::Element => e.name.local.as_ref(),
        _ => "",
    }
}

pub fn is_html(r: &Root, n: N) -> bool {
    r.doc.get_node(n).and_then(|x| x.element_data()).is_some_and(|e| e.name.ns == ns!(html))
}

pub fn parent(r: &Root, n: N) -> Option<N> {
    r.js.shadow.parent(&r.doc, n)
}

pub fn child_count(r: &Root, n: N) -> usize {
    match r.js.shadow.list(n) {
        Some(v) => v.len(),
        None => r.doc.get_node(n).map_or(0, |x| x.children.len()),
    }
}

pub fn child_at(r: &Root, n: N, i: usize) -> Option<N> {
    match r.js.shadow.list(n) {
        Some(v) => v.get(i).map(|&k| NodeId::from_u64(k)),
        None => r.doc.get_node(n)?.children.get(i).copied(),
    }
}

pub fn kids(r: &Root, n: N) -> Vec<N> {
    (0..child_count(r, n)).filter_map(|i| child_at(r, n, i)).collect()
}

pub fn index(r: &Root, n: N) -> usize {
    let Some(p) = parent(r, n) else { return 0 };
    match r.js.shadow.list(p) {
        Some(v) => v.iter().position(|&k| k == n.as_u64()).unwrap_or(0),
        None => r.doc.get_node(p).and_then(|x| x.children.iter().position(|&c| c == n)).unwrap_or(0),
    }
}

pub fn first_child(r: &Root, n: N) -> Option<N> {
    child_at(r, n, 0)
}

pub fn last_child(r: &Root, n: N) -> Option<N> {
    child_at(r, n, child_count(r, n).checked_sub(1)?)
}

pub fn next_sibling(r: &Root, n: N) -> Option<N> {
    child_at(r, parent(r, n)?, index(r, n) + 1)
}

pub fn prev_sibling(r: &Root, n: N) -> Option<N> {
    child_at(r, parent(r, n)?, index(r, n).checked_sub(1)?)
}

/// Text or Comment data (empty for other nodes).
pub fn data(r: &Root, n: N) -> &str {
    match r.doc.get_node(n).map(|x| &x.data) {
        Some(NodeData::Text(t)) => &t.content,
        Some(NodeData::Comment { contents, .. }) => contents,
        _ => "",
    }
}

pub fn u16len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// Byte index of UTF-16 offset `off` in `s` (an offset inside a surrogate pair rounds up).
pub fn byte_of(s: &str, off: usize) -> usize {
    let mut u = 0;
    for (i, c) in s.char_indices() {
        if u >= off {
            return i;
        }
        u += c.len_utf16();
    }
    s.len()
}

/// UTF-16 substring [from, to).
pub fn sub16(s: &str, from: usize, to: usize) -> &str {
    let a = byte_of(s, from);
    &s[a..byte_of(s, to).max(a)]
}

/// https://dom.spec.whatwg.org/#concept-node-length
pub fn length(r: &Root, n: N) -> usize {
    match kind(r, n) {
        Kind::Text | Kind::Comment => u16len(data(r, n)),
        _ => child_count(r, n),
    }
}

pub fn root_of(r: &Root, mut n: N) -> N {
    while let Some(p) = parent(r, n) {
        n = p;
    }
    n
}

/// `a` is an inclusive ancestor of `b`.
pub fn is_inclusive_ancestor(r: &Root, a: N, b: N) -> bool {
    let mut c = Some(b);
    while let Some(x) = c {
        if x == a {
            return true;
        }
        c = parent(r, x);
    }
    false
}

pub fn is_ancestor(r: &Root, a: N, b: N) -> bool {
    a != b && is_inclusive_ancestor(r, a, b)
}

/// Inclusive ancestors from the root down to `n`.
fn path(r: &Root, n: N) -> Vec<N> {
    let mut v = vec![n];
    let mut c = n;
    while let Some(p) = parent(r, c) {
        v.push(p);
        c = p;
    }
    v.reverse();
    v
}

/// Tree order: Less when `a` precedes `b`. Nodes in different trees compare by id (the spec
/// leaves it implementation-defined but consistent).
pub fn tree_order(r: &Root, a: N, b: N) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let (pa, pb) = (path(r, a), path(r, b));
    if pa[0] != pb[0] {
        return pa[0].as_u64().cmp(&pb[0].as_u64());
    }
    let i = pa.iter().zip(&pb).take_while(|(x, y)| x == y).count();
    if i == pa.len() {
        return Ordering::Less;
    }
    if i == pb.len() {
        return Ordering::Greater;
    }
    index(r, pa[i]).cmp(&index(r, pb[i]))
}

/// The node after `n` in tree order within `n`'s root, optionally not descending into `n`.
pub fn following(r: &Root, n: N, skip_children: bool) -> Option<N> {
    if !skip_children {
        if let Some(c) = first_child(r, n) {
            return Some(c);
        }
    }
    let mut c = n;
    loop {
        if let Some(s) = next_sibling(r, c) {
            return Some(s);
        }
        c = parent(r, c)?;
    }
}

/// The node before `n` in tree order.
pub fn preceding(r: &Root, n: N) -> Option<N> {
    match prev_sibling(r, n) {
        Some(mut s) => {
            while let Some(l) = last_child(r, s) {
                s = l;
            }
            Some(s)
        }
        None => parent(r, n),
    }
}

/// Inclusive descendants of `n` in tree order.
pub fn descendants(r: &Root, n: N) -> Vec<N> {
    let mut out = Vec::new();
    let mut stack = vec![n];
    while let Some(x) = stack.pop() {
        out.push(x);
        let k = kids(r, x);
        stack.extend(k.into_iter().rev());
    }
    out
}

/// Text content of `n` (descendant Text data in tree order; data for CharacterData).
pub fn text_content(r: &Root, n: N) -> String {
    if is_chardata(r, n) {
        return data(r, n).to_string();
    }
    descendants(r, n).into_iter().filter(|&d| is_text(r, d)).map(|d| data(r, d)).collect()
}

// ---------------------------------------------------------------------------------------
// Mutation. Everything goes through jsdom's insert/remove paths so shadow distribution,
// script starting and live range updates (super::hooks) happen exactly as for page JS.

pub fn create_text(r: &mut Root, s: &str) -> N {
    r.doc.mutate().create_text_node(s)
}

pub fn create_element(r: &mut Root, local: &str) -> N {
    r.doc.mutate().create_element(QualName::new(None, ns!(html), LocalName::from(local)), Vec::new())
}

pub fn create_fragment(r: &mut Root) -> N {
    create_element(r, "sarko-fragment")
}

/// https://dom.spec.whatwg.org/#concept-node-clone (not deep).
pub fn clone_shallow(r: &mut Root, n: N) -> N {
    match kind(r, n) {
        Kind::Text => {
            let d = data(r, n).to_string();
            create_text(r, &d)
        }
        Kind::Comment => {
            let d = data(r, n).to_string();
            r.doc.mutate().create_comment_node(&d)
        }
        Kind::Fragment => create_fragment(r),
        _ => {
            let c = r.doc.mutate().deep_clone_node(n);
            r.doc.mutate().remove_and_drop_all_children(c);
            c
        }
    }
}

/// Insert `node` (a fragment inserts its children) into `parent` before `before`.
pub fn insert_before(r: &mut Root, parent: N, node: N, before: Option<N>) {
    crate::jsdom::insert_children(r, parent, node, before);
}

pub fn append(r: &mut Root, parent: N, node: N) {
    insert_before(r, parent, node, None);
}

pub fn remove(r: &mut Root, node: N) {
    crate::jsdom::remove_child(r, node);
}

/// https://dom.spec.whatwg.org/#concept-cd-replace
pub fn replace_data(r: &mut Root, n: N, off: usize, count: usize, new: &str) -> Res<()> {
    let len = length(r, n);
    if off > len {
        return Err(DomErr::IndexSize);
    }
    let count = count.min(len - off);
    let old = data(r, n);
    let (a, b) = (byte_of(old, off), byte_of(old, off + count));
    let mut s = String::with_capacity(old.len() + new.len());
    s.push_str(&old[..a]);
    s.push_str(new);
    s.push_str(&old[b..]);
    if r.js.editing.log.is_some() {
        let old = data(r, n).to_string();
        super::hooks::changed(r, n, None, Some(&old));
    }
    r.doc.mutate().set_node_text(n, &s);
    r.js.dirty = true;
    super::hooks::data_replaced(r, n, off, count, u16len(new));
    Ok(())
}

pub fn set_data(r: &mut Root, n: N, new: &str) {
    let len = length(r, n);
    let _ = replace_data(r, n, 0, len, new);
}

/// https://dom.spec.whatwg.org/#concept-text-split
pub fn split_text(r: &mut Root, n: N, off: usize) -> Res<N> {
    let len = length(r, n);
    if off > len {
        return Err(DomErr::IndexSize);
    }
    let tail = sub16(data(r, n), off, len).to_string();
    let new = create_text(r, &tail);
    if let Some(p) = parent(r, n) {
        let next = next_sibling(r, n);
        insert_before(r, p, new, next);
        super::hooks::split(r, n, new, off, p, index(r, n));
    }
    replace_data(r, n, off, len - off, "")?;
    Ok(new)
}

/// https://dom.spec.whatwg.org/#dom-node-normalize
pub fn normalize(r: &mut Root, node: N) {
    let texts: Vec<N> = descendants(r, node).into_iter().filter(|&d| d != node && is_text(r, d)).collect();
    for t in texts {
        if !exists(r, t) || parent(r, t).is_none() && t != node {
            continue;
        }
        // Skip text nodes merged into an earlier sibling already.
        if !is_inclusive_ancestor(r, node, t) {
            continue;
        }
        let mut len = length(r, t);
        if len == 0 {
            remove(r, t);
            continue;
        }
        let mut run = Vec::new();
        let mut c = next_sibling(r, t);
        while let Some(x) = c.filter(|&x| is_text(r, x)) {
            run.push(x);
            c = next_sibling(r, x);
        }
        if run.is_empty() {
            continue;
        }
        let more: String = run.iter().map(|&x| data(r, x)).collect();
        let _ = replace_data(r, t, len, 0, &more);
        for &x in &run {
            super::hooks::merged(r, x, t, len);
            len += length(r, x);
        }
        for x in run {
            remove(r, x);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Attributes and inline style.

pub fn attr<'a>(r: &'a Root, n: N, name: &str) -> Option<&'a str> {
    crate::jsdom::find_attr(&r.doc, n, name)
}

fn log_attr(r: &mut Root, n: N, name: &str) {
    if r.js.editing.log.is_some() {
        let old = attr(r, n, name).map(str::to_string);
        super::hooks::changed(r, n, Some(name), old.as_deref());
    }
}

pub fn set_attr(r: &mut Root, n: N, name: &str, value: &str) {
    log_attr(r, n, name);
    crate::jsdom::set_attr(r, n, name, value);
}

pub fn remove_attr(r: &mut Root, n: N, name: &str) {
    log_attr(r, n, name);
    let qn = crate::jsdom::attr_name(&r.doc, n, name);
    r.doc.mutate().clear_attribute(n, qn);
    r.js.dirty = true;
}

pub fn attr_count(r: &Root, n: N) -> usize {
    r.doc.get_node(n).and_then(|x| x.element_data()).map_or(0, |e| e.attrs.len())
}

pub fn attr_names(r: &Root, n: N) -> Vec<String> {
    r.doc.get_node(n).and_then(|x| x.element_data()).map(|e| e.attrs.iter().map(|a| a.name.local.to_string()).collect()).unwrap_or_default()
}

/// The declarations of the style attribute, in order: (property lowercased, value).
pub fn style_decls(r: &Root, n: N) -> Vec<(String, String)> {
    attr(r, n, "style")
        .unwrap_or("")
        .split(';')
        .filter_map(|d| d.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// `el.style.getPropertyValue(prop)` for a longhand or a simple shorthand as written.
pub fn style_get(r: &Root, n: N, prop: &str) -> String {
    style_decls(r, n).into_iter().rev().find(|(k, _)| k == prop).map(|(_, v)| v).unwrap_or_default()
}

/// `el.style.setProperty(prop, value)` / removeProperty when value is empty. Removes the
/// attribute when no declaration is left (browsers keep `style=""`; the editing spec then
/// removes empty style attributes itself).
pub fn style_set(r: &mut Root, n: N, prop: &str, value: &str) {
    let mut decls: Vec<(String, String)> = style_decls(r, n);
    let pos = decls.iter().position(|(k, _)| k == prop);
    decls.retain(|(k, _)| k != prop);
    // Removing a shorthand removes its longhands (margin: margin-left, ...).
    if value.is_empty() && matches!(prop, "margin" | "padding" | "border") {
        decls.retain(|(k, _)| !k.starts_with(prop));
    }
    // Shorthands written as text-decoration cover the -line longhand and vice versa.
    if prop == "text-decoration" || prop == "text-decoration-line" {
        decls.retain(|(k, _)| k != "text-decoration" && k != "text-decoration-line");
    }
    if !value.is_empty() {
        let at = pos.unwrap_or(decls.len()).min(decls.len());
        decls.insert(at, (prop.to_string(), value.to_string()));
    }
    let s: Vec<String> = decls.iter().map(|(k, v)| format!("{k}: {v};")).collect();
    let s = s.join(" ");
    if s.is_empty() && attr(r, n, "style").is_some() {
        set_attr(r, n, "style", "");
    } else if !s.is_empty() {
        set_attr(r, n, "style", &s);
    }
}

/// Computed value of `prop` (style resolved first), as getComputedStyle serializes it; a text
/// node reads its parent element's.
pub fn computed(r: &mut Root, n: N, prop: &str) -> String {
    let el = if is_element(r, n) { Some(n) } else { parent(r, n).filter(|&p| is_element(r, p)) };
    let Some(el) = el else { return String::new() };
    crate::webstd::fresh(&mut r.doc);
    crate::webstd::computed_value(&r.doc, el, prop)
}

/// Whether author style (a stylesheet rule or the style attribute, not the UA sheet) declares
/// `white-space` (its longhands) for element `n`. Style must be fresh (`computed` resolves).
pub fn author_white_space(r: &mut Root, n: N) -> bool {
    use style::properties::{LonghandId, PropertyDeclarationId};
    use style::rule_tree::CascadeOrigin;
    use style::stylesheets::Origin;
    crate::webstd::fresh(&mut r.doc);
    let Some(styles) = r.doc.get_node(n).and_then(|x| x.primary_styles()) else { return false };
    let Some(rules) = styles.rules.as_ref() else { return false };
    let guard = r.doc.guard().read();
    rules.self_and_ancestors().any(|rn| {
        let level: CascadeOrigin = rn.cascade_level().origin();
        level.origin() == Origin::Author
            && rn.style_source().is_some_and(|s| {
                let b = s.read(&guard);
                b.contains(PropertyDeclarationId::Longhand(LonghandId::WhiteSpaceCollapse)) || b.contains(PropertyDeclarationId::Longhand(LonghandId::TextWrapMode))
            })
    })
}
