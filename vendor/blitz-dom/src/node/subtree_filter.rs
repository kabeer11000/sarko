//! sarko patch: per-node subtree filter for querySelector, Gecko's design (stylo's
//! `TElement::subtree_filter`, `selectors::subtree_filter`): a 64-bit bloom over the local
//! names, classes and attribute names of a node and all its descendants. Stylo's
//! querySelector fast paths skip a subtree whose filter lacks the hashes a match needs, so a
//! `[data-id="x"]` query no longer walks every node of the document.
//!
//! Invariant: a node's filter holds its own hashes and every child's filter. Creation sets the
//! own hashes ([`own_filter`]); attribute changes and insertions OR new bits into the node and
//! its ancestors (`BaseDocument::add_to_subtree_filter`). Removals leave stale bits: a false
//! positive costs a walk, never a wrong result. The filter is plain node data in the tab arena
//! and the atom hashes are deterministic (phf with a fixed key, or the inline bytes), so it
//! survives hibernation into another process.

use blitz_traits::node_id::NodeId;
use markup5ever::{LocalName, ns};
use selectors::subtree_filter::hash_for_subtree_filter;
use style::bloom::AtomExt;

use super::{ElementData, NodeData};
use crate::BaseDocument;

fn hash(atom: &impl AtomExt) -> u64 {
    hash_for_subtree_filter(atom.get_hash32())
}

/// The hashes a node contributes itself (0 for non-elements).
pub(crate) fn own_filter(data: &NodeData) -> u64 {
    match data {
        NodeData::Element(element) => element_filter(element),
        _ => 0,
    }
}

fn element_filter(element: &ElementData) -> u64 {
    let mut filter = hash(&element.name.local) | class_filter(element);
    for attr in element.attrs.iter() {
        filter |= attr_filter(element, &attr.name.local);
    }
    filter
}

fn class_filter(element: &ElementData) -> u64 {
    element.classes.iter().fold(0, |filter, class| filter | hash(class))
}

fn attr_filter(element: &ElementData, name: &LocalName) -> u64 {
    // `[viewBox]` tested at an HTML ancestor looks for the lowercase hash (dom_apis'
    // AttributeInNoNamespaceExists, after Gecko), so foreign elements add both cases.
    if element.name.ns != ns!(html) && name.bytes().any(|b| b.is_ascii_uppercase()) {
        hash(name) | hash(&LocalName::from(name.to_ascii_lowercase()))
    } else {
        hash(name)
    }
}

impl BaseDocument {
    /// OR `bits` into `node_id` and its ancestors, stopping at the first one that already
    /// has them (by the invariant, so do all above it).
    pub(crate) fn add_to_subtree_filter(&mut self, node_id: NodeId, bits: u64) {
        let mut id = Some(node_id);
        while let Some(node) = id.and_then(|id| self.nodes.get_mut(id)) {
            if node.subtree_filter & bits == bits {
                return;
            }
            node.subtree_filter |= bits;
            id = node.parent;
        }
    }

    /// After attribute `name` of an element was set: add its hashes (and the class list's, for
    /// `class`). The only attribute a set adds besides `name` is `checked` for `checked`.
    pub(crate) fn refresh_subtree_filter(&mut self, node_id: NodeId, name: &LocalName) {
        let Some(element) = self.nodes.get(node_id).and_then(|node| node.element_data()) else {
            return;
        };
        let mut bits = attr_filter(element, name);
        if *name == markup5ever::local_name!("class") {
            bits |= class_filter(element);
        }
        self.add_to_subtree_filter(node_id, bits);
    }
}

#[cfg(test)]
mod tests {
    use blitz_traits::node_id::NodeId;
    use markup5ever::{LocalName, QualName, ns};

    use crate::{Attribute, BaseDocument, DocumentConfig};

