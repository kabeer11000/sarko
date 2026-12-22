//! Shadow DOM over Blitz: the logical tree (shadow roots, light and fallback children) kept
//! next to the native composed tree, slot distribution, scoped styles, declarative shadow
//! roots and the HTML fragment serialization algorithm (which needs the logical tree).
use crate::jsdom::detach;
use blitz_dom::{local_name, ns, BaseDocument, LocalName, NodeData, NodeId, QualName};
use std::collections::HashMap;

mod html;
mod slots;
pub use html::native;
pub use slots::after_op;

// Shadow DOM. Blitz has no shadow trees, so the native tree is the *composed* (flat) tree
// that Blitz styles and renders: host > <sarko-shadow-root style=display:contents> > shadow
// content, with each <slot> (display: contents) holding its assigned light nodes (or its
// fallback content). Unassigned light nodes are detached. The logical tree page JS sees is
// kept here and every structural op is translated: light children of hosts and fallback
// children of slots have logical parents/children lists. Shadow <style> text is rewritten to
// approximate scoping (selectors prefixed with the host tag, :host / ::slotted mapped).

#[derive(Default)]
pub struct Shadow {
    pub(crate) roots: HashMap<u64, u64>,
    pub(crate) hosts: HashMap<u64, u64>,
    pub(crate) light: HashMap<u64, Vec<u64>>,
    pub(crate) fallback: HashMap<u64, Vec<u64>>,
    pub(crate) lparent: HashMap<u64, u64>,
    /// style element -> hash of the text we last wrote into it
    scoped: HashMap<u64, u64>,
    /// Scoping is by host tag, so every instance of a component gets the same scoped CSS
    /// (Reddit: 1290 shadow <style>s, 122 MB, 85 distinct). One element per distinct text
    /// carries it; the copies stay empty. css hash -> (carrier element, css); element -> css
    /// hash for the empty copies, so one is promoted when the carrier leaves the document.
    canon: HashMap<u64, (u64, String)>,
    copies: HashMap<u64, u64>,
    /// shadow root -> its flags (html::CLOSED etc.; DOM "shadow root" mode, delegates focus,
    /// clonable, serializable, declarative, slot assignment). Absent = open, all false.
    pub(crate) flags: HashMap<u64, u32>,
    /// The next innerHTML parse creates declarative shadow roots (setHTMLUnsafe, op 901).
    pub(crate) dsd: bool,
    /// slot -> (host, assigned nodes) as of the last distribution (slots.rs).
    pub(crate) assigned: HashMap<u64, (u64, Vec<u64>)>,
    /// Imperative slot API: slot -> manually assigned nodes, node -> its manual slot.
    pub(crate) manual: HashMap<u64, Vec<u64>>,
    pub(crate) manual_of: HashMap<u64, u64>,
    /// Slots whose assigned nodes changed (HTML "signal a slot change"), and whether the JS
    /// microtask that fires their slotchange events is already queued.
    pub(crate) slot_changes: Vec<u64>,
    pub(crate) slot_signal: bool,
    /// host -> a display:none element under it holding the host's unassigned light children,
    /// so they stay in the native tree (document queries, getElementById) without rendering;
    /// and the reverse map (the holder has no logical parent).
    pub(crate) unassigned: HashMap<u64, u64>,
    pub(crate) holder_of: HashMap<u64, u64>,
}

pub(crate) fn nid(k: u64) -> NodeId {
    NodeId::from_u64(k)
}

