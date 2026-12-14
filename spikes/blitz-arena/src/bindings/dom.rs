//! Node and Element over blitz-dom: the one implementation of the generated traits, used by
//! the generated natives and by the matching jsdom.rs ops (5, 6, 7, 11, 13, 21, 48), so both
//! binding paths run the same code. Tree accessors see the logical tree (shadow DOM:
//! jsdom::Shadow) and allocate nothing.

use super::{ElementImpl, Id, NodeImpl};
use crate::engine::Root;
use crate::jsdom::{attr_local, attr_name, is_element, set_attr, Shadow};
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
}

impl ElementImpl for Dom<'_> {
    fn get_attribute(&mut self, this: Id, qualified_name: &str) -> Option<String> {
        let n = self.node(this)?;
        let doc = self.doc();
        doc.get_node(n)?.attr(attr_local(doc, n, qualified_name)).map(str::to_string)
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
        let Some(n) = self.node(this) else { return false };
        let doc = self.doc();
        doc.get_node(n).is_some_and(|x| x.attr(attr_local(doc, n, qualified_name)).is_some())
    }
}
