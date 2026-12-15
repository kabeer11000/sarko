//! Node and Element over blitz-dom: the one implementation of the generated traits, used by
//! the generated natives and by the matching jsdom.rs ops (5, 6, 7, 11, 13, 21, 48), so both
//! binding paths run the same code. Tree accessors see the logical tree (shadow DOM:
//! jsdom::Shadow) and allocate nothing.

use super::sm::{Collection, DomErr};
use super::{ElementImpl, Id, NodeImpl};
use crate::engine::Root;
use crate::jsdom::{attr_name, find_attr, is_element, is_template, set_attr, Shadow};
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

    /// JS id -> node (0 is the document); None for anything else or a node that is gone.
    fn node(&self, id: Id) -> Option<NodeId> {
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
        let i = k.index_of(n)?.checked_add_signed(delta)?;
        k.at(i).map(|c| self.js(c))
    }

    /// The nearest element sibling of `this` in direction `step` (+1 / -1).
    fn element_sibling(&self, this: Id, step: isize) -> Option<Id> {
        let n = self.node(this)?;
        let parent = self.r.js.shadow.parent(self.doc(), n)?;
        let k = self.kids(parent);
        let mut i = k.index_of(n)?;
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
    fn index_of(&self, n: NodeId) -> Option<usize> {
        match self {
            Kids::Logical(v) => v.iter().position(|&k| k == n.as_u64()),
            Kids::Native(v) => v.iter().position(|&c| c == n),
        }
    }
}

impl NodeImpl for Dom<'_> {
    fn node_type(&mut self, this: Id) -> u16 {
        match self.node(this).map(|n| &self.doc().get_node(n).unwrap().data) {
            Some(NodeData::Document(_)) => 9,
            Some(NodeData::Element(_)) | Some(NodeData::AnonymousBlock(_)) => 1,
            Some(NodeData::Text(_)) => 3,
            Some(NodeData::Comment { .. }) => 8,
            _ => 0,
        }
    }

    /// https://dom.spec.whatwg.org/#dom-node-nodename (DocumentFragment and ShadowRoot, which
    /// are elements natively, override it in platform.js).
    fn node_name(&mut self, this: Id) -> String {
        let Some(node) = self.node(this).and_then(|n| self.doc().get_node(n)) else { return String::new() };
        match &node.data {
            NodeData::Element(e) => {
                let local: &str = &e.name.local;
                let q = match &e.name.prefix {
                    Some(p) => format!("{}:{local}", &**p),
                    None => local.to_string(),
                };
                // HTML uppercase: only for elements in the HTML namespace (an HTML document).
                if e.name.ns == ns!(html) { q.to_ascii_uppercase() } else { q }
            }
            NodeData::Text(_) => "#text".into(),
            NodeData::Comment { .. } => "#comment".into(),
            NodeData::Document(_) => "#document".into(),
            _ => String::new(),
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
            NodeData::Comment { contents } => contents.clone(),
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
}

impl ElementImpl for Dom<'_> {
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
            let doc: &mut BaseDocument = &mut self.r.doc;
            let qn = attr_name(doc, n, qualified_name);
            doc.mutate().clear_attribute(n, qn);
            self.r.js.dirty = true;
        }
    }

    fn has_attribute(&mut self, this: Id, qualified_name: &str) -> bool {
        self.node(this).is_some_and(|n| find_attr(self.doc(), n, qualified_name).is_some())
    }

    fn local_name(&mut self, this: Id) -> String {
        let Some(n) = self.node(this) else { return String::new() };
        self.doc().get_node(n).and_then(|x| x.element_data()).map(|e| e.name.local.to_string()).unwrap_or_default()
    }

    fn prefix(&mut self, this: Id) -> Option<String> {
        let n = self.node(this)?;
        self.doc().get_node(n)?.element_data()?.name.prefix.as_ref().map(|p| p.to_string())
    }

    fn tag_name(&mut self, this: Id) -> String {
        if self.element(this).is_some() { self.node_name(this) } else { String::new() }
    }

    fn id(&mut self, this: Id) -> String {
        self.get_attribute(this, "id").unwrap_or_default()
    }

    fn class_name(&mut self, this: Id) -> String {
        self.get_attribute(this, "class").unwrap_or_default()
    }

    fn matches(&mut self, this: Id, selectors: &str) -> Result<bool, DomErr> {
        let Some(n) = self.node(this) else { return Ok(false) };
        self.doc().matches_selector(n, selectors).map_err(|_| bad_selector(selectors))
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

    /// First match in tree order (stops there; shadow trees filter the full list).
    fn query_selector(&mut self, this: Id, selectors: &str) -> Result<Option<Id>, DomErr> {
        if self.r.js.shadow.active() {
            return Ok(self.query_selector_all(this, selectors)?.first().copied());
        }
        let Some(scope) = self.scope(this) else { return Ok(None) };
        let r = self.doc().query_selector_in(scope, selectors).map_err(|_| bad_selector(selectors))?;
        Ok(r.map(|n| self.js(n)))
    }

    fn query_selector_all(&mut self, this: Id, selectors: &str) -> Result<Vec<Id>, DomErr> {
        let Some(scope) = self.scope(this) else { return Ok(Vec::new()) };
        let doc = self.doc();
        let v = if scope == doc.root_node().id { doc.query_selector_all(selectors) } else { doc.query_selector_all_in(scope, selectors) };
        let v = v.map_err(|_| bad_selector(selectors))?;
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
