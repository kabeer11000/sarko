//! Node and Element over blitz-dom: the one implementation of the generated traits, used by
//! the generated natives and by the matching jsdom.rs ops (5, 6, 7, 11, 13, 21, 48), so both
//! binding paths run the same code. Tree accessors see the logical tree (shadow DOM:
//! jsdom::Shadow) and allocate nothing.

use super::sm::{Collection, DomErr, Name};
use super::{ElementImpl, Id, NodeImpl};
use crate::engine::Root;
use crate::jsdom::{attr_name, find_attr, insert_children, is_element, is_template, remove_child as detach, set_attr, set_text, Shadow};
use blitz_dom::{ns, BaseDocument, NodeData, NodeId};
use std::ffi::c_void;

pub struct Dom<'a> {
    r: &'a mut Root,
}

impl<'a> Dom<'a> {
    pub fn new(r: &'a mut Root) -> Self {
        Dom { r }
    }

    /// The page behind a JS host pointer (a `*mut Root` in the tab's arena).
    pub fn of(host: *mut c_void) -> Self {
        // Safety: hosts are the Roots registered with their contexts (jsdom::ensure_ctx); a
        // native runs inside the page's arena with no other borrow of the Root live.
        Dom { r: unsafe { &mut *(host as *mut Root) } }
    }

    fn doc(&self) -> &BaseDocument {
        &self.r.doc
    }

    /// Whether the subtree of `id` holds a custom element candidate.
    pub(super) fn has_custom(&self, id: Id) -> bool {
        let Some(n) = self.node(id) else { return false };
        let doc = self.doc();
        let mut stack = vec![n];
        while let Some(x) = stack.pop() {
            let Some(node) = doc.get_node(x) else { continue };
            if crate::jsdom::is_custom_candidate(node) {
                return true;
            }
            self.r.js.shadow.push_children(doc, x, &mut stack);
        }
        false
    }

    /// The node above `id` as mutation records see it: its logical parent, or the host of a
    /// shadow root.
    pub(super) fn above(&self, id: Id) -> Option<Id> {
        let n = self.node(id)?;
        let sh = &self.r.js.shadow;
        sh.parent(self.doc(), n).or_else(|| sh.hosts.get(&n.as_u64()).map(|&h| NodeId::from_u64(h))).map(|p| self.js(p))
    }

    /// Whether a child's subtree of `id` holds a custom element candidate.
    pub(super) fn has_custom_below(&self, id: Id) -> bool {
        self.node(id).is_some_and(|n| {
            let k = self.kids(n);
            (0..k.len()).filter_map(|i| k.at(i)).any(|c| self.has_custom(self.js(c)))
        })
    }

    /// What decides the interface of a node that no custom element definition can claim: one
    /// number per HTML tag and one for text. None for everything platform.js must look at (other
    /// namespaces, prefixes, hyphenated names, `is`) and for names outside the static atom set,
    /// whose data is a pointer.
    pub(super) fn plain_kind(&self, id: Id) -> Option<u64> {
        match &self.doc().get_node(self.node(id)?)?.data {
            NodeData::Text(_) => Some(super::sm::TEXT_KIND),
            NodeData::Element(e) => {
                let n = &e.name;
                let plain = n.ns == ns!(html)
                    && n.prefix.is_none()
                    && !n.local.is_dynamic()
                    && !n.local.contains('-')
                    && e.attrs().iter().all(|a| &*a.name.local != "is");
                plain.then(|| n.local.unsafe_data())
            }
            _ => None,
        }
    }

    /// JS id -> node (0 is the document); None for anything else or a node that is gone.
    pub(super) fn node(&self, id: Id) -> Option<NodeId> {
        let doc = self.doc();
        let n = if id == 0.0 {
            doc.root_node().id
        } else if id > 0.0 {
            NodeId::from_u64(id as u64)
        } else {
            return None;
        };
        doc.get_node(n).map(|_| n)
    }

