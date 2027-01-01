#[cfg(feature = "devtools")]
use blitz_traits::devtools::{
    AttributeChanged, CharacterDataChanged, MutationRecord, NodeInserted, NodeRemoved,
};
use blitz_traits::node_id::NodeId;
use markup5ever::{LocalName, ns};
use std::collections::HashSet;
use std::mem;
use std::ops::{Deref, DerefMut, Range};

use crate::layout::damage::ALL_DAMAGE;
use crate::net::{ResourceHandler, StylesheetHandler};
use crate::node::{CanvasData, NodeFlags, SpecialElementData};
use crate::stylo::DeviceChanges;
use crate::util::ImageType;
use crate::{
    Attribute, BaseDocument, Document, ElementData, Node, NodeData, QualName, local_name, qual_name,
};
use blitz_traits::shell::Viewport;
use selectors::matching::ElementSelectorFlags;
use style::Atom;
use style::invalidation::element::restyle_hints::RestyleHint;
use style_dom::ElementState;
use thin_vec::ThinVec;

macro_rules! tag_and_attr {
    ($tag:tt, $attr:tt) => {
        (&local_name!($tag), &local_name!($attr))
    };
}

/// Buffer a mutation record for the document's devtools provider (if any).
/// The record is only built if there is a provider.
macro_rules! devtools {
    ($mutr:expr, $record:expr) => {
        #[cfg(feature = "devtools")]
        if $mutr.doc.devtools_provider.is_some() {
            $mutr.devtools_records.push($record);
        }
    };
}

#[derive(Debug, Clone)]
pub enum AppendTextErr {
    /// The node is not a text node
    NotTextNode,
}

/// Operations that happen almost immediately, but are deferred within a
/// function for borrow-checker reasons.
enum SpecialOp {
    LoadImage(NodeId),
    SourceChanged(NodeId), // sarko patch: a <source> entered a tree
    LoadIframe(NodeId),
    LoadStylesheet(NodeId),
    UnloadStylesheet(NodeId),
    LoadCustomPaintSource(NodeId),
    ProcessButtonInput(NodeId),
    UnloadSubDocument(NodeId),
    #[cfg(feature = "custom-widget")]
    UnloadCustomWidget(NodeId),
}

pub struct DocumentMutator<'doc> {
    /// Document is public as an escape hatch, but users of this API should ideally avoid using it
    /// and prefer exposing additional functionality in DocumentMutator.
    pub doc: &'doc mut BaseDocument,

    eager_op_queue: Vec<SpecialOp>,

    // Tracked nodes for deferred processing when mutations have completed
    title_node: Option<NodeId>,
    style_nodes: HashSet<NodeId>,
    form_nodes: HashSet<NodeId>,

    /// Whether an element/attribute that affect animation status has been seen
    recompute_is_animating: bool,

    /// Whether any mutation that affects rendered output has been performed
    mutations_occurred: bool,

    /// sarko patch: whether anything changed, in or out of the document (BaseDocument::tree_gen)
    touched: bool,

    /// The (latest) node which has been mounted in and had autofocus=true, if any
    #[cfg(feature = "autofocus")]
    node_to_autofocus: Option<NodeId>,

    /// Mutations to report to the document's devtools provider on flush
    #[cfg(feature = "devtools")]
    devtools_records: Vec<MutationRecord>,
}

impl Drop for DocumentMutator<'_> {
    fn drop(&mut self) {
        self.flush(); // Defined at bottom of file
        if self.touched {
            self.doc.tree_gen += 1; // sarko patch: see BaseDocument::tree_gen
        }
        if self.mutations_occurred {
            self.doc.has_changes = true;
            self.doc.change_gen += 1; // sarko patch: see BaseDocument::change_gen
            self.doc.shell_provider.request_redraw();
        }
    }
}

