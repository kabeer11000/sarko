/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! A collection of invalidations due to changes in which stylesheets affect a
//! document.

#![deny(unsafe_code)]

use crate::Atom;
use crate::LocalName as SelectorLocalName;
use crate::context::QuirksMode;
use crate::data::ElementData;
use crate::derives::*;
use crate::device::Device;
use crate::dom::{TDocument, TElement, TNode};
use dom::ElementState; // sarko patch
use crate::invalidation::element::element_wrapper::{ElementSnapshot, ElementWrapper, Snapshots};
use crate::invalidation::element::restyle_hints::RestyleHint;
use crate::selector_map::{MaybeCaseInsensitiveHashMap, PrecomputedHashMap, PrecomputedHashSet};
use crate::selector_parser::{SelectorImpl, Snapshot, SnapshotMap};
use crate::shared_lock::SharedRwLockReadGuard;
use crate::simple_buckets_map::SimpleBucketsMap;
use crate::stylesheets::{
    CssRule, CssRuleRef, CustomMediaMap, EffectiveRules, EffectiveRulesIterator,
    StylesheetInDocument,
};
use crate::stylist::CascadeDataDifference;
use crate::values::AtomIdent;
use crate::values::specified::position::PositionTryFallbacksItem;
use selectors::parser::{Component, LocalName, Selector};

/// The kind of change that happened for a given rule.
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, Hash, MallocSizeOf, PartialEq)]
pub enum RuleChangeKind {
    /// Some change in the rule which we don't know about, and could have made
    /// the rule change in any way.
    Generic = 0,
    /// The rule was inserted.
    Insertion,
    /// The rule was removed.
    Removal,
    /// A change in the declarations of a style rule.
    StyleRuleDeclarations,
    /// A change in the declarations of an @position-try rule.
    PositionTryDeclarations,
}

/// A style sheet invalidation represents a kind of element or subtree that may
/// need to be restyled. Whether it represents a whole subtree or just a single
/// element is determined by the given InvalidationKind in
/// StylesheetInvalidationSet's maps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Invalidation<'a> {
    /// An element with a given id.
    ID(&'a AtomIdent),
    /// An element with a given class name.
    Class(&'a AtomIdent),
    /// An element with a given local name.
    LocalName {
        name: &'a SelectorLocalName,
        lower_name: &'a SelectorLocalName,
    },
    /// sarko patch: the root element (`:root`).
    Root,
    /// sarko patch: an element in any of the given states (`:hover`, `:fullscreen`).
    State(ElementState),
    /// sarko patch: an element carrying an attribute with a given name (`[dir="ltr" i]`).
    AttrName {
        name: &'a SelectorLocalName,
        lower_name: &'a SelectorLocalName,
    },
}

impl Invalidation<'_> {
    fn is_id(&self) -> bool {
        matches!(*self, Invalidation::ID(..))
    }

    fn is_id_or_class(&self) -> bool {
        matches!(*self, Invalidation::ID(..) | Invalidation::Class(..))
    }

    fn is_state(&self) -> bool {
        matches!(*self, Invalidation::State(..) | Invalidation::AttrName { .. })
    }
}

/// Whether we should invalidate just the element, or the whole subtree within
/// it.
#[derive(Clone, Copy, Debug, Default, Eq, MallocSizeOf, Ord, PartialEq, PartialOrd)]
enum InvalidationKind {
    #[default]
    None = 0,
    Element,
    Scope,
}

impl std::ops::BitOrAssign for InvalidationKind {
    #[inline]
    fn bitor_assign(&mut self, other: Self) {
        *self = std::cmp::max(*self, other);
    }
}

impl InvalidationKind {
    #[inline]
    fn is_scope(self) -> bool {
        matches!(self, Self::Scope)
    }

    #[inline]
    fn add(&mut self, other: Option<&InvalidationKind>) {
        if let Some(other) = other {
            *self |= *other;
        }
    }
}

