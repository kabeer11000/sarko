//! sarko patch: inline box edges (parley InlineBoxKind, parley_web `push_edge`): white space
//! collapsing around them and line breaking as if they were not there.

use parley::{FontContext, InlineBox, Layout, LayoutContext, TextStyle, WhiteSpaceCollapse};
use parley_web::{CaseTransform, InlineBuilder, InlineBuilderScratch};

fn build(f: impl FnOnce(&mut InlineBuilder<'_, (), u32>)) -> (String, Layout<()>) {
    let mut font_cx = FontContext::new();
    let mut layout_cx = LayoutContext::new();
    let mut scratch = InlineBuilderScratch::default();
    let runs = layout_cx.style_run_builder(&mut font_cx, 1.0, true);
    let mut builder =
        InlineBuilder::new(runs, &mut scratch, normal(), CaseTransform::NONE, String::new());
    f(&mut builder);
    let mut layout = Layout::new();
    let (text, _) = builder.build_into(&mut layout);
    (text, layout)
}

fn normal() -> TextStyle<'static, 'static, ()> {
    TextStyle {
        white_space_collapse: WhiteSpaceCollapse::Collapse,
        ..TextStyle::default()
    }
}

fn inline_box(id: u64) -> InlineBox {
    InlineBox {
        id,
        index: 0,
        width: 1.0,
        height: 1.0,
        baseline: None,
        vertical_align: Default::default(),
        kind: Default::default(),
    }
}

/// An inline box edge (margin, border, padding) of kind `kind`, `width` wide.
fn edge(id: u64, kind: parley::InlineBoxKind, width: f32) -> InlineBox {
    InlineBox {
        width,
        height: 0.0,
        kind,
        ..inline_box(id)
    }
}

#[test]
fn white_space_collapses_across_edges() {
    use parley::InlineBoxKind::{EndEdge, StartEdge};
    const E: char = '\u{FFFC}';
    // `a <span> b </span> c`, the span with padding: the space before the start edge stays
    // outside, the one before the end edge moves after it, and the others collapse away.
    let (text, _) = build(|b| {
        b.push_text(1, "a ");
        b.push_span(normal(), CaseTransform::NONE);
        b.push_edge(edge(9, StartEdge, 5.0));
        b.push_text(2, " b ");
        b.push_edge(edge(9, EndEdge, 5.0));
        b.pop_span();
        b.push_text(3, " c ");
    });
    assert_eq!(text, format!("a {E}b{E} c"));
    // At the start of the text, white space after an edge is removed.
    let (text, _) = build(|b| {
        b.push_span(normal(), CaseTransform::NONE);
        b.push_edge(edge(9, StartEdge, 5.0));
        b.push_text(2, "  b");
        b.pop_span();
    });
    assert_eq!(text, format!("{E}b"));
}

#[test]
fn edges_do_not_break_words() {
    use parley::InlineBoxKind::{EndEdge, StartEdge};
    // `ab<span>cd</span>ef` with padding on the span is one word: its min-content width is
    // the whole line.
    let (_, mut layout) = build(|b| {
        b.push_text(1, "ab");
        b.push_span(normal(), CaseTransform::NONE);
        b.push_edge(edge(9, StartEdge, 5.0));
        b.push_text(2, "cd");
        b.push_edge(edge(9, EndEdge, 5.0));
        b.pop_span();
        b.push_text(3, "ef gh");
    });
    let widths = layout.calculate_content_widths();
    layout.break_all_lines(Some(widths.min));
    assert_eq!(layout.len(), 2, "breaks only at the space");
}

