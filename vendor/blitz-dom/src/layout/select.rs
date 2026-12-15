//! sarko patch: drop-down `<select>` boxes (no `multiple`, `size` <= 1). HTML renders them as
//! a box showing the selected option's label (html.spec.whatwg.org "the select element":
//! rendering); the options themselves stay `display: none`. Without this a select had no
//! in-flow content, so with an auto or percentage height it collapsed to 0 px and showed
//! nothing (icon.kitchen's form fields).
//!
//! Layout: a leaf box whose content is the widest option label (Chrome sizes a menulist to its
//! longest option) plus room for the arrow when `appearance` is not `none`, one line high. The
//! selected label's text layout is kept on the element (`ElementData::select_label`) and painted
//! by blitz-paint, vertically centred in the content box, with the arrow.
//! ponytail: the popup list is not drawn (picking an option needs the keyboard or script).

use blitz_traits::node_id::NodeId;
use markup5ever::local_name;
use style::servo_arc::Arc as ServoArc;
use style::properties::longhands::appearance::computed_value::T as Appearance;
use taffy::{LayoutInput, LayoutOutput, compute_leaf_layout};

use crate::{BaseDocument, node::ElementData};

/// Width of the arrow area of a select with native appearance, in CSS px (Chrome's menulist
/// arrow plus its padding).
pub const ARROW_WIDTH: f32 = 20.0;

/// Start inset of the label of a select with native appearance, in CSS px.
pub const TEXT_INSET: f32 = 4.0;

/// Whether `el` is a `<select>` shown as a drop-down box.
pub(crate) fn is_dropdown(el: &ElementData) -> bool {
    *el.name.local == *"select"
        && !el.has_attr(local_name!("multiple"))
        && el
            .attr(local_name!("size"))
            .and_then(|s| s.trim().parse::<u32>().ok())
            .is_none_or(|n| n <= 1)
}

/// Whether the select is drawn with its native arrow (`appearance` other than `none`).
pub fn has_arrow(style: &style::properties::ComputedValues) -> bool {
    style.get_box().appearance != Appearance::None
}

/// The option elements of `select` in tree order (inside optgroups too).
fn options(doc: &BaseDocument, select: NodeId, out: &mut Vec<NodeId>) {
    for &c in &doc.nodes[select].children {
        let Some(el) = doc.nodes[c].element_data() else { continue };
        match el.name.local.as_ref() {
            "option" => out.push(c),
            "optgroup" => options(doc, c, out),
            _ => {}
        }
    }
}

/// An option's label: its `label` attribute, else its text with white space collapsed.
fn label(doc: &BaseDocument, option: NodeId) -> String {
    let node = &doc.nodes[option];
    if let Some(l) = node.attr(local_name!("label")).filter(|l| !l.is_empty()) {
        return l.to_string();
    }
    node.text_content().split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

/// The option the box shows: the last one with `selected` (the selectedness setting keeps
/// one), else the first that is not disabled.
fn shown(doc: &BaseDocument, opts: &[NodeId]) -> Option<NodeId> {
    let has = |o: NodeId, a| doc.nodes[o].attr(a).is_some();
    opts.iter().rev().copied().find(|&o| has(o, local_name!("selected"))).or_else(|| opts.iter().copied().find(|&o| !has(o, local_name!("disabled"))))
}

/// Lay out the drop-down box `id` (see the module docs).
pub(crate) fn compute(
    doc: &mut BaseDocument,
    id: NodeId,
    inputs: LayoutInput,
    line_height: Option<f32>,
) -> LayoutOutput {
    let Some(style) = doc.nodes[id].primary_styles().map(|s| ServoArc::clone(&*s)) else {
        return LayoutOutput::HIDDEN;
    };
    let mut opts = Vec::new();
    options(doc, id, &mut opts);
    let scale = doc.viewport.scale();
    let selected = shown(doc, &opts);
    let mut widest: f32 = 0.0;
    let mut shown_layout = None;
    for &o in &opts {
        let text = label(doc, o);
        let layout = super::placeholder::line(doc, id, &style, &text);
        widest = widest.max(layout.width() / scale);
        if Some(o) == selected {
            shown_layout = Some(layout);
        }
    }
    let text_height = shown_layout.as_ref().map_or(0.0, |l| l.height() / scale);
    let height = line_height.unwrap_or(text_height).max(text_height);
    let width = widest + if has_arrow(&style) { TEXT_INSET + ARROW_WIDTH } else { 0.0 };
    if inputs.run_mode == taffy::RunMode::PerformLayout {
        if let Some(el) = doc.nodes[id].element_data_mut() {
            el.select_label = shown_layout.map(Box::new);
        }
    }
    let node = &doc.nodes[id];
    compute_leaf_layout(inputs, &node.layout_style(), super::resolve_calc_value, |_known, _available| taffy::Size { width, height })
}
