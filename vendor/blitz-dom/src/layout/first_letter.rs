//! sarko patch: `::first-letter` (CSS Pseudo 4 section 3.2, CSS 2.1 section 5.12.2).
//!
//! When an inline formatting context holds the first formatted line of a block container that
//! has a `::first-letter` style, construction gives the context root a pseudo-element box: an
//! anonymous element styled by the pseudo-element (so floats, borders, backgrounds and line
//! height work as they do for `::before`) holding a text node with the letter. The inline
//! builder lays it out in place of the first `len` bytes of the source text node.
//!
//! The box belongs to the context root (`ElementData::first_letter`): it is dropped when the root
//! is reconstructed or removed and made again by the next construction, so there is no update
//! path to keep in sync. A changed `::first-letter` style reconstructs its element
//! (stylo/traversal.rs).
//!
//! ponytail: the letter's text node is not in the DOM, and offsets into the source text node map
//! from `len` on (a caret inside the letter lands at the start of the rest). Nested `::first-letter`
//! styles (an ancestor's and a descendant's both applying) use the nearest one only.

use blitz_traits::node_id::NodeId;
use stylo_taffy::CopyStyleGetters;
use icu_properties::{
    CodePointMapData,
    props::{GeneralCategory, GeneralCategoryGroup},
};
use markup5ever::local_name;
use style::{
    context::CascadeInputs,
    properties::ComputedValues,
    selector_parser::PseudoElement,
    servo_arc::Arc,
    shared_lock::StylesheetGuards,
    values::{
        computed::{Display, Float},
        specified::box_::{DisplayInside, DisplayOutside},
    },
};

use super::damage::ALL_DAMAGE;
use super::replaced::is_inline_box_element;
use crate::node::{FirstLetter, NodeFlags};
use crate::stylo::BlitzNode;
use crate::{BaseDocument, ElementData, Node, NodeData, NodeTree, qual_name};

/// Make the `::first-letter` box of the inline formatting context rooted at `root`, if it has
/// one. The caller has dropped the previous one ([`drop_first_letter`]) and flushed the
/// `::before`/`::after` boxes of its content.
pub(crate) fn make_first_letter(doc: &mut BaseDocument, root: NodeId) -> Option<FirstLetter> {
    let owner = owner(&doc.nodes, root)?;
    let pseudo = first_letter_style(&doc.nodes[owner])?;
    if !PseudoElement::FirstLetter.should_exist(&pseudo) {
        return None;
    }
    let (text, len) = match walk_children(&doc.nodes, root) {
        Step::Found(text, len) => (text, len),
        Step::Skip | Step::Stop => return None,
    };
    let parent = doc.nodes[text].parent?;

    // The pseudo-element inherits from the box that holds the letter (e.g. a `<span>` or the
    // `::before` it starts), which stylo's eager style (computed against `owner`) does not know.
    let style = if parent == owner {
        pseudo
    } else {
        let parent_style = doc.nodes[parent].primary_styles()?.clone();
        let read_guard = doc.guard.read();
        let guards = StylesheetGuards::same(&read_guard);
        doc.stylist.compute_pseudo_element_style_with_inputs::<BlitzNode>(
            CascadeInputs::new_from_style(&pseudo),
            &PseudoElement::FirstLetter,
            &guards,
            Some(&parent_style),
            None,
        )
    };

    let pe = make_pseudo_box(doc, parent, root, style);
    let letter = doc.nodes[text].text_data()?.content[..len].to_owned();
    let letter = doc.create_text_node(&letter);
    doc.nodes[letter].parent = Some(pe);
    if doc.nodes[pe].flags.contains(NodeFlags::IS_IN_DOCUMENT) {
        doc.nodes[letter].flags.insert(NodeFlags::IS_IN_DOCUMENT);
    }
    doc.nodes[pe].children.push(letter);
    doc.pending_style_image_nodes.push(pe);

    let first_letter = FirstLetter {
        pe,
        text,
        len: len as u32,
    };
    doc.nodes[root].element_data_mut()?.first_letter = Some(Box::new(first_letter));
    Some(first_letter)
}

