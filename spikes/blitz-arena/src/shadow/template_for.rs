//! `<template for="name">` patching (declarative partial updates), as a pass over a parsed tree:
//! the template's contents replace the `<?marker name>` or `<?start name>`..`<?end>` range found
//! inside the template's parent. Runs after declarative shadow roots, so an attached
//! `shadowrootmode` template is already gone. tasks/wpt-template-for.md
//!
//! ponytail: after parsing, not inside the parser, so scripts never see a half-patched tree and
//! text around a removed template is not merged; moving this into the tree sink fixes both.

use super::{nid, HashMap, Shadow};
use blitz_dom::{ns, BaseDocument, NodeData, NodeId};

/// Marker and start PIs of one tree by name, in tree order.
type Marks = HashMap<String, Vec<NodeId>>;

/// Cheap test for the fragment paths: markup without both cannot patch anything.
pub(crate) fn may_patch(html: &str) -> bool {
    html.contains("<?") && html.as_bytes().windows(9).any(|w| w.eq_ignore_ascii_case(b"<template"))
}

fn pi_target(doc: &BaseDocument, n: NodeId) -> Option<&str> {
    match &doc.get_node(n)?.data {
        NodeData::Comment { pi, .. } => pi.as_deref(),
        _ => None,
    }
}

/// The name of a `<?marker>` or `<?start>`.
fn marker_name(doc: &BaseDocument, n: NodeId) -> Option<String> {
    match &doc.get_node(n)?.data {
        NodeData::Comment { contents, pi: Some(t) } if t == "marker" || t == "start" => name_attr(contents).filter(|v| !v.is_empty()),
        _ => None,
    }
}

/// `for` of an HTML template that can patch (not empty, not a customized built-in).
fn patch_name(doc: &BaseDocument, n: NodeId) -> Option<&str> {
    let e = doc.get_node(n)?.element_data()?;
    if e.name.ns != ns!(html) || &*e.name.local != "template" {
        return None;
    }
    let attr = |a: &str| e.attrs.iter().find(|x| x.name.ns == ns!() && &*x.name.local == a).map(|x| &*x.value);
    if attr("is").is_some() {
        return None;
    }
    attr("for").filter(|v| !v.is_empty())
}

fn child_named(doc: &BaseDocument, n: NodeId, name: &str) -> Option<NodeId> {
    doc.get_node(n)?.children.iter().copied().find(|&c| doc.get_node(c).and_then(|x| x.element_data()).is_some_and(|e| &*e.name.local == name))
}

impl Shadow {
    /// Apply every `template[for]` under `top`, in tree order; template contents and shadow
    /// roots are trees of their own. `document`: `top` is a parsed document (or stands for one),
    /// where a template directly in the body also reaches the head.
    pub(crate) fn patch_templates(&mut self, doc: &mut BaseDocument, top: NodeId, document: bool) {
        let html = document.then(|| child_named(doc, top, "html")).flatten();
        let body = html.and_then(|h| child_named(doc, h, "body"));
        let mut dirty = Vec::new();
        let mut trees = vec![top];
        while let Some(tree) = trees.pop() {
            let mut marks = Marks::default();
            // (node, moved here by a patch: behind the walk, so not last in tree order)
            let mut stack = vec![(tree, false)];
            while let Some((n, moved)) = stack.pop() {
                if let Some(name) = marker_name(doc, n) {
                    let list = marks.entry(name).or_default();
                    let at = if moved { list.partition_point(|&m| self.precedes(doc, m, n)) } else { list.len() };
                    list.insert(at, n);
                    continue;
                }
                if let Some(name) = patch_name(doc, n).map(str::to_owned) {
                    let parent = self.parent(doc, n);
                    let scope = if body.is_some() && parent == body { html } else { parent };
                    if let Some(kids) = scope.and_then(|s| self.patch(doc, n, &name, s, &mut marks, &mut dirty)) {
                        stack.extend(kids.into_iter().rev().map(|k| (k, true)));
                        continue;
                    }
                }
                let Some(node) = doc.get_node(n) else { continue };
                trees.extend(node.element_data().and_then(|e| e.template_contents));
                trees.extend(self.roots.get(&n.as_u64()).map(|&r| nid(r)));
                match self.list(n) {
                    Some(v) => stack.extend(v.iter().rev().map(|&k| (nid(k), moved))),
                    None => stack.extend(node.children.iter().rev().map(|&k| (k, moved))),
                }
            }
        }
        dirty.sort_unstable();
        dirty.dedup();
        for h in dirty {
            self.distribute(doc, h);
        }
    }

    /// Apply template `t` to the first marker `name` inside `scope`. Returns the moved nodes,
    /// or None when there is no such marker (`t` then stays an ordinary template).
    fn patch(&mut self, doc: &mut BaseDocument, t: NodeId, name: &str, scope: NodeId, marks: &mut Marks, dirty: &mut Vec<u64>) -> Option<Vec<NodeId>> {
        let list = marks.get_mut(name)?;
        // The walk has only passed nodes before `t`, so those inside `scope` end the list.
        let at = list.partition_point(|&m| !self.within(doc, m, scope));
        let start = *list.get(at)?;
        let parent = self.parent(doc, start)?;
        list.remove(at);
        // Where the content goes (None: appended to `parent`), and what the range removes.
        let (mut anchor, mut end, mut old) = (None, None, Vec::new());
        if pi_target(doc, start) == Some("marker") {
            anchor = Some(start);
        } else {
            // ponytail: O(siblings) per patch.
            let siblings = self.children(doc, parent);
            let mut depth = 0u32;
            for &s in siblings.iter().skip_while(|&&s| s != start).skip(1) {
                // The parser has not passed the template yet: the range stops there.
                if s == t || self.within(doc, t, s) {
                    anchor = Some(s);
                    break;
                }
                match pi_target(doc, s) {
                    Some("start") => depth += 1,
                    Some("end") if depth == 0 => {
                        anchor = Some(s);
                        end = Some(s);
                        break;
                    }
                    Some("end") => depth -= 1,
                    _ => {}
                }
                old.push(s);
            }
        }
        // ponytail: removed nodes are detached, not freed (as declarative shadow templates are).
        for n in old {
            self.forget(doc, n, marks);
            dirty.extend(self.detach(doc, n));
        }
        let contents = doc.mutate().template_contents(t);
        let kids = doc.get_node(contents).map(|c| c.children.to_vec()).unwrap_or_default();
        if !kids.is_empty() {
            dirty.extend(self.insert(doc, parent, &kids, anchor));
        }
        for n in [Some(start), end, Some(t)].into_iter().flatten() {
            dirty.extend(self.detach(doc, n));
        }
        Some(kids)
    }