impl DocumentMutator<'_> {
    pub fn new<'doc>(doc: &'doc mut BaseDocument) -> DocumentMutator<'doc> {
        DocumentMutator {
            doc,
            eager_op_queue: Vec::new(),
            title_node: None,
            style_nodes: HashSet::new(),
            form_nodes: HashSet::new(),
            recompute_is_animating: false,
            mutations_occurred: false,
            touched: false, // sarko patch: see BaseDocument::tree_gen
            #[cfg(feature = "autofocus")]
            node_to_autofocus: None,
            #[cfg(feature = "devtools")]
            devtools_records: Vec::new(),
        }
    }

    // Query methods

    pub fn node_has_parent(&self, node_id: NodeId) -> bool {
        self.doc.nodes[node_id].parent.is_some()
    }

    pub fn previous_sibling_id(&self, node_id: NodeId) -> Option<NodeId> {
        self.doc.nodes[node_id].backward(1).map(|node| node.id)
    }

    pub fn next_sibling_id(&self, node_id: NodeId) -> Option<NodeId> {
        self.doc.nodes[node_id].forward(1).map(|node| node.id)
    }

    pub fn parent_id(&self, node_id: NodeId) -> Option<NodeId> {
        self.doc.nodes[node_id].parent
    }

    pub fn last_child_id(&self, node_id: NodeId) -> Option<NodeId> {
        self.doc.nodes[node_id].children.last().copied()
    }

    pub fn child_ids(&self, node_id: NodeId) -> ThinVec<NodeId> {
        self.doc.nodes[node_id].children.clone()
    }

    pub fn element_name(&self, node_id: NodeId) -> Option<&QualName> {
        self.doc.nodes[node_id].element_data().map(|el| &el.name)
    }

    pub fn node_at_path(&self, start_node_id: NodeId, path: &[u8]) -> NodeId {
        let mut current = &self.doc.nodes[start_node_id];
        for i in path {
            let new_id = current.children[*i as usize];
            current = &self.doc.nodes[new_id];
        }
        current.id
    }

    // Node creation methods

    pub fn create_comment_node(&mut self, contents: &str) -> NodeId {
        self.doc.create_node(NodeData::Comment {
            contents: contents.to_string(),
            pi: None,
        })
    }

    // sarko patch: processing instructions.
    pub fn create_pi_node(&mut self, target: &str, data: &str) -> NodeId {
        self.doc.create_node(NodeData::Comment {
            contents: data.to_string(),
            pi: Some(target.to_string()),
        })
    }

    pub fn create_text_node(&mut self, text: &str) -> NodeId {
        self.doc.create_text_node(text)
    }

    pub fn create_element(&mut self, name: QualName, attrs: Vec<Attribute>) -> NodeId {
        // sarko patch: see BaseDocument::sarko_inline_handlers
        self.doc.sarko_inline_handlers |= attrs.iter().any(|a| a.name.ns == ns!() && a.name.local.starts_with("on"));
        let mut data = ElementData::new(name, attrs);
        data.flush_style_attribute(self.doc.guard(), &self.doc.sarko_base.url_extra_data());

        // Stylo data is created by the style traversal (`ensure_data`): Stylo treats an
        // element having data as it having been styled.
        self.doc.create_node(NodeData::Element(Box::new(data)))
    }

    pub fn deep_clone_node(&mut self, node_id: NodeId) -> NodeId {
        self.doc.deep_clone_node(node_id)
    }

    /// Create (or return the existing) "template contents" fragment node for a
    /// `<template>` element. The contents node is detached from the tree (so it
    /// is inert: never styled or rendered) and is exposed to JavaScript as the
    /// template's `content` DocumentFragment.
    pub fn template_contents(&mut self, template_id: NodeId) -> NodeId {
        if let Some(contents_id) = self.try_template_contents(template_id) {
            return contents_id;
        }
        let name = QualName::new(
            None,
            markup5ever::ns!(html),
            markup5ever::LocalName::from("#document-fragment"),
        );
        let contents_id = self.create_element(name, Vec::new());
        if let Some(element) = self
            .doc
            .get_node_mut(template_id)
            .and_then(|node| node.element_data_mut())
        {
            element.template_contents = Some(contents_id);
        }
        contents_id
    }

    /// The "template contents" fragment node of a `<template>` element (if any)
    pub fn try_template_contents(&self, template_id: NodeId) -> Option<NodeId> {
        self.doc
            .get_node(template_id)
            .and_then(|node| node.element_data())
            .and_then(|element| element.template_contents)
    }

    // Node mutation methods

    /// sarko patch: the content of `node_id` changed, so the `dir=auto` elements around it may
    /// have changed direction (stylo/directionality.rs).
    fn sarko_dir_content_changed(&mut self, node_id: NodeId) {
        let mut next = Some(node_id);
        while let Some(id) = next {
            let node = &mut self.doc.nodes[id];
            next = node.parent;
            if let Some(element) = node.element_data_mut()
                && crate::stylo::directionality::is_auto(element)
            {
                element.presentational_hints.take();
                node.set_restyle_hint(RestyleHint::restyle_subtree());
                node.mark_ancestors_dirty();
            }
        }
    }

    /// Set the text of a text or comment node
    pub fn set_node_text(&mut self, node_id: NodeId, value: &str) {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        let node = &mut self.doc.nodes[node_id];

        let text = match node.data {
            NodeData::Text(ref mut text) => text,
            // Comments are not rendered, so changing one doesn't damage anything
            NodeData::Comment { ref mut contents, .. } => {
                if *contents != value {
                    *contents = value.to_string();
                    if node_is_in_document {
                        devtools!(
                            self,
                            MutationRecord::CharacterDataChanged(CharacterDataChanged { node_id })
                        );
                    }
                }
                return;
            }
            // TODO: otherwise this is basically element.textContent which is a bit different - need to parse as html
            _ => return,
        };

        let changed = text.content != value;
        if changed {
            self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen
            text.content.clear();
            text.content.push_str(value);
            node.insert_damage(ALL_DAMAGE);
            if node_is_in_document {
                devtools!(
                    self,
                    MutationRecord::CharacterDataChanged(CharacterDataChanged { node_id })
                );
            }
            // Mark ancestors dirty so the style traversal visits this subtree.
            // Without this, the traversal may skip nodes with pending damage.
            node.mark_ancestors_dirty();
            let parent_id = node.parent;

            // Also insert damage on the parent element, since text content changes
            // affect the parent's layout (text may wrap differently, change size, etc.)
            if let Some(parent_id) = parent_id {
                let parent = &mut self.doc.nodes[parent_id];
                parent.insert_damage(ALL_DAMAGE);
            }

            if let Some(parent_id) = parent_id {
                self.sarko_dir_content_changed(parent_id);
            }
            self.maybe_record_node(parent_id);
        }
    }

    pub fn append_text_to_node(
        &mut self,
        node_id: NodeId,
        text: &str,
    ) -> Result<(), AppendTextErr> {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        let node = &mut self.doc.nodes[node_id];
        node.insert_damage(ALL_DAMAGE);
        node.mark_ancestors_dirty();
        let parent_id = node.parent;
        match node.text_data_mut() {
            Some(data) => {
                data.content += text;
                self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen
                if node_is_in_document {
                    devtools!(
                        self,
                        MutationRecord::CharacterDataChanged(CharacterDataChanged { node_id })
                    );
                }
                if let Some(parent_id) = parent_id {
                    self.doc.nodes[parent_id].insert_damage(ALL_DAMAGE);
                }
                Ok(())
            }
            None => Err(AppendTextErr::NotTextNode),
        }
    }

    pub fn add_attrs_if_missing(&mut self, node_id: NodeId, attrs: Vec<Attribute>) {
        let node = &mut self.doc.nodes[node_id];
        node.insert_damage(ALL_DAMAGE);
        let element_data = node.element_data_mut().expect("Not an element");

        let existing_names = element_data
            .attrs
            .iter()
            .map(|e| e.name.clone())
            .collect::<HashSet<_>>();

        for attr in attrs
            .into_iter()
            .filter(|attr| !existing_names.contains(&attr.name))
        {
            self.set_attribute(node_id, attr.name, &attr.value);
        }
    }

    /// sarko patch: the `value` IDL setter of a text control (HTML value mode "value"): sets
    /// the value and the dirty value flag and leaves the `value` attribute alone; `dirty: false`
    /// is the reset algorithm. Creates the editor if layout has not (yet: `display: none`).
    /// False for an element without an editor (not a text control).
    pub fn set_text_control_value(&mut self, node_id: NodeId, value: &str, dirty: bool) -> bool {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        let Some(element) = self.doc.nodes[node_id].element_data_mut() else {
            return false;
        };
        if element.text_input_data().is_none() {
            let Some(is_multiline) = element.text_control_multiline() else {
                return false;
            };
            element.special_data =
                SpecialElementData::TextInput(crate::node::TextInputData::new(is_multiline));
        }
        let input_data = element.text_input_data_mut().unwrap();
        let changed = input_data.editor.raw_text() != value;
        {
        let font_ctx = &mut self.doc.font_ctx.lock().unwrap();
        input_data.set_text(font_ctx, &mut self.doc.layout_ctx, value);
        if changed {
            // A new value puts the text cursor at its end (HTML value setter).
            input_data.editor.driver(font_ctx, &mut self.doc.layout_ctx).move_to_text_end();
        }
        }
        input_data.dirty = dirty;
        input_data.user_edited = false;
        self.mutations_occurred |= node_is_in_document;
        self.touched = true;
        self.doc.nodes[node_id].mark_ancestors_dirty();
        if changed {
            self.doc.nodes[node_id].insert_damage(ALL_DAMAGE);
            self.sarko_dir_content_changed(node_id);
        }
        true
    }

    pub fn set_attribute(&mut self, node_id: NodeId, name: QualName, value: &str) {
        let local = name.local.clone();
        let base_gen = self.doc.sarko_base_gen;
        self.set_attribute_inner(node_id, name, value);
        if self.doc.sarko_base_gen != base_gen {
            self.doc.sarko_update_base(); // sarko patch: see BaseDocument::sarko_base
        }
        // sarko patch: after every branch below (the class list is parsed there).
        self.doc.refresh_subtree_filter(node_id, &local);
    }

    fn set_attribute_inner(&mut self, node_id: NodeId, name: QualName, value: &str) {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        self.sarko_named_attr(node_id, &name, node_is_in_document);
        // sarko patch: see BaseDocument::sarko_inline_handlers
        self.doc.sarko_inline_handlers |= name.ns == ns!() && name.local.starts_with("on");
        if node_is_in_document {
            self.doc.snapshot_node(node_id, &name.local);

            self.restyle_for_attribute_change(node_id, &name.local);
        }

        if name.ns == ns!() && name.local == local_name!("id") && node_is_in_document {
            if let Some(old_id) = self.doc.nodes[node_id]
                .element_data()
                .map(|element| element.id.clone())
            {
                if let Some(old_id) = old_id {
                    self.doc.remove_from_id_map(&old_id, node_id);
                }
                self.doc.add_to_id_map(value, node_id);
            }
        }

        let node = &mut self.doc.nodes[node_id];

        let NodeData::Element(ref mut element) = node.data else {
            return;
        };

        self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen
        // If element is a CustomWidget, then Ccall attribute_changed on it
        #[cfg(feature = "custom-widget")]
        if let SpecialElementData::CustomWidget(widget_data) = &mut element.special_data {
            let old_value = element.attrs.get(&name).as_ref().map(|attr| &*attr.value);
            widget_data
                .widget
                .attribute_changed(&name.local, old_value, Some(value));
        }

        element.attrs.set(name.clone(), value);
        if name.ns == ns!() && matches!(name.local, local_name!("required") | local_name!("type")) {
            element.flush_required_state();
        }
        // sarko patch: an input that becomes type=file loses its value and dirty flag (HTML
        // value mode "filename"); a text editor made again later starts from the attribute.
        if name.ns == ns!()
            && name.local == local_name!("type")
            && value.eq_ignore_ascii_case("file")
            && element.text_input_data().is_some()
        {
            element.special_data = SpecialElementData::None;
        }
        element.presentational_hints.take();
        if node_is_in_document {
            devtools!(
                self,
                MutationRecord::AttributeChanged(AttributeChanged {
                    node_id,
                    name: blitz_traits::SmolStr::new(&*name.local),
                })
            );
        }

        // Focusability is cached on the element and comes from these
        // attributes, so it has to follow a change to one of them: a widget
        // that hands the focus around its own children - a menu, a grid -
        // sets their tabindex after creating them.
        if name.local == local_name!("tabindex")
            || name.local == local_name!("href")
            || name.local == local_name!("disabled")
            || name.local == local_name!("contenteditable") // sarko patch: editing hosts
        {
            element.flush_is_focussable();
        }

        if name.local == local_name!("href") {
            element.flush_link_state();
        }

        if name.local == local_name!("open") {
            element.flush_open_state();
        }

        let tag = &element.name.local;
        let attr = &name.local;

        if name.ns == ns!()
            && *attr == local_name!("media")
            && matches!(tag.as_ref(), "style" | "link")
        {
            self.doc.update_stylesheet_media(node_id, value);
            return;
        }

        if name.ns == ns!() && *attr == local_name!("id") {
            element.id = Some(Atom::from(value))
        }

        if name.ns == ns!() && *attr == local_name!("class") {
            element.classes = crate::node::parse_classes(value);
        }

        if *attr == local_name!("value") {
            // sarko patch: the value follows the attribute only while it is not dirty (HTML;
            // the flag is the editor's for text controls, SarkoControl's for other inputs).
            let clean = element.sarko_value_attr_changed();
            if let Some(input_data) = element.text_input_data_mut().filter(|d| clean && !d.dirty) {
                // Update text input value
                input_data.set_text(
                    &mut self.doc.font_ctx.lock().unwrap(),
                    &mut self.doc.layout_ctx,
                    value,
                );
            }
            return;
        }

        if name.ns == ns!() && *attr == local_name!("style") {
            // sarko patch: see BaseDocument::sarko_next_style_block
            match self.doc.sarko_next_style_block.take() {
                Some(block) => element.style_attribute = Some(style::servo_arc::Arc::new(self.doc.guard.wrap(block))),
                None => element.flush_style_attribute(&self.doc.guard, &self.doc.sarko_base.url_extra_data()),
            }
            node.set_restyle_hint(RestyleHint::RESTYLE_STYLE_ATTRIBUTE);
            return;
        }

        if *attr == local_name!("disabled") && element.can_be_disabled() {
            node.disable();
            return;
        }

        // If node if not in the document, then don't apply any special behaviours
        // and simply set the attribute value
        if !node.flags.is_in_document() {
            // sarko patch: HTML runs "update the image data" when an <img>'s src changes whether
            // or not it is connected (`new Image().src = url` preloads and fires load/error).
            let img_src = sarko_image_attr(element, attr);
            // Except checkedness, which is read back from the checkbox state once it exists
            let option_selected = (tag, attr) == tag_and_attr!("option", "selected");
            if (tag, attr) == tag_and_attr!("input", "checked")
                && element.checkbox_input_checked().is_some()
            {
                element.sarko_checked_attr_changed(true); // sarko patch: presence, dirty flag
            }
            if option_selected {
                element.sarko_checked_attr_changed(true);
                self.doc.sarko_option_took_selection(node_id);
                return;
            }
            if img_src {
                self.sarko_source_changed(node_id);
            }
            return;
        }

        // Custom widgets replace the element's built-in tag-specific behaviour
        #[cfg(feature = "custom-widget")]
        if element.custom_widget_data().is_some() {
            return;
        }

        if (tag, attr) == tag_and_attr!("option", "selected") {
            element.sarko_checked_attr_changed(true);
            self.doc.sarko_option_took_selection(node_id);
        } else if (tag, attr) == tag_and_attr!("input", "checked") {
            element.sarko_checked_attr_changed(true); // sarko patch: presence, dirty flag
        } else if sarko_policy_attr(element, attr) {
            self.sarko_policy_changed(node_id);
        } else if sarko_image_attr(element, attr) {
            self.sarko_source_changed(node_id); // sarko patch: src, srcset, sizes, <source>
        } else if (cfg!(feature = "svg")
                && element.name.ns == ns!(svg)
                && matches!(&**tag, "image" | "feImage")
                && *attr == local_name!("href"))
        {
            self.load_image(node_id);
        } else if (tag, attr) == tag_and_attr!("canvas", "src") {
            self.load_custom_paint_src(node_id);
        } else if (tag, attr) == tag_and_attr!("link", "href")
            || (tag, attr) == tag_and_attr!("link", "rel")
        {
            self.load_linked_stylesheet(node_id);
        } else if (tag, attr) == tag_and_attr!("iframe", "src")
            || (tag, attr) == tag_and_attr!("iframe", "srcdoc")
        {
            self.load_iframe(node_id);
        }
    }

    /// sarko patch: see BaseDocument::sarko_named_gen. Before the change, so a name
    /// attribute being removed still counts; the tag alone decides (cheap, rare).
    fn sarko_named_attr(&mut self, node_id: NodeId, name: &QualName, in_document: bool) {
        // See BaseDocument::sarko_base_key.
        if in_document && name.local == local_name!("href") && self.doc.nodes[node_id].data.is_element_with_tag_name(&local_name!("base")) {
            self.doc.sarko_base_gen += 1;
        }
        if in_document && name.ns == ns!() && name.local == local_name!("name") {
            let named_kind = self.doc.nodes[node_id].element_data().is_some_and(|e| {
                e.name.ns == ns!(html)
                    && matches!(e.name.local, local_name!("embed") | local_name!("form") | local_name!("img") | local_name!("object"))
            });
            if named_kind {
                self.doc.sarko_named_gen += 1;
            }
        }
    }

    pub fn clear_attribute(&mut self, node_id: NodeId, name: QualName) {
        // sarko patch: see BaseDocument::sarko_base
        let base_gen = self.doc.sarko_base_gen;
        self.clear_attribute_inner(node_id, name);
        if self.doc.sarko_base_gen != base_gen {
            self.doc.sarko_update_base();
        }
    }

    fn clear_attribute_inner(&mut self, node_id: NodeId, name: QualName) {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        self.sarko_named_attr(node_id, &name, node_is_in_document);
        if node_is_in_document {
            self.doc.snapshot_node(node_id, &name.local);

            self.restyle_for_attribute_change(node_id, &name.local);
        }

        if name.ns == ns!() && name.local == local_name!("id") && node_is_in_document {
            if let Some(old_id) = self.doc.nodes[node_id]
                .element_data()
                .and_then(|element| element.id.clone())
            {
                self.doc.remove_from_id_map(&old_id, node_id);
            }
        }

        let node = &mut self.doc.nodes[node_id];

        let Some(element) = node.element_data_mut() else {
            return;
        };

        let removed_attr = element.attrs.remove(&name);
        let had_attr = removed_attr.is_some();
        if !had_attr {
            return;
        }
        if name.ns == ns!()
            && ((name.local == local_name!("checked") && element.name.local == local_name!("input"))
                || (name.local == local_name!("selected") && element.name.local == local_name!("option")))
        {
            element.sarko_checked_attr_changed(false); // sarko patch: presence, dirty checkedness flag
        }
        if name.ns == ns!() && matches!(name.local, local_name!("required") | local_name!("type")) {
            element.flush_required_state();
        }
        element.presentational_hints.take();
        self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen
        if node_is_in_document {
            devtools!(
                self,
                MutationRecord::AttributeChanged(AttributeChanged {
                    node_id,
                    name: blitz_traits::SmolStr::new(&*name.local),
                })
            );
        }

        // If element is a CustomWidget, then call attribute_changed on it
        #[cfg(feature = "custom-widget")]
        if let SpecialElementData::CustomWidget(widget_data) = &mut element.special_data {
            let old_value = removed_attr.as_ref().map(|attr| &*attr.value);
            widget_data
                .widget
                .attribute_changed(&name.local, old_value, None);
        }

        let image_source = sarko_image_attr(element, &name.local); // sarko patch
        let image_policy = sarko_policy_attr(element, &name.local);

        if name.ns == ns!() && name.local == local_name!("id") {
            element.id = None;
        }

        if name.ns == ns!() && name.local == local_name!("class") {
            element.classes.clear();
        }

        // As in `set_attribute`: taking one of these away can make the element
        // unfocusable again.
        if name.local == local_name!("tabindex")
            || name.local == local_name!("href")
            || name.local == local_name!("disabled")
            || name.local == local_name!("contenteditable") // sarko patch: editing hosts
        {
            element.flush_is_focussable();
        }

        if name.local == local_name!("href") {
            element.flush_link_state();
        }

        if name.local == local_name!("open") {
            element.flush_open_state();
        }

        // Update text input value
        // sarko patch: only while the value is not dirty (HTML).
        if name.local == local_name!("value") && element.sarko_value_attr_changed() {
            if let Some(input_data) = element.text_input_data_mut().filter(|d| !d.dirty) {
                input_data.set_text(
                    &mut self.doc.font_ctx.lock().unwrap(),
                    &mut self.doc.layout_ctx,
                    "",
                );
            }
        }

        if image_policy {
            self.sarko_policy_changed(node_id);
            return;
        }
        if image_source {
            self.sarko_source_changed(node_id); // sarko patch
            return;
        }

        let tag = &element.name.local;
        let attr = &name.local;

        if name.ns == ns!()
            && *attr == local_name!("media")
            && matches!(tag.as_ref(), "style" | "link")
        {
            self.doc.update_stylesheet_media(node_id, "");
            return;
        }

        if *attr == local_name!("disabled") && element.can_be_disabled() {
            node.enable();
            return;
        }

        if name.ns == ns!() && *attr == local_name!("style") {
            element.flush_style_attribute(&self.doc.guard, &self.doc.sarko_base.url_extra_data());
            node.set_restyle_hint(RestyleHint::RESTYLE_STYLE_ATTRIBUTE);
        } else if (tag, attr) == tag_and_attr!("canvas", "src") {
            self.recompute_is_animating = true;
        } else if (tag, attr) == tag_and_attr!("link", "href") {
            self.unload_stylesheet(node_id);
        } else if (tag, attr) == tag_and_attr!("iframe", "srcdoc") && node_is_in_document {
            // Fall back to loading from the `src` attribute (if any)
            self.load_iframe(node_id);
        }
    }

    pub fn set_style_property(&mut self, node_id: NodeId, name: &str, value: &str) {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        self.doc.set_style_property(node_id, name, value);
        self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen
    }

    pub fn remove_style_property(&mut self, node_id: NodeId, name: &str) {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        self.doc.remove_style_property(node_id, name);
        self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen
    }

    pub fn set_sub_document(&mut self, node_id: NodeId, sub_document: Box<dyn Document>) {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        self.doc.set_sub_document(node_id, sub_document);
        self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen
    }

    pub fn remove_sub_document(&mut self, node_id: NodeId) {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        self.doc.remove_sub_document(node_id);
        self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen
    }

    #[cfg(feature = "custom-widget")]
    pub fn set_custom_widget(&mut self, node_id: NodeId, widget: Box<dyn crate::Widget>) {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        self.doc.set_custom_widget(node_id, widget);
        self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen
    }

    #[cfg(feature = "custom-widget")]
    pub fn remove_custom_widget(&mut self, node_id: NodeId) {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        self.doc.remove_custom_widget(node_id);
        self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen
    }

    /// Remove the node from it's parent but don't drop it
    pub fn remove_node(&mut self, node_id: NodeId) {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        // Process the subtree *before* severing the parent link so that
        // interaction state referencing removed nodes can retarget to the
        // nearest surviving ancestor.
        // Before the subtree is processed: that drops the node's pending snapshot.
        let keyed = self.sarko_removed_sibling_key(node_id);
        self.process_removed_subtree(node_id);
        self.sarko_leaving_picture(node_id);

        let node = &mut self.doc.nodes[node_id];
        // sarko patch: a detached node is out of layout; its old container may be freed.
        node.layout_parent.set(None);

        // Update child_idx values
        if let Some(parent_id) = node.parent.take() {
            self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen
            let parent = &mut self.doc.nodes[parent_id];
            parent.insert_damage(ALL_DAMAGE);
            let index = parent.index_of_child(node_id).unwrap_or(0);
            parent.children.retain(|id| *id != node_id);
            if node_is_in_document {
                let is_element = self.doc.nodes[node_id].is_element();
                self.restyle_for_child_list_change(parent_id, index..index, is_element, keyed);
                devtools!(
                    self,
                    MutationRecord::NodeRemoved(NodeRemoved { parent_id, node_id })
                );
            }
            self.maybe_record_node(parent_id);
        }
    }

    pub fn remove_and_drop_node(&mut self, node_id: NodeId) -> Option<Node> {
        self.remove_and_drop_node_with(node_id, &mut |_| {})
    }

    /// Like [`Self::remove_and_drop_node`], but calls `on_drop` with the id of
    /// every dropped node (the node itself and all of its descendants).
    pub fn remove_and_drop_node_with(
        &mut self,
        node_id: NodeId,
        on_drop: &mut dyn FnMut(NodeId),
    ) -> Option<Node> {
        let node_is_in_document = self.doc.nodes[node_id].flags.is_in_document();
        let keyed = self.sarko_removed_sibling_key(node_id);
        self.process_removed_subtree(node_id);
        self.sarko_leaving_picture(node_id);

        let node = self.doc.drop_node_ignoring_parent_with(node_id, on_drop);
        self.mutations_occurred |= node_is_in_document; self.touched = true; // sarko patch: see BaseDocument::tree_gen

        // Update child_idx values
        if let Some(parent_id) = node.as_ref().and_then(|node| node.parent) {
            let parent = &mut self.doc.nodes[parent_id];
            parent.insert_damage(ALL_DAMAGE);
            let parent_is_in_doc = parent.flags.is_in_document();
            let index = parent.index_of_child(node_id).unwrap_or(0);
            parent.children.retain(|id| *id != node_id);

            if parent_is_in_doc {
                let is_element = node.as_ref().is_some_and(|node| node.is_element());
                self.restyle_for_child_list_change(parent_id, index..index, is_element, keyed);
                devtools!(
                    self,
                    MutationRecord::NodeRemoved(NodeRemoved { parent_id, node_id })
                );
            }

            self.maybe_record_node(parent_id);
        }

        node
    }

    pub fn remove_and_drop_all_children(&mut self, node_id: NodeId) {
        self.remove_all_children_keeping(node_id, &|_, _| false);
    }

    /// sarko patch: remove all children of `node_id`, dropping them except those for which
    /// `keep` is true, which are detached and stay valid parentless nodes (DOM "replace all"
    /// while script may still hold some of them).
    pub fn remove_all_children_keeping(
        &mut self,
        node_id: NodeId,
        keep: &dyn Fn(&BaseDocument, NodeId) -> bool,
    ) {
        let parent = &mut self.doc.nodes[node_id];
        let parent_is_in_doc = parent.flags.is_in_document();
        let children = mem::take(&mut parent.children);
        self.mutations_occurred |= parent_is_in_doc && !children.is_empty(); self.touched = true; // sarko patch: see BaseDocument::tree_gen

        if parent_is_in_doc {
            let any_element = children.iter().any(|id| self.doc.nodes[*id].is_element());
            self.restyle_for_child_list_change(node_id, 0..0, any_element, false);
        }

        for child_id in children {
            self.process_removed_subtree(child_id);
            if keep(self.doc, child_id) {
                let child = &mut self.doc.nodes[child_id];
                child.layout_parent.set(None);
                child.parent = None;
            } else {
                let _ = self.doc.drop_node_ignoring_parent(child_id);
            }
            if parent_is_in_doc {
                devtools!(
                    self,
                    MutationRecord::NodeRemoved(NodeRemoved {
                        parent_id: node_id,
                        node_id: child_id,
                    })
                );
            }
        }
        self.maybe_record_node(node_id);
    }

    /// Restyle an in-document element whose attribute is about to change. Only the element
    /// is hinted: its snapshot lets Stylo's invalidator find the siblings and descendants
    /// whose selectors depend on the attribute. `style`, `class` and `id` reach layout only
    /// through the computed style (whose diff yields the damage); other attributes may not.
    fn restyle_for_attribute_change(&mut self, node_id: NodeId, attr: &LocalName) {
        let node = &mut self.doc.nodes[node_id];
        let is_style = *attr == local_name!("style");
        // Attributes that box construction or layout read directly. Any other attribute only
        // reaches layout through the cascade, so its damage comes from the computed-style diff.
        // Inline SVG is rendered from its serialized source, so every SVG attribute counts.
        let is_svg = node
            .element_data()
            .is_some_and(|element| element.name.ns == markup5ever::ns!(svg));
        let read_by_layout = is_svg
            || matches!(
                *attr,
                local_name!("type")
                    | local_name!("value")
                    | local_name!("checked")
                    | local_name!("selected")
                    | local_name!("width")
                    | local_name!("height")
                    | local_name!("colspan")
                    | local_name!("rowspan")
                    | local_name!("rows")
                    | local_name!("cols")
                    | local_name!("start")
                    | local_name!("reversed")
                    | local_name!("src")
                    | local_name!("srcdoc")
                    | local_name!("span")
                    // sarko patch: the placeholder text is laid out at box construction
                    // (layout/placeholder.rs); pages often set it after the input is in the tree.
                    | local_name!("placeholder")
            );
        // sarko patch: `dir` changes what `:dir()` matches below and what `dir=auto` around it
        // skips; `value` and `type` change what an auto input takes its direction from.
        let dir_changed = *attr == local_name!("dir");
        let dir_content = dir_changed || *attr == local_name!("value") || *attr == local_name!("type");
        // A table's `cellpadding` and `border` give its cells presentational hints, not on the table.
        let restyles_cells = (*attr == local_name!("cellpadding") || *attr == local_name!("border"))
            && node.data.is_element_with_tag_name(&local_name!("table"));
        if let Some(mut data) = node.try_stylo_element_data_mut().and_then(|s| s.get_mut()) {
            data.hint |= if is_style {
                RestyleHint::RESTYLE_STYLE_ATTRIBUTE
            } else {
                RestyleHint::RESTYLE_SELF
            };
            if restyles_cells {
                data.hint |= RestyleHint::RESTYLE_DESCENDANTS;
            }
            if read_by_layout {
                data.damage.insert(ALL_DAMAGE);
            }
        }
        if read_by_layout {
            node.mark_damaged();
        }
        // Mark ancestors dirty so the style traversal visits this subtree.
        node.mark_ancestors_dirty();
        if dir_changed {
            node.set_restyle_hint(RestyleHint::restyle_subtree());
        }
        if dir_content {
            self.sarko_dir_content_changed(node_id);
        }
    }

    /// Restyle an in-document element whose child list changed, `changed` being the position
    /// of the inserted children (empty, at the former position of a removed child). New
    /// children are styled by the traversal regardless; the element and its other children
    /// only need restyling where its selector flags record a selector that depends on them.
    /// `elements` is whether any inserted or removed node is an element; `removed_keyed` is
    /// [`Self::sarko_removed_sibling_key`] of a removed node.
    fn restyle_for_child_list_change(&mut self, parent_id: NodeId, changed: Range<usize>, elements: bool, removed_keyed: bool) {
        let parent = &self.doc.nodes[parent_id];
        let flags = parent.selector_flags().get();
        let mut hint = RestyleHint::empty();
        if flags.intersects(
            ElementSelectorFlags::HAS_EMPTY_SELECTOR
                | ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR
                | ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR_NON_SUBJECT,
        ) {
            hint |= RestyleHint::RESTYLE_SELF;
        }
        // sarko patch: an insertion or removal changes later siblings' sibling-combinator
        // matches only if an inserted or removed element, or the element before the change
        // (`+` adjacency), carries a key of a
        // compound left of a sibling combinator. Reddit inserted into a <slot> holding ~7500
        // elements under Tailwind's `.x.hidden ~ *`, restyling all of them each time.
        // `:nth-child()` sets the same flag (plus HAS_SLOW_SELECTOR_NTH): every insertion moves
        // later siblings' indexes, whatever the inserted element carries.
        let siblings = flags.contains(ElementSelectorFlags::HAS_SLOW_SELECTOR_LATER_SIBLINGS)
            && (removed_keyed
                || flags.contains(ElementSelectorFlags::HAS_SLOW_SELECTOR_NTH)
                || self.sarko_sibling_relevant(parent_id, &parent.children, &changed));
        // A change with no earlier element sibling restyles all children with one hint rather
        // than hinting each later sibling, so inserting or removing at the front stays linear.
        let front_change = siblings
            && !parent.children[..changed.start]
                .iter()
                .any(|id| self.doc.nodes[*id].is_element());
        if !elements {
            // sarko patch: sibling and child-index selectors (`:nth-child`, `:first-child`,
            // `+`, `~`, sibling-index()) only count elements, so inserting or removing only
            // text and comments cannot change what they match; only `:empty` (above) sees
            // text. Lit inserts a comment marker before <html>, which hinted the root as a
            // changed edge child and restyled the whole document.
        } else if front_change
            || flags.intersects(
                ElementSelectorFlags::HAS_SLOW_SELECTOR
                    | ElementSelectorFlags::HAS_SLOW_SELECTOR_NTH_OF
                    | ElementSelectorFlags::MAY_HAVE_TREE_COUNTING_FUNCTION,
            )
        {
            hint |= RestyleHint::RESTYLE_DESCENDANTS;
        } else {
            let children = mem::take(&mut self.doc.nodes[parent_id].children);
            let later = if siblings {
                changed.end..children.len()
            } else {
                0..0
            };
            // The element children that were first/last before an insertion, or are after a
            // removal; text nodes don't count for `:first-child`/`:last-child`.
            let mut edge = [None, None];
            if flags.contains(ElementSelectorFlags::HAS_EDGE_CHILD_SELECTOR) {
                let is_element = |id: &NodeId| self.doc.nodes[*id].is_element();
                if !children[..changed.start].iter().any(is_element) {
                    edge[0] = children[changed.end..].iter().copied().find(is_element);
                }
                if !children[changed.end..].iter().any(is_element) {
                    edge[1] = children[..changed.start]
                        .iter()
                        .rev()
                        .copied()
                        .find(is_element);
                }
            }
            for id in children[later].iter().chain(edge.iter().flatten()) {
                self.doc.nodes[*id].set_restyle_hint(RestyleHint::restyle_subtree());
            }
            self.doc.nodes[parent_id].children = children;
        }
        // sarko patch: a :has() anchor in a non-subject position (`a:has(> b) + c`,
        // `a:has(b) c`): what can change is the anchor's descendants and its later siblings,
        // not the anchor itself (WPT css/selectors/invalidation/has-sibling-propagation).
        if flags.contains(ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR_NON_SUBJECT) {
            hint |= RestyleHint::RESTYLE_DESCENDANTS;
            if let Some(grand) = self.doc.nodes[parent_id].parent {
                let siblings = mem::take(&mut self.doc.nodes[grand].children);
                if let Some(i) = siblings.iter().position(|id| *id == parent_id) {
                    for id in &siblings[i + 1..] {
                        self.doc.nodes[*id].set_restyle_hint(RestyleHint::restyle_subtree());
                    }
                }
                self.doc.nodes[grand].children = siblings;
                self.doc.nodes[grand].set_dirty_descendants();
            }
        }

        let parent = &mut self.doc.nodes[parent_id];
        if !hint.is_empty() {
            if let Some(mut data) = parent
                .try_stylo_element_data_mut()
                .and_then(|s| s.get_mut())
            {
                data.hint |= hint;
            }
        }
        // The traversal only descends into an element flagged as having dirty descendants.
        parent.set_dirty_descendants();
        parent.mark_ancestors_dirty();
        self.sarko_dir_content_changed(parent_id);
    }

    /// sarko patch: whether `id` carries a key of a compound left of a sibling combinator
    /// (`Stylist::sarko_sibling_keys`).
    fn sarko_carries_sibling_key(&self, id: NodeId) -> bool {
        let Some(el) = self.doc.nodes[id].element_data() else { return false };
        self.doc.stylist.sarko_sibling_keys().any(|k| Self::sarko_carries(&k.sibling, el))
    }

    /// sarko patch: [`Self::sarko_carries_sibling_key`] for a node about to be removed. One
    /// with a pending snapshot counts: later siblings may be styled by what it used to carry,
    /// and the snapshot that would tell the invalidator goes with it.
    fn sarko_removed_sibling_key(&self, id: NodeId) -> bool {
        self.doc.nodes[id].has_snapshot() || self.sarko_carries_sibling_key(id)
    }

    fn sarko_carries(keys: &style::stylist::SarkoKeys, el: &ElementData) -> bool {
        keys.local_names.contains(&el.name.local)
            || el.attrs.iter().any(|a| {
                keys.attrs.contains(&a.name.local)
                    || (a.name.local == local_name!("id") && keys.ids.contains(&style::Atom::from(&*a.value)))
                    || (a.name.local == local_name!("class")
                        && a.value.split_ascii_whitespace().any(|c| keys.classes.contains(&style::Atom::from(c))))
            })
    }

    /// sarko patch: whether the change at `children[changed]` under `parent` can change what
    /// sibling combinators match among later siblings, judging by the parent, the inserted
    /// elements and the element before them. Rules added since the last style flush are not in
    /// the keys yet; their insertion invalidates by their own subject.
    fn sarko_sibling_relevant(&self, parent: NodeId, children: &[NodeId], changed: &Range<usize>) -> bool {
        let stylist = &self.doc.stylist;
        if stylist.sarko_sibling_keys().any(|k| k.any) {
            return true;
        }
        if let Some(el) = self.doc.nodes[parent].element_data() {
            if stylist.sarko_sibling_keys().any(|k| Self::sarko_carries(&k.parent, el)) {
                return true;
            }
        }
        let prev = children[..changed.start].iter().rev().find(|id| self.doc.nodes[**id].is_element());
        children[changed.clone()].iter().chain(prev).any(|id| self.sarko_carries_sibling_key(*id))
    }

    // Tree mutation methods
    pub fn remove_node_if_unparented(&mut self, node_id: NodeId) {
        self.remove_node_if_unparented_with(node_id, &mut |_| {});
    }

    /// Like [`Self::remove_node_if_unparented`], but calls `on_drop` with the id of
    /// every dropped node (the node itself and all of its descendants).
    pub fn remove_node_if_unparented_with(
        &mut self,
        node_id: NodeId,
        on_drop: &mut dyn FnMut(NodeId),
    ) {
        if let Some(node) = self.doc.get_node(node_id) {
            if node.parent.is_none() {
                self.remove_and_drop_node_with(node_id, on_drop);
            }
        }
    }

    /// Remove all of the children from old_parent_id and append them to new_parent_id
    pub fn append_children(&mut self, parent_id: NodeId, child_ids: &[NodeId]) {
        self.add_children_to_parent(parent_id, child_ids, &|parent, child_ids| {
            let index = parent.children.len();
            parent.children.extend_from_slice(child_ids);
            index
        });
    }

    pub fn insert_nodes_before(&mut self, anchor_node_id: NodeId, new_node_ids: &[NodeId]) {
        let parent_id = self.doc.nodes[anchor_node_id].parent.unwrap();
        self.add_children_to_parent(parent_id, new_node_ids, &|parent, child_ids| {
            let node_child_idx = parent.index_of_child(anchor_node_id).unwrap();
            parent
                .children
                .splice(node_child_idx..node_child_idx, child_ids.iter().copied());
            node_child_idx
        });
    }

    fn add_children_to_parent(
        &mut self,
        parent_id: NodeId,
        child_ids: &[NodeId],
        insert_children_fn: &dyn Fn(&mut Node, &[NodeId]) -> usize,
    ) {
        let new_parent_is_in_document = self.doc.nodes[parent_id].flags.is_in_document();
        self.mutations_occurred |= new_parent_is_in_document && !child_ids.is_empty(); self.touched = true; // sarko patch: see BaseDocument::tree_gen

        // If one of the moved subtrees contains the focused node, the ancestors it is
        // detached from stop matching :focus-within. Record them while the parent links
        // are still intact; the state is transferred after the children are reattached.
        let mut focus_within_old_chain: Option<Vec<NodeId>> = None;

        // Detach the children from their old parents *before* inserting them into
        // the new parent (matching DOM `insertBefore` semantics). If a child is
        // being moved within the same parent then detaching it after insertion
        // would remove both the old and the newly-inserted entries from the
        // parent's child list, and anchor indices would be computed against a
        // child list that still contains the moved nodes.
        for child_id in child_ids.iter().copied() {
            let child = &self.doc.nodes[child_id];
            if child.contains_focus() {
                focus_within_old_chain = Some(self.doc.maybe_node_element_ancestors(child.parent));
            }

            let child = &mut self.doc.nodes[child_id];
            let child_was_in_doc = child.flags.is_in_document();
            self.mutations_occurred |= child_was_in_doc; self.touched = true; // sarko patch: see BaseDocument::tree_gen
            let Some(old_parent_id) = child.parent.take() else {
                continue;
            };

            let old_parent = &mut self.doc.nodes[old_parent_id];
            old_parent.insert_damage(ALL_DAMAGE);
            let index = old_parent.index_of_child(child_id).unwrap_or(0);
            old_parent.children.retain(|id| *id != child_id);

            if child_was_in_doc {
                let is_element = self.doc.nodes[child_id].is_element();
                let keyed = self.sarko_removed_sibling_key(child_id);
                self.restyle_for_child_list_change(old_parent_id, index..index, is_element, keyed);
                devtools!(
                    self,
                    MutationRecord::NodeRemoved(NodeRemoved {
                        parent_id: old_parent_id,
                        node_id: child_id,
                    })
                );
            }

            self.maybe_record_node(old_parent_id);
        }

        let new_parent = &mut self.doc.nodes[parent_id];
        new_parent.insert_damage(ALL_DAMAGE);
        let index = insert_children_fn(new_parent, child_ids);
        // sarko patch: the parent's subtree now holds the children's names.
        let bits = child_ids.iter().fold(0, |bits, id| bits | self.doc.nodes[*id].subtree_filter);
        self.doc.add_to_subtree_filter(parent_id, bits);

        if new_parent_is_in_document {
            let any_element = child_ids.iter().any(|id| self.doc.nodes[*id].is_element());
            self.restyle_for_child_list_change(parent_id, index..index + child_ids.len(), any_element, false);
        }

        for child_id in child_ids.iter().copied() {
            let child = &mut self.doc.nodes[child_id];
            let child_was_in_doc = child.flags.is_in_document();
            child.parent = Some(parent_id);
            // A moved or re-attached subtree keeps its styles, but everything above it changed.
            if new_parent_is_in_document && child.primary_styles().is_some() {
                child.set_restyle_hint(RestyleHint::restyle_subtree());
            }

            if new_parent_is_in_document {
                devtools!(
                    self,
                    MutationRecord::NodeInserted(NodeInserted {
                        parent_id,
                        node_id: child_id,
                        previous_sibling_id: self.devtools_previous_sibling(parent_id, child_id),
                    })
                );
            }

            if new_parent_is_in_document && !child_was_in_doc {
                self.process_added_subtree(child_id);
            } else if !new_parent_is_in_document && child_was_in_doc {
                self.process_removed_subtree(child_id);
            }
        }

        // Transfer :focus-within from the old ancestor chain to the new one (the
        // shared prefix stays). If the subtree left the document, the focus was
        // cleared with it and only the old chain needs the state removed.
        if let Some(old_chain) = focus_within_old_chain {
            let new_chain = match self.doc.focus_node_id {
                Some(_) => self.doc.node_element_ancestors(parent_id),
                None => Vec::new(),
            };
            let same_count = old_chain
                .iter()
                .zip(&new_chain)
                .take_while(|(o, n)| o == n)
                .count();
            for &id in old_chain.iter().skip(same_count) {
                self.doc
                    .snapshot_node_and(id, ElementState::FOCUS_WITHIN, |node| {
                        node.remove_focus_within()
                    });
            }
            for &id in new_chain.iter().skip(same_count) {
                self.doc
                    .snapshot_node_and(id, ElementState::FOCUS_WITHIN, |node| {
                        node.add_focus_within()
                    });
            }
        }

        self.maybe_record_node(parent_id);
    }

    /// The nearest preceding sibling of `node_id` in `parent_id`'s children
    /// that devtools show (not a whitespace-only text node or anonymous block)
    #[cfg(feature = "devtools")]
    fn devtools_previous_sibling(&self, parent_id: NodeId, node_id: NodeId) -> Option<NodeId> {
        let parent = &self.doc.nodes[parent_id];
        let index = parent.index_of_child(node_id)?;
        parent.children[..index].iter().rev().copied().find(|id| {
            let node = &self.doc.nodes[*id];
            !node.is_whitespace_node() && !node.is_anonymous()
        })
    }

    // Tree mutation methods (that defer to other methods)
    pub fn insert_nodes_after(&mut self, anchor_node_id: NodeId, new_node_ids: &[NodeId]) {
        match self.next_sibling_id(anchor_node_id) {
            Some(id) => self.insert_nodes_before(id, new_node_ids),
            None => {
                let parent_id = self.parent_id(anchor_node_id).unwrap();
                self.append_children(parent_id, new_node_ids)
            }
        }
    }

    pub fn reparent_children(&mut self, old_parent_id: NodeId, new_parent_id: NodeId) {
        let child_ids = std::mem::take(&mut self.doc.nodes[old_parent_id].children);
        self.maybe_record_node(old_parent_id);
        self.append_children(new_parent_id, &child_ids);
    }

    pub fn replace_node_with(&mut self, anchor_node_id: NodeId, new_node_ids: &[NodeId]) {
        self.insert_nodes_before(anchor_node_id, new_node_ids);
        self.remove_node(anchor_node_id);
    }

    // === ParentNode / ChildNode mixin mutation methods ===
    //
    // These implement the DOM spec's mutation semantics for the ParentNode and
    // ChildNode mixins (`append`/`prepend`/`replaceChildren` and
    // `before`/`after`/`replaceWith`). Callers pass lists of node ids with
    // string arguments already converted to (detached) text nodes and
    // DocumentFragment arguments already expanded into their children (per the
    // DOM spec's "insert a node" steps).

    /// Detach (rather than drop) any already-parented nodes, so that references
    /// to them (and their descendants) remain valid
    fn detach_all(&mut self, node_ids: &[NodeId]) {
        for node_id in node_ids {
            if self.node_has_parent(*node_id) {
                self.remove_node(*node_id);
            }
        }
    }

    /// The nearest sibling of `anchor_id` (in the direction given by `offset`:
    /// +1 = following, -1 = preceding) which is not in `excluded` — the spec's
    /// "viable next/previous sibling" for ChildNode mutation methods
    fn viable_sibling(
        &self,
        anchor_id: NodeId,
        offset: isize,
        excluded: &[NodeId],
    ) -> Option<NodeId> {
        let node = self.doc.get_node(anchor_id)?;
        let parent = self.doc.get_node(node.parent?)?;
        let mut index = parent.index_of_child(anchor_id)?;
        loop {
            index = index.checked_add_signed(offset)?;
            let sibling_id = *parent.children.get(index)?;
            if !excluded.contains(&sibling_id) {
                return Some(sibling_id);
            }
        }
    }

    /// ParentNode's `prepend()`: insert the nodes at the start of `parent_id`'s
    /// children (ParentNode's `append()` is [`append_children`](Self::append_children))
    pub fn prepend_nodes(&mut self, parent_id: NodeId, node_ids: &[NodeId]) {
        self.detach_all(node_ids);
        match self.child_ids(parent_id).first().copied() {
            Some(first_child_id) => self.insert_nodes_before(first_child_id, node_ids),
            None => self.append_children(parent_id, node_ids),
        }
    }

    /// ParentNode's `replaceChildren()`: replace all of `parent_id`'s children
    /// with the given nodes. The existing children are detached rather than
    /// dropped, so that references to them remain valid.
    pub fn replace_children(&mut self, parent_id: NodeId, node_ids: &[NodeId]) {
        self.detach_all(node_ids);
        for child_id in self.child_ids(parent_id) {
            self.remove_node(child_id);
        }
        self.append_children(parent_id, node_ids);
    }

    /// ChildNode's `before()`: insert the nodes before `anchor_id`. The
    /// insertion point is after the nearest preceding sibling which isn't
    /// itself being inserted (or at the start of the parent if there is none).
    /// Does nothing if the anchor has no parent.
    pub fn before_node(&mut self, anchor_id: NodeId, node_ids: &[NodeId]) {
        let Some(parent_id) = self.parent_id(anchor_id) else {
            return;
        };
        let viable_prev = self.viable_sibling(anchor_id, -1, node_ids);
        self.detach_all(node_ids);
        match viable_prev {
            Some(prev_id) => self.insert_nodes_after(prev_id, node_ids),
            None => match self.child_ids(parent_id).first().copied() {
                Some(first_child_id) => self.insert_nodes_before(first_child_id, node_ids),
                None => self.append_children(parent_id, node_ids),
            },
        }
    }

    /// ChildNode's `after()`: insert the nodes after `anchor_id`. The insertion
    /// point is before the nearest following sibling which isn't itself being
    /// inserted (or at the end of the parent if there is none). Does nothing if
    /// the anchor has no parent.
    pub fn after_node(&mut self, anchor_id: NodeId, node_ids: &[NodeId]) {
        let Some(parent_id) = self.parent_id(anchor_id) else {
            return;
        };
        let viable_next = self.viable_sibling(anchor_id, 1, node_ids);
        self.detach_all(node_ids);
        match viable_next {
            Some(next_id) => self.insert_nodes_before(next_id, node_ids),
            None => self.append_children(parent_id, node_ids),
        }
    }

    /// ChildNode's `replaceWith()`: replace `anchor_id` with the nodes in its
    /// parent's child list. If the anchor is itself one of the inserted nodes,
    /// they are inserted at its old position (the spec's "viable next sibling"
    /// handling). The anchor is detached rather than dropped, so references to
    /// it remain valid. Does nothing if the anchor has no parent.
    pub fn replace_with_nodes(&mut self, anchor_id: NodeId, node_ids: &[NodeId]) {
        let Some(parent_id) = self.parent_id(anchor_id) else {
            return;
        };
        let viable_next = self.viable_sibling(anchor_id, 1, node_ids);
        self.detach_all(node_ids);
        if self.node_has_parent(anchor_id) {
            self.replace_node_with(anchor_id, node_ids);
        } else {
            match viable_next {
                Some(next_id) => self.insert_nodes_before(next_id, node_ids),
                None => self.append_children(parent_id, node_ids),
            }
        }
    }
}

