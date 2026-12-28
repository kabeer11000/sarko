//! sarko patch: CSS counters (css-lists-3 section 4).
//!
//! One walk over the element tree in document order, ::before and ::after included, keeps the
//! counter stack: `counter-reset`, `counter-increment` (plus the implicit `list-item`
//! increment of list items) and `counter-set`, with HTML's `ol start/reversed` and
//! `li value`. It records what box construction needs: each list item's marker and the text
//! of pseudo-elements whose `content` uses `counter()`/`counters()`.
//!
//! The walk runs only on frames that construct boxes (DOM or display/content/counter style
//! changes). Results are cached in the document; nodes whose marker or text changed get
//! construction damage, so an unchanged page does no further work. `display: none` subtrees
//! generate no counters and are skipped.

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use markup5ever::local_name;
use style::counter_style::CounterStyle;
use style::properties::ComputedValues;
use style::url::ComputedUrl;
use style::values::computed::image::Image;
use style::selector_parser::PseudoElement;
use style::servo_arc::Arc as ServoArc;
use style::shared_lock::{SharedRwLockReadGuard, StylesheetGuards};
use style::stylist::RuleInclusion;
use style::values::generics::counters::{Content, ContentItem};
use style::Atom;

use super::counter_style::{is_bullet_name, CounterStyles};
use super::damage::{ALL_DAMAGE, CONSTRUCT_BOX, CONSTRUCT_DESCENDENT, CONSTRUCT_FC};
use crate::node::Marker;
use crate::stylo::BlitzNode;
use crate::BaseDocument;
use blitz_traits::node_id::NodeId;

/// Counter output of the last walk.
#[derive(Default)]
pub(crate) struct CounterCache {
    /// The marker of each `display: list-item` element (`None`: `list-style-type: none`).
    pub markers: HashMap<NodeId, Option<Marker>>,
    /// The marker of each `display: list-item` ::before (false) / ::after (true).
    pub pseudo_markers: HashMap<(NodeId, bool), Marker>,
    /// The `::marker` style of list items that author rules give one (css-lists-3 section 3).
    pub marker_styles: HashMap<NodeId, ServoArc<ComputedValues>>,
    /// Text of ::before (false) / ::after (true) whose `content` uses counters.
    pub pseudo_text: HashMap<(NodeId, bool), Vec<Piece>>,
}

/// One box of generated content: a run of text, or an image (its URL).
#[derive(Clone, PartialEq)]
pub(crate) enum Piece {
    Text(String),
    Image(String),
}

/// Append `run` to the text `pieces` end with.
pub(crate) fn push_text(pieces: &mut Vec<Piece>, run: &str) {
    match pieces.last_mut() {
        Some(Piece::Text(text)) => text.push_str(run),
        _ => pieces.push(Piece::Text(run.to_string())),
    }
}

struct Counter {
    name: Atom,
    value: i32,
    /// The parent of the element that created it: the counter is visible to that element,
    /// its following siblings and their descendants, and ends with the parent.
    scope: NodeId,
    reversed: bool,
}

struct Walk<'a> {
    doc: &'a BaseDocument,
    guard: &'a SharedRwLockReadGuard<'a>,
    styles: CounterStyles<'a>,
    stack: Vec<Counter>,
    out: CounterCache,
    list_item: Atom,
    /// Scope of counters used before any reset: the whole document, as browsers do (and
    /// WPT expects), rather than CSS 2.1's "as if reset on that element".
    root: NodeId,
    /// Nesting level of quotation marks, in document order.
    quote_depth: usize,
}

/// Recompute counters if this frame constructs boxes or an @counter-style changed. Returns
/// whether any node was damaged because its marker or counter text changed.
pub(crate) fn resolve_counters(doc: &mut BaseDocument, root: NodeId) -> bool {
    let constructs = doc.nodes[root]
        .damage()
        .is_some_and(|d| d.intersects(CONSTRUCT_BOX | CONSTRUCT_FC | CONSTRUCT_DESCENDENT));
    let styles_changed = std::mem::take(&mut doc.scratch.counter_styles_changed);
    if !constructs && !styles_changed {
        return false;
    }
    let out = {
        let guard = doc.guard.read();
        let mut walk = Walk {
            doc,
            guard: &guard,
            styles: CounterStyles { stylist: &doc.stylist, guard: &guard },
            stack: Vec::new(),
            out: CounterCache::default(),
            list_item: Atom::from("list-item"),
            root,
            quote_depth: 0,
        };
        let _ = walk.element(root, root);
        walk.out
    };

    let old = std::mem::take(&mut doc.scratch.counters);
    let mut changed: Vec<NodeId> = Vec::new();
    for (id, marker) in &out.markers {
        if old.markers.get(id) != Some(marker) {
            changed.push(*id);
        }
    }
    changed.extend(old.markers.keys().filter(|id| !out.markers.contains_key(id)));
    for (key, text) in &out.pseudo_text {
        if old.pseudo_text.get(key) != Some(text) {
            changed.push(key.0);
        }
    }
    changed.extend(old.pseudo_text.keys().filter(|k| !out.pseudo_text.contains_key(k)).map(|k| k.0));
    doc.scratch.counters = out;

    let mut damaged = false;
    for id in changed {
        let Some(node) = doc.nodes.get_mut(id) else { continue };
        if node.damage().is_some_and(|d| d.contains(CONSTRUCT_BOX)) {
            continue;
        }
        node.insert_damage(ALL_DAMAGE);
        node.mark_damaged();
        damaged = true;
    }
    damaged
}

