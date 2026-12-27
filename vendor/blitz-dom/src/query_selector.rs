use std::collections::HashMap;
use std::sync::Mutex;

use blitz_traits::node_id::NodeId;
use selectors::matching::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, SelectorCaches,
    matches_selector_list,
};
use selectors::attr::CaseSensitivity;
use selectors::parser::{Combinator, Component, Selector};
use selectors::subtree_filter::hash_for_subtree_filter;
use style::bloom::AtomExt;
use selectors::{Element as _, SelectorList};
use smallvec::SmallVec;
use style::dom::TDocument;
use style::values::AtomIdent;
use style::dom_apis::{
    MayUseInvalidation, QueryAll, QueryFirst, element_closest, element_matches, query_selector,
};
use style::selector_parser::{SelectorImpl, SelectorParser};
use style_traits::ParseError;

use crate::stylo::BlitzNode;
use crate::{BaseDocument, Node};

/// sarko patch: parsed selector lists by source text, per document (querySelector, matches
/// and closest re-parsed the string on every call; apps and benchmarks repeat a few selectors
/// thousands of times). Lives in the document, so in the tab arena: plain data that hibernates
/// with it. `SelectorList` clones are refcount bumps.
/// ponytail: cleared when full instead of LRU; an LRU when pages cycle through more than
/// `SELECTOR_CACHE_MAX` distinct selectors in a hot loop.
#[derive(Default)]
pub(crate) struct SelectorCache(Mutex<HashMap<Box<str>, SelectorList<SelectorImpl>>>);

const SELECTOR_CACHE_MAX: usize = 256;

/// sarko patch: whether allocations made now land in the same arena as the given address
/// (the embedder's allocator routes by thread). The selector cache stores only parses made in
/// the document's own arena: a parse on the system heap (embedder code outside the tab arena)
/// stored in the document would leave a pointer out of the arena (hibernation invariant 2).
/// Unset: no arenas, always true. A fn pointer into the exe image, set once at start-up.
pub static SARKO_ALLOCATING_NEAR: std::sync::OnceLock<fn(*const ()) -> bool> =
    std::sync::OnceLock::new();