impl<'doc> DocumentMutator<'doc> {
    pub fn flush(&mut self) {
        if self.recompute_is_animating {
            self.doc.has_canvas = self.doc.compute_has_canvas();
        }

        if let Some(id) = self.title_node {
            let title = self.doc.nodes[id].text_content();
            self.doc.shell_provider.set_window_title(title);
        }

        // Add/Update inline stylesheets (<style> elements)
        // sarko patch: parsed lazily (BaseDocument::flush_pending_styles).
        self.doc.sarko_pending_styles.extend(self.style_nodes.drain());

        for id in self.form_nodes.drain() {
            self.doc.reset_form_owner(id);
        }

        #[cfg(feature = "autofocus")]
        if let Some(node_id) = self.node_to_autofocus.take() {
            if self.doc.get_node(node_id).is_some() {
                self.doc.set_focus_to(node_id);
            }
        }

        #[cfg(feature = "devtools")]
        if !self.devtools_records.is_empty() {
            if let Some(provider) = &self.doc.devtools_provider {
                provider.mutations(&self.devtools_records);
            }
            self.devtools_records.clear();
        }
    }

    pub fn set_inner_html(&mut self, node_id: NodeId, html: &str) {
        self.remove_and_drop_all_children(node_id);
        self.doc
            .html_parser_provider
            .clone()
            .parse_inner_html(self, node_id, html);
    }