    fn js(&self, n: NodeId) -> Id {
        if n == self.doc().root_node().id { 0.0 } else { n.as_u64() as f64 }
    }

    fn element(&self, id: Id) -> Option<NodeId> {
        self.node(id).filter(|&n| is_element(self.doc(), n))
    }

    /// The logical children of `n` (light/fallback list in shadow trees, else native).
    fn kids(&self, n: NodeId) -> Kids<'_> {
        let sh: &Shadow = &self.r.js.shadow;
        match sh.list(n) {
            Some(v) => Kids::Logical(v),
            None => Kids::Native(self.doc().get_node(n).map_or(&[][..], |x| &x.children[..])),
        }
    }

    /// The logical sibling `delta` places away from `this`.
    fn sibling(&self, this: Id, delta: isize) -> Option<Id> {
        let n = self.node(this)?;
        let parent = self.r.js.shadow.parent(self.doc(), n)?;
        let k = self.kids(parent);
        let i = k.index_of(self.doc(), n)?.checked_add_signed(delta)?;
        k.at(i).map(|c| self.js(c))
    }

    /// The nearest element sibling of `this` in direction `step` (+1 / -1).
    fn element_sibling(&self, this: Id, step: isize) -> Option<Id> {
        let n = self.node(this)?;
        let parent = self.r.js.shadow.parent(self.doc(), n)?;
        let k = self.kids(parent);
        let mut i = k.index_of(self.doc(), n)?;
        loop {
            i = i.checked_add_signed(step)?;
            let c = k.at(i)?;
            if is_element(self.doc(), c) {
                return Some(self.js(c));
            }
        }
    }

    /// The logical element children of `this`.
    fn element_kids(&self, this: Id) -> impl Iterator<Item = NodeId> + '_ {
        let k = self.node(this).map(|n| self.kids(n));
        let len = k.as_ref().map_or(0, Kids::len);
        (0..len).filter_map(move |i| k.as_ref()?.at(i)).filter(|&c| is_element(self.doc(), c))
    }

    /// The event path of `this` without shadow trees: the node and its ancestors, in order,
    /// through `f` (false stops). None when shadow roots exist (retargeting: webstd/shadow.js).
    pub fn path(&mut self, this: Id, mut f: impl FnMut(Id) -> bool) -> Option<()> {
        if self.r.js.shadow.active() {
            return None;
        }
        let mut c = self.node(this);
        while let Some(n) = c {
            if !f(self.js(n)) {
                break;
            }
            c = self.doc().get_node(n).and_then(|x| x.parent);
        }
        Some(())
    }

    /// nodeType of `id`, None for no node (reflector class choice, sm.rs).
    pub fn kind(&mut self, id: Id) -> Option<u16> {
        self.node(id)?;
        Some(self.node_type(id))
    }

    /// The query scope of `this` (a template's contents stand in for the template).
    fn scope(&mut self, this: Id) -> Option<NodeId> {
        let n = self.node(this)?;
        Some(if is_template(self.doc(), n) { self.r.doc.mutate().template_contents(n) } else { n })
    }
}

/// SARKO_QS_LOG=1: every querySelector(All) from JS to stderr with its time, to find which
/// call takes a slow path (`qs|qsa <us> doc|el <selector>`).
fn qs_log_on() -> bool {
    static ON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
    crate::webstd::env_flag(&ON, "SARKO_QS_LOG")
}

fn qs_log(kind: &str, sel: &str, at_root: bool, t: std::time::Instant) {
    let us = t.elapsed().as_micros();
    crate::arena::outside(|| log::info!(target: "dom", "{kind} {us} {} {sel}", if at_root { "doc" } else { "el" }));
}

fn bad_selector(sel: &str) -> DomErr {
    DomErr { name: "SyntaxError", msg: format!("'{sel}' is not a valid selector") }
}