/// A set of invalidations due to stylesheet changes.
///
/// TODO(emilio): We might be able to do the same analysis for media query changes too (or even
/// selector changes?) specially now that we take the cascade data difference into account.
#[derive(Debug, Default, MallocSizeOf)]
pub struct StylesheetInvalidationSet {
    buckets: SimpleBucketsMap<InvalidationKind>,
    /// sarko patch: invalidations keyed by attribute name, for selectors whose key compound
    /// has no id, class or tag (`[dir="ltr" i]`). Without it such a selector made the whole
    /// document restyle: Reddit adds ~30 component sheets holding one, ~250 ms each.
    attr_names: PrecomputedHashMap<SelectorLocalName, InvalidationKind>,
    /// sarko patch: `:root` keys, and state pseudo-class keys (the union of their states,
    /// with the strongest kind among them).
    root: InvalidationKind,
    states: u64, // ElementState bits (it has no Default)
    states_kind: InvalidationKind,
    /// sarko patch: names of inserted @property and @counter-style rules. `Stylist::flush`
    /// invalidates fully only if one changed what is in effect for its name; the same rule
    /// added again (Reddit repeats them in ~30 component sheets) changes nothing.
    pub sarko_global_rules: Vec<SarkoGlobalRule>,
    /// sarko patch: an @counter-style in effect changed. Computed values never depend on
    /// counter styles (markers and counter() text are made at layout), so this asks the
    /// embedder to redo its counter text instead of restyling.
    pub sarko_counter_styles_changed: bool,
    /// sarko patch: names of inserted @keyframes rules: elements (or their eager pseudos)
    /// whose computed animation-name lists one restyle. Servo's device cannot tell whether a
    /// name is referenced, so each @keyframes restyled the whole document (Reddit: 11 times,
    /// ~300 ms each once the page is built).
    animation_names: PrecomputedHashSet<Atom>,
    style_fully_invalid: bool,
    /// The difference between the old and new cascade data, incrementally collected until flush()
    /// returns it.
    pub cascade_data_difference: CascadeDataDifference,
}

impl StylesheetInvalidationSet {
    /// Create an empty `StylesheetInvalidationSet`.
    pub fn new() -> Self {
        Default::default()
    }

    /// Mark the DOM tree styles' as fully invalid.
    pub fn invalidate_fully(&mut self) {
        debug!("StylesheetInvalidationSet::invalidate_fully");
        self.buckets.clear();
        self.attr_names.clear();
        self.animation_names.clear();
        (self.root, self.states, self.states_kind) = (InvalidationKind::None, 0, InvalidationKind::None);
        self.style_fully_invalid = true;
    }

    /// Analyze the given stylesheet, and collect invalidations from their rules, in order to avoid
    /// doing a full restyle when we style the document next time.
    pub fn collect_invalidations_for<S>(
        &mut self,
        device: &Device,
        custom_media: &CustomMediaMap,
        stylesheet: &S,
        guard: &SharedRwLockReadGuard,
    ) where
        S: StylesheetInDocument,
    {
        debug!("StylesheetInvalidationSet::collect_invalidations_for");
        if self.style_fully_invalid {
            debug!(" > Fully invalid already");
            return;
        }

        if !stylesheet.enabled() || !stylesheet.is_effective_for_device(device, custom_media, guard)
        {
            debug!(" > Stylesheet was not effective");
            return; // Nothing to do here.
        }

        let quirks_mode = device.quirks_mode();
        for rule in stylesheet
            .contents(guard)
            .effective_rules(device, custom_media, guard)
        {
            self.collect_invalidations_for_rule(
                rule,
                guard,
                device,
                quirks_mode,
                /* is_generic_change = */ false,
                // Note(dshin): Technically, the iterator should provide the ancestor chain as it
                // traverses down, but it shouldn't make a difference.
                &[],
            );
            if self.style_fully_invalid {
                break;
            }
        }

        debug!(
            " > resulting class invalidations: {:?}",
            self.buckets.classes
        );
        debug!(" > resulting id invalidations: {:?}", self.buckets.ids);
        debug!(
            " > resulting local name invalidations: {:?}",
            self.buckets.local_names
        );
        debug!(" > style_fully_invalid: {}", self.style_fully_invalid);
    }