    /// Drop the markers of a subtree about to be removed.
    fn forget(&self, doc: &BaseDocument, n: NodeId, marks: &mut Marks) {
        let mut stack = vec![n];
        while let Some(n) = stack.pop() {
            if let Some(list) = marker_name(doc, n).and_then(|name| marks.get_mut(&name)) {
                list.retain(|&m| m != n);
            }
            self.push_children(doc, n, &mut stack);
        }
    }

    /// `a` comes before `b` in tree order (both in one logical tree).
    fn precedes(&self, doc: &BaseDocument, a: NodeId, b: NodeId) -> bool {
        let chain = |mut n: NodeId| {
            let mut v = vec![n];
            while let Some(p) = self.parent(doc, n) {
                v.push(p);
                n = p;
            }
            v.reverse();
            v
        };
        let (x, y) = (chain(a), chain(b));
        match x.iter().zip(&y).position(|(p, q)| p != q) {
            Some(i) if i > 0 => self.children(doc, x[i - 1]).into_iter().find(|&s| s == x[i] || s == y[i]) == Some(x[i]),
            _ => x.len() < y.len(),
        }
    }
}

/// The `name` pseudo-attribute of a PI's data (https://www.w3.org/TR/xml-stylesheet/). Data that
/// is not a list of well-formed, distinct pseudo-attributes has none. The same grammar as
/// ProcessingInstruction.getAttribute (platform.js).
fn name_attr(data: &str) -> Option<String> {
    const WS: [char; 4] = [' ', '\t', '\r', '\n'];
    let (mut rest, mut seen, mut name) = (data, Vec::new(), None);
    loop {
        let t = rest.trim_start_matches(WS);
        if t.is_empty() {
            return name;
        }
        if !seen.is_empty() && t.len() == rest.len() {
            return None; // no white space between two
        }
        let (key, after) = t.split_at(t.find(|c| !is_name_char(c)).unwrap_or(t.len()));
        if !key.starts_with(is_name_start) || seen.contains(&key) {
            return None;
        }
        let after = after.trim_start_matches(WS).strip_prefix('=')?.trim_start_matches(WS);
        let quote = after.chars().next().filter(|&c| c == '"' || c == '\'')?;
        let (value, tail) = after[1..].split_once(quote)?;
        if value.contains('<') {
            return None;
        }
        let value = unref(value)?;
        if key == "name" {
            name = Some(value);
        }
        seen.push(key);
        rest = tail;
    }
}

/// XML references in a pseudo-attribute value; None for a malformed one.
fn unref(value: &str) -> Option<String> {
    let mut parts = value.split('&');
    let mut out = parts.next().unwrap_or("").to_string();
    for part in parts {
        let (reference, tail) = part.split_once(';')?;
        out.push(match reference {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let number = reference.strip_prefix('#')?;
                let (digits, radix) = number.strip_prefix('x').map_or((number, 10), |hex| (hex, 16));
                if !digits.chars().all(|c| c.is_digit(radix)) {
                    return None;
                }
                let c = char::from_u32(u32::from_str_radix(digits, radix).ok()?)?;
                if !matches!(c, '\t' | '\n' | '\r' | ' '..='\u{fffd}' | '\u{10000}'..) {
                    return None;
                }
                c
            }
        });
        out.push_str(tail);
    }
    Some(out)
}

/// XML NameStartChar.
fn is_name_start(c: char) -> bool {
    matches!(c, ':' | 'A'..='Z' | '_' | 'a'..='z' | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{2ff}' | '\u{370}'..='\u{37d}'
        | '\u{37f}'..='\u{1fff}' | '\u{200c}'..='\u{200d}' | '\u{2070}'..='\u{218f}' | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}'
        | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}' | '\u{10000}'..='\u{effff}')
}

/// XML NameChar.
fn is_name_char(c: char) -> bool {
    is_name_start(c) || matches!(c, '-' | '.' | '0'..='9' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}')
}

#[test]
fn marker_names() {
    for (data, name) in [("name=\"p\"", "p"), (" name = 'a#b' other=\"1\" ", "a#b"), ("name=\"a&amp;&#x62;\"", "a&b")] {
        assert_eq!(name_attr(data).as_deref(), Some(name), "{data}");
    }
    for bad in ["", "name=\"p\" name=\"q\"", "name=\"j\" junk", "junk name=\"k\"", "name=\"n\"other=\"1\"", "name=\"e\" 1x=\"y\"", "name=\"a\" ><lol", "name=\"&x;\""] {
        assert_eq!(name_attr(bad), None, "{bad}");
    }
}