/// A pseudo-element box styled `style` that no children list holds; its owner frees it.
/// `parent` is what it inherits and is painted under; `anchor` says whether it is in the document.
pub(super) fn make_pseudo_box(doc: &mut BaseDocument, parent: NodeId, anchor: NodeId, style: Arc<ComputedValues>) -> NodeId {
    let pe = doc.create_node(NodeData::AnonymousBlock(Box::new(ElementData::new(
        qual_name!("div", html),
        Vec::new(),
    ))));
    let in_document = doc.nodes[anchor].flags.contains(NodeFlags::IS_IN_DOCUMENT);
    let node = &mut doc.nodes[pe];
    node.parent = Some(parent);
    if in_document {
        node.flags.insert(NodeFlags::IS_IN_DOCUMENT);
    }
    node.record_out_of_flow(&style);
    let mut element_data = style::data::ElementData::default();
    element_data.styles.primary = Some(style);
    element_data.set_restyled();
    element_data.damage = ALL_DAMAGE;
    *node.stylo_element_data_mut().ensure_init_mut() = element_data;
    pe
}

/// Drop the `::first-letter` box of `node` (an inline formatting context root), if any.
pub(crate) fn drop_first_letter(doc: &mut BaseDocument, node: NodeId) {
    let first_letter = doc
        .nodes
        .get_mut(node)
        .and_then(Node::element_data_mut)
        .and_then(|el| el.first_letter.take());
    if let Some(first_letter) = first_letter {
        free_first_letter(doc, &first_letter);
    }
}

/// Remove the box `first_letter` (not linked into any children list) and its text from the slab.
pub(crate) fn free_first_letter(doc: &mut BaseDocument, first_letter: &FirstLetter) {
    if let Some(pe) = doc.remove_node_from_tree(first_letter.pe) {
        for &child in &pe.children {
            doc.remove_node_from_tree(child);
        }
    }
}

fn first_letter_style(node: &Node) -> Option<Arc<ComputedValues>> {
    node.try_stylo_element_data()?
        .get()?
        .styles
        .pseudos
        .get(&PseudoElement::FirstLetter)
        .cloned()
}

/// The element whose `::first-letter` applies to the first line of the context rooted at `root`:
/// the root itself or the nearest block container ancestor whose first formatted line it starts.
fn owner(nodes: &NodeTree, root: NodeId) -> Option<NodeId> {
    let mut id = root;
    loop {
        let node = &nodes[id];
        if !node.is_anonymous() && is_block_container(node) && has_first_letter_style(node) {
            return Some(id);
        }
        let parent = node.parent?;
        if !is_block_container(&nodes[parent]) || !starts_first_line(nodes, parent, id) {
            return None;
        }
        id = parent;
    }
}

fn has_first_letter_style(node: &Node) -> bool {
    node.try_stylo_element_data()
        .and_then(|data| data.get())
        .is_some_and(|data| data.styles.pseudos.get(&PseudoElement::FirstLetter).is_some())
}

/// Block containers (not flex, grid or table boxes, nor inline boxes) have a first letter.
fn is_block_container(node: &Node) -> bool {
    let Some(display) = node.display_style() else {
        return false;
    };
    match display.inside() {
        DisplayInside::Flow => display.outside() != DisplayOutside::Inline,
        DisplayInside::FlowRoot | DisplayInside::TableCell => true,
        _ => false,
    }
}

/// Whether the in-flow block-level box `id` (a child or anonymous block of `parent`) comes first
/// among `parent`'s in-flow content, so `parent`'s first formatted line is inside it.
fn starts_first_line(nodes: &NodeTree, parent: NodeId, id: NodeId) -> bool {
    let node = &nodes[id];
    if node.display_style().is_none_or(|d| d.outside() != DisplayOutside::Block) || out_of_flow(node)
    {
        return false;
    }
    let parent = &nodes[parent];
    // An anonymous block starts where its first child does.
    let first = match node.is_anonymous() && parent.before() != Some(id) {
        true => match node.children.first() {
            Some(&first) => first,
            None => return false,
        },
        false => id,
    };
    if parent.before() == Some(first) {
        return true;
    }
    if parent.before().is_some_and(|before| !skippable(&nodes[before])) {
        return false;
    }
    for &child in &parent.children {
        if child == first {
            return true;
        }
        if !skippable(&nodes[child]) {
            return false;
        }
    }
    parent.after() == Some(first)
}