    fn flush_eager_ops(&mut self) {
        let mut ops = mem::take(&mut self.eager_op_queue);
        for op in ops.drain(0..) {
            match op {
                SpecialOp::LoadImage(node_id) => self.load_image(node_id),
                SpecialOp::SourceChanged(node_id) => self.sarko_source_changed(node_id), // sarko patch
                SpecialOp::LoadIframe(node_id) => self.load_iframe(node_id),
                SpecialOp::LoadStylesheet(node_id) => self.load_linked_stylesheet(node_id),
                SpecialOp::UnloadStylesheet(node_id) => self.unload_stylesheet(node_id),
                SpecialOp::LoadCustomPaintSource(node_id) => self.load_custom_paint_src(node_id),
                SpecialOp::ProcessButtonInput(node_id) => self.process_button_input(node_id),
                SpecialOp::UnloadSubDocument(node_id) => self.remove_sub_document(node_id),
                #[cfg(feature = "custom-widget")]
                SpecialOp::UnloadCustomWidget(node_id) => self.remove_custom_widget(node_id),
            }
        }

        // Queue is empty, but put Vec back anyway so allocation can be reused.
        self.eager_op_queue = ops;
    }

    fn process_added_subtree(&mut self, node_id: NodeId) {
        let base_gen = self.doc.sarko_base_gen; // sarko patch: see BaseDocument::sarko_base
        self.doc.iter_subtree_mut(node_id, |node_id, doc| {
            let node = &mut doc.nodes[node_id];
            node.flags.set(NodeFlags::IS_IN_DOCUMENT, true);
            node.insert_damage(ALL_DAMAGE);

            // If the node has an "id" attribute, store it in the ID map.
            if let Some(id_attr) = node.attr(local_name!("id")).map(ToString::to_string) {
                doc.add_to_id_map(&id_attr, node_id);
            }
            if BaseDocument::sarko_is_named(&doc.nodes[node_id]) {
                doc.sarko_named_gen += 1; // sarko patch: see BaseDocument::sarko_named_gen
            }
            // sarko patch: see BaseDocument::sarko_base_key
            if doc.nodes[node_id].data.is_element_with_tag_name(&local_name!("base")) {
                doc.sarko_bases += 1;
                doc.sarko_base_gen += 1;
            }

            let node = &mut doc.nodes[node_id];
            let NodeData::Element(ref mut element) = node.data else {
                return;
            };

            // Custom widgets replace the element's built-in tag-specific behaviour
            #[cfg(feature = "custom-widget")]
            let has_custom_widget = element.custom_widget_data().is_some();
            #[cfg(not(feature = "custom-widget"))]
            let has_custom_widget = false;

            // Custom post-processing by element tag name
            let tag = element.name.local.as_ref();
            match tag {
                "title" => self.title_node = Some(node_id),
                "option" => doc.sarko_option_took_selection(node_id), // sarko patch
                "style" => {
                    self.style_nodes.insert(node_id);
                }
                _ if has_custom_widget => {}
                "link" => self.eager_op_queue.push(SpecialOp::LoadStylesheet(node_id)),
                "img" | "embed" | "video" => self.eager_op_queue.push(SpecialOp::LoadImage(node_id)),
                // sarko patch: a <source> joining a <picture> changes what its images show.
                "source" => self.eager_op_queue.push(SpecialOp::SourceChanged(node_id)),
                "image" | "feImage" if cfg!(feature = "svg") && element.name.ns == ns!(svg) => {
                    self.eager_op_queue.push(SpecialOp::LoadImage(node_id))
                }
                "iframe" => {
                    self.eager_op_queue.push(SpecialOp::LoadIframe(node_id));
                    doc.sarko_iframe_gen += 1; // sarko patch: see BaseDocument::sarko_iframe_gen
                }
                "canvas" => self
                    .eager_op_queue
                    .push(SpecialOp::LoadCustomPaintSource(node_id)),
                "button" | "fieldset" | "input" | "select" | "textarea" | "object" | "output" => {
                    // sarko patch: an image `<object>` loads it like an `<img>`
                    if tag == "object" {
                        self.eager_op_queue.push(SpecialOp::LoadImage(node_id));
                    }
                    self.eager_op_queue
                        .push(SpecialOp::ProcessButtonInput(node_id));
                    self.form_nodes.insert(node_id);
                }
                _ => {}
            }

            #[cfg(feature = "autofocus")]
            if node.is_focussable() {
                if let NodeData::Element(ref element) = node.data {
                    // `autofocus` is a boolean attribute, so presence alone enables it
                    // (`<input autofocus>`). "false" is still ignored, because Dioxus
                    // writes `autofocus: false` as the string "false".
                    if let Some(value) = element.attr(local_name!("autofocus")) {
                        if value != "false" {
                            self.node_to_autofocus = Some(node_id);
                        }
                    }
                }
            }
        });

        // sarko patch: before the queued loads, which resolve against it
        if self.doc.sarko_base_gen != base_gen {
            self.doc.sarko_update_base();
        }
        self.flush_eager_ops();
    }

    fn process_removed_subtree(&mut self, node_id: NodeId) {
        let base_gen = self.doc.sarko_base_gen; // sarko patch: see BaseDocument::sarko_base
        self.doc.iter_subtree_mut(node_id, |node_id, doc| {
            doc.reset_node_scroll_state(node_id);
            // sarko patch: see BaseDocument::sarko_base_key
            let node = &doc.nodes[node_id];
            if node.flags.is_in_document() && node.data.is_element_with_tag_name(&local_name!("base")) {
                doc.sarko_bases -= 1;
                doc.sarko_base_gen += 1;
            }
            doc.nodes[node_id]
                .flags
                .set(NodeFlags::IS_IN_DOCUMENT, false);

            // Clear any interaction state that references this node, running
            // the usual teardown steps (unhover/unactive the surviving
            // ancestor chain, IME disable on blur of a focused input).
            doc.clear_interaction_state_for_removed_node(node_id);

            let node = &mut doc.nodes[node_id];

            // Clear the text selection if one of its endpoints references this node.
            // This prevents stale selection endpoint references.
            if doc.text_selection.anchor.node_or_parent == Some(node_id)
                || doc.text_selection.focus.node_or_parent == Some(node_id)
            {
                doc.text_selection.clear();
            }

            // Remove any snapshot for this node to prevent stale snapshot references
            // during style invalidation.
            if node.has_snapshot() {
                let opaque_id = node.opaque();
                doc.snapshots.remove(&opaque_id);
                node.set_has_snapshot(false);
            }

            // If the node has an "id" attribute remove it from the ID map.
            if let Some(id_attr) = node.attr(local_name!("id")).map(ToString::to_string) {
                doc.remove_from_id_map(&id_attr, node_id);
            }
            if BaseDocument::sarko_is_named(&doc.nodes[node_id]) {
                doc.sarko_named_gen += 1; // sarko patch: see BaseDocument::sarko_named_gen
            }
            // sarko patch: see BaseDocument::sarko_iframe_gen
            if doc.nodes[node_id].data.is_element_with_tag_name(&local_name!("iframe")) {
                doc.sarko_iframe_gen += 1;
            }

            let node = &mut doc.nodes[node_id];
            let NodeData::Element(ref mut element) = node.data else {
                return;
            };

            match &element.special_data {
                SpecialElementData::SubDocument(_) => {
                    self.eager_op_queue
                        .push(SpecialOp::UnloadSubDocument(node_id));
                }
                #[cfg(feature = "custom-widget")]
                SpecialElementData::CustomWidget(_) => {
                    self.eager_op_queue
                        .push(SpecialOp::UnloadCustomWidget(node_id));
                }
                SpecialElementData::Stylesheet(_) => self
                    .eager_op_queue
                    .push(SpecialOp::UnloadStylesheet(node_id)),
                SpecialElementData::Image(_) => {}
                SpecialElementData::Canvas(_) => {
                    self.recompute_is_animating = true;
                }
                SpecialElementData::TableRoot(_) => {}
                SpecialElementData::TextInput(_) => {}
                SpecialElementData::CheckboxInput(_) => {}
                #[cfg(feature = "file-input")]
                SpecialElementData::FileInput(_) => {}
                SpecialElementData::None => {}
            }
        });

        // sarko patch
        if self.doc.sarko_base_gen != base_gen {
            self.doc.sarko_update_base();
        }
        self.flush_eager_ops();
    }

    fn maybe_record_node(&mut self, node_id: impl Into<Option<NodeId>>) {
        let Some(node_id) = node_id.into() else {
            return;
        };
        // sarko patch: called wherever a node's child list changes (and for text changes,
        // which only cost a needless refill): record nodes whose children script lists live.
        if self.doc.nodes[node_id].flags.contains(crate::node::NodeFlags::SARKO_LIVE_KIDS) {
            self.doc.sarko_kids_changed.push(node_id);
        }

        let Some(tag_name) = self.doc.nodes[node_id]
            .data
            .downcast_element()
            .map(|elem| &elem.name.local)
        else {
            return;
        };

        match tag_name.as_ref() {
            "title" => self.title_node = Some(node_id),
            "style" => {
                self.style_nodes.insert(node_id);
            }
            _ => {}
        }
    }

    fn load_linked_stylesheet(&mut self, target_id: NodeId) {
        let node = &self.doc.nodes[target_id];

        let mut is_in_head = false;
        let mut parent_id = node.parent;
        while let Some(id) = parent_id
            && !is_in_head
        {
            let parent = &self.doc.nodes[id];
            is_in_head |= parent.data.is_element_with_tag_name(&local_name!("head"));
            parent_id = parent.parent;
        }

        let rel_attr = node.attr(local_name!("rel"));
        let href_attr = node.attr(local_name!("href"));
        let media_attr = node.attr(local_name!("media")).map(str::to_owned);

        let (Some(rels), Some(href)) = (rel_attr, href_attr) else {
            return;
        };
        if !rels
            .split_ascii_whitespace()
            .any(|rel| rel.eq_ignore_ascii_case("stylesheet"))
        {
            return;
        }

        let Some(url) = self.doc.resolve_url(href) else {
            return;
        };
        let handler = ResourceHandler::new(
            self.doc.tx.clone(),
            self.doc.id(),
            Some(node.id),
            self.doc.shell_provider.clone(),
            StylesheetHandler {
                source_url: url.clone(),
                guard: self.doc.guard.clone(),
                net_provider: self.doc.net_provider.clone(),
                abort_signal: self.doc.abort_signal.clone(),
            },
        );

        self.doc.sarko_sheet_requests.push(target_id); // sarko patch: see its docs
        // Like browsers, fetch a stylesheet whose media doesn't match, but don't block
        // rendering on it
        let mut request = crate::net::stylesheet_request(self.doc.build_request(url));
        // sarko patch: track every media-matching sheet fetch (script-blocking style sheets).
        if !self.doc.net_provider.is_noop()
            && media_attr.as_deref().is_none_or(|media| self.doc.media_matches(media))
        {
            self.doc.sarko_pending_sheets.retain(|&(_, n)| n != target_id); // a new href replaces
            self.doc.sarko_pending_sheets.push((handler.request_id(), target_id));
        }
        if is_in_head
            && !self.doc.net_provider.is_noop()
            && media_attr
                .as_deref()
                .is_none_or(|media| self.doc.media_matches(media))
        {
            self.doc
                .pending_critical_resources
                .insert(handler.request_id());
            // sarko patch: tell the embedder's net provider this request blocks rendering
            // (private header, removed before the request goes out).
            request.headers.insert(
                crate::net::SARKO_BLOCKING_HEADER,
                "1".parse().unwrap(),
            );
        }

        self.doc
            .net_provider
            .fetch(self.doc.id(), request, Box::new(handler));
    }