impl Shadow {
    pub(crate) fn active(&self) -> bool {
        !self.roots.is_empty()
    }
    pub(crate) fn parent(&self, doc: &BaseDocument, n: NodeId) -> Option<NodeId> {
        if let Some(&p) = self.lparent.get(&n.as_u64()) {
            return Some(nid(p));
        }
        if self.hosts.contains_key(&n.as_u64()) || self.holder_of.contains_key(&n.as_u64()) {
            return None;
        }
        doc.get_node(n)?.parent
    }
    pub(crate) fn list(&self, n: NodeId) -> Option<&Vec<u64>> {
        self.light.get(&n.as_u64()).or_else(|| self.fallback.get(&n.as_u64()))
    }
    pub(crate) fn children(&self, doc: &BaseDocument, n: NodeId) -> Vec<NodeId> {
        match self.list(n) {
            Some(v) => v.iter().map(|&k| nid(k)).collect(),
            None => doc.get_node(n).map(|n| n.children.to_vec()).unwrap_or_default(),
        }
    }
    /// The shadow root whose tree logically contains `n`.
    pub(crate) fn tree_root(&self, doc: &BaseDocument, n: NodeId) -> Option<u64> {
        let mut c = Some(n);
        while let Some(x) = c {
            if self.hosts.contains_key(&x.as_u64()) {
                return Some(x.as_u64());
            }
            c = self.parent(doc, x);
        }
        None
    }
    pub(crate) fn host_of_tree(&self, doc: &BaseDocument, n: NodeId) -> Option<u64> {
        self.tree_root(doc, n).map(|r| self.hosts[&r])
    }
    /// `n` is a logical descendant of `scope` (not crossing into or out of shadow trees).
    pub(crate) fn within(&self, doc: &BaseDocument, n: NodeId, scope: NodeId) -> bool {
        let mut c = self.parent(doc, n);
        while let Some(x) = c {
            if x == scope {
                return true;
            }
            c = self.parent(doc, x);
        }
        false
    }
    pub(crate) fn text(&self, doc: &BaseDocument, n: NodeId, out: &mut String) {
        let Some(node) = doc.get_node(n) else { return };
        match &node.data {
            NodeData::Text(t) => out.push_str(&t.content),
            NodeData::Element(_) | NodeData::AnonymousBlock(_) => {
                for c in self.children(doc, n) {
                    self.text(doc, c, out);
                }
            }
            _ => {}
        }
    }
    /// Remove `n` from its logical parent. Returns the host whose distribution changed.
    pub(crate) fn detach(&mut self, doc: &mut BaseDocument, n: NodeId) -> Vec<u64> {
        let k = n.as_u64();
        let mut affected = Vec::new();
        if let Some(p) = self.lparent.remove(&k) {
            if let Some(v) = self.light.get_mut(&p) {
                v.retain(|&x| x != k);
                affected.push(p);
                // A slot leaving a host's light children also leaves the tree the host is in.
                if has_slot(doc, n) {
                    affected.extend(self.host_of_tree(doc, nid(p)));
                }
            } else if let Some(v) = self.fallback.get_mut(&p) {
                v.retain(|&x| x != k);
                affected.extend(self.host_of_tree(doc, nid(p)));
            }
        } else if let Some(p) = doc.get_node(n).and_then(|x| x.parent) {
            affected.extend(self.host_of_tree(doc, p));
        }
        detach(doc, n);
        if !self.canon.is_empty() {
            self.promote_copies(doc); // the removed subtree may have held a shared style's carrier
        }
        affected
    }
    /// Logical insert of `nodes` into `parent` before `before`. Returns hosts to redistribute.
    pub(crate) fn insert(&mut self, doc: &mut BaseDocument, parent: NodeId, nodes: &[NodeId], before: Option<NodeId>) -> Vec<u64> {
        let mut dirty: Vec<u64> = nodes.iter().flat_map(|&c| self.detach(doc, c)).collect();
        let pk = parent.as_u64();
        let is_host = self.roots.contains_key(&pk);
        if is_host || self.fallback.contains_key(&pk) {
            let list = if is_host { self.light.get_mut(&pk) } else { self.fallback.get_mut(&pk) }.unwrap();
            let at = before.and_then(|b| list.iter().position(|&x| x == b.as_u64())).unwrap_or(list.len());
            list.splice(at..at, nodes.iter().map(|n| n.as_u64()));
            for &c in nodes {
                self.lparent.insert(c.as_u64(), pk);
            }
            dirty.extend(if is_host { Some(pk) } else { self.host_of_tree(doc, parent) });
            if is_host && nodes.iter().any(|&c| has_slot(doc, c)) {
                dirty.extend(self.host_of_tree(doc, parent));
            }
        } else {
            let mut m = doc.mutate();
            match before {
                Some(b) if m.doc.get_node(b).is_some_and(|n| n.parent == Some(parent)) => m.insert_nodes_before(b, nodes),
                _ => m.append_children(parent, nodes),
            }
            drop(m);
            if self.active() {
                dirty.extend(self.host_of_tree(doc, parent));
            }
        }
        dirty
    }
    /// Drop every logical child of a host or slot (nodes are detached, not freed).
    pub(crate) fn clear(&mut self, doc: &mut BaseDocument, n: NodeId) {
        let kids = self.children(doc, n);
        for c in kids {
            self.detach(doc, c);
        }
    }
    pub(crate) fn attach(&mut self, doc: &mut BaseDocument, host: NodeId) -> NodeId {
        let hk = host.as_u64();
        if let Some(&r) = self.roots.get(&hk) {
            return nid(r);
        }
        let kids = doc.get_node(host).map(|n| n.children.to_vec()).unwrap_or_default();
        for &c in &kids {
            detach(doc, c);
            self.lparent.insert(c.as_u64(), hk);
        }
        let qn = QualName::new(None, ns!(html), LocalName::from("sarko-shadow-root"));
        let mut m = doc.mutate();
        let r = m.create_element(qn, Vec::new());
        m.set_attribute(r, QualName::new(None, ns!(), local_name!("style")), "display: contents");
        m.append_children(host, &[r]);
        drop(m);
        self.light.insert(hk, kids.iter().map(|c| c.as_u64()).collect());
        self.roots.insert(hk, r.as_u64());
        self.hosts.insert(r.as_u64(), hk);
        r
    }
    /// Keep `rest` (the unassigned light children of `host`, in order) in the host's hidden
    /// holder element.
    fn hold_unassigned(&mut self, doc: &mut BaseDocument, host: u64, rest: &[NodeId]) {
        let holder = match self.unassigned.get(&host) {
            Some(&h) => nid(h),
            None if rest.is_empty() => return,
            None => {
                let mut m = doc.mutate();
                let h = m.create_element(QualName::new(None, ns!(html), LocalName::from("sarko-unassigned")), Vec::new());
                m.set_attribute(h, QualName::new(None, ns!(), local_name!("style")), "display: none");
                m.append_children(nid(host), &[h]);
                drop(m);
                self.unassigned.insert(host, h.as_u64());
                self.holder_of.insert(h.as_u64(), host);
                h
            }
        };
        let have = doc.get_node(holder).map(|n| n.children.to_vec()).unwrap_or_default();
        if have != rest {
            for c in have.into_iter().chain(rest.iter().copied()) {
                detach(doc, c);
            }
            doc.mutate().append_children(holder, rest);
        }
    }
    /// Recompute slot assignment for `host` and make the native (composed) tree match.
    pub(crate) fn distribute(&mut self, doc: &mut BaseDocument, host: u64) {
        let Some(&rk) = self.roots.get(&host) else { return };
        let rid = nid(rk);
        let in_tree = |sh: &Shadow, doc: &BaseDocument, v: Vec<NodeId>| -> Vec<NodeId> { v.into_iter().filter(|&s| sh.tree_root(doc, s) == Some(rk)).collect() };
        let found = doc.query_selector_all_in(rid, "slot").map(|v| v.to_vec()).unwrap_or_default();
        let slots = in_tree(self, doc, found);
        for &s in &slots {
            let k = s.as_u64();
            if !self.fallback.contains_key(&k) {
                let kids: Vec<u64> = doc.get_node(s).map(|n| n.children.iter().map(|c| c.as_u64()).collect()).unwrap_or_default();
                for &c in &kids {
                    self.lparent.insert(c, k);
                }
                self.fallback.insert(k, kids);
            }
        }
        let mut assigned: HashMap<u64, Vec<NodeId>> = HashMap::new();
        let mut rest: Vec<NodeId> = Vec::new(); // unassigned light children
        let light: &[u64] = self.light.get(&host).map(|v| v.as_slice()).unwrap_or(&[]);
        let slottable = |doc: &BaseDocument, l: u64| doc.get_node(nid(l)).is_some_and(|n| matches!(n.data, NodeData::Element(_) | NodeData::Text(_)));
        if self.flags.get(&rk).is_some_and(|f| f & html::MANUAL_SLOTS != 0) {
            // DOM "find slottables", manual: the slot's manually assigned nodes that are
            // children of the host, in assignment order.
            for &s in &slots {
                let got: Vec<NodeId> = self.manual.get(&s.as_u64()).into_iter().flatten().filter(|&&l| light.contains(&l) && slottable(doc, l)).map(|&l| nid(l)).collect();
                if !got.is_empty() {
                    assigned.insert(s.as_u64(), got);
                }
            }
            let taken: std::collections::HashSet<NodeId> = assigned.values().flatten().copied().collect();
            for &l in light {
                if !taken.contains(&nid(l)) {
                    rest.push(nid(l));
                }
            }
        } else {
            let names: Vec<String> = slots.iter().map(|&s| doc.get_node(s).and_then(|n| n.attr(local_name!("name"))).unwrap_or("").to_string()).collect();
            for &l in light {
                let name = doc.get_node(nid(l)).and_then(|n| n.attr(LocalName::from("slot"))).unwrap_or("");
                match names.iter().position(|x| x == name) {
                    Some(i) if slottable(doc, l) => assigned.entry(slots[i].as_u64()).or_default().push(nid(l)),
                    _ => rest.push(nid(l)),
                }
            }
        }
        self.note_assignment(host, &slots, &assigned);
        self.hold_unassigned(doc, host, &rest);
        for &s in &slots {
            let want: Vec<NodeId> = match assigned.get(&s.as_u64()) {
                Some(v) => v.clone(),
                None => self.fallback[&s.as_u64()].iter().map(|&k| nid(k)).collect(),
            };
            let have = doc.get_node(s).map(|n| n.children.to_vec()).unwrap_or_default();
            if have != want {
                for c in have.into_iter().chain(want.iter().copied()) {
                    detach(doc, c);
                }
                doc.mutate().append_children(s, &want);
            }
        }
        // Approximate style scoping for <style> elements of this shadow tree.
        let tag = doc.get_node(nid(host)).and_then(|n| n.element_data()).map(|e| e.name.local.to_string()).unwrap_or_default();
        self.promote_copies(doc);
        let found = doc.query_selector_all_in(rid, "style").map(|v| v.to_vec()).unwrap_or_default();
        for st in in_tree(self, doc, found) {
            let k = st.as_u64();
            let text = doc.get_node(st).map(|n| n.text_content()).unwrap_or_default();
            let h = hash_str(&text);
            if self.scoped.get(&k) == Some(&h) {
                continue;
            }
            self.copies.remove(&k);
            let css = scope_css(&text, &tag);
            let ch = hash_str(&css);
            // ponytail: an empty copy drops a repeat of rules already in the cascade, which only
            // moves where identical rules sit in source order; per-root cascade data (as
            // browsers keep) is the real upgrade.
            let carried = self.canon.get(&ch).is_some_and(|&(c, _)| c != k && self.carries(doc, c, ch));
            let written = if carried {
                self.copies.insert(k, ch);
                String::new()
            } else {
                self.canon.insert(ch, (k, css.clone()));
                css
            };
            self.scoped.insert(k, hash_str(&written));
            set_text(doc, st, &written);
        }
    }