    /// sarko patch: whether any attribute, `:root` or state key was collected.
    fn sarko_has_keys(&self) -> bool {
        !self.attr_names.is_empty()
            || self.root != InvalidationKind::None
            || self.states != 0
            || !self.animation_names.is_empty()
    }

    /// Returns whether there's no invalidation to process.
    pub fn is_empty(&self) -> bool {
        !self.style_fully_invalid
            && self.buckets.is_empty()
            && !self.sarko_has_keys()
            && self.cascade_data_difference.is_empty()
    }

    fn invalidation_kind_for<E>(
        &self,
        element: E,
        data: &ElementData,
        snapshot: Option<&Snapshot>,
        quirks_mode: QuirksMode,
    ) -> InvalidationKind
    where
        E: TElement,
    {
        debug_assert!(!self.style_fully_invalid);

        let mut kind = InvalidationKind::None;

        if !self.buckets.classes.is_empty() {
            element.each_class(|c| {
                kind.add(self.buckets.classes.get(c, quirks_mode));
            });

            if kind.is_scope() {
                return kind;
            }

            if let Some(snapshot) = snapshot {
                snapshot.each_class(|c| {
                    kind.add(self.buckets.classes.get(c, quirks_mode));
                });

                if kind.is_scope() {
                    return kind;
                }
            }
        }

        if !self.buckets.ids.is_empty() {
            if let Some(id) = element.id() {
                kind.add(self.buckets.ids.get(id, quirks_mode));
                if kind.is_scope() {
                    return kind;
                }
            }

            if let Some(old_id) = snapshot.and_then(|s| s.id_attr()) {
                kind.add(self.buckets.ids.get(old_id, quirks_mode));
                if kind.is_scope() {
                    return kind;
                }
            }
        }

        if !self.buckets.local_names.is_empty() {
            kind.add(self.buckets.local_names.get(element.local_name()));
        }

        // An attribute changed in this flush is covered by the snapshot invalidation, which
        // runs against the flushed stylist (new rules included); here only current ones count.
        if !self.attr_names.is_empty() && !kind.is_scope() {
            element.each_attr_name(|name| kind.add(self.attr_names.get(name)));
        }
        if self.root != InvalidationKind::None && selectors::Element::is_root(&element) {
            kind |= self.root;
        }
        if element.state().bits() & self.states != 0 {
            kind |= self.states_kind;
        }
        if !self.animation_names.is_empty() && kind == InvalidationKind::None {
            let pseudos = data.styles.pseudos.as_optional_array().into_iter().flatten().flatten();
            let refers = data.styles.get_primary().into_iter().chain(pseudos).any(|style| {
                style.get_ui().animation_name_iter().any(|n| n.as_atom().is_some_and(|a| self.animation_names.contains(a)))
            });
            if refers {
                kind = InvalidationKind::Element;
            }
        }

        kind
    }

    /// Processes the style invalidation set, invalidating elements as needed.
    /// Returns true if any style invalidations occurred.
    pub fn process_style<E>(&self, root: E, snapshots: Option<&SnapshotMap>) -> bool
    where
        E: TElement,
    {
        debug!(
            "StylesheetInvalidationSet::process_style({root:?}, snapshots: {})",
            snapshots.is_some()
        );

        {
            let mut data = match root.mutate_data() {
                Some(data) => data,
                None => return false,
            };

            if self.style_fully_invalid || self.cascade_data_difference.layer_order_changed {
                debug!(
                    "fully_invalid = {}, layer_order_changed = {}",
                    self.style_fully_invalid, self.cascade_data_difference.layer_order_changed,
                );
                data.hint.insert(RestyleHint::restyle_subtree());
                return true;
            }
        }

        if self.buckets.is_empty() && !self.sarko_has_keys() {
            debug!("process_invalidations: empty invalidation set");
            return false;
        }

        let quirks_mode = root.as_node().owner_doc().quirks_mode();
        let snapshots = snapshots.map(Snapshots::new);
        self.process_invalidations_in_subtree(root, snapshots.as_ref(), quirks_mode)
    }