    fn unload_stylesheet(&mut self, node_id: NodeId) {
        let node = &mut self.doc.nodes[node_id];
        let Some(element) = node.element_data_mut() else {
            unreachable!();
        };
        // An icon link never holds a stylesheet, and a stylesheet link holds none
        // until its fetch has completed.
        let stylesheet = match element.special_data.take() {
            SpecialElementData::Stylesheet(stylesheet) => stylesheet,
            other => {
                element.special_data = other;
                return;
            }
        };

        // sarko patch: no force_stylesheet_origins_dirty here. remove_stylesheet already
        // records the invalidations of the removed rules (full only for rules it cannot
        // target); forcing all origins dirty restyled the whole document and rebuilt every
        // origin's cascade data on each removed <style> (Lit's shadow styles: ~80 ms each).
        let guard = self.doc.guard.read();
        self.doc.stylist.remove_stylesheet(stylesheet, &guard);

        self.doc.nodes_to_stylesheet.remove(&node_id);
        self.doc.sarko_sheet_order.retain(|id| *id != node_id);
        self.doc.stylesheet_generation += 1;
    }

    /// Load the image of an `<img>`, or the href of an SVG `<image>` or `<feImage>`,
    /// which usvg reads from the image cache when parsing the `<svg>`.
    /// sarko patch: a source attribute of an `<img>` or of a `<picture>`'s `<source>` changed.
    fn sarko_source_changed(&mut self, node_id: NodeId) {
        for img in self.doc.sarko_images_affected_by(node_id) {
            self.load_image(img);
        }
    }

    /// sarko patch: `node_id` is about to leave its parent: an `<img>` leaving a `<picture>`,
    /// or the images after a leaving `<source>`, select their source again (queued: runs once
    /// the node is gone).
    fn sarko_leaving_picture(&mut self, node_id: NodeId) {
        let in_picture = self.doc.nodes[node_id].parent.is_some_and(|p| self.doc.nodes[p].data.is_element_with_tag_name(&local_name!("picture")));
        if in_picture {
            for img in self.doc.sarko_images_affected_by(node_id) {
                self.eager_op_queue.push(SpecialOp::SourceChanged(img));
            }
        }
    }

    /// sarko patch: `crossorigin` / `referrerpolicy` of an `<img>` with a request changed.
    fn sarko_policy_changed(&mut self, node_id: NodeId) {
        let policy = self.doc.sarko_image_policy(node_id);
        if self.doc.sarko_image_source.get(&node_id).is_some_and(|s| s.2 != policy) {
            self.load_image(node_id);
        }
    }

    pub(crate) fn load_image(&mut self, target_id: NodeId) {
        let Some(element) = self.doc.nodes[target_id].element_data() else {
            return;
        };
        let svg = element.name.ns == ns!(svg);
        let selected = if svg {
            // usvg resolves `data:` URLs and `#fragment` references itself
            element
                .svg_href()
                .filter(|href| !href.is_empty() && !href.starts_with('#') && !is_data_url(href))
                .map(|href| (href.to_string(), 1.0))
        } else {
            // sarko patch: an image in `<embed>` or `<object>`, and a video's poster, are shown
            // like an `<img>`.
            let attr = match &*element.name.local {
                "embed" => Some("src"),
                "object" => Some("data"),
                "video" => Some("poster"),
                _ => None,
            };
            match attr {
                Some(attr) if element.attr(LocalName::from("type")).is_some_and(|t| attr != "poster" && !t.starts_with("image/")) => None,
                Some(attr) => element.attr(LocalName::from(attr)).filter(|src| !src.is_empty()).map(|src| (src.to_string(), 1.0)),
                None => self.doc.sarko_select_image_source(target_id), // srcset, sizes, picture
            }
        };
        // sarko patch: whatever this element was waiting for is superseded: it must neither
        // delay `load` nor land on top of the new source. The URL's entry stays, so another
        // element asking for it joins the request in flight.
        for waiting in self.doc.pending_images.values_mut() {
            waiting.retain(|(id, kind)| *id != target_id || !matches!(kind, ImageType::Image));
        }
        let Some((raw_src, density)) = selected else {
            // sarko patch: the source went away: no request, no image.
            if self.doc.sarko_image_source.remove(&target_id).is_some() {
                self.doc.sarko_image_ok.remove(&target_id);
                self.doc.sarko_image_shown.remove(&target_id);
                let node = &mut self.doc.nodes[target_id];
                node.element_data_mut().unwrap().special_data = SpecialElementData::None;
                node.clear_layout_cache();
                node.insert_damage(ALL_DAMAGE);
            }
            return;
        };
        let url = self.doc.resolve_url(&raw_src);
        if !svg {
            let current = url.as_ref().map_or(raw_src, |u| u.to_string());
            let policy = self.doc.sarko_image_policy(target_id);
            let old = self.doc.sarko_image_source.insert(target_id, (current, density, policy));
            if old.is_some_and(|(_, d, _)| d != density) {
                self.doc.nodes[target_id].clear_layout_cache();
                self.doc.nodes[target_id].insert_damage(ALL_DAMAGE);
            }
        }
        let Some(src) = url else {
            return;
        };

        // Check cache first
        let key = format!("{}{src}", self.doc.sarko_cors_key(target_id, &src)); // sarko patch
        if let Some(cached_image) = self.doc.image_cache.get(&key) {
            #[cfg(feature = "tracing")]
            tracing::info!("Loading image {src} from cache");
            let node = &mut self.doc.nodes[target_id];
            node.element_data_mut().unwrap().special_data =
                SpecialElementData::Image(Box::new(cached_image.clone()));
            node.clear_layout_cache();
            node.insert_damage(ALL_DAMAGE);
            self.doc.sarko_image_shown.insert(target_id, key);
            self.doc.sarko_image_result(target_id, true); // sarko patch: `load` even from cache
            return;
        }

        self.doc.fetch_image(src, target_id, ImageType::Image);
    }

    fn load_iframe(&mut self, target_id: NodeId) {
        if self.doc.subdocument_depth >= crate::iframe::MAX_SUBDOCUMENT_DEPTH {
            #[cfg(feature = "tracing")]
            tracing::warn!(
                "Not loading iframe: max sub-document nesting depth ({}) reached",
                crate::iframe::MAX_SUBDOCUMENT_DEPTH
            );
            return;
        }

        let node = &self.doc.nodes[target_id];
        let Some(element) = node.element_data() else {
            return;
        };

        // `srcdoc` takes precedence over `src`
        if let Some(srcdoc) = element.attr(local_name!("srcdoc")) {
            let srcdoc = srcdoc.to_string();
            self.doc.load_iframe_srcdoc(target_id, &srcdoc);
            return;
        }

        let Some(raw_src) = element.attr(local_name!("src")) else {
            return;
        };
        if raw_src.is_empty() {
            return;
        }
        let Some(url) = self.doc.resolve_url(raw_src) else {
            #[cfg(feature = "tracing")]
            tracing::warn!("Not loading iframe: could not resolve url {raw_src}");
            return;
        };
        // sarko patch: about:blank is an empty document, not a network load.
        if url.scheme() == "about" {
            self.doc.sarko_navigate_iframe(target_id, url);
            return;
        }
        // sarko patch: a javascript: src keeps the initial about:blank document (and its load
        // event); it is not a network load.
        // ponytail: the URL is not evaluated, so a string result does not become the document.
        if url.scheme() == "javascript" {
            self.doc.sarko_blank_iframe(target_id);
            return;
        }
        self.doc.start_iframe_load(target_id, url);
    }

    fn load_custom_paint_src(&mut self, target_id: NodeId) {
        let node = &mut self.doc.nodes[target_id];
        if let Some(raw_src) = node.attr(local_name!("src")) {
            if let Ok(custom_paint_source_id) = raw_src.parse::<u64>() {
                self.recompute_is_animating = true;
                let canvas_data = SpecialElementData::Canvas(CanvasData {
                    custom_paint_source_id,
                });
                node.element_data_mut().unwrap().special_data = canvas_data;
            }
        }
    }

    fn process_button_input(&mut self, target_id: NodeId) {
        let node = &self.doc.nodes[target_id];
        let Some(data) = node.element_data() else {
            return;
        };

        let tagname = data.name.local.as_ref();
        let type_attr = data.attr(local_name!("type"));
        let value = data.attr(local_name!("value"));

        // Checkbox state must exist even if the input never gets a box (e.g. `display: none`
        // inside a `<label>`), so that it can be toggled and matched by `:checked`.
        if let ("input", Some("checkbox" | "radio")) = (tagname, type_attr) {
            let element = self.doc.nodes[target_id].element_data_mut().unwrap();
            if element.checkbox_input_checked().is_none() {
                let checked = element.sarko_checkedness(); // sarko patch: checkedness set before
                element.special_data = SpecialElementData::CheckboxInput(checked);
                element.set_checkbox_input_checked(checked);
            }
            return;
        }

        // Add content of "value" attribute as a text node child if:
        //   - Tag name is
        if let ("input", Some("button" | "submit" | "reset"), Some(value)) =
            (tagname, type_attr, value)
        {
            let value = value.to_string();
            let id = self.create_text_node(&value);
            self.append_children(target_id, &[id]);
            return;
        }
        #[cfg(feature = "file-input")]
        if let ("input", Some("file")) = (tagname, type_attr) {
            let button_id = self.create_element(
                qual_name!("button", html),
                vec![
                    Attribute {
                        name: qual_name!("type", html),
                        value: "button".to_string(),
                    },
                    Attribute {
                        name: qual_name!("tabindex", html),
                        value: "-1".to_string(),
                    },
                ],
            );
            let label_id = self.create_element(qual_name!("label", html), vec![]);
            let text_id = self.create_text_node("No File Selected");
            let button_text_id = self.create_text_node("Browse");
            self.append_children(target_id, &[button_id, label_id]);
            self.append_children(label_id, &[text_id]);
            self.append_children(button_id, &[button_text_id]);
        }
    }
}

fn is_data_url(url: &str) -> bool {
    url.trim_start()
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
}

// sarko patch: set_input_checked_state (parsed "true"/"false") replaced by
// ElementData::sarko_checked_attr_changed (attribute presence, dirty checkedness flag).

/// Type that allows mutable access to the viewport
/// And syncs it back to stylist on drop.
pub struct ViewportMut<'doc> {
    doc: &'doc mut BaseDocument,
    initial_viewport: Viewport,
}
impl ViewportMut<'_> {
    pub fn new(doc: &mut BaseDocument) -> ViewportMut<'_> {
        let initial_viewport = doc.viewport.clone();
        ViewportMut {
            doc,
            initial_viewport,
        }
    }
}
impl Deref for ViewportMut<'_> {
    type Target = Viewport;

    fn deref(&self) -> &Self::Target {
        &self.doc.viewport
    }
}
impl DerefMut for ViewportMut<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.doc.viewport
    }
}
impl Drop for ViewportMut<'_> {
    fn drop(&mut self) {
        if self.doc.viewport == self.initial_viewport {
            return;
        }

        let changes = DeviceChanges::from_viewports(&self.initial_viewport, &self.doc.viewport);
        self.doc.queue_device_changes(changes);
    }
}

#[cfg(test)]
mod test {
    use style::media_queries::MediaType;
    use style::servo_arc::Arc as ServoArc;
    use style_dom::ElementState;

    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use blitz_traits::shell::{ColorScheme, ShellProvider, Viewport};

    use super::{DocumentMutator, NodeId};
    use crate::{Attribute, BaseDocument, DocumentConfig, ElementData, NodeData, qual_name};

    #[test]
    fn unresolvable_relative_urls_are_skipped() {
        // Without a base url, relative urls cannot be resolved against the default
        // `data:` document url. Loading such resources should be skipped, not panic.
        let mut document = BaseDocument::new(DocumentConfig::default());
        let root_id = document.root_node().id;
        let attr = |name, value: &str| Attribute {
            name,
            value: value.to_string(),
        };

        let mut mutator = document.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let img = mutator.create_element(
            qual_name!("img"),
            vec![attr(qual_name!("src"), "image.png")],
        );
        let link = mutator.create_element(
            qual_name!("link"),
            vec![
                attr(qual_name!("rel"), "stylesheet"),
                attr(qual_name!("href"), "style.css"),
            ],
        );
        mutator.append_children(html, &[img, link]);
        mutator.append_children(root_id, &[html]);
        mutator.set_attribute(img, qual_name!("src"), "other.png");
        drop(mutator);

        document.resolve_at_frame_time();
    }

    // sarko patch: a dropped out-of-flow box stayed in its containing block's hoisted list and
    // the next layout indexed the freed slot (163.com, britannica.com, zoho.com).
    #[test]
    fn layout_after_dropping_a_hoisted_box() {
        let mut document = BaseDocument::new(DocumentConfig::default());
        let root_id = document.root_node().id;
        let style = |value: &str| vec![Attribute { name: qual_name!("style"), value: value.to_string() }];

        let mut mutator = document.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let containing = mutator.create_element(qual_name!("div"), style("display:block; position:relative"));
        let middle = mutator.create_element(qual_name!("div"), style("display:block"));
        let hoisted = mutator.create_element(qual_name!("div"), style("display:block; position:absolute"));
        mutator.append_children(middle, &[hoisted]);
        mutator.append_children(containing, &[middle]);
        mutator.append_children(html, &[containing]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);
        document.resolve_at_frame_time();

        document.mutate().remove_and_drop_node(hoisted);
        assert!(document.nodes[containing].extra().is_none_or(|e| e.hoisted_children.borrow().is_empty()));
        document.resolve_at_frame_time();
    }

    // sarko patch: a box that stops being laid out (here moved into an <svg>) keeps the layout
    // parent of its last layout; once that is dropped, a rect query indexed the freed slot
    // ("invalid SlotMap key used").
    #[test]
    fn rect_of_a_box_whose_old_layout_parent_was_dropped() {
        let mut document = BaseDocument::new(DocumentConfig::default());
        let root_id = document.root_node().id;
        let style = |value: &str| vec![Attribute { name: qual_name!("style"), value: value.to_string() }];

        let mut mutator = document.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let old = mutator.create_element(qual_name!("div"), style("display:block"));
        let moved = mutator.create_element(qual_name!("div"), style("display:block"));
        let svg = mutator.create_element(qual_name!("svg", svg), vec![]);
        let group = mutator.create_element(qual_name!("g", svg), vec![]);
        mutator.append_children(svg, &[group]);
        mutator.append_children(old, &[moved]);
        mutator.append_children(html, &[old, svg]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);
        document.resolve_at_frame_time();

        let mut mutator = document.mutate();
        mutator.append_children(group, &[moved]);
        mutator.remove_and_drop_node(old);
        drop(mutator);
        document.resolve_at_frame_time();
        assert!(document.get_client_bounding_rect(moved).is_some());
        assert!(document.offset_rect(moved).is_some());
    }

    // sarko patch: text and comment nodes have no layout data; a geometry query on one must
    // not panic ("`layout_data` is not available on this node kind").
    #[test]
    fn rect_of_a_node_without_a_box() {
        let mut document = BaseDocument::new(DocumentConfig::default());
        let root_id = document.root_node().id;
        let mut mutator = document.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let text = mutator.create_text_node("text");
        let comment = mutator.create_comment_node("comment");
        mutator.append_children(html, &[text, comment]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);
        document.resolve_at_frame_time();
        for id in [text, comment] {
            let _ = document.get_client_bounding_rect(id);
            let _ = document.offset_rect(id);
            document.scroll_into_view(id, Default::default(), crate::ScrollLogicalPosition::Start, crate::ScrollLogicalPosition::Nearest);
        }
    }

    #[test]
    fn removing_href_from_a_link_without_a_loaded_stylesheet() {
        // An icon link never holds a stylesheet, and a stylesheet link holds none
        // until its fetch completes (here it never starts, as the url is unresolvable).
        let mut document = BaseDocument::new(DocumentConfig::default());
        let root_id = document.root_node().id;
        let attr = |name, value: &str| Attribute {
            name,
            value: value.to_string(),
        };

        let mut mutator = document.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let icon = mutator.create_element(
            qual_name!("link"),
            vec![
                attr(qual_name!("rel"), "icon"),
                attr(qual_name!("href"), "favicon.png"),
            ],
        );
        let stylesheet = mutator.create_element(
            qual_name!("link"),
            vec![
                attr(qual_name!("rel"), "stylesheet"),
                attr(qual_name!("href"), "style.css"),
            ],
        );
        mutator.append_children(html, &[icon, stylesheet]);
        mutator.append_children(root_id, &[html]);
        mutator.clear_attribute(icon, qual_name!("href"));
        mutator.clear_attribute(stylesheet, qual_name!("href"));
        drop(mutator);

        document.resolve_at_frame_time();
    }