    /// `c` is in the document and still holds the scoped CSS hashed `ch`.
    fn carries(&self, doc: &BaseDocument, c: u64, ch: u64) -> bool {
        // The carrier's recorded text hash is the hash of the CSS it was given (`ch`).
        self.scoped.get(&c) == Some(&ch) && !self.copies.contains_key(&c) && doc.get_node(nid(c)).is_some_and(|n| n.flags.is_in_document())
    }

    /// Carriers that left the document (or changed text) hand their CSS to a connected copy.
    fn promote_copies(&mut self, doc: &mut BaseDocument) {
        let lost: Vec<u64> = self.canon.iter().filter(|&(&ch, &(c, _))| !self.carries(doc, c, ch)).map(|(&ch, _)| ch).collect();
        for ch in lost {
            let Some((_, css)) = self.canon.remove(&ch) else { continue };
            let heir = self.copies.iter().find(|&(&e, &h)| h == ch && doc.get_node(nid(e)).is_some_and(|n| n.flags.is_in_document())).map(|(&e, _)| e);
            self.copies.retain(|&e, _| doc.get_node(nid(e)).is_some());
            let Some(e) = heir else { continue };
            self.copies.remove(&e);
            self.scoped.insert(e, hash_str(&css));
            set_text(doc, nid(e), &css);
            self.canon.insert(ch, (e, css));
        }
    }
}