    /// Process style invalidations in a given subtree. This traverses the
    /// subtree looking for elements that match the invalidations in our hash
    /// map members.
    ///
    /// Returns whether it invalidated at least one element's style.
    #[allow(unsafe_code)]
    fn process_invalidations_in_subtree<E>(
        &self,
        element: E,
        snapshots: Option<&Snapshots>,
        quirks_mode: QuirksMode,
    ) -> bool
    where
        E: TElement,
    {
        debug!("process_invalidations_in_subtree({:?})", element);
        let mut data = match element.mutate_data() {
            Some(data) => data,
            None => return false,
        };

        if !data.has_styles() {
            return false;
        }

        if data.hint.contains_subtree() {
            debug!(
                "process_invalidations_in_subtree: {:?} was already invalid",
                element
            );
            return false;
        }

        let element_wrapper = snapshots.map(|s| ElementWrapper::new(element, s));
        let snapshot = element_wrapper.as_ref().and_then(|e| e.snapshot());

        match self.invalidation_kind_for(element, &data, snapshot, quirks_mode) {
            InvalidationKind::None => {},
            InvalidationKind::Element => {
                debug!(
                    "process_invalidations_in_subtree: {:?} matched self",
                    element
                );
                data.hint.insert(RestyleHint::RESTYLE_SELF);
            },
            InvalidationKind::Scope => {
                debug!(
                    "process_invalidations_in_subtree: {:?} matched subtree",
                    element
                );
                data.hint.insert(RestyleHint::restyle_subtree());
                return true;
            },
        }

        let mut any_children_invalid = false;

        for child in element.traversal_children() {
            let child = match child.as_element() {
                Some(e) => e,
                None => continue,
            };

            any_children_invalid |=
                self.process_invalidations_in_subtree(child, snapshots, quirks_mode);
        }

        if any_children_invalid {
            debug!(
                "Children of {:?} changed, setting dirty descendants",
                element
            );
            unsafe { element.set_dirty_descendants() }
        }

        data.hint.contains(RestyleHint::RESTYLE_SELF) || any_children_invalid
    }