enum Kids<'a> {
    Logical(&'a [u64]),
    Native(&'a [NodeId]),
}

impl Kids<'_> {
    fn len(&self) -> usize {
        match self {
            Kids::Logical(v) => v.len(),
            Kids::Native(v) => v.len(),
        }
    }
    fn at(&self, i: usize) -> Option<NodeId> {
        match self {
            Kids::Logical(v) => v.get(i).map(|&k| NodeId::from_u64(k)),
            Kids::Native(v) => v.get(i).copied(),
        }
    }
    /// Native lists use the node's hinted child index (O(1) sibling steps in JS walks).
    fn index_of(&self, doc: &BaseDocument, n: NodeId) -> Option<usize> {
        match self {
            Kids::Logical(v) => v.iter().position(|&k| k == n.as_u64()),
            Kids::Native(v) => match doc.get_node(n).and_then(|x| x.child_index()) {
                Some(i) if v.get(i) == Some(&n) => Some(i),
                _ => v.iter().position(|&c| c == n),
            },
        }
    }
}

impl NodeImpl for Dom<'_> {
    fn node_type(&mut self, this: Id) -> u16 {
        match self.node(this).map(|n| &self.doc().get_node(n).unwrap().data) {
            Some(NodeData::Document(_)) => 9,
            Some(NodeData::Element(_)) | Some(NodeData::AnonymousBlock(_)) => 1,
            Some(NodeData::Text(_)) => 3,
            Some(NodeData::Comment { pi, .. }) => if pi.is_some() { 7 } else { 8 },
            _ => 0,
        }
    }

    /// https://dom.spec.whatwg.org/#dom-node-nodename (DocumentFragment and ShadowRoot, which
    /// are elements natively, override it in platform.js).
    fn node_name(&mut self, this: Id) -> Name {
        let Some(node) = self.node(this).and_then(|n| self.doc().get_node(n)) else { return Name::Lit("") };
        match &node.data {
            // HTML uppercase: only for elements in the HTML namespace (an HTML document).
            NodeData::Element(e) => Name::Qual { local: e.name.local.clone(), prefix: e.name.prefix.clone(), upper: e.name.ns == ns!(html) },
            NodeData::Text(_) => Name::Lit("#text"),
            NodeData::Comment { pi: None, .. } => Name::Lit("#comment"),
            NodeData::Comment { pi: Some(t), .. } => Name::Owned(t.clone()),
            NodeData::Document(_) => Name::Lit("#document"),
            _ => Name::Lit(""),
        }
    }

    fn parent_node(&mut self, this: Id) -> Option<Id> {
        let n = self.node(this)?;
        self.r.js.shadow.parent(self.doc(), n).map(|p| self.js(p))
    }

    fn child_nodes(&mut self, this: Id) -> Vec<Id> {
        let Some(n) = self.node(this) else { return Vec::new() };
        let k = self.kids(n);
        (0..k.len()).filter_map(|i| k.at(i)).map(|c| self.js(c)).collect()
    }

    fn first_child(&mut self, this: Id) -> Option<Id> {
        let n = self.node(this)?;
        self.kids(n).at(0).map(|c| self.js(c))
    }

    fn last_child(&mut self, this: Id) -> Option<Id> {
        let n = self.node(this)?;
        let k = self.kids(n);
        k.at(k.len().checked_sub(1)?).map(|c| self.js(c))
    }

    fn previous_sibling(&mut self, this: Id) -> Option<Id> {
        self.sibling(this, -1)
    }

    fn next_sibling(&mut self, this: Id) -> Option<Id> {
        self.sibling(this, 1)
    }

    /// Fragments and shadow roots are elements natively (sarko-fragment, #document-fragment,
    /// sarko-shadow-root) but not Elements for JS.
    fn parent_element(&mut self, this: Id) -> Option<Id> {
        let p = self.parent_node(this)?;
        let e = self.doc().get_node(self.element(p)?)?.element_data()?;
        let fragment = matches!(&*e.name.local, "sarko-fragment" | "#document-fragment" | "sarko-shadow-root");
        (!fragment).then_some(p)
    }

    fn has_child_nodes(&mut self, this: Id) -> bool {
        self.node(this).is_some_and(|n| self.kids(n).len() > 0)
    }

    /// https://dom.spec.whatwg.org/#dom-node-textcontent (null for the document).
    fn text_content(&mut self, this: Id) -> Option<String> {
        let n = self.node(this)?;
        let doc = self.doc();
        let sh = &self.r.js.shadow;
        Some(match &doc.get_node(n)?.data {
            NodeData::Document(_) => return None,
            NodeData::Comment { contents, .. } => contents.clone(),
            _ if sh.active() => {
                let mut out = String::new();
                sh.text(doc, n, &mut out);
                out
            }
            _ => doc.get_node(n)?.text_content(),
        })
    }

    /// Inclusive descendant, along the logical tree.
    fn contains(&mut self, this: Id, other: Option<Id>) -> bool {
        let (Some(me), Some(mut n)) = (self.node(this), other.and_then(|o| self.node(o))) else { return false };
        loop {
            if n == me {
                return true;
            }
            match self.r.js.shadow.parent(self.doc(), n) {
                Some(p) => n = p,
                None => return false,
            }
        }
    }

    /// https://dom.spec.whatwg.org/#dom-node-textcontent (setter; nothing for the document).
    fn set_text_content(&mut self, this: Id, value: Option<&str>) {
        let Some(n) = self.node(this) else { return };
        if !matches!(self.doc().get_node(n).map(|x| &x.data), Some(NodeData::Document(_))) {
            set_text(self.r, n, value.unwrap_or(""));
        }
    }

    fn insert_before(&mut self, this: Id, node: Id, child: Option<Id>) -> Result<Id, DomErr> {
        self.pre_insert("insertBefore", this, node, child)
    }

    fn append_child(&mut self, this: Id, node: Id) -> Result<Id, DomErr> {
        self.pre_insert("appendChild", this, node, None)
    }

    /// https://dom.spec.whatwg.org/#concept-node-pre-remove
    fn remove_child(&mut self, this: Id, child: Id) -> Result<Id, DomErr> {
        let Some(p) = self.node(this) else { return Ok(child) };
        let target = self.children_of(p);
        let c = self.node(child).filter(|&c| {
            let parent = self.r.js.shadow.parent(self.doc(), c);
            parent == Some(p) || parent == Some(target)
        });
        if self.dropped(child) {
            return Ok(child);
        }
        let Some(c) = c else { return Err(dom_err("removeChild", "NotFoundError", "The node to be removed is not a child of this node.")) };
        detach(self.r, c);
        Ok(child)
    }
}

