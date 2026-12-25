//! sarko patch: anonymous table boxes (CSS 2.2 17.2.1). Table parts with no table get an
//! anonymous table (`construct.rs`); inside a table, row group or row, runs of children that
//! are not allowed there get an anonymous row or cell.

use blitz_traits::node_id::NodeId;
use style::selector_parser::PseudoElement;
use style::values::computed::Display;
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use stylo_taffy::CopyStyleGetters;
use thin_vec::ThinVec;

use crate::BaseDocument;
use crate::node::NodeKind;

use super::construct::{create_anonymous_box, flush_pseudo_elements};
use super::damage::{CONSTRUCT_BOX, CONSTRUCT_DESCENDENT, CONSTRUCT_FC};

/// Whether a box with this `display` only makes sense inside a table
pub(crate) fn is_table_part(display: Display) -> bool {
    display.outside() == DisplayOutside::TableCaption
        || matches!(
            display.inside(),
            DisplayInside::TableCell
                | DisplayInside::TableRow
                | DisplayInside::TableRowGroup
                | DisplayInside::TableHeaderGroup
                | DisplayInside::TableFooterGroup
                | DisplayInside::TableColumn
                | DisplayInside::TableColumnGroup
        )
}

/// The `display` inside of the table box whose children are being collected
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TablePart {
    Table,
    RowGroup,
    Row,
}

/// The children of `node_id` (with `::before`/`::after`, looking through `display: contents`)
/// with every run of boxes that does not belong in a `part` wrapped in an anonymous box.
/// Created boxes are recorded in `anonymous`, which the table root owns.
pub(crate) fn table_children(
    doc: &mut BaseDocument,
    node_id: NodeId,
    part: TablePart,
    anonymous: &mut ThinVec<NodeId>,
) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut run = None;
    collect(doc, node_id, part, anonymous, &mut out, &mut run);
    out
}

fn collect(
    doc: &mut BaseDocument,
    node_id: NodeId,
    part: TablePart,
    anonymous: &mut ThinVec<NodeId>,
    out: &mut Vec<NodeId>,
    run: &mut Option<NodeId>,
) {
    // Rows and row groups are never constructed, so their pseudo-elements are made here
    if !doc.nodes[node_id].is_anonymous() {
        flush_pseudo_elements(doc, node_id);
    }
    let node = &doc.nodes[node_id];
    let children: Vec<NodeId> = node
        .before()
        .into_iter()
        .chain(node.children.iter().copied())
        .chain(node.after())
        .collect();

    for child_id in children {
        let child = &doc.nodes[child_id];
        if child.data.kind() == NodeKind::Comment {
            continue;
        }
        // White space between table parts is dropped even when `white-space` preserves it
        if child.is_whitespace_node() {
            if let Some(anon_id) = *run {
                doc.nodes[anon_id].children.push(child_id);
            }
            continue;
        }
        let display = child.display_style();
        if display.is_some_and(|d| d.inside() == DisplayInside::Contents) {
            doc.nodes[child_id].remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
            collect(doc, child_id, part, anonymous, out, run);
            continue;
        }
        let belongs = match display {
            None => false, // text
            Some(display) => {
                // `display: none` and out-of-flow boxes do not break up a run
                if display.inside() == DisplayInside::None
                    || child
                        .primary_styles()
                        .is_some_and(|s| s.clone_position().is_absolutely_positioned())
                {
                    out.push(child_id);
                    continue;
                }
                match part {
                    TablePart::Table => {
                        is_table_part(display) && display.inside() != DisplayInside::TableCell
                    }
                    TablePart::RowGroup => display.inside() == DisplayInside::TableRow,
                    TablePart::Row => display.inside() == DisplayInside::TableCell,
                }
            }
        };
        if belongs {
            *run = None;
            out.push(child_id);
            continue;
        }
        let anon_id = *run.get_or_insert_with(|| {
            let pseudo = match part {
                TablePart::Row => PseudoElement::ServoAnonymousTableCell,
                _ => PseudoElement::ServoAnonymousTableRow,
            };
            let anon_id = create_anonymous_box(doc, node_id, pseudo);
            anonymous.push(anon_id);
            out.push(anon_id);
            anon_id
        });
        doc.nodes[anon_id].children.push(child_id);
    }
}