    /// TODO(emilio): Reuse the bucket stuff from selectormap? That handles :is() / :where() etc.
    fn scan_component<'a>(
        component: &'a Component<SelectorImpl>,
        invalidation: &mut Option<Invalidation<'a>>,
    ) {
        match *component {
            Component::LocalName(LocalName {
                ref name,
                ref lower_name,
            }) => {
                if invalidation.is_none() {
                    *invalidation = Some(Invalidation::LocalName { name, lower_name });
                }
            },
            Component::Class(ref class) => {
                if invalidation.is_none_or(|s| !s.is_id_or_class()) {
                    *invalidation = Some(Invalidation::Class(class));
                }
            },
            Component::ID(ref id) if invalidation.is_none_or(|s| !s.is_id()) => {
                *invalidation = Some(Invalidation::ID(id));
            },
            // sarko patch: a shadow sheet's scope, `sarko-shadow-root:where([sarko-c-<hash>])`
            // (spikes/blitz-arena/src/shadow/styles.rs). The attribute names the sheet's own
            // trees; the tag beside it is on every shadow tree, so a component's sheet coming
            // or going restyled the whole page.
            Component::Where(ref list) if invalidation.is_none_or(|s| matches!(s, Invalidation::LocalName { .. })) => {
                if let [only] = list.slice() {
                    for c in only.iter() {
                        if let Component::AttributeInNoNamespaceExists { ref local_name, ref local_name_lower } = *c {
                            if local_name.0.starts_with("sarko-c-") {
                                *invalidation = Some(Invalidation::AttrName { name: local_name, lower_name: local_name_lower });
                            }
                        }
                    }
                }
            },
            // sarko patch: the weakest key, only when the compound has nothing else.
            Component::AttributeInNoNamespaceExists {
                ref local_name,
                ref local_name_lower,
            } if invalidation.is_none() => {
                *invalidation = Some(Invalidation::AttrName { name: local_name, lower_name: local_name_lower });
            },
            Component::AttributeInNoNamespace { ref local_name, .. } if invalidation.is_none() => {
                *invalidation = Some(Invalidation::AttrName { name: local_name, lower_name: local_name });
            },
            Component::AttributeOther(ref attr) if invalidation.is_none() => {
                *invalidation = Some(Invalidation::AttrName { name: &attr.local_name, lower_name: &attr.local_name_lower });
            },
            // sarko patch: `::placeholder` only renders for elements with a placeholder.
            #[cfg(feature = "servo")]
            Component::PseudoElement(crate::selector_parser::PseudoElement::Placeholder)
                if invalidation.is_none() =>
            {
                static PLACEHOLDER: SelectorLocalName = local_name!("placeholder");
                *invalidation = Some(Invalidation::AttrName { name: &PLACEHOLDER, lower_name: &PLACEHOLDER });
            },
            Component::Root if invalidation.is_none_or(|s| s.is_state()) => {
                *invalidation = Some(Invalidation::Root);
            },
            // sarko patch: a state pseudo-class (:hover, :fullscreen, :any-link, ...) matches
            // only elements in that state now (states changed in this flush: snapshots).
            Component::NonTSPseudoClass(ref pc) if invalidation.is_none() && !pc.state_flag().is_empty() => {
                *invalidation = Some(Invalidation::State(pc.state_flag()));
            },
            _ => {
                // Ignore everything else, at least for now.
            },
        }
    }

    /// Collect invalidations for a given selector.
    ///
    /// We look at the outermost local name, class, or ID selector to the left
    /// of an ancestor combinator, in order to restyle only a given subtree.
    ///
    /// If the selector has no ancestor combinator, then we do the same for
    /// the only sequence it has, but record it as an element invalidation
    /// instead of a subtree invalidation.
    ///
    /// We prefer IDs to classs, and classes to local names, on the basis
    /// that the former should be more specific than the latter. We also
    /// prefer to generate subtree invalidations for the outermost part
    /// of the selector, to reduce the amount of traversal we need to do
    /// when flushing invalidations.
    fn collect_invalidations(
        &mut self,
        selector: &Selector<SelectorImpl>,
        quirks_mode: QuirksMode,
    ) {
        debug!(
            "StylesheetInvalidationSet::collect_invalidations({:?})",
            selector
        );

        let mut element_invalidation: Option<Invalidation> = None;
        let mut subtree_invalidation: Option<Invalidation> = None;

        let mut scan_for_element_invalidation = true;
        let mut scan_for_subtree_invalidation = false;
        let mut lists = Vec::new(); // sarko patch: see below

        let mut iter = selector.iter();

        loop {
            for component in &mut iter {
                if scan_for_element_invalidation {
                    Self::scan_component(component, &mut element_invalidation);
                    if let Component::Where(ref list) | Component::Is(ref list) = *component {
                        lists.push(list);
                    }
                } else if scan_for_subtree_invalidation {
                    Self::scan_component(component, &mut subtree_invalidation);
                }
            }
            match iter.next_sequence() {
                None => break,
                Some(combinator) => {
                    scan_for_subtree_invalidation = combinator.is_ancestor();
                },
            }
            scan_for_element_invalidation = false;
        }

        // sarko patch: an element the selector matches has the last compound's id or class, so
        // that is key enough, and it restyles that element only. The ancestor is often on the
        // root (`[data-color-mode] .x`, `body .x`, `.js .x`): one such rule restyled the page.
        // A shadow sheet keeps its own trees' key (`scan_component`).
        let own = |s: &Invalidation| matches!(s, Invalidation::AttrName { name, .. } if name.0.starts_with("sarko-c-"));
        if element_invalidation.is_some_and(|e| e.is_id_or_class()) && !subtree_invalidation.as_ref().is_some_and(own) {
            subtree_invalidation = None;
        }

        // sarko patch: `:where(.x)`, `:is(.a, .b):hover` with no key of its own: what it matches
        // matches one of the list, whose keys do.
        if subtree_invalidation.is_none() && !element_invalidation.is_some_and(|e| !e.is_state()) {
            if let Some(list) = lists.first() {
                for s in list.slice() {
                    self.collect_invalidations(s, quirks_mode);
                    if self.style_fully_invalid {
                        return;
                    }
                }
                return;
            }
        }

        if let Some(s) = subtree_invalidation {
            debug!(" > Found subtree invalidation: {:?}", s);
            if self.insert_invalidation(s, InvalidationKind::Scope, quirks_mode) {
                return;
            }
        }

        if let Some(s) = element_invalidation {
            debug!(" > Found element invalidation: {:?}", s);
            if self.insert_invalidation(s, InvalidationKind::Element, quirks_mode) {
                return;
            }
        }

        // The selector was of a form that we can't handle. Any element could
        // match it, so let's just bail out.
        debug!(" > Can't handle selector or OOMd, marking fully invalid");
        self.invalidate_fully()
    }

    fn insert_invalidation(
        &mut self,
        invalidation: Invalidation,
        kind: InvalidationKind,
        quirks_mode: QuirksMode,
    ) -> bool {
        fn insert_atom(
            map: &mut MaybeCaseInsensitiveHashMap<Atom, InvalidationKind>,
            key: &AtomIdent,
            kind: InvalidationKind,
            quirks_mode: QuirksMode,
        ) -> bool {
            match map.try_get_or_insert_with(&key.0, quirks_mode, || InvalidationKind::None) {
                Ok(existing) => {
                    *existing |= kind;
                    true
                },
                Err(..) => false,
            }
        }

        fn insert_local_name(
            map: &mut PrecomputedHashMap<SelectorLocalName, InvalidationKind>,
            key: &SelectorLocalName,
            kind: InvalidationKind,
        ) -> bool {
            if map.try_reserve(1).is_err() {
                return false;
            }
            *map.entry_ref(key).or_insert(InvalidationKind::None) |= kind;
            true
        }

        match invalidation {
            Invalidation::Class(c) => insert_atom(&mut self.buckets.classes, c, kind, quirks_mode),
            Invalidation::ID(i) => insert_atom(&mut self.buckets.ids, i, kind, quirks_mode),
            Invalidation::LocalName { name, lower_name } => {
                insert_local_name(&mut self.buckets.local_names, name, kind)
                    && (name == lower_name
                        || insert_local_name(&mut self.buckets.local_names, lower_name, kind))
            },
            Invalidation::Root => {
                self.root |= kind;
                true
            },
            Invalidation::State(state) => {
                self.states |= state.bits();
                self.states_kind |= kind;
                true
            },
            Invalidation::AttrName { name, lower_name } => {
                insert_local_name(&mut self.attr_names, name, kind)
                    && (name == lower_name || insert_local_name(&mut self.attr_names, lower_name, kind))
            },
        }
    }

    /// Collects invalidations for a given CSS rule, if not fully invalid already.
    pub fn rule_changed<S>(
        &mut self,
        stylesheet: &S,
        rule: &CssRule,
        guard: &SharedRwLockReadGuard,
        device: &Device,
        quirks_mode: QuirksMode,
        custom_media: &CustomMediaMap,
        change_kind: RuleChangeKind,
        ancestors: &[CssRuleRef],
    ) where
        S: StylesheetInDocument,
    {
        debug!("StylesheetInvalidationSet::rule_changed");
        if !stylesheet.enabled() || !stylesheet.is_effective_for_device(device, custom_media, guard)
        {
            debug!(" > Stylesheet was not effective");
            return; // Nothing to do here.
        }

        if ancestors
            .iter()
            .any(|r| !EffectiveRules::is_effective(guard, device, quirks_mode, custom_media, r))
        {
            debug!(" > Ancestor rules not effective");
            return;
        }

        if change_kind == RuleChangeKind::PositionTryDeclarations {
            // @position-try declaration changes need to be dealt explicitly, since the
            // declarations are mutable and we can't otherwise detect changes to them.
            match *rule {
                CssRule::PositionTry(ref pt) => {
                    self.cascade_data_difference
                        .changed_position_try_names
                        .insert(pt.read_with(guard).name.0.clone());
                },
                _ => debug_assert!(false, "how did position-try decls change on anything else?"),
            }
            return;
        }

        if self.style_fully_invalid {
            return;
        }

        // If the change is generic, we don't have the old rule information to know e.g., the old
        // media condition, or the old selector text, so we might need to invalidate more
        // aggressively. That only applies to the changed rules, for other rules we can just
        // collect invalidations as normal.
        let is_generic_change = change_kind == RuleChangeKind::Generic;
        self.collect_invalidations_for_rule(
            rule,
            guard,
            device,
            quirks_mode,
            is_generic_change,
            ancestors,
        );
        if self.style_fully_invalid {
            return;
        }

        if !is_generic_change
            && !EffectiveRules::is_effective(guard, device, quirks_mode, custom_media, &rule.into())
        {
            return;
        }

        let rules = EffectiveRulesIterator::effective_children(
            device,
            quirks_mode,
            custom_media,
            guard,
            rule,
        );
        for rule in rules {
            self.collect_invalidations_for_rule(
                rule,
                guard,
                device,
                quirks_mode,
                /* is_generic_change = */ false,
                // Note(dshin): Technically, the iterator should provide the ancestor chain as it traverses down, which sould be appended to `ancestors`, but it shouldn't matter.
                &[],
            );
            if self.style_fully_invalid {
                break;
            }
        }
    }

    /// Collects invalidations for a given CSS rule.
    fn collect_invalidations_for_rule(
        &mut self,
        rule: &CssRule,
        guard: &SharedRwLockReadGuard,
        device: &Device,
        quirks_mode: QuirksMode,
        is_generic_change: bool,
        ancestors: &[CssRuleRef],
    ) {
        use crate::stylesheets::CssRule::*;
        debug!("StylesheetInvalidationSet::collect_invalidations_for_rule");
        debug_assert!(!self.style_fully_invalid, "Not worth being here!");

        match *rule {
            Style(ref lock) => {
                if is_generic_change {
                    // TODO(emilio): We need to do this for selector / keyframe
                    // name / font-face changes, because we don't have the old
                    // selector / name.  If we distinguish those changes
                    // specially, then we can at least use this invalidation for
                    // style declaration changes.
                    return self.invalidate_fully();
                }

                let style_rule = lock.read_with(guard);
                for selector in style_rule.selectors.slice() {
                    self.collect_invalidations(selector, quirks_mode);
                    if self.style_fully_invalid {
                        return;
                    }
                }
            },
            NestedDeclarations(..) => {
                if ancestors.iter().any(|r| matches!(r, CssRuleRef::Scope(_))) {
                    self.invalidate_fully();
                }
            },
            Namespace(..) => {
                // It's not clear what handling changes for this correctly would
                // look like.
            },
            LayerStatement(..) => {
                // Layer insertions might alter styling order, but are dealt via
                // cascade_data_difference.
            },
            Document(..) | Import(..) | Media(..) | Supports(..) | Container(..)
            | LayerBlock(..) | StartingStyle(..) | AppearanceBase(..) => {
                // Do nothing, relevant nested rules are visited as part of rule iteration.
            },
            FontFace(..) => {
                // Do nothing, @font-face doesn't affect computed style information on it's own.
                // We'll restyle when the font face loads, if needed.
            },
            Page(..) | Margin(..) => {
                // Do nothing, we don't support OM mutations on print documents, and page rules
                // can't affect anything else.
            },
            Keyframes(ref lock) => {
                if is_generic_change {
                    return self.invalidate_fully();
                }
                let keyframes_rule = lock.read_with(guard);
                if device.animation_name_may_be_referenced(&keyframes_rule.name) {
                    // sarko patch: restyle the elements naming it (animation_names), not all.
                    self.animation_names.insert(keyframes_rule.name.as_atom().clone());
                } else {
                    // Do nothing, this animation can't affect the style of existing elements.
                }
            },
            Property(ref registration) if !is_generic_change => {
                self.sarko_global_rules.push(SarkoGlobalRule::Property(registration.name.0.clone()));
            },
            CounterStyle(ref rule) if !is_generic_change => {
                let name = rule.read_with(guard).name().0.clone();
                self.sarko_global_rules.push(SarkoGlobalRule::CounterStyle(name));
            },
            CounterStyle(..) | Property(..) | FontFeatureValues(..) | FontPaletteValues(..) => {
                debug!(" > Found unsupported rule, marking the whole subtree invalid.");
                self.invalidate_fully();
            },
            Scope(..) => {
                // Addition/removal of @scope requires re-evaluation of scope proximity to properly
                // figure out the styling order.
                self.invalidate_fully();
            },
            PositionTry(..) => {
                // @position-try changes doesn't change style-time information (only layout
                // information) and is handled by invalidate_position_try. So do nothing.
            },
            ViewTransition(..) => {
                // @view-transition doesn't affect element styles.
            },
            CustomMedia(..) => {
                // @custom-media might be referenced by other rules which we can't get a hand on in
                // here, so we don't know which elements are affected.
                //
                // TODO: Maybe track referenced custom-media rules like we do for @keyframe?
                self.invalidate_fully();
            },
        }
    }
}