fn set_text(doc: &mut BaseDocument, st: NodeId, text: &str) {
    let mut m = doc.mutate();
    m.remove_and_drop_all_children(st);
    if !text.is_empty() {
        let t = m.create_text_node(text);
        m.append_children(st, &[t]);
    }
}

/// `n` is a slot or has slot descendants (native subtree).
fn has_slot(doc: &BaseDocument, n: NodeId) -> bool {
    doc.get_node(n).and_then(|x| x.element_data()).is_some_and(|e| &*e.name.local == "slot") || doc.query_selector_all_in(n, "slot").is_ok_and(|v| !v.is_empty())
}

fn hash_str(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Find `name(` ... `)` (balanced) in `s` starting at byte `at`; returns (inner, end).
fn paren_arg(s: &str, open: usize) -> (String, usize) {
    let mut depth = 0;
    for (i, c) in s[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return (s[open + 1..open + i].trim().to_string(), open + i + 1);
                }
            }
            _ => {}
        }
    }
    (s[open + 1..].to_string(), s.len())
}

/// Map one selector of a shadow stylesheet onto the composed light tree.
fn scope_selector(sel: &str, tag: &str) -> String {
    let t = sel.trim();
    if t.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut rest = t;
    let mut has_host = false;
    while let Some(i) = rest.find(":host").or_else(|| rest.find("::slotted(")) {
        let (pre, at) = rest.split_at(i);
        out.push_str(pre);
        if let Some(r) = at.strip_prefix("::slotted") {
            let (arg, end) = paren_arg(r, 0);
            out.push_str(&arg);
            rest = &r[end..];
        } else if let Some(r) = at.strip_prefix(":host-context") {
            has_host = true;
            let (arg, end) = if r.starts_with('(') { paren_arg(r, 0) } else { (String::new(), 0) };
            out.push_str(&format!("{arg} {tag}"));
            rest = &r[end..];
        } else {
            has_host = true;
            let r = &at[5..];
            if r.starts_with('(') {
                let (arg, end) = paren_arg(r, 0);
                if arg.starts_with(['.', '[', ':', '#']) {
                    out.push_str(&format!("{tag}{arg}"));
                } else {
                    out.push_str(&arg);
                }
                rest = &r[end..];
            } else {
                out.push_str(tag);
                rest = r;
            }
        }
    }
    out.push_str(rest);
    if has_host { out } else { format!("{tag} {out}") }
}

