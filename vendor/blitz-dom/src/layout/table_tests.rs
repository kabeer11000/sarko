//! Tests of table column limits, spanning cell widths and geometry next to vertical text.

use super::counter_style::tests::{doc_with, elements};
use crate::node::SpecialElementData;
use crate::{BaseDocument, NodeId};

fn all(doc: &BaseDocument, tag: &str) -> Vec<NodeId> {
    let mut ids = Vec::new();
    elements(doc, doc.root_node().id, &mut ids);
    ids.retain(|id| doc.nodes[*id].element_data().is_some_and(|e| &*e.name.local == tag));
    ids
}

/// (columns, rows) of the collapsed borders of the first table
fn edges(doc: &BaseDocument) -> Option<(usize, usize)> {
    match &doc.nodes[all(doc, "table")[0]].element_data()?.special_data {
        SpecialElementData::TableRoot(table) => table.collapsed.as_ref().map(|b| (b.columns, b.rows)),
        _ => None,
    }
}

fn width(doc: &BaseDocument, id: NodeId) -> f64 {
    doc.get_client_bounding_rect(id).unwrap().width
}

const COLLAPSE: &str = "table { border-collapse: collapse } td { border: 1px solid; padding: 0 } col { width: 1px }";

#[test]
fn column_spans_are_limited() {
    let rows = "<tr><td>a</td></tr>".repeat(3);
    let doc = doc_with(COLLAPSE, &format!("<table><col span=65535></col>{rows}</table>"));
    assert_eq!(edges(&doc), Some((1000, 3)));
    let cols = "<col span=1000></col>".repeat(12);
    let doc = doc_with(COLLAPSE, &format!("<table>{cols}{rows}</table>"));
    assert_eq!(edges(&doc), Some((10_000, 3)));
    // Too many edges to resolve: the cells keep their own borders
    let rows = "<tr><td>a</td></tr>".repeat(200);
    let doc = doc_with(COLLAPSE, &format!("<table>{cols}{rows}</table>"));
    assert_eq!(edges(&doc), None);
    assert_eq!(doc.nodes[all(&doc, "td")[0]].final_layout().border.left, 1.0);
}

#[test]
fn cells_past_the_last_column() {
    // 66 * 1000 columns: past u16
    let cells = "<td colspan=1000>a</td>".repeat(66);
    let doc = doc_with(COLLAPSE, &format!("<table><tr>{cells}</tr><tr><td>b</td><td rowspan=0>c</td></tr></table>"));
    assert_eq!(edges(&doc), Some((10_000, 2)));
}

#[test]
fn spanning_cell_widths_shrink_with_the_table() {
    // An HTML email in a 400px view: the 600px cell must not push the table out
    let css = "body { margin: 0 } table { border-spacing: 0 } td { padding: 0 }";
    let html = "<table style='width: 100%'><tr><td>a</td><td>b</td></tr><tr><td colspan=2 style='width: 600px; padding: 20px'>c</td></tr></table>";
    let doc = doc_with(css, html);
    assert_eq!(width(&doc, all(&doc, "table")[0]), 400.0);
    // Nor a cell of one column
    let doc = doc_with(css, "<table style='width: 100%'><tr><td style='width: 600px'>a</td><td style='min-width: 90px'>b</td></tr></table>");
    let cells = all(&doc, "td");
    assert_eq!((width(&doc, cells[0]), width(&doc, cells[1])), (310.0, 90.0));
    // With room it gets its width, padding included, shared by its columns
    let html = "<table><tr><td>a</td><td>b</td></tr><tr><td colspan=2 style='width: 200px; padding: 0 20px'>c</td></tr></table>";
    let doc = doc_with(css, html);
    let cells = all(&doc, "td");
    assert_eq!((width(&doc, cells[0]), width(&doc, cells[2])), (120.0, 240.0));
    // A column with a width keeps it
    let html = "<table><tr><td style='width: 50px'>a</td><td>b</td></tr><tr><td colspan=2 style='width: 200px'>c</td></tr></table>";
    let doc = doc_with(css, html);
    let cells = all(&doc, "td");
    assert_eq!((width(&doc, cells[0]), width(&doc, cells[1])), (50.0, 150.0));
}

/// One vertical box switches the document to physicalised layout; boxes in columns elsewhere
/// keep their place.
#[test]
fn vertical_text_leaves_columns_alone() {
    let css = "body { margin: 0 } .c { columns: 2; column-gap: 0; column-fill: auto; height: 50px } p { margin: 0; height: 50px } i { writing-mode: vertical-rl; display: block; width: 20px; height: 20px }";
    let page = |vertical: &str| {
        let doc = doc_with(css, &format!("<div class=c><p>a</p><p><b>b</b></p></div>{vertical}"));
        let p = doc.get_client_bounding_rect(all(&doc, "p")[1]).unwrap();
        let b = doc.inline_fragment_rects(all(&doc, "b")[0]).unwrap().next().unwrap();
        (p.x, p.y, b.x, b.y)
    };
    let plain = page("");
    assert_eq!((plain.0, plain.1), (200.0, 0.0));
    assert!(plain.2 >= 200.0);
    assert_eq!(page("<i>x</i>"), plain);
}