/// Content that does not start a line: collapsible white space, comments, boxes out of flow.
fn skippable(node: &Node) -> bool {
    match &node.data {
        NodeData::Text(text) => text.content.chars().all(|c| c.is_ascii_whitespace()),
        NodeData::Comment { .. } => true,
        NodeData::Element(_) | NodeData::AnonymousBlock(_) => {
            node.display_style().is_none_or(|d| d.is_none()) || out_of_flow(node)
        }
        _ => false,
    }
}

fn out_of_flow(node: &Node) -> bool {
    node.primary_styles().is_some_and(|style| {
        style.clone_position().is_absolutely_positioned() || style.clone_float() != Float::None
    })
}

enum Step {
    /// The text node and the byte length of its first letter.
    Found(NodeId, usize),
    /// Nothing that starts a line: keep looking.
    Skip,
    /// The line starts with something that is not a letter: no first letter.
    Stop,
}

fn walk_children(nodes: &NodeTree, id: NodeId) -> Step {
    let node = &nodes[id];
    let children = node.children.iter().copied();
    for child in node.before().into_iter().chain(children).chain(node.after()) {
        match walk(nodes, child) {
            Step::Skip => {}
            step => return step,
        }
    }
    Step::Skip
}

fn walk(nodes: &NodeTree, id: NodeId) -> Step {
    let node = &nodes[id];
    match &node.data {
        NodeData::Text(text) => match letter_len(&text.content) {
            0 if text.content.chars().all(char::is_whitespace) => Step::Skip,
            0 => Step::Stop,
            len => Step::Found(id, len),
        },
        NodeData::Element(el) | NodeData::AnonymousBlock(el) => {
            let display = node.display_style().unwrap_or(Display::inline());
            if display.is_none() || out_of_flow(node) {
                return Step::Skip;
            }
            let transparent = match (display.outside(), display.inside()) {
                (DisplayOutside::None, DisplayInside::Contents) => true,
                (DisplayOutside::Inline, DisplayInside::Flow) => {
                    !is_inline_box_element(el) && el.name.local != local_name!("br")
                }
                _ => false,
            };
            match transparent {
                true => walk_children(nodes, id),
                false => Step::Stop,
            }
        }
        NodeData::Comment { .. } => Step::Skip,
        _ => Step::Stop,
    }
}

/// The byte length of the first letter of `text`: leading white space and punctuation, one
/// typographic letter unit (a character and its combining marks), and the punctuation after it.
/// 0 if no letter comes before white space or the end of the text.
fn letter_len(text: &str) -> usize {
    let categories = CodePointMapData::<GeneralCategory>::new();
    // CSS 2.1 and every engine: open, close, initial, final and other punctuation.
    let punctuation = GeneralCategoryGroup::OpenPunctuation
        .union(GeneralCategoryGroup::ClosePunctuation)
        .union(GeneralCategoryGroup::InitialPunctuation)
        .union(GeneralCategoryGroup::FinalPunctuation)
        .union(GeneralCategoryGroup::OtherPunctuation);
    let is_punctuation = |c: char| punctuation.contains(categories.get(c));
    let mut chars = text.char_indices().peekable();
    fn skip(chars: &mut std::iter::Peekable<std::str::CharIndices>, f: &dyn Fn(char) -> bool) {
        while chars.next_if(|&(_, c)| f(c)).is_some() {}
    }
    skip(&mut chars, &char::is_whitespace);
    skip(&mut chars, &is_punctuation);
    match chars.next() {
        Some((_, c)) if !c.is_whitespace() => {}
        _ => return 0,
    }
    skip(&mut chars, &|c| GeneralCategoryGroup::Mark.contains(categories.get(c)));
    skip(&mut chars, &is_punctuation);
    chars.peek().map_or(text.len(), |&(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::letter_len;

    #[test]
    fn first_letter_extent() {
        assert_eq!(letter_len("Test"), 1);
        assert_eq!(letter_len(")T)est"), 3);
        assert_eq!(letter_len("  \u{201C}A\u{201D} b"), 2 + 3 + 1 + 3);
        assert_eq!(letter_len("e\u{301}x"), 3);
        assert_eq!(letter_len("-T"), 1); // dash punctuation is the letter itself
        assert_eq!(letter_len("(( "), 0);
        assert_eq!(letter_len("   "), 0);
        assert_eq!(letter_len("1st"), 1);
    }
}