impl BaseDocument {
    /// Find the node with the specified id attribute (if one exists).
    /// If multiple nodes have the same id, the first in tree order is returned.
    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        match self.nodes_to_id.get(id)?.as_slice() {
            [] => None,
            [node_id] => Some(*node_id),
            candidates => self.first_in_tree_order(candidates),
        }
    }

    /// Find the first of `candidates` in tree order
    fn first_in_tree_order(&self, candidates: &[NodeId]) -> Option<NodeId> {
        let mut stack = vec![self.root_node_id];
        while let Some(node_id) = stack.pop() {
            if candidates.contains(&node_id) {
                return Some(node_id);
            }
            stack.extend(self.nodes[node_id].children.iter().rev().copied());
        }
        None
    }

    /// Add a node to the id-to-node map
    pub(crate) fn add_to_id_map(&mut self, id: &str, node_id: NodeId) {
        if id.is_empty() {
            return;
        }
        let node_ids = self.nodes_to_id.entry(id.to_string()).or_default();
        if !node_ids.contains(&node_id) {
            node_ids.push(node_id);
        }
    }

    /// Remove a node from the id-to-node map
    pub(crate) fn remove_from_id_map(&mut self, id: &str, node_id: NodeId) {
        if let Some(node_ids) = self.nodes_to_id.get_mut(id) {
            node_ids.retain(|nid| *nid != node_id);
            if node_ids.is_empty() {
                self.nodes_to_id.remove(id);
            }
        }
    }

    /// sarko patch: whether `node` is one of the window's named element kinds with a name
    /// attribute (see `sarko_named_gen`).
    pub(crate) fn sarko_is_named(node: &Node) -> bool {
        use markup5ever::{local_name, ns};
        node.element_data().is_some_and(|e| {
            e.name.ns == ns!(html)
                && matches!(e.name.local, local_name!("embed") | local_name!("form") | local_name!("img") | local_name!("object"))
                && e.attr(local_name!("name")).is_some()
        })
    }

    /// Find the first node that matches the selector specified as a string
    /// Returns:
    ///   - Err(_) if parsing the selector fails
    ///   - Ok(None) if nothing matches
    ///   - Ok(Some(node_id)) with the first node ID that matches if one is found
    pub fn query_selector(&self, selector: &str) -> Result<Option<NodeId>, ParseError> {
        self.query_selector_in(self.root_node_id, selector)
    }

    /// Find the first descendant of `scope` that matches the selector specified
    /// as a string.
    ///
    /// The scope node itself is never matched. Selector parts may match nodes
    /// outside the scope while evaluating relationships between descendants.
    ///
    /// Returns:
    ///   - `Err(_)` if parsing the selector fails
    ///   - `Ok(None)` if nothing matches
    ///   - `Ok(Some(node_id))` with the first matching descendant ID otherwise
    pub fn query_selector_in(
        &self,
        scope: NodeId,
        selector: &str,
    ) -> Result<Option<NodeId>, ParseError> {
        let selector_list = self.cached_selector_list(selector)?;
        Ok(self.query_selector_in_raw(scope, &selector_list))
    }

    /// Find the first descendant of the document root that matches the
    /// selector(s) specified in `selector_list`.
    ///
    /// The document root itself is never matched. Selector parts may match
    /// nodes outside the scope while evaluating relationships between
    /// descendants.
    pub fn query_selector_raw(&self, selector_list: &SelectorList<SelectorImpl>) -> Option<NodeId> {
        self.query_selector_in_raw(self.root_node_id, selector_list)
    }

    /// Find the first descendant of `scope` that matches the selector(s)
    /// specified in `selector_list`.
    ///
    /// The scope node itself is never matched. Selector parts may match nodes
    /// outside the scope while evaluating relationships between descendants.
    pub fn query_selector_in_raw(
        &self,
        scope: NodeId,
        selector_list: &SelectorList<SelectorImpl>,
    ) -> Option<NodeId> {
        if let Some(hit) = self.query_id_fast(scope, selector_list) {
            return hit;
        }
        if let Some(hits) = self.query_tag_fast(scope, selector_list) {
            return hits.first().copied();
        }
        let mut first = None;
        let mut take = |id| {
            first = Some(id);
            true
        };
        let walked = self
            .query_types(scope, selector_list, &mut take)
            .or_else(|| self.query_under_ancestor_class(scope, selector_list, &mut take));
        if walked.is_some() {
            return first;
        }
        let root_node = &self.nodes[scope];
        let mut result = None;
        query_selector::<BlitzNode, QueryFirst>(
            BlitzNode(root_node),
            selector_list,
            &mut result,
            self.may_use_invalidation_for(scope),
        );

        result.map(|node| node.id)
    }

    /// Find all nodes that match the selector specified as a string
    /// Returns:
    ///   - `Err(_)` if parsing the selector fails
    ///   - `Ok(SmallVec<usize>)` with all matching nodes otherwise
    pub fn query_selector_all(&self, selector: &str) -> Result<SmallVec<[NodeId; 32]>, ParseError> {
        self.query_selector_all_in(self.root_node_id, selector)
    }

    /// Find all descendants of `scope` that match the selector specified as a
    /// string, in tree order.
    ///
    /// The scope node itself is never matched. Selector parts may match nodes
    /// outside the scope while evaluating relationships between descendants.
    ///
    /// Returns:
    ///   - `Err(_)` if parsing the selector fails
    ///   - `Ok(_)` with all matching descendant IDs otherwise
    pub fn query_selector_all_in(
        &self,
        scope: NodeId,
        selector: &str,
    ) -> Result<SmallVec<[NodeId; 32]>, ParseError> {
        let selector_list = self.cached_selector_list(selector)?;
        Ok(self.query_selector_all_in_raw(scope, &selector_list))
    }

    /// Find all descendants of the document root that match the selector(s)
    /// specified in `selector_list`, in tree order.
    ///
    /// The document root itself is never matched. Selector parts may match
    /// nodes outside the scope while evaluating relationships between
    /// descendants.
    pub fn query_selector_all_raw(
        &self,
        selector_list: &SelectorList<SelectorImpl>,
    ) -> SmallVec<[NodeId; 32]> {
        self.query_selector_all_in_raw(self.root_node_id, selector_list)
    }

    /// Find all descendants of `scope` that match the selector(s) specified in
    /// `selector_list`, in tree order.
    ///
    /// The scope node itself is never matched. Selector parts may match nodes
    /// outside the scope while evaluating relationships between descendants.
    pub fn query_selector_all_in_raw(
        &self,
        scope: NodeId,
        selector_list: &SelectorList<SelectorImpl>,
    ) -> SmallVec<[NodeId; 32]> {
        if let Some(hit) = self.query_id_fast(scope, selector_list) {
            return hit.into_iter().collect();
        }
        if let Some(hits) = self.query_tag_fast(scope, selector_list) {
            return hits;
        }
        let mut all = SmallVec::new();
        let mut take = |id| {
            all.push(id);
            false
        };
        let walked = self
            .query_types(scope, selector_list, &mut take)
            .or_else(|| self.query_under_ancestor_class(scope, selector_list, &mut take));
        if walked.is_some() {
            return all;
        }
        let root_node = &self.nodes[scope];
        let mut results = SmallVec::new();
        query_selector::<BlitzNode, QueryAll>(
            BlitzNode(root_node),
            selector_list,
            &mut results,
            self.may_use_invalidation_for(scope),
        );

        results.iter().map(|node| node.id).collect()
    }

    fn may_use_invalidation_for(&self, scope: NodeId) -> MayUseInvalidation {
        if scope == self.root_node_id {
            MayUseInvalidation::Yes
        } else {
            MayUseInvalidation::No
        }
    }

    /// Test whether the node identified by `node_id` matches the selector
    /// specified as a string.
    ///
    /// Non-element nodes never match.
    pub fn matches_selector(&self, node_id: NodeId, selector: &str) -> Result<bool, ParseError> {
        let selector_list = self.cached_selector_list(selector)?;
        Ok(self.nodes[node_id].matches_selector_raw(&selector_list))
    }

    /// Find the closest matching element at or above the node identified by
    /// `node_id`.
    ///
    /// Non-element nodes never match and return `None`.
    pub fn closest(&self, node_id: NodeId, selector: &str) -> Result<Option<NodeId>, ParseError> {
        let selector_list = self.cached_selector_list(selector)?;
        Ok(self.nodes[node_id].closest_raw(&selector_list))
    }

    /// sarko patch: a lone `#id` under a connected scope, answered from the id map instead of
    /// a walk of the scope's subtree. `None` when it does not apply (other selectors, a
    /// disconnected scope, duplicate ids): the caller walks.
    fn query_id_fast(
        &self,
        scope: NodeId,
        selector_list: &SelectorList<SelectorImpl>,
    ) -> Option<Option<NodeId>> {
        let [selector] = selector_list.slice() else {
            return None;
        };
        if selector.len() != 1 {
            return None;
        }
        let Some(Component::ID(id)) = selector.iter().next() else {
            return None;
        };
        // The id map only holds connected elements.
        if scope != self.root_node_id && !self.nodes.get(scope)?.flags.is_in_document() {
            return None;
        }
        let node_id = match self.nodes_to_id.get(&*id.0).map(SmallVec::as_slice) {
            None | Some([]) => return Some(None),
            Some([node_id]) => *node_id,
            Some(_) => return None,
        };
        // A strict descendant of the scope (the scope itself never matches).
        let mut ancestor = self.nodes.get(node_id)?.parent;
        while let Some(a) = ancestor {
            if a == scope {
                return Some(Some(node_id));
            }
            ancestor = self.nodes.get(a)?.parent;
        }
        Some(None)
    }

    /// sarko patch: a lone custom-element type selector (`shreddit-app`) from the tag index
    /// instead of a walk of the whole scope: on a big page with hundreds of distinct tags the
    /// subtree bloom filter saturates and every such query walked everything (Reddit: ~250 per
    /// load at ~0.5 ms; tests/tag-query-bench.html?many). Matches in tree order; `None` when it
    /// does not apply (other selectors, mixed-case names, many candidates: the walk is as fast).
    fn query_tag_fast(
        &self,
        scope: NodeId,
        selector_list: &SelectorList<SelectorImpl>,
    ) -> Option<SmallVec<[NodeId; 32]>> {
        const MAX_CANDIDATES: usize = 64;
        let [selector] = selector_list.slice() else {
            return None;
        };
        if selector.len() != 1 {
            return None;
        }
        let Some(Component::LocalName(name)) = selector.iter().next() else {
            return None;
        };
        if name.name != name.lower_name || !name.name.0.contains('-') {
            return None;
        }
        if scope != self.root_node_id && !self.nodes.get(scope)?.flags.is_in_document() {
            return None;
        }
        let Some(candidates) = self.tag_index.get(&name.name.0) else {
            return Some(SmallVec::new());
        };
        if candidates.len() > MAX_CANDIDATES {
            return None;
        }
        // (path of child indexes from the scope, node) for each connected strict descendant.
        let mut found: SmallVec<[(SmallVec<[u32; 16]>, NodeId); 8]> = SmallVec::new();
        'next: for &id in candidates {
            let node = self.nodes.get(id)?;
            if id == scope || !node.flags.is_in_document() {
                continue;
            }
            let mut path = SmallVec::<[u32; 16]>::new();
            let mut cur = id;
            loop {
                let Some(parent) = self.nodes.get(cur)?.parent else { continue 'next };
                let k = self.nodes.get(parent)?.children.iter().position(|&c| c == cur)?;
                path.push(k as u32);
                if parent == scope {
                    break;
                }
                cur = parent;
            }
            path.reverse();
            found.push((path, id));
        }
        found.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Some(found.into_iter().map(|(_, id)| id).collect())
    }

    /// sarko patch: type selectors (`img`, `input,select,textarea`) by a walk that only compares
    /// names. Stylo runs a list through the full matcher on every element (Reddit: a
    /// form-control list at ~3.5 ms a query) and steps even a single type sibling by sibling.
    /// `None` when it does not apply (other selectors, mixed-case names).
    fn query_types(
        &self,
        scope: NodeId,
        selector_list: &SelectorList<SelectorImpl>,
        on_match: &mut impl FnMut(NodeId) -> bool,
    ) -> Option<()> {
        let mut names = SmallVec::<[_; 8]>::new();
        for selector in selector_list.slice() {
            match selector.iter().next() {
                Some(Component::LocalName(n)) if selector.len() == 1 && n.name == n.lower_name => {
                    names.push(&n.name.0);
                }
                _ => return None,
            }
        }
        self.walk_descendants(scope, |node| {
            let hit = node.element_data().is_some_and(|e| names.iter().any(|&n| *n == e.name.local));
            if hit && on_match(node.id) {
                return Walk::Stop;
            }
            Walk::Children
        });
        Some(())
    }

    /// sarko patch: selectors like `.filters [href]` (descendant/child combinators with a class
    /// in an ancestor compound). Stylo filters on the rightmost compound and runs the full
    /// matcher, ancestor walk included, on every element with an `href`; here the walk only
    /// tests for the class and matches inside the subtrees of the outermost elements that
    /// have it, where every match must lie. `on_match` gets matches in tree order and returns
    /// true to stop. `None` when it does not apply: the caller uses stylo.
    fn query_under_ancestor_class(
        &self,
        scope: NodeId,
        selector_list: &SelectorList<SelectorImpl>,
        mut on_match: impl FnMut(NodeId) -> bool,
    ) -> Option<()> {
        let [selector] = selector_list.slice() else {
            return None;
        };
        let class = ancestor_class(selector)?;
        let quirks_mode = BlitzNode(&self.nodes[self.root_node_id]).quirks_mode();
        let mut caches = SelectorCaches::default();
        let mut context = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut caches,
            quirks_mode,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        let case = context.classes_and_ids_case_sensitivity();
        // A class root at or above the scope would make descendants of the scope match
        // without a root inside it.
        let mut up = Some(scope);
        while let Some(id) = up {
            let node = self.nodes.get(id)?;
            if node.is_element() && BlitzNode(node).has_class(class, case) {
                return None;
            }
            up = node.parent;
        }
        let scope_node = BlitzNode(&self.nodes[scope]);
        context.scope_element = scope_node.is_element().then(|| scope_node.opaque());

        // Subtrees whose filter lacks the class hold no class root (node::subtree_filter).
        let class_hash = (case == CaseSensitivity::CaseSensitive)
            .then(|| hash_for_subtree_filter(class.0.get_hash32()));
        let mut stopped = false;
        self.walk_descendants(scope, |node| {
            if !(node.is_element() && BlitzNode(node).has_class(class, case)) {
                if class_hash.is_some_and(|h| node.subtree_filter & h != h) {
                    return Walk::SkipChildren;
                }
                return Walk::Children;
            }
            // An outermost class root: it cannot match itself (no class root above it).
            self.walk_descendants(node.id, |inner| {
                if inner.is_element()
                    && matches_selector_list(selector_list, BlitzNode(inner), &mut context)
                    && on_match(inner.id)
                {
                    stopped = true;
                    return Walk::Stop;
                }
                Walk::Children
            });
            if stopped {
                Walk::Stop
            } else {
                Walk::SkipChildren
            }
        });
        Some(())
    }

    /// Preorder over the descendants of `root` (not `root` itself) through the child lists,
    /// with an explicit stack (no parent or sibling lookups per step).
    fn walk_descendants(&self, root: NodeId, mut visit: impl FnMut(&Node) -> Walk) {
        let mut stack: SmallVec<[std::slice::Iter<'_, NodeId>; 32]> = SmallVec::new();
        stack.push(self.nodes[root].children.iter());
        while let Some(top) = stack.last_mut() {
            let Some(&id) = top.next() else {
                stack.pop();
                continue;
            };
            let node = &self.nodes[id];
            match visit(node) {
                Walk::Children => stack.push(node.children.iter()),
                Walk::SkipChildren => {}
                Walk::Stop => return,
            }
        }
    }

    /// `try_parse_selector_list` through the document's selector cache.
    pub fn cached_selector_list(
        &self,
        input: &str,
    ) -> Result<SelectorList<SelectorImpl>, ParseError> {
        let cacheable = SARKO_ALLOCATING_NEAR
            .get()
            .is_none_or(|near| near(self as *const Self as *const ()));
        if !cacheable {
            return self.try_parse_selector_list(input);
        }
        let mut cache = self.selector_cache.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = cache.get(input) {
            return Ok(list.clone());
        }
        let list = self.try_parse_selector_list(input)?;
        if cache.len() >= SELECTOR_CACHE_MAX {
            cache.clear();
        }
        cache.insert(input.into(), list.clone());
        Ok(list)
    }

    pub fn try_parse_selector_list(
        &self,
        input: &str,
    ) -> Result<SelectorList<SelectorImpl>, ParseError> {
        let url_extra_data = self.sarko_base.url_extra_data();
        SelectorParser::parse_author_origin_no_namespace(input, &url_extra_data)
    }
}