    #[cfg(feature = "custom-widget")]
    #[test]
    fn custom_widget_replays_initial_attributes() {
        use std::sync::Mutex;

        type AttributeChange = (String, Option<String>, Option<String>);
        struct RecordingWidget(Arc<Mutex<Vec<AttributeChange>>>);

        impl crate::Widget for RecordingWidget {
            fn attribute_changed(&mut self, name: &str, old: Option<&str>, new: Option<&str>) {
                self.0.lock().unwrap().push((
                    name.to_owned(),
                    old.map(str::to_owned),
                    new.map(str::to_owned),
                ));
            }
        }

        for via_mutator in [false, true] {
            for initially_empty in [false, true] {
                let mut document = BaseDocument::new(DocumentConfig::default());
                let attrs = if initially_empty {
                    vec![]
                } else {
                    vec![
                        Attribute {
                            name: qual_name!("title"),
                            value: "initial".into(),
                        },
                        Attribute {
                            name: qual_name!("lang"),
                            value: "".into(),
                        },
                    ]
                };
                let id = document.create_node(NodeData::Element(Box::new(ElementData::new(
                    qual_name!("div"),
                    attrs,
                ))));
                let calls = Arc::new(Mutex::new(Vec::new()));
                let widget = Box::new(RecordingWidget(Arc::clone(&calls)));
                if via_mutator {
                    document.mutate().set_custom_widget(id, widget);
                } else {
                    document.set_custom_widget(id, widget);
                }

                let mut expected = if initially_empty {
                    vec![]
                } else {
                    vec![
                        ("title".into(), None, Some("initial".into())),
                        ("lang".into(), None, Some("".into())),
                    ]
                };
                assert_eq!(*calls.lock().unwrap(), expected);

                let mut mutator = document.mutate();
                mutator.set_attribute(id, qual_name!("title"), "updated");
                mutator.clear_attribute(id, qual_name!("title"));
                expected.extend([
                    (
                        "title".into(),
                        (!initially_empty).then(|| "initial".into()),
                        Some("updated".into()),
                    ),
                    ("title".into(), Some("updated".into()), None),
                ]);
                assert_eq!(*calls.lock().unwrap(), expected);
            }
        }
    }

    #[test]
    fn media_type_defaults_to_screen() {
        let mut document = BaseDocument::new(DocumentConfig::default());
        assert_eq!(*document.media_type(), MediaType::screen());
        assert_eq!(document.stylist_device().media_type(), MediaType::screen());
    }

    #[test]
    fn media_type_honors_config() {
        let mut document = BaseDocument::new(DocumentConfig {
            media_type: Some(MediaType::print()),
            ..Default::default()
        });
        assert_eq!(*document.media_type(), MediaType::print());
        assert_eq!(document.stylist_device().media_type(), MediaType::print());
    }

    #[test]
    fn set_media_type_updates_stylist_device() {
        let mut document = BaseDocument::new(DocumentConfig::default());
        assert_eq!(document.stylist_device().media_type(), MediaType::screen());

        document.set_media_type(MediaType::print());
        assert_eq!(*document.media_type(), MediaType::print());
        assert_eq!(document.stylist_device().media_type(), MediaType::print());
    }

    #[test]
    fn mutator_remove_disabled() {
        let mut document = BaseDocument::new(DocumentConfig::default());
        let id = document.create_node(NodeData::Element(Box::new(ElementData::new(
            qual_name!("button"),
            vec![Attribute {
                name: qual_name!("disabled"),
                value: "".into(),
            }],
        ))));

        let node = document.get_node(id).unwrap();
        assert!(
            node.element_state().contains(ElementState::DISABLED),
            "form node is disabled"
        );
        assert!(
            !node.element_state().contains(ElementState::ENABLED),
            "form node is not enabled yet"
        );

        let mut mutator = document.mutate();
        mutator.clear_attribute(id, qual_name!("disabled"));
        drop(mutator);

        let node = document.get_node(id).unwrap();
        assert!(
            !node.element_state().contains(ElementState::DISABLED),
            "form node is no longer disabled"
        );
        assert!(
            node.element_state().contains(ElementState::ENABLED),
            "form node is enabled"
        );
    }

    #[test]
    fn mutator_set_disabled() {
        let mut document = BaseDocument::new(DocumentConfig::default());
        let id = document.create_node(NodeData::Element(Box::new(ElementData::new(
            qual_name!("button"),
            vec![],
        ))));

        let node = document.get_node(id).unwrap();
        assert!(
            !node.element_state().contains(ElementState::DISABLED),
            "form node is not disabled"
        );
        assert!(
            node.element_state().contains(ElementState::ENABLED),
            "form node is enabled"
        );

        let mut mutator = document.mutate();
        mutator.set_attribute(id, qual_name!("disabled"), "");
        drop(mutator);

        let node = document.get_node(id).unwrap();

        assert!(
            node.element_state().contains(ElementState::DISABLED),
            "form node is disabled"
        );
        assert!(
            !node.element_state().contains(ElementState::ENABLED),
            "form node is no longer enabled enabled"
        );
    }

    #[test]
    fn mutator_set_disabled_invalid_node() {
        let mut document = BaseDocument::new(DocumentConfig::default());
        let id = document.create_node(NodeData::Element(Box::new(ElementData::new(
            qual_name!("a"),
            vec![],
        ))));

        let node = document.get_node(id).unwrap();
        assert!(
            !node.element_state().contains(ElementState::DISABLED),
            "form node is not disabled"
        );
        assert!(
            !node.element_state().contains(ElementState::ENABLED),
            "form node is enabled"
        );

        let mut mutator = document.mutate();
        mutator.set_attribute(id, qual_name!("disabled"), "");
        drop(mutator);

        let node = document.get_node(id).unwrap();
        assert!(
            !node.element_state().contains(ElementState::DISABLED),
            "form node is not disabled"
        );
        assert!(
            !node.element_state().contains(ElementState::ENABLED),
            "form node is enabled"
        );
    }

    #[test]
    fn mutator_id_attribute_updates_id_map() {
        let mut document = BaseDocument::new(DocumentConfig::default());
        let root_id = document.root_node().id;

        let node_id = {
            let mut mutator = document.mutate();
            let node_id = mutator.create_element(
                qual_name!("div"),
                vec![Attribute {
                    name: qual_name!("id"),
                    value: "old".into(),
                }],
            );
            mutator.append_children(root_id, &[node_id]);
            node_id
        };
        assert_eq!(document.get_element_by_id("old"), Some(node_id));

        {
            let mut mutator = document.mutate();
            mutator.set_attribute(node_id, qual_name!("id"), "new");
        }
        assert_eq!(document.get_element_by_id("new"), Some(node_id));
        assert_eq!(document.get_element_by_id("old"), None);

        {
            let mut mutator = document.mutate();
            mutator.clear_attribute(node_id, qual_name!("id"));
        }
        assert_eq!(document.get_element_by_id("new"), None);
    }

    #[test]
    fn get_element_by_id_duplicate_ids_first_in_tree_order_wins() {
        let mut document = BaseDocument::new(DocumentConfig::default());
        let root_id = document.root_node().id;

        let (first_id, second_id) = {
            let mut mutator = document.mutate();
            let first_id = mutator.create_element(qual_name!("div"), vec![]);
            let second_id = mutator.create_element(qual_name!("div"), vec![]);
            mutator.append_children(root_id, &[first_id, second_id]);
            // Assign the id to the later node first so that insertion order
            // differs from tree order
            mutator.set_attribute(second_id, qual_name!("id"), "dup");
            mutator.set_attribute(first_id, qual_name!("id"), "dup");
            (first_id, second_id)
        };
        assert_eq!(document.get_element_by_id("dup"), Some(first_id));

        {
            let mut mutator = document.mutate();
            mutator.remove_node(first_id);
        }
        assert_eq!(document.get_element_by_id("dup"), Some(second_id));
    }

    #[derive(Default)]
    struct RedrawShell {
        redraw_requests: AtomicUsize,
    }

