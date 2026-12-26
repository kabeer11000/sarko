//! sarko patch: HTML directionality (the `dir` attribute, `dir=auto`, `<bdi>`), read by `:dir()`
//! and by the `direction` hint of auto elements. Computed on demand; the mutator restyles what
//! depends on it.
use markup5ever::{local_name, ns};

use crate::Node;
use crate::node::{ElementData, NodeData};

fn dir_attr(element: &ElementData) -> Option<&str> {
    element.attr(local_name!("dir")).filter(|dir| ["ltr", "rtl", "auto"].iter().any(|k| dir.eq_ignore_ascii_case(k)))
}

/// Whether `element` takes its direction from its content.
pub(crate) fn is_auto(element: &ElementData) -> bool {
    match dir_attr(element) {
        Some(dir) => dir.eq_ignore_ascii_case("auto"),
        None => element.name.ns == ns!(html) && &*element.name.local == "bdi",
    }
}

/// `Some(true)` for right-to-left, `Some(false)` for left-to-right.
pub(crate) fn is_rtl(node: &Node) -> bool {
    let mut current = Some(node);
    while let Some(node) = current {
        if let NodeData::Element(element) = &node.data {
            if is_auto(element) {
                return auto_direction(node).unwrap_or(false);
            }
            if let Some(dir) = dir_attr(element) {
                return dir.eq_ignore_ascii_case("rtl");
            }
            if element.name.local == local_name!("input")
                && element.attr(local_name!("type")).is_some_and(|t| t.eq_ignore_ascii_case("tel"))
            {
                return false;
            }
        }
        current = node.parent_node();
    }
    false
}

/// The direction of the first strong character of an auto element's own content.
fn auto_direction(node: &Node) -> Option<bool> {
    if let NodeData::Element(element) = &node.data {
        let value_types = ["text", "search", "tel", "url", "email", "password", "submit", "reset", "button", "hidden"];
        let is_input = element.name.local == local_name!("input")
            && element.attr(local_name!("type")).is_none_or(|t| value_types.iter().any(|k| t.eq_ignore_ascii_case(k)));
        if is_input || element.name.local == local_name!("textarea") {
            if let Some(text) = element.text_input_data() {
                return first_strong(text.editor.raw_text());
            }
            if is_input {
                return element.attr(local_name!("value")).and_then(first_strong);
            }
        }
    }
    content_direction(node)
}

fn content_direction(node: &Node) -> Option<bool> {
    node.children.iter().find_map(|&id| {
        let child = node.with(id);
        match &child.data {
            NodeData::Text(text) => first_strong(&text.content),
            NodeData::Element(element) => {
                let skipped = dir_attr(element).is_some()
                    || matches!(&*element.name.local, "bdi" | "script" | "style" | "textarea");
                if skipped { None } else { content_direction(child) }
            }
            _ => None,
        }
    })
}

fn first_strong(text: &str) -> Option<bool> {
    use icu_properties::{CodePointMapData, props::BidiClass};
    let classes = CodePointMapData::<BidiClass>::new();
    text.chars().find_map(|c| match classes.get(c) {
        BidiClass::LeftToRight => Some(false),
        BidiClass::RightToLeft | BidiClass::ArabicLetter => Some(true),
        _ => None,
    })
}