enum Walk {
    Children,
    SkipChildren,
    Stop,
}

/// A class every match of `selector` has on a strict ancestor: one in a compound left of the
/// rightmost, when every combinator is a descendant or child combinator.
fn ancestor_class(selector: &Selector<SelectorImpl>) -> Option<&AtomIdent> {
    let mut iter = selector.iter();
    for _ in &mut iter {}
    let mut class = None;
    loop {
        match iter.next_sequence() {
            None => return class,
            Some(Combinator::Descendant | Combinator::Child) => {}
            Some(_) => return None,
        }
        for component in &mut iter {
            if let (None, Component::Class(c)) = (class, component) {
                class = Some(c);
            }
        }
    }
}

impl Node {
    /// Find the first descendant of this node that matches the selector(s)
    /// specified in `selector_list`.
    ///
    /// The scope node itself is never matched. Selector parts may match nodes
    /// outside the scope while evaluating relationships between descendants.
    ///
    /// Text and comment scope nodes return no matches.
    pub fn query_selector_raw(&self, selector_list: &SelectorList<SelectorImpl>) -> Option<NodeId> {
        let mut result = None;
        query_selector::<BlitzNode, QueryFirst>(
            BlitzNode(self),
            selector_list,
            &mut result,
            MayUseInvalidation::No,
        );
        result.map(|node| node.id)
    }