fn dom_err(member: &str, name: &'static str, why: &str) -> DomErr {
    DomErr { name, msg: format!("Failed to execute '{member}' on 'Node': {why}") }
}

impl Dom<'_> {
    /// A node JS still holds whose blitz node was dropped (textContent/innerHTML keep held
    /// children since jsdom::remove_children; other drop paths, e.g. document.title, do not).
    /// The tree members treat it as before the native bindings (op 16/17: nothing to insert or
    /// remove, a dropped reference child appends) instead of throwing, which jQuery's
    /// buildFragment hit on Wikipedia.
    fn dropped(&self, id: Id) -> bool {
        id > 0.0 && self.node(id).is_none()
    }

    /// Where children of `n` go: a template's contents (as op 16 does), else `n`.
    fn children_of(&mut self, n: NodeId) -> NodeId {
        if is_template(self.doc(), n) { self.r.doc.mutate().template_contents(n) } else { n }
    }

    /// https://dom.spec.whatwg.org/#concept-node-pre-insert: validity steps 1-5 (the
    /// document's own child rules, step 6, are not checked), then the insertion.
    fn pre_insert(&mut self, member: &str, parent: Id, node: Id, child: Option<Id>) -> Result<Id, DomErr> {
        let hierarchy = |why: &str| Err(dom_err(member, "HierarchyRequestError", why));
        let Some(p) = self.node(parent) else { return Ok(node) };
        if !matches!(self.doc().get_node(p).map(|x| &x.data), Some(NodeData::Document(_) | NodeData::Element(_))) {
            return hierarchy("This node type does not support this method.");
        }
        let Some(n) = self.node(node) else {
            if self.dropped(node) {
                return Ok(node);
            }
            return hierarchy("The new child is not a node of this document.");
        };
        match self.doc().get_node(n).map(|x| &x.data) {
            Some(NodeData::Document(_)) => return hierarchy("Nodes of type '#document' may not be inserted inside nodes of type '#document'."),
            Some(NodeData::Text(_)) if parent == 0.0 => return hierarchy("Nodes of type '#text' may not be inserted inside nodes of type '#document'."),
            _ => {}
        }
        if self.contains(node, Some(parent)) {
            return hierarchy("The new child element contains the parent.");
        }
        let target = self.children_of(p);
        let mut before = match child {
            None => None,
            Some(c) if self.dropped(c) => None,
            Some(c) => match self.node(c).filter(|&c| self.r.js.shadow.parent(self.doc(), c) == Some(target)) {
                Some(c) => Some(c),
                None => return Err(dom_err(member, "NotFoundError", "The node before which the new node is to be inserted is not a child of this node.")),
            },
        };
        // "If referenceChild is node, set it to node's next sibling."
        if before == Some(n) {
            before = self.next_sibling(node).and_then(|s| self.node(s));
        }
        if !insert_children(self.r, p, n, before) {
            return hierarchy("The new child element contains the parent.");
        }
        Ok(node)
    }
}

