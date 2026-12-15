//! sarko patch: `placeholder` text for `<input>` and `<textarea>`.
//!
//! The text is laid out once when the editor is (re)built, in the input's own font, and painted
//! by blitz-paint while the editor is empty. Its colour is the lazily computed `::placeholder`
//! style (author rules, else the UA rule in default.css).
//! ponytail: one layout at build-time scale; a zoom change keeps the old scale until the input
//! is rebuilt, and the placeholder never wraps (textarea placeholders stay on one line).

use blitz_traits::node_id::NodeId;
use markup5ever::local_name;
use parley_web::{CaseTransform, InlineBuilder};
use style::{
    selector_parser::PseudoElement, shared_lock::StylesheetGuards, stylist::RuleInclusion,
};

use stylo_taffy::CopyStyleGetters;

use style::servo_arc::Arc as ServoArc;

use crate::{BaseDocument, stylo::BlitzNode, text::parley::stylo_to_parley};

pub(crate) fn build(
    doc: &mut BaseDocument,
    id: NodeId,
) -> Option<(Box<parley::Layout<crate::text::parley::TextBrush>>, style::color::AbsoluteColor)> {
    let node = &doc.nodes[id];
    let text = node.attr(local_name!("placeholder")).filter(|t| !t.is_empty())?;
    // Line breaks in the attribute are stripped for single-line inputs and kept for textareas;
    // the layout never wraps, so both read as one line here.
    let text = text.replace(['\r', '\n'], " ");
    let style = ServoArc::clone(&*node.primary_styles()?);

    let color = {
        let guard = doc.guard.read();
        let guards = StylesheetGuards::same(&guard);
        doc.stylist
            .lazily_compute_pseudo_element_style(
                &guards,
                BlitzNode(node),
                &PseudoElement::Placeholder,
                RuleInclusion::All,
                &style,
                false,
                None,
            )
            .map_or_else(|| style.clone_color(), |s| s.clone_color())
    };

    let layout = line(doc, id, &style, &text);
    Some((Box::new(layout), color))
}

/// `text` laid out on one unwrapped line in the style of element `id` (also used for the
/// label of drop-down `<select>` boxes, layout/select.rs).
pub(crate) fn line(
    doc: &mut BaseDocument,
    id: NodeId,
    style: &style::properties::ComputedValues,
    text: &str,
) -> parley::Layout<crate::text::parley::TextBrush> {
    let parley_style = stylo_to_parley::style(id, style);
    let mut font_ctx = doc.font_ctx.lock().unwrap();
    let runs = doc
        .layout_ctx
        .style_run_builder(&mut font_ctx, doc.viewport.scale(), true);
    let mut builder = InlineBuilder::new(
        runs,
        &mut doc.inline_scratch,
        parley_style,
        CaseTransform::NONE,
        String::new(),
    );
    builder.push_generated_text(id, text);
    let mut layout = parley::Layout::new();
    builder.build_into(&mut layout);
    layout.break_all_lines(None);
    layout
}