    /// Find all descendants of this node that match the selector(s) specified
    /// in `selector_list`, in tree order.
    ///
    /// The scope node itself is never matched. Selector parts may match nodes
    /// outside the scope while evaluating relationships between descendants.
    ///
    /// Text and comment scope nodes return no matches.
    pub fn query_selector_all_raw(
        &self,
        selector_list: &SelectorList<SelectorImpl>,
    ) -> SmallVec<[NodeId; 32]> {
        let mut results = SmallVec::new();
        query_selector::<BlitzNode, QueryAll>(
            BlitzNode(self),
            selector_list,
            &mut results,
            MayUseInvalidation::No,
        );
        results.iter().map(|node| node.id).collect()
    }

    /// Test whether this element matches the selector(s) specified in
    /// `selector_list`.
    ///
    /// Non-element nodes never match.
    pub fn matches_selector_raw(&self, selector_list: &SelectorList<SelectorImpl>) -> bool {
        if !self.is_element() {
            return false;
        }

        let quirks_mode = BlitzNode(self.owner_doc()).quirks_mode();
        element_matches(&BlitzNode(self), selector_list, quirks_mode)
    }

    /// Find the closest matching element at or above this element.
    ///
    /// Non-element nodes never match and return `None`.
    pub fn closest_raw(&self, selector_list: &SelectorList<SelectorImpl>) -> Option<NodeId> {
        if !self.is_element() {
            return None;
        }

        let quirks_mode = BlitzNode(self.owner_doc()).quirks_mode();
        element_closest(BlitzNode(self), selector_list, quirks_mode).map(|node| node.id)
    }
}