fn scope_selectors(list: &str, tag: &str) -> String {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (i, c) in list.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(scope_selector(&list[start..i], tag));
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(scope_selector(&list[start..], tag));
    format!("{} ", parts.join(", "))
}

/// Rewrite a shadow stylesheet: every style rule's selectors are scoped to `tag`; at-rules
/// that contain rules (@media, @supports, ...) are recursed into; others pass through.
pub fn scope_css(css: &str, tag: &str) -> String {
    if tag.is_empty() {
        return css.to_string();
    }
    let b = css.as_bytes();
    let mut out = String::with_capacity(css.len() + css.len() / 4);
    let mut stack: Vec<bool> = Vec::new(); // block holds rules?
    let (mut i, mut start) = (0, 0);
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = css[i + 2..].find("*/").map_or(b.len(), |e| i + 2 + e + 2);
                continue;
            }
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' => {
                let rules = stack.last().copied().unwrap_or(true);
                let prelude = &css[start..i];
                let t = prelude.trim_start();
                if rules && !t.starts_with('@') {
                    out.push_str(&scope_selectors(prelude, tag));
                    stack.push(false);
                } else {
                    out.push_str(prelude);
                    let kw: String = t.trim_start_matches('@').chars().take_while(|c| c.is_alphanumeric() || *c == '-').collect();
                    stack.push(rules && matches!(kw.as_str(), "media" | "supports" | "container" | "layer" | "scope" | "document"));
                }
                out.push('{');
                start = i + 1;
            }
            b'}' => {
                out.push_str(&css[start..=i]);
                stack.pop();
                start = i + 1;
            }
            b';' if stack.last().copied().unwrap_or(true) => {
                out.push_str(&css[start..=i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push_str(&css[start.min(css.len())..]);
    out
}