/// Invalidates for any absolutely positioned element that references the given @position-try fallback names.
pub fn invalidate_position_try<E>(
    element: E,
    changed_names: &PrecomputedHashSet<Atom>,
    invalidate_self: &mut impl FnMut(E, &mut ElementData),
    invalidated_descendants: &mut impl FnMut(E),
) -> bool
where
    E: TElement,
{
    debug_assert!(
        !changed_names.is_empty(),
        "Don't call me if there's nothing to do"
    );
    let mut data = match element.mutate_data() {
        Some(data) => data,
        None => return false,
    };

    let mut self_invalid = false;
    let style = data.styles.primary();
    if style.get_box().get_position().is_absolutely_positioned() {
        let fallbacks = style.get_position_try_fallbacks();
        let referenced = fallbacks.value.0.iter().any(|f| match f {
            PositionTryFallbacksItem::IdentAndOrTactic(ident_or_tactic) => {
                changed_names.contains(&ident_or_tactic.ident.0)
            },
            PositionTryFallbacksItem::PositionArea(..) => false,
        });

        if referenced {
            self_invalid = true;
            invalidate_self(element, &mut data);
        }
    }
    let mut any_children_invalid = false;
    for child in element.traversal_children() {
        let Some(e) = child.as_element() else {
            continue;
        };
        any_children_invalid |=
            invalidate_position_try(e, changed_names, invalidate_self, invalidated_descendants);
    }
    if any_children_invalid {
        invalidated_descendants(element);
    }
    self_invalid || any_children_invalid
}

/// sarko patch: a global at-rule whose insertion invalidates only if it changes what is in
/// effect for its name (see `StylesheetInvalidationSet::sarko_global_rules`).
#[derive(Debug, MallocSizeOf)]
pub enum SarkoGlobalRule {
    /// An @property rule's custom property name.
    Property(Atom),
    /// An @counter-style rule's name.
    CounterStyle(Atom),
}
