/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! sarko patch: invalidates the styles that queried font metrics (`ex`, `ch`, `cap`, `ic`,
//! `font-size-adjust`, ...), for when a web font finishes loading. Only those computed
//! values can change with the face; recascading the whole document for each loaded font
//! restyled Reddit's ~7600 elements once per font. Modelled on `viewport_units`.

use crate::computed_value_flags::ComputedValueFlags;
use crate::dom::{TElement, TNode};
use crate::invalidation::element::restyle_hints::RestyleHint;

/// Marks every element whose primary or eager pseudo-element style depends on font metrics
/// for recascade. Returns whether any element was invalidated.
pub fn invalidate<E>(root: E) -> bool
where
    E: TElement,
{
    invalidate_recursively(root)
}

fn invalidate_recursively<E>(element: E) -> bool
where
    E: TElement,
{
    let mut data = match element.mutate_data() {
        Some(data) => data,
        None => return false,
    };
    if data.hint.will_recascade_subtree() {
        return false;
    }
    let metrics = ComputedValueFlags::DEPENDS_ON_SELF_FONT_METRICS
        | ComputedValueFlags::DEPENDS_ON_INHERITED_FONT_METRICS;
    let pseudos = data.styles.pseudos.as_optional_array().into_iter().flatten().flatten();
    let uses = data
        .styles
        .get_primary()
        .into_iter()
        .chain(pseudos)
        .any(|style| style.flags.intersects(metrics));
    if uses {
        data.hint.insert(RestyleHint::RECASCADE_SELF);
    }
    drop(data);

    let mut any_children_invalid = false;
    for child in element.traversal_children() {
        if let Some(child) = child.as_element() {
            any_children_invalid |= invalidate_recursively(child);
        }
    }
    if any_children_invalid {
        unsafe { element.set_dirty_descendants() }
    }
    uses || any_children_invalid
}