    impl ShellProvider for RedrawShell {
        fn request_redraw(&self) {
            self.redraw_requests.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn mutator_requests_redraw_only_after_mutation() {
        let shell = Arc::new(RedrawShell::default());
        let mut document = BaseDocument::new(DocumentConfig {
            shell_provider: Some(shell.clone()),
            ..Default::default()
        });
        let root_id = document.root_node().id;

        {
            let mut mutator = document.mutate();
            let parent_id = mutator.create_element(qual_name!("div"), vec![]);
            let child_id = mutator.create_element(qual_name!("span"), vec![]);
            mutator.append_children(parent_id, &[child_id]);
            mutator.remove_and_drop_all_children(parent_id);
            mutator.set_attribute(parent_id, qual_name!("id"), "detached");
        }
        assert_eq!(shell.redraw_requests.load(Ordering::Relaxed), 0);

        {
            let mutator = document.mutate();
            assert_eq!(mutator.child_ids(root_id).len(), 0);
        }

        {
            let mut mutator = document.mutate();
            let node_id = mutator.create_element(qual_name!("div"), vec![]);
            mutator.append_children(root_id, &[node_id]);
            mutator.set_attribute(node_id, qual_name!("id"), "in-document");
        }
        assert_eq!(shell.redraw_requests.load(Ordering::Relaxed), 1);

        {
            let mut mutator = document.mutate();
            let parent_id = mutator.create_element(qual_name!("div"), vec![]);
            let child_id = mutator.create_element(qual_name!("span"), vec![]);
            mutator.append_children(root_id, &[parent_id]);
            mutator.append_children(parent_id, &[child_id]);
            mutator.remove_and_drop_all_children(parent_id);
        }
        assert_eq!(shell.redraw_requests.load(Ordering::Relaxed), 2);

        {
            let mut mutator = document.mutate();
            let parent_id = mutator.create_element(qual_name!("div"), vec![]);
            let child_id = mutator.create_element(qual_name!("span"), vec![]);
            let detached_target_id = mutator.create_element(qual_name!("div"), vec![]);
            mutator.append_children(root_id, &[parent_id]);
            mutator.append_children(parent_id, &[child_id]);
            assert_eq!(shell.redraw_requests.load(Ordering::Relaxed), 2);
            mutator.append_children(detached_target_id, &[child_id]);
        }
        assert_eq!(shell.redraw_requests.load(Ordering::Relaxed), 3);
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn devtools_provider_records_in_document_mutations() {
        use blitz_traits::devtools::{
            AttributeChanged, CharacterDataChanged, DevtoolsProvider, MutationRecord, NodeInserted,
            NodeRemoved,
        };
        use std::sync::Mutex;

        #[derive(Default)]
        struct Recorder(Mutex<Vec<MutationRecord>>);
        impl DevtoolsProvider for Recorder {
            fn mutations(&self, records: &[MutationRecord]) {
                self.0.lock().unwrap().extend_from_slice(records);
            }
        }

        let inserted = |parent_id, node_id, previous_sibling_id| {
            MutationRecord::NodeInserted(NodeInserted {
                parent_id,
                node_id,
                previous_sibling_id,
            })
        };
        let removed =
            |parent_id, node_id| MutationRecord::NodeRemoved(NodeRemoved { parent_id, node_id });
        let attr_changed = |node_id, name: &str| {
            MutationRecord::AttributeChanged(AttributeChanged {
                node_id,
                name: name.into(),
            })
        };
        let text_changed =
            |node_id| MutationRecord::CharacterDataChanged(CharacterDataChanged { node_id });

        let recorder = Arc::new(Recorder::default());
        let mut document = BaseDocument::new(DocumentConfig {
            devtools_provider: Some(recorder.clone()),
            ..Default::default()
        });
        let root_id = document.root_node().id;
        let take = || std::mem::take(&mut *recorder.0.lock().unwrap());

        // Building a detached subtree is not reported; inserting it reports its root only
        let mut mutator = document.mutate();
        let div = mutator.create_element(qual_name!("div"), vec![]);
        let text = mutator.create_text_node("a");
        mutator.append_children(div, &[text]);
        mutator.set_attribute(div, qual_name!("id"), "x");
        mutator.set_node_text(text, "b");
        mutator.flush();
        assert!(take().is_empty());
        // Mutations are delivered when the mutator is flushed
        mutator.append_children(root_id, &[div]);
        assert!(take().is_empty());
        mutator.flush();
        assert_eq!(take(), [inserted(root_id, div, None)]);

        mutator.set_attribute(div, qual_name!("class"), "c");
        mutator.clear_attribute(div, qual_name!("class"));
        mutator.clear_attribute(div, qual_name!("class"));
        mutator.set_node_text(text, "c");
        mutator.set_node_text(text, "c");
        mutator.append_text_to_node(text, "d").unwrap();
        let comment = mutator.create_comment_node("e");
        mutator.set_node_text(comment, "f");
        mutator.append_children(div, &[comment]);
        mutator.set_node_text(comment, "g");
        mutator.set_node_text(comment, "g");
        mutator.flush();
        assert_eq!(
            take(),
            [
                attr_changed(div, "class"),
                attr_changed(div, "class"),
                text_changed(text),
                text_changed(text),
                inserted(div, comment, Some(text)),
                text_changed(comment),
            ]
        );
        assert!(matches!(
            &mutator.doc.get_node(comment).unwrap().data,
            NodeData::Comment { contents, .. } if contents == "g"
        ));

        // Moving a node reports its removal and insertion
        let span = mutator.create_element(qual_name!("span"), vec![]);
        mutator.append_children(root_id, &[span]);
        mutator.append_children(span, &[text]);
        mutator.remove_node(span);
        mutator.append_children(root_id, &[span]);
        mutator.remove_and_drop_all_children(span);
        mutator.remove_and_drop_node(div);
        mutator.flush();
        assert_eq!(
            take(),
            [
                inserted(root_id, span, Some(div)),
                removed(div, text),
                inserted(span, text, None),
                removed(root_id, span),
                inserted(root_id, span, Some(div)),
                removed(span, text),
                removed(root_id, div),
            ]
        );

        // Whitespace-only text is skipped when finding the previous sibling
        let ws = mutator.create_text_node(" ");
        let b = mutator.create_element(qual_name!("b"), vec![]);
        mutator.append_children(span, &[ws, b]);
        mutator.flush();
        assert_eq!(take(), [inserted(span, ws, None), inserted(span, b, None)]);
        drop(mutator);
    }

    #[test]
    fn moving_subtree_out_of_document_clears_in_document_flag() {
        let shell = Arc::new(RedrawShell::default());
        let mut document = BaseDocument::new(DocumentConfig {
            shell_provider: Some(shell.clone()),
            ..Default::default()
        });
        let root_id = document.root_node().id;
        let (child_id, grandchild_id, detached_parent_id) = {
            let mut mutator = document.mutate();
            let in_document_parent_id = mutator.create_element(qual_name!("div"), vec![]);
            let child_id = mutator.create_element(qual_name!("div"), vec![]);
            let grandchild_id = mutator.create_element(qual_name!("span"), vec![]);
            let detached_parent_id = mutator.create_element(qual_name!("section"), vec![]);
            mutator.append_children(root_id, &[in_document_parent_id]);
            mutator.append_children(in_document_parent_id, &[child_id]);
            mutator.append_children(child_id, &[grandchild_id]);
            (child_id, grandchild_id, detached_parent_id)
        };
        assert_eq!(shell.redraw_requests.load(Ordering::Relaxed), 1);
        assert!(document.get_node(child_id).unwrap().flags.is_in_document());
        assert!(
            document
                .get_node(grandchild_id)
                .unwrap()
                .flags
                .is_in_document()
        );

        {
            let mut mutator = document.mutate();
            mutator.append_children(detached_parent_id, &[child_id]);
        }
        assert_eq!(shell.redraw_requests.load(Ordering::Relaxed), 2);
        assert!(!document.get_node(child_id).unwrap().flags.is_in_document());
        assert!(
            !document
                .get_node(grandchild_id)
                .unwrap()
                .flags
                .is_in_document()
        );

        {
            let mut mutator = document.mutate();
            mutator.set_attribute(child_id, qual_name!("id"), "detached");
        }
        assert_eq!(shell.redraw_requests.load(Ordering::Relaxed), 2);

        {
            let mut mutator = document.mutate();
            mutator.append_children(root_id, &[child_id]);
        }
        assert_eq!(shell.redraw_requests.load(Ordering::Relaxed), 3);
        assert!(document.get_node(child_id).unwrap().flags.is_in_document());
        assert!(
            document
                .get_node(grandchild_id)
                .unwrap()
                .flags
                .is_in_document()
        );
    }

    #[test]
    fn style_property_updates_nested_layout() {
        let mut document = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let root_id = document.root_node().id;

        let mover_id = {
            let mut mutator = document.mutate();
            let parent_id = mutator.create_element(qual_name!("div"), vec![]);
            let mover_id = mutator.create_element(qual_name!("div"), vec![]);
            mutator.set_style_property(parent_id, "position", "relative");
            mutator.set_style_property(parent_id, "width", "800px");
            mutator.set_style_property(parent_id, "height", "600px");
            mutator.set_style_property(mover_id, "position", "absolute");
            mutator.set_style_property(mover_id, "left", "0px");
            mutator.set_style_property(mover_id, "top", "0px");
            mutator.append_children(parent_id, &[mover_id]);
            mutator.append_children(root_id, &[parent_id]);
            mover_id
        };

        document.resolve_at_frame_time();
        assert_eq!(
            document
                .get_node(mover_id)
                .unwrap()
                .final_layout()
                .location
                .x,
            0.0
        );

        {
            let mut mutator = document.mutate();
            mutator.set_style_property(mover_id, "left", "120px");
        }

        document.resolve_at_frame_time();
        assert_eq!(
            document
                .get_node(mover_id)
                .unwrap()
                .final_layout()
                .location
                .x,
            120.0
        );
    }

    /// Hit testing before the first resolve reaches elements that have no computed styles
    /// yet: a pointer already over a window as it opens.
    #[test]
    fn hit_testing_before_the_first_resolve() {
        let mut document = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let root_id = document.root_node().id;
        {
            let mut mutator = document.mutate();
            let html = mutator.create_element(qual_name!("html", html), vec![]);
            mutator.append_children(root_id, &[html]);
        }
        // Nothing is laid out yet, so nothing is hit; what matters is that it doesn't panic.
        assert!(document.hit(10.0, 10.0).is_none());
    }

    #[test]
    fn style_property_mutation_copies_blocks_in_rule_tree() {
        let mut document = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let root_id = document.root_node().id;

        let div_id = {
            let mut mutator = document.mutate();
            let div_id = mutator.create_element(qual_name!("div"), vec![]);
            mutator.set_style_property(div_id, "width", "100px");
            mutator.set_style_property(div_id, "height", "50px");
            mutator.append_children(root_id, &[div_id]);
            div_id
        };

        let style_block = |document: &BaseDocument| {
            document
                .get_node(div_id)
                .unwrap()
                .element_data()
                .unwrap()
                .style_attribute
                .clone()
                .unwrap()
        };

        let before_resolve = style_block(&document);
        {
            let mut mutator = document.mutate();
            mutator.set_style_property(div_id, "height", "60px");
        }
        // Not yet in the rule tree: mutated in place.
        assert!(ServoArc::ptr_eq(&before_resolve, &style_block(&document)));

        document.resolve_at_frame_time();
        let in_rule_tree = style_block(&document);
        assert!(
            in_rule_tree
                .read_with(&document.guard.read())
                .immutable
                .load(Ordering::Relaxed)
        );

        {
            let mut mutator = document.mutate();
            mutator.set_style_property(div_id, "width", "200px");
        }
        let after_set = style_block(&document);
        assert!(!ServoArc::ptr_eq(&in_rule_tree, &after_set));
        {
            let guard = document.guard.read();
            let old = in_rule_tree.read_with(&guard);
            let new = after_set.read_with(&guard);
            assert_eq!(old.declarations().len(), 2);
            assert_eq!(new.declarations().len(), 2);
            assert_ne!(old, new);
        }

        document.resolve_at_frame_time();
        assert_eq!(
            document.get_node(div_id).unwrap().final_layout().size.width,
            200.0
        );

        let in_rule_tree = style_block(&document);
        {
            let mut mutator = document.mutate();
            mutator.remove_style_property(div_id, "height");
        }
        let after_remove = style_block(&document);
        assert!(!ServoArc::ptr_eq(&in_rule_tree, &after_remove));
        {
            let guard = document.guard.read();
            assert_eq!(in_rule_tree.read_with(&guard).declarations().len(), 2);
            assert_eq!(after_remove.read_with(&guard).declarations().len(), 1);
        }
    }

    fn qual_name(name: &str) -> crate::QualName {
        crate::QualName::new(None, crate::ns!(), crate::LocalName::from(name))
    }

    fn attr(name: &str, value: &str) -> Attribute {
        Attribute {
            name: qual_name(name),
            value: value.to_string(),
        }
    }

    fn div(m: &mut DocumentMutator<'_>, attrs: &[(&str, &str)]) -> NodeId {
        let attrs = attrs.iter().map(|(k, v)| attr(k, v)).collect();
        m.create_element(qual_name!("div"), attrs)
    }

    /// Tag, layout and resolved style of every element and `::before`/`::after`, in tree order.
    type Snapshot = Vec<(String, [f32; 4], Vec<String>)>;

    fn snapshot(doc: &BaseDocument) -> Snapshot {
        let mut out = Vec::new();
        let mut stack = vec![(doc.root_node().id, "")];
        while let Some((id, pseudo)) = stack.pop() {
            let node = doc.get_node(id).unwrap();
            if let Some(el) = node.element_data() {
                let l = node.final_layout();
                let rect = [l.location.x, l.location.y, l.size.width, l.size.height];
                let style = crate::resolved_style_property_names()
                    .iter()
                    .map(|name| doc.resolved_style_value(id, name))
                    .collect();
                out.push((format!("{}{pseudo}", el.name.local), rect, style));
            }
            stack.extend(node.after().map(|id| (id, "::after")));
            stack.extend(node.children.iter().rev().map(|id| (*id, "")));
            stack.extend(node.before().map(|id| (id, "::before")));
        }
        out
    }

    /// Asserts that the incremental result matches the fresh one, element by element,
    /// naming the first differing property.
    fn assert_matches_fresh(incremental: &Snapshot, fresh: &Snapshot) {
        let boxes = |s: &Snapshot| -> Vec<(String, [f32; 4])> {
            s.iter().map(|(n, r, _)| (n.clone(), *r)).collect()
        };
        assert_eq!(
            boxes(incremental),
            boxes(fresh),
            "incremental layout differs from a fresh layout of the mutated document"
        );
        for (i, ((name, _, inc), (_, _, fre))) in incremental.iter().zip(fresh).enumerate() {
            let differing: Vec<String> = crate::resolved_style_property_names()
                .iter()
                .zip(inc.iter().zip(fre))
                .filter(|(_, (a, b))| a != b)
                .map(|(property, (a, b))| format!("{property}: {a:?} vs {b:?}"))
                .collect();
            assert!(
                differing.is_empty(),
                "resolved style of {name} (element {i}) differs from a fresh layout of the mutated document: {}",
                differing.join(", ")
            );
        }
    }

    /// Checks that a document mutated after its first layout ends up with the same layout
    /// and styles as a document built directly in the mutated state. `build` returns the
    /// node ids that `mutate` operates on; the mutation must change the layout or styles.
    fn check_incremental_restyle(
        css: &str,
        build: impl Fn(&mut DocumentMutator<'_>) -> Vec<NodeId>,
        mutate: impl Fn(&mut DocumentMutator<'_>, &[NodeId]),
    ) {
        check_incremental_restyle_steps(css, build, &[&mutate]);
    }

    /// One mutation batch of [`check_incremental_restyle_steps`].
    type Step<'a> = &'a dyn Fn(&mut DocumentMutator<'_>, &[NodeId]);

    /// Like [`check_incremental_restyle`], but each step is a separate mutation batch
    /// with a layout in between; the fresh document applies all steps before its layout.
    fn check_incremental_restyle_steps(
        css: &str,
        build: impl Fn(&mut DocumentMutator<'_>) -> Vec<NodeId>,
        steps: &[Step<'_>],
    ) {
        let new_document = || {
            let mut doc = BaseDocument::new(DocumentConfig {
                viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
                ..Default::default()
            });
            doc.add_user_agent_stylesheet(crate::UserAgentStylesheet::parse(&format!(
                "html, div {{ display: block }} {css}"
            )));
            let root_id = doc.root_node().id;
            let ids = {
                let mut m = doc.mutate();
                let html = m.create_element(qual_name!("html"), vec![]);
                m.append_children(root_id, &[html]);
                build(&mut m)
            };
            (doc, ids)
        };

        let (mut incremental, ids) = new_document();
        incremental.resolve_at_frame_time();
        let before = snapshot(&incremental);
        for mutate in steps {
            mutate(&mut incremental.mutate(), &ids);
            incremental.resolve_at_frame_time();
        }
        let after = snapshot(&incremental);

        let (mut fresh, ids) = new_document();
        for mutate in steps {
            mutate(&mut fresh.mutate(), &ids);
        }
        fresh.resolve_at_frame_time();
        assert_matches_fresh(&after, &snapshot(&fresh));
        assert_ne!(
            before, after,
            "the mutation should change the layout or styles"
        );
    }

    fn parent_with_children(m: &mut DocumentMutator<'_>, count: usize) -> Vec<NodeId> {
        let root_id = m.doc.root_element().id;
        let parent = div(m, &[]);
        let children: Vec<NodeId> = (0..count).map(|_| div(m, &[])).collect();
        m.append_children(parent, &children);
        m.append_children(root_id, &[parent]);
        std::iter::once(parent).chain(children).collect()
    }

    /// `parent > [div.a, div, div, div]` under sibling-combinator rules, one child removed:
    /// `keyed` (the `.a` one) or an unkeyed one between two others.
    fn check_sibling_removal(css: &str, classes: [&'static str; 3], remove: usize) {
        check_incremental_restyle(
            &format!("div {{ width: 100px; height: 10px }} {css}"),
            |m| {
                let ids = parent_with_children(m, 3);
                for (id, class) in ids[1..].iter().zip(classes) {
                    m.set_attribute(*id, qual_name!("class"), class);
                }
                ids
            },
            |m, ids| {
                m.remove_and_drop_node(ids[remove]);
            },
        );
    }

    #[test]
    fn removal_restyles_siblings_by_the_removed_element() {
        check_sibling_removal(".a ~ .b { height: 30px }", ["a", "", "b"], 1);
    }

    #[test]
    fn removal_restyles_siblings_by_the_element_before_it() {
        check_sibling_removal(".a + .b { height: 30px }", ["a", "", "b"], 2);
    }

    #[test]
    fn removal_after_a_class_change_restyles_siblings() {
        check_incremental_restyle(
            "div { width: 100px; height: 10px } .a ~ .b { height: 30px }",
            |m| {
                let ids = parent_with_children(m, 2);
                m.set_attribute(ids[1], qual_name!("class"), "a");
                m.set_attribute(ids[2], qual_name!("class"), "b");
                ids
            },
            // No layout between the two: the snapshot of the removed element is dropped.
            |m, ids| {
                m.clear_attribute(ids[1], qual_name!("class"));
                m.remove_and_drop_node(ids[1]);
            },
        );
    }

    /// `html > parent.hidden > [child, child]`, ids in that order; `.hidden` is `display: none`.
    fn hidden_parent_with_children(m: &mut DocumentMutator<'_>, count: usize) -> Vec<NodeId> {
        let ids = parent_with_children(m, count);
        m.set_attribute(ids[0], qual_name!("class"), "hidden");
        ids
    }

    const HIDDEN_CSS: &str = "div { height: 10px; width: 100px } .hidden { display: none }";

    fn unhide(m: &mut DocumentMutator<'_>, ids: &[NodeId]) {
        m.clear_attribute(ids[0], qual_name!("class"));
    }

    #[test]
    fn attribute_change_in_hidden_subtree_then_unhide() {
        check_incremental_restyle_steps(
            &format!("{HIDDEN_CSS} [data-a] ~ div {{ width: 200px; color: red }}"),
            |m| hidden_parent_with_children(m, 3),
            &[
                &|m, ids| m.set_attribute(ids[1], qual_name("data-a"), "1"),
                &unhide,
            ],
        );
    }

    #[test]
    fn class_change_in_hidden_subtree_then_unhide() {
        check_incremental_restyle_steps(
            &format!("{HIDDEN_CSS} .x {{ width: 200px }} .x div {{ color: red }}"),
            |m| {
                let ids = hidden_parent_with_children(m, 1);
                let grandchild = div(m, &[]);
                m.append_children(ids[1], &[grandchild]);
                ids
            },
            &[
                &|m, ids| m.set_attribute(ids[1], qual_name!("class"), "x"),
                &unhide,
            ],
        );
    }

    #[test]
    fn style_change_in_hidden_subtree_then_unhide() {
        check_incremental_restyle_steps(
            &format!("{HIDDEN_CSS} .half {{ width: 50% }}"),
            |m| {
                let ids = hidden_parent_with_children(m, 1);
                let grandchild = div(m, &[("class", "half")]);
                m.append_children(ids[1], &[grandchild]);
                ids
            },
            &[
                &|m, ids| m.set_attribute(ids[1], qual_name!("style"), "width: 400px"),
                &unhide,
            ],
        );
    }

    #[test]
    fn insert_in_hidden_subtree_then_unhide() {
        check_incremental_restyle_steps(
            &format!("{HIDDEN_CSS} div:last-child {{ height: 30px }} div:empty {{ width: 20px }}"),
            |m| hidden_parent_with_children(m, 1),
            &[
                &|m, ids| {
                    let child = div(m, &[]);
                    m.append_children(ids[0], &[child]);
                },
                &unhide,
            ],
        );
    }

    #[test]
    fn remove_in_hidden_subtree_then_unhide() {
        check_incremental_restyle_steps(
            &format!("{HIDDEN_CSS} div:first-child {{ height: 30px }}"),
            |m| hidden_parent_with_children(m, 2),
            &[
                &|m, ids| {
                    m.remove_and_drop_node(ids[1]);
                },
                &unhide,
            ],
        );
    }

    #[test]
    fn pseudo_rule_matched_in_hidden_subtree_then_unhide() {
        check_incremental_restyle_steps(
            &format!(
                "{HIDDEN_CSS} .x > div::before {{ content: 'a'; display: block; height: 20px }}"
            ),
            |m| {
                let ids = hidden_parent_with_children(m, 1);
                let grandchild = div(m, &[]);
                m.append_children(ids[1], &[grandchild]);
                ids
            },
            &[
                &|m, ids| m.set_attribute(ids[1], qual_name!("class"), "x"),
                &unhide,
            ],
        );
    }

    #[test]
    fn unhide_and_attribute_change_in_one_batch() {
        check_incremental_restyle(
            &format!("{HIDDEN_CSS} [data-a] ~ div {{ width: 200px; color: red }}"),
            |m| hidden_parent_with_children(m, 3),
            |m, ids| {
                unhide(m, ids);
                m.set_attribute(ids[1], qual_name("data-a"), "1");
            },
        );
    }

    #[test]
    fn hide_and_attribute_change_then_unhide() {
        check_incremental_restyle_steps(
            &format!("{HIDDEN_CSS} [data-a] ~ div {{ width: 200px; color: red }}"),
            |m| parent_with_children(m, 3),
            &[
                &|m, ids| {
                    m.set_attribute(ids[0], qual_name!("class"), "hidden");
                    m.set_attribute(ids[1], qual_name("data-a"), "1");
                },
                &unhide,
            ],
        );
    }

    #[test]
    fn hide_then_mutate_then_unhide() {
        check_incremental_restyle_steps(
            &format!("{HIDDEN_CSS} .x {{ color: red }} div:empty {{ width: 20px }}"),
            |m| parent_with_children(m, 2),
            &[
                &|m, ids| m.set_attribute(ids[0], qual_name!("class"), "hidden"),
                &|m, ids| {
                    m.set_attribute(ids[1], qual_name!("class"), "x");
                    m.remove_and_drop_node(ids[2]);
                },
                &unhide,
            ],
        );
    }

    #[test]
    fn class_change_restyles_descendants() {
        check_incremental_restyle(
            "div { height: 10px; width: 100px } .wide div { width: 300px }",
            |m| parent_with_children(m, 1),
            |m, ids| m.set_attribute(ids[0], qual_name!("class"), "wide"),
        );
    }

    #[test]
    fn class_removal_restyles_descendants() {
        check_incremental_restyle(
            "div { height: 10px; width: 100px } .wide div { width: 300px }",
            |m| {
                let ids = parent_with_children(m, 1);
                m.set_attribute(ids[0], qual_name!("class"), "wide");
                ids
            },
            |m, ids| m.clear_attribute(ids[0], qual_name!("class")),
        );
    }

    #[test]
    fn id_change_restyles_children() {
        check_incremental_restyle(
            "div { height: 10px; width: 100px } #x > div { height: 50px }",
            |m| parent_with_children(m, 2),
            |m, ids| m.set_attribute(ids[0], qual_name!("id"), "x"),
        );
    }

    #[test]
    fn attribute_change_restyles_later_siblings() {
        check_incremental_restyle(
            "div { height: 10px; width: 50px } [data-a] ~ div { width: 200px }",
            |m| parent_with_children(m, 3),
            |m, ids| m.set_attribute(ids[1], qual_name("data-a"), "1"),
        );
    }

    #[test]
    fn style_attribute_change_restyles_inheriting_descendants() {
        check_incremental_restyle(
            "div { height: 10px } .em { width: 2em }",
            |m| {
                let root_id = m.doc.root_element().id;
                let parent = div(m, &[]);
                let child = div(m, &[("class", "em")]);
                m.append_children(parent, &[child]);
                m.append_children(root_id, &[parent]);
                vec![parent, child]
            },
            |m, ids| m.set_attribute(ids[0], qual_name!("style"), "font-size: 40px"),
        );
    }

    #[test]
    fn style_width_change_relayouts_descendants() {
        check_incremental_restyle(
            "div { height: 10px } .half { width: 50% }",
            |m| {
                let root_id = m.doc.root_element().id;
                let parent = div(m, &[("style", "width: 400px")]);
                let child = div(m, &[("class", "half")]);
                m.append_children(parent, &[child]);
                m.append_children(root_id, &[parent]);
                vec![parent, child]
            },
            |m, ids| m.set_style_property(ids[0], "width", "200px"),
        );
    }

    #[test]
    fn appending_a_child_restyles_empty_parent() {
        check_incremental_restyle(
            "div { height: 10px; width: 100px } div:empty { height: 30px }",
            |m| parent_with_children(m, 0),
            |m, ids| {
                let child = div(m, &[]);
                m.append_children(ids[0], &[child]);
            },
        );
    }

    #[test]
    fn removing_the_last_child_restyles_empty_parent() {
        check_incremental_restyle(
            "div { height: 10px; width: 100px } div:empty { height: 30px }",
            |m| parent_with_children(m, 1),
            |m, ids| {
                m.remove_and_drop_node(ids[1]);
            },
        );
    }

    #[test]
    fn inserting_a_child_restyles_nth_child_siblings() {
        check_incremental_restyle(
            "div { height: 10px; width: 50px } div:nth-child(2n) { width: 200px }",
            |m| parent_with_children(m, 3),
            |m, ids| {
                let child = div(m, &[]);
                m.insert_nodes_before(ids[1], &[child]);
            },
        );
    }

    #[test]
    fn removing_a_child_restyles_nth_child_siblings() {
        check_incremental_restyle(
            "div { height: 10px; width: 50px } div:nth-child(2n) { width: 200px }",
            |m| parent_with_children(m, 3),
            |m, ids| {
                m.remove_and_drop_node(ids[1]);
            },
        );
    }

    #[test]
    fn appending_a_child_restyles_previous_last_child() {
        check_incremental_restyle(
            "div { height: 10px; width: 50px } div:last-child { width: 200px }",
            |m| parent_with_children(m, 2),
            |m, ids| {
                let child = div(m, &[]);
                m.append_children(ids[0], &[child]);
            },
        );
    }

    #[test]
    fn removing_the_first_child_restyles_new_first_child() {
        check_incremental_restyle(
            "div { height: 10px; width: 50px } div:first-child { width: 200px }",
            |m| parent_with_children(m, 2),
            |m, ids| {
                m.remove_and_drop_node(ids[1]);
            },
        );
    }

    #[test]
    fn inserting_a_sibling_restyles_later_siblings() {
        check_incremental_restyle(
            "div { height: 10px; width: 50px } .a ~ div { width: 200px }",
            |m| parent_with_children(m, 2),
            |m, ids| {
                let child = div(m, &[("class", "a")]);
                m.insert_nodes_before(ids[1], &[child]);
            },
        );
    }

    #[test]
    fn style_change_on_inline_element_rebuilds_inline_layout() {
        check_incremental_restyle(
            "div { width: 300px; font-size: 20px }",
            |m| {
                let root_id = m.doc.root_element().id;
                let block = div(m, &[]);
                let before = m.create_text_node("Text is available under the ");
                let link = m.create_element(qual_name!("a"), vec![]);
                let link_text =
                    m.create_text_node("Creative Commons Attribution-ShareAlike 4.0 License");
                let after = m.create_text_node("; additional terms may apply.");
                m.append_children(link, &[link_text]);
                m.append_children(block, &[before, link, after]);
                m.append_children(root_id, &[block]);
                vec![block, link]
            },
            |m, ids| m.set_attribute(ids[1], qual_name!("style"), "font-size: 40px"),
        );
    }

    #[test]
    fn moving_a_child_restyles_both_parents() {
        check_incremental_restyle(
            "div { height: 10px; width: 50px } div:empty { height: 30px } div:last-child { width: 200px }",
            |m| {
                let root_id = m.doc.root_element().id;
                let a = div(m, &[]);
                let b = div(m, &[]);
                let child = div(m, &[]);
                let other = div(m, &[]);
                m.append_children(a, &[child, other]);
                m.append_children(root_id, &[a, b]);
                vec![a, b, child]
            },
            |m, ids| m.append_children(ids[1], &[ids[2]]),
        );
    }

    #[test]
    fn class_change_recolors_descendants() {
        check_incremental_restyle(
            "div { height: 10px; width: 100px } .x div { color: red }",
            |m| parent_with_children(m, 1),
            |m, ids| m.set_attribute(ids[0], qual_name!("class"), "x"),
        );
    }

    const PSEUDO_CSS: &str = "div { height: 10px; width: 100px } \
        .x > div::before { content: 'a'; display: block; height: 20px }";

    #[test]
    fn class_change_creates_before_pseudo_on_children() {
        check_incremental_restyle(
            PSEUDO_CSS,
            |m| parent_with_children(m, 1),
            |m, ids| m.set_attribute(ids[0], qual_name!("class"), "x"),
        );
    }

    #[test]
    fn class_removal_removes_before_pseudo_on_children() {
        check_incremental_restyle(
            PSEUDO_CSS,
            |m| {
                let ids = parent_with_children(m, 1);
                m.set_attribute(ids[0], qual_name!("class"), "x");
                ids
            },
            |m, ids| m.clear_attribute(ids[0], qual_name!("class")),
        );
    }

    #[test]
    fn attribute_change_creates_after_pseudo_on_later_siblings() {
        check_incremental_restyle(
            "div { height: 10px; width: 100px } \
             [data-a] ~ div::after { content: 'a'; display: block; height: 20px }",
            |m| parent_with_children(m, 2),
            |m, ids| m.set_attribute(ids[1], qual_name("data-a"), ""),
        );
    }

    #[test]
    fn class_change_recolors_before_pseudo_on_children() {
        check_incremental_restyle(
            "div { height: 10px; width: 100px } \
             div::before { content: 'a'; display: block; height: 20px } \
             .x > div::before { color: red }",
            |m| parent_with_children(m, 1),
            |m, ids| m.set_attribute(ids[0], qual_name!("class"), "x"),
        );
    }

    #[test]
    fn attribute_change_recolors_after_pseudo_on_later_siblings() {
        check_incremental_restyle(
            "div { height: 10px; width: 100px } \
             div::after { content: 'a'; display: block; height: 20px } \
             [data-a] ~ div::after { color: red }",
            |m| parent_with_children(m, 2),
            |m, ids| m.set_attribute(ids[1], qual_name("data-a"), ""),
        );
    }

    /// Like `check_incremental_restyle`, with the focus on `ids[focus]` before the first layout.
    fn check_incremental_restyle_with_focus(
        css: &str,
        focus: usize,
        build: impl Fn(&mut DocumentMutator<'_>) -> Vec<NodeId>,
        mutate: impl Fn(&mut DocumentMutator<'_>, &[NodeId]),
    ) {
        let new_document = || {
            let mut doc = BaseDocument::new(DocumentConfig {
                viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
                ..Default::default()
            });
            doc.add_user_agent_stylesheet(crate::UserAgentStylesheet::parse(&format!(
                "html, div {{ display: block }} {css}"
            )));
            let root_id = doc.root_node().id;
            let ids = {
                let mut m = doc.mutate();
                let html = m.create_element(qual_name!("html"), vec![]);
                m.append_children(root_id, &[html]);
                build(&mut m)
            };
            doc.set_focus_to(ids[focus]);
            (doc, ids)
        };

        let (mut incremental, ids) = new_document();
        incremental.resolve_at_frame_time();
        let before = snapshot(&incremental);
        mutate(&mut incremental.mutate(), &ids);
        incremental.resolve_at_frame_time();
        let after = snapshot(&incremental);

        let (mut fresh, ids) = new_document();
        mutate(&mut fresh.mutate(), &ids);
        fresh.resolve_at_frame_time();
        assert_matches_fresh(&after, &snapshot(&fresh));
        assert_ne!(
            before, after,
            "the mutation should change the layout or styles"
        );
    }

    /// `html > [container > [sibling, holder > [input]], other]`, ids in that order.
    fn focus_tree(m: &mut DocumentMutator<'_>) -> Vec<NodeId> {
        let root_id = m.doc.root_element().id;
        let container = div(m, &[]);
        let sibling = div(m, &[]);
        let holder = div(m, &[]);
        let input = m.create_element(qual_name!("input"), vec![]);
        let other = div(m, &[]);
        m.append_children(holder, &[input]);
        m.append_children(container, &[sibling, holder]);
        m.append_children(root_id, &[container, other]);
        vec![container, sibling, holder, input, other]
    }

    #[test]
    fn removing_the_focused_subtree_restyles_focus_within_ancestors() {
        check_incremental_restyle_with_focus(
            "div { height: 10px; width: 100px } div:focus-within { height: 30px }",
            3,
            focus_tree,
            |m, ids| {
                m.remove_and_drop_node(ids[0]);
            },
        );
    }

    #[test]
    fn moving_the_focused_element_restyles_focus_within_ancestors() {
        check_incremental_restyle_with_focus(
            "div { height: 10px; width: 100px } div:focus-within { height: 30px }",
            3,
            focus_tree,
            |m, ids| m.append_children(ids[4], &[ids[3]]),
        );
    }

    /// `html > parent > [" ", child, child, " "]`, ids `[parent, child, child]`.
    fn parent_with_text_and_children(m: &mut DocumentMutator<'_>, count: usize) -> Vec<NodeId> {
        let root_id = m.doc.root_element().id;
        let parent = div(m, &[]);
        let leading = m.create_text_node(" ");
        let children: Vec<NodeId> = (0..count).map(|_| div(m, &[])).collect();
        let trailing = m.create_text_node(" ");
        m.append_children(parent, &[leading]);
        m.append_children(parent, &children);
        m.append_children(parent, &[trailing]);
        m.append_children(root_id, &[parent]);
        std::iter::once(parent).chain(children).collect()
    }

    #[test]
    fn inserting_before_the_first_element_child_restyles_it_across_text() {
        check_incremental_restyle(
            "div > div:first-child { width: 200px }",
            |m| parent_with_text_and_children(m, 2),
            |m, ids| {
                let new = div(m, &[]);
                m.insert_nodes_before(ids[1], &[new]);
            },
        );
    }

    #[test]
    fn inserting_after_the_last_element_child_restyles_it_across_text() {
        check_incremental_restyle(
            "div > div:last-child { width: 200px }",
            |m| parent_with_text_and_children(m, 2),
            |m, ids| {
                let new = div(m, &[]);
                m.insert_nodes_after(ids[2], &[new]);
            },
        );
    }

    #[test]
    fn removing_the_first_element_child_restyles_the_next_across_text() {
        check_incremental_restyle(
            "div > div:first-child { width: 200px }",
            |m| parent_with_text_and_children(m, 2),
            |m, ids| m.remove_node(ids[1]),
        );
    }

    #[test]
    fn removing_the_last_element_child_restyles_the_previous_across_text() {
        check_incremental_restyle(
            "div > div:last-child { width: 200px }",
            |m| parent_with_text_and_children(m, 2),
            |m, ids| m.remove_node(ids[2]),
        );
    }

    #[test]
    fn removing_the_first_child_restyles_nth_child_siblings() {
        check_incremental_restyle(
            "div > div:nth-child(2) { width: 200px }",
            |m| parent_with_children(m, 3),
            |m, ids| m.remove_node(ids[1]),
        );
    }

    #[test]
    fn removing_children_front_to_back_restyles_nth_child_siblings() {
        check_incremental_restyle(
            "div > div:nth-child(2) { width: 200px } div + div { color: red }",
            |m| parent_with_text_and_children(m, 4),
            |m, ids| {
                m.remove_node(ids[1]);
                m.remove_node(ids[2]);
            },
        );
    }

    #[test]
    fn appending_text_restyles_empty_parent() {
        check_incremental_restyle(
            "div { height: 10px; width: 100px } div:empty { height: 30px }",
            |m| parent_with_children(m, 0),
            |m, ids| {
                let text = m.create_text_node("x");
                m.append_children(ids[0], &[text]);
            },
        );
    }

    /// Sibling and child-index selectors only count elements: inserting or removing a comment
    /// or text node must not hint the element siblings (Lit's comment before `<html>` used to
    /// restyle the whole document).
    #[test]
    fn non_element_child_changes_leave_sibling_selectors_alone() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        doc.add_user_agent_stylesheet(crate::UserAgentStylesheet::parse(
            "html, div { display: block } div:first-child, div:last-child, div:nth-child(2), div + div, div ~ div { color: red }",
        ));
        let root_id = doc.root_node().id;
        let ids = {
            let mut m = doc.mutate();
            let html = m.create_element(qual_name!("html"), vec![]);
            m.append_children(root_id, &[html]);
            parent_with_children(&mut m, 3)
        };
        doc.resolve_at_frame_time();
        let hinted = |doc: &BaseDocument| -> Vec<NodeId> {
            ids.iter()
                .copied()
                .filter(|id| {
                    let data = doc.nodes[*id].try_stylo_element_data().unwrap();
                    !data.get().unwrap().hint.is_empty()
                })
                .collect()
        };
        let (comment, text) = {
            let mut m = doc.mutate();
            let comment = m.create_comment_node("");
            m.insert_nodes_before(ids[1], &[comment]);
            let text = m.create_text_node("x");
            m.append_children(ids[0], &[text]);
            (comment, text)
        };
        assert_eq!(hinted(&doc), Vec::<NodeId>::new(), "inserting non-elements hinted siblings");
        doc.resolve_at_frame_time();
        {
            let mut m = doc.mutate();
            m.remove_node(comment);
            m.remove_and_drop_node(text);
        }
        assert_eq!(hinted(&doc), Vec::<NodeId>::new(), "removing non-elements hinted siblings");
    }

    /// Removing a `<style>` relies on the stylist's own invalidation of the removed rules
    /// (no forced full restyle): tag, class, id and `@media`-nested rules all un-apply.
    /// sarko patch: hiding an ancestor, or removing an element from the document, cancels its
    /// CSS animations. Their running animation sets kept the document animating (a full
    /// repaint every frame) forever.
    #[test]
    fn hiding_an_ancestor_cancels_css_animations() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        doc.add_user_agent_stylesheet(crate::UserAgentStylesheet::parse(
            "html, div { display: block } .hidden { display: none }",
        ));
        let root_id = doc.root_node().id;
        let ids = {
            let mut m = doc.mutate();
            let html = m.create_element(qual_name!("html"), vec![]);
            m.append_children(root_id, &[html]);
            let style = m.create_element(qual_name!("style"), vec![]);
            let css = m.create_text_node(
                "@keyframes spin { to { opacity: 0 } } div > div { animation: spin 1s infinite }",
            );
            m.append_children(style, &[css]);
            m.append_children(html, &[style]);
            parent_with_children(&mut m, 2)
        };
        doc.resolve_at_frame_time();
        assert!(doc.sarko_needs_frames(), "the children's animations run");
        doc.mutate().set_attribute(ids[0], qual_name!("class"), "hidden");
        doc.resolve_at_frame_time();
        assert!(!doc.sarko_needs_frames(), "hiding their parent cancelled them");
        doc.mutate().set_attribute(ids[0], qual_name!("class"), "");
        doc.resolve_at_frame_time();
        assert!(doc.sarko_needs_frames(), "shown again, they restart");
        doc.mutate().remove_node(ids[1]);
        doc.mutate().remove_node(ids[2]);
        doc.resolve_at_frame_time();
        assert!(!doc.sarko_needs_frames(), "removing the elements cancelled them");
    }

    #[test]
    fn removing_a_style_element_unapplies_its_rules() {
        check_incremental_restyle(
            "div { height: 10px; width: 100px }",
            |m| {
                let root_id = m.doc.root_element().id;
                let style = m.create_element(qual_name!("style"), vec![]);
                let css = m.create_text_node(
                    "div > div { width: 200px } .a { height: 30px } #b { height: 40px } @media all { .c { width: 50px } }",
                );
                m.append_children(style, &[css]);
                m.append_children(root_id, &[style]);
                let mut ids = parent_with_children(m, 3);
                m.set_attribute(ids[1], qual_name!("class"), "a");
                m.set_attribute(ids[2], qual_name!("id"), "b");
                m.set_attribute(ids[3], qual_name!("class"), "c");
                ids.insert(0, style);
                ids
            },
            |m, ids| m.remove_node(ids[0]),
        );
    }

    #[test]
    fn inserting_at_the_front_restyles_adjacent_sibling_rules() {
        check_incremental_restyle(
            "div + div { color: red } div > div:nth-child(2) { width: 200px }",
            |m| parent_with_text_and_children(m, 3),
            |m, ids| {
                let new = div(m, &[("class", "a")]);
                m.insert_nodes_before(ids[1], &[new]);
            },
        );
    }
}

/// sarko patch: an attribute that takes part in image source selection (sarko_srcset.rs).
fn sarko_image_attr(element: &crate::node::ElementData, attr: &LocalName) -> bool {
    element.name.ns == ns!(html)
        && match &*element.name.local {
            "img" => matches!(&**attr, "src" | "srcset" | "sizes"),
            "embed" => &**attr == "src",
            "object" => &**attr == "data",
            "video" => &**attr == "poster",
            "source" => matches!(&**attr, "srcset" | "sizes" | "media" | "type"),
            _ => false,
        }
}

fn sarko_policy_attr(element: &crate::node::ElementData, attr: &LocalName) -> bool {
    element.name.ns == ns!(html) && &*element.name.local == "img" && matches!(&**attr, "crossorigin" | "referrerpolicy")
}