/// Whether an element's style creates, changes or shows a counter.
fn takes_part(style: &ComputedValues) -> bool {
    let c = style.get_counters();
    style.get_box().display.is_list_item()
        || !c.counter_reset.is_empty()
        || !c.counter_increment.is_empty()
        || !c.counter_set.is_empty()
}

/// The same for ::before / ::after; `content` that is only strings and images takes no part.
fn pseudo_takes_part(style: &ComputedValues) -> bool {
    takes_part(style)
        || matches!(&style.get_counters().content, Content::Items(items)
            if items.items.iter().any(|i| !matches!(i, ContentItem::String(..) | ContentItem::Image(..))))
}

impl Walk<'_> {
    /// Walk `id`'s subtree; false if something in it takes part in counters or quotes.
    fn element(&mut self, id: NodeId, scope: NodeId) -> bool {
        let doc = self.doc;
        let node = &doc.nodes[id];
        // Nothing to contribute and nothing changed: the walk would leave no trace. Without
        // this, every frame that builds a box walked the whole document.
        if node.counter_free.load(Ordering::Relaxed) && !node.has_damaged_descendants() && node.damage().is_some_and(|d| d.is_empty()) {
            return true;
        }
        let mut free = true;
        if node.is_element() {
            let Some(style) = node.primary_styles().map(|s| s.clone()) else { return true };
            if style.get_box().display.is_none() {
                return true;
            }
            free = !takes_part(&style);
            self.apply(Some(id), scope, &style);
            if style.get_box().display.is_list_item() {
                let marker = self.list_item_marker(id, &style);
                self.out.markers.insert(id, marker);
            }
            // Stylo's eager pseudo array is [after, before, ...].
            let (before, after) = node
                .try_stylo_element_data()
                .and_then(|d| d.get())
                .map(|d| {
                    let p = d.styles.pseudos.as_array();
                    (p[1].clone(), p[0].clone())
                })
                .unwrap_or((None, None));
            if let Some(before) = before {
                free &= !pseudo_takes_part(&before);
                self.pseudo(id, false, &before);
            }
            for &child in &node.children {
                free &= self.element(child, id);
            }
            if let Some(after) = after {
                free &= !pseudo_takes_part(&after);
                self.pseudo(id, true, &after);
            }
        } else {
            // Text and comments have no children; the document node has the root element.
            for &child in &node.children {
                free &= self.element(child, id);
            }
        }
        node.counter_free.store(free, Ordering::Relaxed);
        // Counters created by this element's children go out of scope with it; they are on
        // top of the stack (those of deeper descendants were dropped already).
        while self.stack.last().is_some_and(|c| c.scope == id) {
            self.stack.pop();
        }
        free
    }

    fn pseudo(&mut self, host: NodeId, after: bool, style: &ComputedValues) {
        let Content::Items(items) = &style.get_counters().content else { return };
        if style.get_box().display.is_none() {
            return;
        }
        self.apply(None, host, style);
        if style.get_box().display.is_list_item() {
            if let Some(marker) = self.marker(style) {
                self.out.pseudo_markers.insert((host, after), marker);
            }
        }
        let items = &items.items[..items.alt_start];
        if !items.iter().any(|i| !matches!(i, ContentItem::String(..) | ContentItem::Image(..))) {
            return;
        }
        let pieces = self.content_pieces(host, items, style);
        self.out.pseudo_text.insert((host, after), pieces);
    }

    /// The boxes of a `content` list on `host` (a pseudo-element of it, styled `style`).
    fn content_pieces(&mut self, host: NodeId, items: &[ContentItem<Image>], style: &ComputedValues) -> Vec<Piece> {
        let mut pieces = Vec::new();
        for item in items {
            match item {
                ContentItem::String(s) => push_text(&mut pieces, s),
                ContentItem::Image(Image::Url(ComputedUrl::Valid(url))) => pieces.push(Piece::Image(url.as_str().to_string())),
                ContentItem::Counter(name, style) => {
                    let i = self.innermost_or_new(&name.0);
                    push_text(&mut pieces, &self.styles.representation(self.stack[i].value, style));
                }
                ContentItem::Counters(name, separator, style) => {
                    self.innermost_or_new(&name.0);
                    let mut first = true;
                    for c in self.stack.iter().filter(|c| same(&c.name, &name.0)) {
                        if !first {
                            push_text(&mut pieces, separator);
                        }
                        first = false;
                        push_text(&mut pieces, &self.styles.representation(c.value, style));
                    }
                }
                ContentItem::OpenQuote => {
                    let quotes = &style.get_list().quotes;
                    push_text(&mut pieces, &super::quotes::mark(self.doc, host, quotes, self.quote_depth, true));
                    self.quote_depth += 1;
                }
                ContentItem::CloseQuote => {
                    // Nothing to close: no mark and the depth stays.
                    if self.quote_depth > 0 {
                        self.quote_depth -= 1;
                        let quotes = &style.get_list().quotes;
                        push_text(&mut pieces, &super::quotes::mark(self.doc, host, quotes, self.quote_depth, false));
                    }
                }
                ContentItem::NoOpenQuote => self.quote_depth += 1,
                ContentItem::NoCloseQuote => self.quote_depth = self.quote_depth.saturating_sub(1),
                // ponytail: other images (gradients) are not generated.
                _ => {}
            }
        }
        pieces
    }

    /// The marker of list item `id`: what its `::marker` `content` says, else what
    /// `list-style-type` does.
    fn list_item_marker(&mut self, id: NodeId, style: &ComputedValues) -> Option<Marker> {
        let guards = StylesheetGuards::same(self.guard);
        // A probe: `None` unless an author rule names the marker, so other lists pay nothing.
        let marker = self.doc.stylist.lazily_compute_pseudo_element_style(
            &guards,
            BlitzNode(&self.doc.nodes[id]),
            &PseudoElement::Marker,
            RuleInclusion::All,
            style,
            true,
            None,
        );
        let Some(marker) = marker else { return self.marker(style) };
        let out = match &marker.get_counters().content {
            Content::None => None,
            Content::Items(items) => {
                let pieces = self.content_pieces(id, &items.items[..items.alt_start], &marker);
                // ponytail: an image in a marker is left out.
                let text = pieces.into_iter().filter_map(|piece| match piece {
                    Piece::Text(text) => Some(text),
                    Piece::Image(_) => None,
                });
                Some(Marker::String(text.collect()))
            }
            Content::Normal => self.marker(style),
        };
        self.out.marker_styles.insert(id, marker);
        out
    }

    /// Apply `counter-reset`, `counter-increment` (with the implicit `list-item` increment)
    /// and `counter-set` of an element (`id`) or pseudo-element (`None`) whose counters are
    /// scoped to `scope`.
    fn apply(&mut self, id: Option<NodeId>, scope: NodeId, style: &ComputedValues) {
        let list_item = self.list_item.clone();
        let doc = self.doc;
        let el = id.and_then(|id| doc.nodes[id].element_data());
        let html = |name| el.is_some_and(|e| e.name.local == name);
        let counters = style.get_counters();

        for pair in counters.counter_reset.iter() {
            let (mut value, mut reversed) = (pair.value, pair.is_reversed);
            // HTML: `<ol start reversed>` maps to `counter-reset: [reversed(]list-item[)] N`;
            // the UA sheet's plain `counter-reset: list-item` stands in for it.
            if same(&pair.name.0, &list_item) && html(local_name!("ol")) && value == 0 && !reversed {
                let e = el.unwrap();
                let start: Option<i32> = e.attr_parsed(local_name!("start"));
                if e.attr(local_name!("reversed")).is_some() {
                    reversed = true;
                    value = match start {
                        Some(s) => s.saturating_add(1),
                        None => self.reversed_start(id.unwrap(), &pair.name.0),
                    };
                } else if let Some(s) = start {
                    value = s.saturating_sub(1);
                }
            } else if reversed && value == i32::MIN {
                value = id.map_or(1, |id| self.reversed_start(id, &pair.name.0));
            }
            self.instantiate(&pair.name.0, value, scope, reversed);
        }

        let mut incremented_list_item = false;
        for pair in counters.counter_increment.iter() {
            incremented_list_item |= same(&pair.name.0, &list_item);
            let i = self.innermost_or_new(&pair.name.0);
            self.stack[i].value = self.stack[i].value.saturating_add(pair.value);
        }
        if style.get_box().display.is_list_item() && !incremented_list_item {
            let i = self.innermost_or_new(&list_item);
            let step = if self.stack[i].reversed { -1 } else { 1 };
            self.stack[i].value = self.stack[i].value.saturating_add(step);
        }

        let mut set_list_item = false;
        for pair in counters.counter_set.iter() {
            set_list_item |= same(&pair.name.0, &list_item);
            let i = self.innermost_or_new(&pair.name.0);
            self.stack[i].value = pair.value;
        }
        // HTML: `<li value>` maps to `counter-set: list-item N`.
        if !set_list_item && html(local_name!("li")) {
            if let Some(v) = el.unwrap().attr_parsed::<i32>(local_name!("value")) {
                let i = self.innermost_or_new(&list_item);
                self.stack[i].value = v;
            }
        }
    }

    /// Create a counter (css-lists-3 "instantiate a counter"): one created by this element
    /// or a previous sibling (same scope) is replaced.
    fn instantiate(&mut self, name: &Atom, value: i32, scope: NodeId, reversed: bool) -> usize {
        if let Some(i) = self.stack.iter().rposition(|c| same(&c.name, name)) {
            if self.stack[i].scope == scope {
                self.stack.remove(i);
            }
        }
        self.stack.push(Counter { name: name.clone(), value, scope, reversed });
        self.stack.len() - 1
    }

    fn innermost_or_new(&mut self, name: &Atom) -> usize {
        match self.stack.iter().rposition(|c| same(&c.name, name)) {
            Some(i) => i,
            None => {
                // Below every scoped counter, so scopes keep popping from the top.
                let root = Counter { name: name.clone(), value: 0, scope: self.root, reversed: false };
                self.stack.insert(0, root);
                0
            }
        }
    }

    fn marker(&self, style: &ComputedValues) -> Option<Marker> {
        let value = self.stack.iter().rev().find(|c| same(&c.name, &self.list_item)).map_or(0, |c| c.value);
        let list_style = &style.get_list().list_style_type.0;
        match list_style {
            CounterStyle::Name(name) if is_bullet_name(&name.0) => {
                let text = self.styles.marker(value, list_style)?;
                text.chars().next().map(Marker::Char)
            }
            _ => self.styles.marker(value, list_style).map(Marker::String),
        }
    }

    /// The initial value of a reversed counter `name` created by `id` ("reversed()"
    /// without a value), chosen as browsers and WPT (css-lists/li-value-reversed-*) do: the
    /// last increment in scope lands on its own magnitude (three plain items show 3, 2, 1;
    /// `-1, -1, -2` shows 5, 4, 2). When something sets the counter (`counter-set`,
    /// `<li value>`), the increments before the setter count down to the set value minus the
    /// setter's own step (or the last step if it has none). Nested lists (which reset their own
    /// counter) and display:none subtrees are not in scope. The scope is the element and its
    /// descendants and, except for a list, its following siblings.
    fn reversed_start(&self, id: NodeId, name: &Atom) -> i32 {
        let doc = self.doc;
        let list_item = same(name, &self.list_item);
        let is_list = doc.nodes[id]
            .element_data()
            .is_some_and(|e| matches!(&*e.name.local, "ol" | "ul" | "menu"));
        let (mut sum, mut last) = (0i64, -1i64);
        let mut todo: Vec<NodeId> = Vec::new();
        if let Some(parent) = doc.nodes[id].parent.filter(|_| !is_list) {
            let siblings = &doc.nodes[parent].children;
            let after = siblings.iter().position(|c| *c == id).map_or(siblings.len(), |i| i + 1);
            todo.extend(siblings[after..].iter().rev().copied());
        }
        todo.push(id);
        while let Some(n) = todo.pop() {
            let node = &doc.nodes[n];
            let Some(style) = node.primary_styles() else { continue };
            let display = style.get_box().display;
            let c = style.get_counters();
            if display.is_none() || (n != id && c.counter_reset.iter().any(|p| same(&p.name.0, name))) {
                continue;
            }
            let explicit = c.counter_increment.iter().find(|p| same(&p.name.0, name));
            let implicit = if list_item && display.is_list_item() { -1 } else { 0 };
            let inc = explicit.map_or(implicit, |p| i64::from(p.value));
            let set = c.counter_set.iter().find(|p| same(&p.name.0, name)).map(|p| p.value).or_else(|| {
                node.element_data()
                    .filter(|e| list_item && e.name.local == local_name!("li"))
                    .and_then(|e| e.attr_parsed::<i32>(local_name!("value")))
            });
            if let Some(v) = set {
                let step = if inc != 0 { inc } else { last };
                return (i64::from(v) - sum - step).clamp(i32::MIN.into(), i32::MAX.into()) as i32;
            }
            sum += inc;
            if inc != 0 {
                last = inc;
            }
            todo.extend(node.children.iter().rev().copied());
        }
        (-sum - last).clamp(i32::MIN.into(), i32::MAX.into()) as i32
    }
}

/// Atom equality by text: atoms from the UA sheet live in the statics arena's atom table and
/// those of the page in its tab's, so the same dynamic name can have two different atoms.
fn same(a: &Atom, b: &Atom) -> bool {
    a == b || **a == **b
}