impl ElementImpl for Dom<'_> {
    fn set_id(&mut self, this: Id, value: &str) {
        self.set_attribute(this, "id", value);
    }

    fn set_class_name(&mut self, this: Id, value: &str) {
        self.set_attribute(this, "class", value);
    }

    fn get_attribute(&mut self, this: Id, qualified_name: &str) -> Option<String> {
        let n = self.node(this)?;
        find_attr(self.doc(), n, qualified_name).map(str::to_string)
    }

    fn set_attribute(&mut self, this: Id, qualified_name: &str, value: &str) {
        if let Some(n) = self.element(this) {
            set_attr(self.r, n, qualified_name, value);
        }
    }

    fn remove_attribute(&mut self, this: Id, qualified_name: &str) {
        if let Some(n) = self.element(this) {
            let html_had = crate::html::before_attr(self.r, n, qualified_name); // wpt-html: attribute change steps
            let doc: &mut BaseDocument = &mut self.r.doc;
            let qn = attr_name(doc, n, qualified_name);
            doc.mutate().clear_attribute(n, qn);
            self.r.js.dirty = true;
            crate::html::attr_changed(self.r, n, qualified_name, html_had);
        }
    }

    fn has_attribute(&mut self, this: Id, qualified_name: &str) -> bool {
        self.node(this).is_some_and(|n| find_attr(self.doc(), n, qualified_name).is_some())
    }

    fn local_name(&mut self, this: Id) -> Name {
        let e = self.node(this).and_then(|n| self.doc().get_node(n)?.element_data());
        e.map_or(Name::Lit(""), |e| Name::Qual { local: e.name.local.clone(), prefix: None, upper: false })
    }

    fn prefix(&mut self, this: Id) -> Option<String> {
        let n = self.node(this)?;
        self.doc().get_node(n)?.element_data()?.name.prefix.as_ref().map(|p| p.to_string())
    }

    fn tag_name(&mut self, this: Id) -> Name {
        if self.element(this).is_some() { self.node_name(this) } else { Name::Lit("") }
    }

    fn id(&mut self, this: Id) -> String {
        self.get_attribute(this, "id").unwrap_or_default()
    }

    fn class_name(&mut self, this: Id) -> String {
        self.get_attribute(this, "class").unwrap_or_default()
    }

    fn matches(&mut self, this: Id, selectors: &str) -> Result<bool, DomErr> {
        let Some(n) = self.node(this) else { return Ok(false) };
        crate::html::before_selector(self.r, selectors, n);
        self.doc().matches_selector(n, selectors).map_err(|_| bad_selector(selectors))
    }

    /// https://dom.spec.whatwg.org/#dom-element-closest: inclusive ancestors through the
    /// logical (shadow-aware) parent, Elements only; one parse for the whole walk.
    fn closest(&mut self, this: Id, selectors: &str) -> Result<Option<Id>, DomErr> {
        if self.element(this).is_none() {
            return Ok(None);
        }
        if let Some(n) = self.node(this) {
            crate::html::before_selector(self.r, selectors, n);
        }
        let list = self.doc().cached_selector_list(selectors).map_err(|_| bad_selector(selectors))?;
        let mut cur = Some(this);
        while let Some(id) = cur {
            let doc = self.doc();
            if self.node(id).and_then(|n| doc.get_node(n)).is_some_and(|x| x.matches_selector_raw(&list)) {
                return Ok(Some(id));
            }
            cur = self.parent_element(id);
        }
        Ok(None)
    }

    fn children(&mut self, this: Id) -> Collection {
        Collection(self.element_kids(this).map(|c| self.js(c)).collect())
    }

    fn first_element_child(&mut self, this: Id) -> Option<Id> {
        self.element_kids(this).next().map(|c| self.js(c))
    }

    fn last_element_child(&mut self, this: Id) -> Option<Id> {
        self.element_kids(this).last().map(|c| self.js(c))
    }

    fn child_element_count(&mut self, this: Id) -> u32 {
        self.element_kids(this).count() as u32
    }

    /// First match in tree order (stops there). With shadow trees the composed tree also holds
    /// nodes outside the logical scope: the first composed match is the answer when it is in
    /// scope (the common case; Reddit spent ~9% of its load in full-list queries here), else
    /// the filtered full list decides.
    fn query_selector(&mut self, this: Id, selectors: &str) -> Result<Option<Id>, DomErr> {
        let Some(scope) = self.scope(this) else { return Ok(None) };
        crate::html::before_selector(self.r, selectors, scope);
        let t = qs_log_on().then(std::time::Instant::now);
        let r = self.doc().query_selector_in(scope, selectors).map_err(|_| bad_selector(selectors))?;
        if let Some(t) = t {
            qs_log("qs", selectors, scope == self.doc().root_node().id, t);
        }
        let sh = &self.r.js.shadow;
        if sh.active() && r.is_some_and(|n| !sh.within(&self.r.doc, n, scope)) {
            return Ok(self.query_selector_all(this, selectors)?.first().copied());
        }
        Ok(r.map(|n| self.js(n)))
    }

    fn query_selector_all(&mut self, this: Id, selectors: &str) -> Result<Vec<Id>, DomErr> {
        let Some(scope) = self.scope(this) else { return Ok(Vec::new()) };
        crate::html::before_selector(self.r, selectors, scope);
        let doc = self.doc();
        let t = qs_log_on().then(std::time::Instant::now);
        let at_root = scope == doc.root_node().id;
        let v = if at_root { doc.query_selector_all(selectors) } else { doc.query_selector_all_in(scope, selectors) };
        let v = v.map_err(|_| bad_selector(selectors))?;
        if let Some(t) = t {
            qs_log("qsa", selectors, at_root, t);
        }
        let sh = &self.r.js.shadow;
        Ok(v.into_iter().filter(|&n| !sh.active() || sh.within(doc, n, scope)).map(|n| self.js(n)).collect())
    }

    fn previous_element_sibling(&mut self, this: Id) -> Option<Id> {
        self.element_sibling(this, -1)
    }

    fn next_element_sibling(&mut self, this: Id) -> Option<Id> {
        self.element_sibling(this, 1)
    }
}
