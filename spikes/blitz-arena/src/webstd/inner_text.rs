//! HTMLElement.innerText getter (HTML 3.2.7, "rendered text collection steps") from Blitz's
//! computed styles: display:none subtrees and non-visible text are left out, white space
//! collapses as CSS lays it out, blocks and paragraphs add required line breaks, <br> is a line
//! feed, table cells and rows add tabs and line feeds. An element that is not being rendered
//! answers its descendant text content.
//!
//! Op 1210 innerText(node) (recaptcha stream, ops 1210..=1219). Bot checks compare innerText
//! with textContent (script and style text, hidden text); it was an alias of textContent.
//! ponytail: white space at line starts/ends is trimmed around required breaks only (not at
//! soft wraps, which layout would also trim; innerText ignores soft wraps anyway); select/option
//! and form controls are walked as plain elements.

use super::{fresh, node, root};
use crate::engine::Root;
use crate::js::{Arg, Ret};
use blitz_dom::{BaseDocument, CopyStyleGetters, Node, NodeData, NodeId};
use style::computed_values::visibility::T as Visibility;
use style::computed_values::white_space_collapse::T as WhiteSpaceCollapse;
use style::values::computed::Display;
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use style::values::specified::text::TextTransformCase;

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    match op {
        1210 => {
            let doc: &mut BaseDocument = &mut root(p).doc;
            fresh(doc);
            match node(doc, a.first().unwrap_or(&none)) {
                Some(id) => Ret::Str(inner_text(doc, id)),
                None => Ret::Str(String::new()),
            }
        }
        _ => Ret::Throw(format!("unknown innerText op {op}")),
    }
}

enum Item {
    /// Text and how its white space behaves (CSS white-space-collapse).
    Text(String, Space),
    /// A replaced inline box (image, form control): white space around it stays.
    Atom,
    /// The edges of an atomic inline box (inline-block, inline-flex, ...): its own line, with
    /// the white space around it kept.
    Open,
    Close,
    /// A required line break count.
    Break(u8),
}

#[derive(Clone, Copy, PartialEq)]
enum Space {
    Preserve,
    Collapse,
    /// pre-line: spaces and tabs collapse, line feeds stay.
    Breaks,
}

fn display(n: &Node) -> Option<Display> {
    n.primary_styles().map(|s| s.clone_display())
}

/// Being rendered: the element and its ancestors have computed styles and none is display:none.
fn rendered(doc: &BaseDocument, id: NodeId) -> bool {
    let mut cur = doc.get_node(id);
    while let Some(n) = cur {
        if n.is_element() && display(n).is_none_or(|d| d == Display::None) {
            return false;
        }
        cur = n.parent.and_then(|p| doc.get_node(p));
    }
    true
}

pub fn inner_text(doc: &BaseDocument, id: NodeId) -> String {
    let Some(n) = doc.get_node(id) else { return String::new() };
    if !rendered(doc, id) {
        return n.text_content();
    }
    let mut items = Vec::new();
    for &c in n.children.iter() {
        collect(doc, c, &mut items);
    }
    join(items)
}

fn is_element(n: &Node, name: &str) -> bool {
    n.element_data().is_some_and(|e| &*e.name.local == name)
}

/// The next element sibling with a display of `d` (a later cell of the row, a later row).
fn has_later(doc: &BaseDocument, n: &Node, d: Display) -> bool {
    let Some(parent) = n.parent.and_then(|p| doc.get_node(p)) else { return false };
    let at = parent.children.iter().position(|&c| c == n.id).unwrap_or(usize::MAX);
    parent.children.iter().skip(at.saturating_add(1)).filter_map(|&c| doc.get_node(c)).any(|s| display(s) == Some(d))
}