    /// Random attribute, class and tree mutations (connected and detached subtrees, moves,
    /// removals, deep clones); after each step, querySelectorAll with the filter must match
    /// a brute-force walk that tests every descendant.
    #[test]
    fn queries_match_a_full_walk_after_random_mutations() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rand = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let attr = |name: &str| QualName::new(None, ns!(), LocalName::from(name));
        let names = ["data-a", "data-b", "data-c", "title", "class"];
        let values = ["1", "2", "x y", "y", "z x"];
        let tags = [("div", ns!(html)), ("span", ns!(html)), ("p", ns!(html)), ("svg", ns!(svg)), ("rect", ns!(svg))];
        let selectors = [
            "[data-a]", "[data-b=\"1\"]", ".x", ".y [data-c]", "span", "div.z", "[title]",
            "p [data-a]", ".x > span", "[viewBox]", "svg [viewBox]", "rect", ".y .z",
        ];

        let mut doc = BaseDocument::new(DocumentConfig::default());
        let root = doc.root_node().id;
        let mut nodes: Vec<NodeId> = Vec::new();
        {
            let mut m = doc.mutate();
            let html = m.create_element(QualName::new(None, ns!(html), LocalName::from("html")), vec![]);
            m.append_children(root, &[html]);
            nodes.push(html);
        }
        for step in 0..3000 {
            let mut m = doc.mutate();
            let pick = |r: usize, nodes: &[NodeId]| nodes[r % nodes.len()];
            match rand(7) {
                0 | 1 => {
                    let (tag, ns) = &tags[rand(tags.len())];
                    let mut attrs = Vec::new();
                    if rand(2) == 0 {
                        attrs.push(Attribute { name: attr(names[rand(names.len())]), value: values[rand(values.len())].into() });
                    }
                    if *tag == "svg" && rand(2) == 0 {
                        attrs.push(Attribute { name: attr("viewBox"), value: "0 0 1 1".into() });
                    }
                    let el = m.create_element(QualName::new(None, ns.clone(), LocalName::from(*tag)), attrs);
                    // Most new nodes are attached; some start their own detached subtree.
                    if rand(5) != 0 {
                        let parent = pick(rand(1 << 20), &nodes);
                        m.append_children(parent, &[el]);
                    }
                    nodes.push(el);
                }
                2 => {
                    let el = pick(rand(1 << 20), &nodes);
                    m.set_attribute(el, attr(names[rand(names.len())]), values[rand(values.len())]);
                }
                3 => {
                    let el = pick(rand(1 << 20), &nodes);
                    m.clear_attribute(el, attr(names[rand(names.len())]));
                }
                4 => {
                    // Move a subtree under another node (not under itself).
                    let (child, parent) = (pick(rand(1 << 20), &nodes), pick(rand(1 << 20), &nodes));
                    let mut up = Some(parent);
                    while let Some(id) = up.filter(|id| *id != child) {
                        up = m.doc.nodes[id].parent;
                    }
                    if up.is_none() && child != nodes[0] {
                        m.append_children(parent, &[child]);
                    }
                }
                5 => {
                    let el = pick(rand(1 << 20), &nodes);
                    if el != nodes[0] && m.doc.nodes[el].parent.is_some() {
                        m.remove_node(el);
                    }
                }
                _ if nodes.len() < 1500 => {
                    let el = pick(rand(1 << 20), &nodes);
                    let copy = m.deep_clone_node(el);
                    let parent = pick(rand(1 << 20), &nodes);
                    m.append_children(parent, &[copy]);
                    let mut stack = vec![copy];
                    while let Some(id) = stack.pop() {
                        nodes.push(id);
                        stack.extend(m.doc.nodes[id].children.iter().copied());
                    }
                }
                _ => {}
            }
            drop(m);
            if step % 10 != 0 {
                continue;
            }
            for scope in [root, nodes[rand(nodes.len())]] {
                for sel in selectors {
                    let got = doc.query_selector_all_in(scope, sel).unwrap();
                    let mut want = Vec::new();
                    let mut stack: Vec<NodeId> = doc.nodes[scope].children.iter().rev().copied().collect();
                    while let Some(id) = stack.pop() {
                        if doc.matches_selector(id, sel).unwrap() {
                            want.push(id);
                        }
                        stack.extend(doc.nodes[id].children.iter().rev().copied());
                    }
                    assert_eq!(got.to_vec(), want, "step {step}: {sel} under {scope:?}");
                }
            }
        }
    }
}
