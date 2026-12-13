//! Node tree. Nodes are never freed (detached nodes stay in the vector), so NodeIds held
//! by JS stay valid for the life of the page.

pub type NodeId = u32;
pub const NONE: NodeId = u32::MAX;
pub const DOCUMENT: NodeId = 0;

pub enum Kind {
    Document,
    Element { tag: String, attrs: Vec<(String, String)> },
    Text(String),
}

pub struct Node {
    pub kind: Kind,
    pub parent: NodeId,
    pub children: Vec<NodeId>,
}

pub struct Dom {
    pub nodes: Vec<Node>,
}

impl Dom {
    pub fn new() -> Dom {
        Dom { nodes: vec![Node { kind: Kind::Document, parent: NONE, children: Vec::new() }] }
    }

    pub fn create(&mut self, kind: Kind) -> NodeId {
        self.nodes.push(Node { kind, parent: NONE, children: Vec::new() });
        (self.nodes.len() - 1) as NodeId
    }

    pub fn element(&mut self, tag: &str, attrs: Vec<(String, String)>) -> NodeId {
        self.create(Kind::Element { tag: tag.to_ascii_lowercase(), attrs })
    }

    pub fn valid(&self, id: NodeId) -> bool {
        (id as usize) < self.nodes.len()
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn tag(&self, id: NodeId) -> Option<&str> {
        match &self.nodes.get(id as usize)?.kind {
            Kind::Element { tag, .. } => Some(tag),
            _ => None,
        }
    }

    pub fn is_tag(&self, id: NodeId, name: &str) -> bool {
        self.tag(id) == Some(name)
    }

    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        match &self.nodes.get(id as usize)?.kind {
            Kind::Element { attrs, .. } => {
                attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
            }
            _ => None,
        }
    }

    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) {
        if let Some(Node { kind: Kind::Element { attrs, .. }, .. }) = self.nodes.get_mut(id as usize) {
            let name = name.to_ascii_lowercase();
            match attrs.iter_mut().find(|(k, _)| *k == name) {
                Some(slot) => slot.1 = value.to_string(),
                None => attrs.push((name, value.to_string())),
            }
        }
    }

    pub fn remove_attr(&mut self, id: NodeId, name: &str) {
        if let Some(Node { kind: Kind::Element { attrs, .. }, .. }) = self.nodes.get_mut(id as usize) {
            attrs.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        }
    }

    pub fn has_class(&self, id: NodeId, class: &str) -> bool {
        self.attr(id, "class").is_some_and(|c| c.split_ascii_whitespace().any(|x| x == class))
    }

    pub fn detach(&mut self, child: NodeId) {
        let p = self.nodes[child as usize].parent;
        if p != NONE {
            self.nodes[p as usize].children.retain(|&c| c != child);
            self.nodes[child as usize].parent = NONE;
        }
    }

    fn is_ancestor(&self, a: NodeId, mut n: NodeId) -> bool {
        while n != NONE {
            if n == a {
                return true;
            }
            n = self.nodes[n as usize].parent;
        }
        false
    }

    /// Insert `child` into `parent` before `before` (or at the end). Fragments
    /// (`#fragment` elements) move their children instead. Returns false on a cycle.
    pub fn insert(&mut self, parent: NodeId, child: NodeId, before: NodeId) -> bool {
        if !self.valid(parent) || !self.valid(child) || self.is_ancestor(child, parent) {
            return false;
        }
        if self.is_tag(child, "#fragment") {
            for c in self.nodes[child as usize].children.clone() {
                self.insert(parent, c, before);
            }
            return true;
        }
        self.detach(child);
        let kids = &mut self.nodes[parent as usize].children;
        let at = kids.iter().position(|&c| c == before).unwrap_or(kids.len());
        kids.insert(at, child);
        self.nodes[child as usize].parent = parent;
        true
    }

    pub fn append(&mut self, parent: NodeId, child: NodeId) -> bool {
        self.insert(parent, child, NONE)
    }

    pub fn parent(&self, id: NodeId) -> NodeId {
        self.nodes.get(id as usize).map_or(NONE, |n| n.parent)
    }

    pub fn element_children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.nodes[id as usize].children.iter().copied().filter(|&c| self.tag(c).is_some())
    }

    /// All descendants of `root` in document order (excluding root).
    pub fn descendants(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self.nodes[root as usize].children.iter().rev().copied().collect();
        while let Some(n) = stack.pop() {
            out.push(n);
            stack.extend(self.nodes[n as usize].children.iter().rev());
        }
        out
    }

    pub fn find_tag(&self, root: NodeId, tag: &str) -> NodeId {
        self.descendants(root).into_iter().find(|&n| self.is_tag(n, tag)).unwrap_or(NONE)
    }

    pub fn text_content(&self, id: NodeId) -> String {
        let mut s = String::new();
        if let Kind::Text(t) = &self.nodes[id as usize].kind {
            return t.clone();
        }
        for n in self.descendants(id) {
            if let Kind::Text(t) = &self.nodes[n as usize].kind {
                s.push_str(t);
            }
        }
        s
    }

    pub fn set_text_content(&mut self, id: NodeId, text: &str) {
        if let Kind::Text(t) = &mut self.nodes[id as usize].kind {
            *t = text.to_string();
            return;
        }
        for c in std::mem::take(&mut self.nodes[id as usize].children) {
            self.nodes[c as usize].parent = NONE;
        }
        if !text.is_empty() {
            let t = self.create(Kind::Text(text.to_string()));
            self.append(id, t);
        }
    }

    pub fn clear_children(&mut self, id: NodeId) {
        for c in std::mem::take(&mut self.nodes[id as usize].children) {
            self.nodes[c as usize].parent = NONE;
        }
    }

    /// Serialize the children of `id` as HTML.
    pub fn inner_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        for &c in &self.nodes[id as usize].children {
            self.serialize(c, &mut out);
        }
        out
    }

    fn serialize(&self, id: NodeId, out: &mut String) {
        match &self.nodes[id as usize].kind {
            Kind::Text(t) => out.push_str(&escape(t)),
            Kind::Document => {}
            Kind::Element { tag, attrs } => {
                out.push('<');
                out.push_str(tag);
                for (k, v) in attrs {
                    out.push_str(&format!(" {k}=\"{}\"", escape(v).replace('"', "&quot;")));
                }
                out.push('>');
                if crate::html::is_void(tag) {
                    return;
                }
                let raw = matches!(tag.as_str(), "script" | "style");
                for &c in &self.nodes[id as usize].children {
                    match (&self.nodes[c as usize].kind, raw) {
                        (Kind::Text(t), true) => out.push_str(t),
                        _ => self.serialize(c, out),
                    }
                }
                out.push_str(&format!("</{tag}>"));
            }
        }
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