fn collect(doc: &BaseDocument, id: NodeId, out: &mut Vec<Item>) {
    let Some(n) = doc.get_node(id) else { return };
    match &n.data {
        NodeData::Text(t) => {
            // A text node takes its styles from its parent element.
            let Some(s) = n.parent.and_then(|p| doc.get_node(p)).and_then(|p| p.primary_styles()) else { return };
            if s.clone_visibility() != Visibility::Visible {
                return;
            }
            let text = match s.clone_text_transform().case() {
                TextTransformCase::Uppercase => t.content.to_uppercase(),
                TextTransformCase::Lowercase => t.content.to_lowercase(),
                _ => t.content.clone(),
            };
            let space = match s.clone_white_space_collapse() {
                WhiteSpaceCollapse::Collapse => Space::Collapse,
                WhiteSpaceCollapse::PreserveBreaks => Space::Breaks,
                _ => Space::Preserve,
            };
            out.push(Item::Text(text, space));
        }
        NodeData::Element(_) => {
            let Some(d) = display(n) else { return };
            if d == Display::None {
                return; // nothing below a display:none box is rendered
            }
            let (p, block) = (is_element(n, "p"), d.outside() == DisplayOutside::Block || d == Display::TableCaption);
            let lines = if p { 2 } else if block && d != Display::TableCell && d != Display::TableRow { 1 } else { 0 };
            if lines > 0 {
                out.push(Item::Break(lines));
            }
            if is_element(n, "br") {
                let visible = n.primary_styles().is_some_and(|s| s.clone_visibility() == Visibility::Visible);
                if visible {
                    out.push(Item::Text("\n".into(), Space::Preserve));
                }
            }
            if !block && ["img", "input", "canvas", "video", "iframe"].iter().any(|t| is_element(n, t)) {
                out.push(Item::Atom);
            }
            let atomic = d.outside() == DisplayOutside::Inline && d.inside() != DisplayInside::Flow;
            if atomic {
                out.push(Item::Open);
            }
            for &c in n.children.iter() {
                collect(doc, c, out);
            }
            if atomic {
                out.push(Item::Close);
            }
            if d == Display::TableCell && has_later(doc, n, Display::TableCell) {
                out.push(Item::Text("\t".into(), Space::Preserve));
            }
            if d == Display::TableRow && (has_later(doc, n, Display::TableRow) || n.parent.and_then(|p| doc.get_node(p)).is_some_and(|g| has_later(doc, g, Display::TableRowGroup))) {
                out.push(Item::Text("\n".into(), Space::Preserve));
            }
            if lines > 0 {
                out.push(Item::Break(lines));
            }
        }
        _ => {}
    }
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

/// Collapse white space as layout does, then the innerText join: required line breaks at the
/// edges dropped, runs of them replaced by that many line feeds (the largest count).
fn join(items: Vec<Item>) -> String {
    let mut out = String::new();
    let mut pending: u8 = 0; // required line breaks waiting for following text
    let mut space = false; // a collapsible space waiting (dropped at a break or the end)
    let mut atom = false; // the last thing was a replaced box
    let mut start = false; // at the start of an atomic inline box: spaces collapse away
    for it in items {
        match it {
            Item::Atom => {
                if pending > 0 {
                    out.extend(std::iter::repeat_n('\n', pending as usize));
                    pending = 0;
                } else if space {
                    out.push(' ');
                }
                space = false;
                atom = true;
            }
            Item::Open => {
                if space && pending == 0 {
                    out.push(' ');
                }
                space = false;
                atom = false;
                start = true;
            }
            Item::Close => {
                space = false;
                atom = true;
                start = false;
            }
            Item::Break(k) => {
                if !out.is_empty() {
                    pending = pending.max(k);
                }
                space = false;
                atom = false;
            }
            Item::Text(t, mode) => {
                for c in t.chars() {
                    let ws = mode != Space::Preserve && is_space(c) && !(mode == Space::Breaks && c == '\n');
                    if ws {
                        // Leading space of a line (after a break or at the start) collapses away.
                        if !start && (atom || !out.is_empty() && pending == 0 && !out.ends_with('\n')) {
                            space = true;
                        }
                        continue;
                    }
                    if pending > 0 {
                        out.extend(std::iter::repeat_n('\n', pending as usize));
                        pending = 0;
                    } else if space && c != '\n' {
                        // A collapsible space before a forced line break (a <br>, a preserved
                        // line feed) hangs at the line end and is removed (CSS Text 4.1.3).
                        out.push(' ');
                    }
                    space = false;
                    atom = false;
                    start = false;
                    out.push(c);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Item, Space, join};

    #[test]
    fn joins_like_browsers() {
        let t = |s: &str| Item::Text(s.into(), Space::Collapse);
        // <div> a </div><div>  b  c </div>
        assert_eq!(join(vec![Item::Break(1), t(" a "), Item::Break(1), Item::Break(1), t("  b  c "), Item::Break(1)]), "a\nb c");
        // <p>x</p><p>y</p> and a leading break dropped
        assert_eq!(join(vec![Item::Break(2), t("x"), Item::Break(2), Item::Break(2), t("y"), Item::Break(2)]), "x\n\ny");
        // inline runs collapse across text nodes; preserved text keeps its spaces
        assert_eq!(join(vec![t("a "), t(" b"), Item::Text("  pre  ".into(), Space::Preserve)]), "a b  pre  ");
        // pre-line, and white space kept around a replaced box
        assert_eq!(join(vec![Item::Text("  a  \n  b".into(), Space::Breaks)]), "a\nb");
        assert_eq!(join(vec![Item::Atom, t(" a "), Item::Atom, t(" b")]), " a  b");
        // a <br> line feed
        assert_eq!(join(vec![t("a"), Item::Text("\n".into(), Space::Preserve), t(" b")]), "a\nb");
        // an empty inline-block keeps both spaces; a filled one trims its own
        assert_eq!(join(vec![t("abc "), Item::Open, Item::Close, t(" def")]), "abc  def");
        assert_eq!(join(vec![t("abc "), Item::Open, t(" def "), Item::Close, t(" ghi")]), "abc def ghi");
        assert_eq!(join(vec![t("123"), Item::Open, t(" abc "), Item::Close, t("def")]), "123abcdef");
        // white space before a <br> is invisible
        assert_eq!(join(vec![t("a \n"), Item::Text("\n".into(), Space::Preserve), t("b")]), "a\nb");
    }
}
