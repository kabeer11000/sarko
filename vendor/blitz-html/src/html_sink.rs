//! An implementation for Html5ever's sink trait, allowing us to parse HTML into a DOM.

use html5ever::ParseOpts;
use html5ever::tokenizer::TokenizerOpts;
use html5ever::tree_builder::TreeBuilderOpts;
use std::borrow::Cow;
use std::cell::{Cell, Ref, RefCell, RefMut};

use blitz_dom::node::Attribute;
use blitz_dom::{DocumentMutator, HtmlParserProvider, NodeId};
use html5ever::{
    QualName,
    tendril::{StrTendril, TendrilSink},
    tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink},
};

/// Convert an html5ever Attribute which uses tendril for its value to a blitz Attribute
/// which uses String.
fn html5ever_to_blitz_attr(attr: html5ever::Attribute) -> Attribute {
    Attribute {
        name: attr.name,
        value: attr.value.to_string(),
    }
}

#[derive(Copy, Clone, Default, Debug)]
pub struct HtmlProvider;

impl HtmlParserProvider for HtmlProvider {
    fn parse_inner_html<'m2, 'doc2>(
        &self,
        mutr: &'m2 mut DocumentMutator<'doc2>,
        element_id: NodeId,
        html: &str,
    ) {
        DocumentHtmlParser::parse_inner_html_into_mutator(mutr, element_id, html);
    }

    fn parse_document(
        &self,
        html: &str,
        config: blitz_dom::DocumentConfig,
    ) -> Box<dyn blitz_dom::Document> {
        Box::new(crate::HtmlDocument::from_html(html, config))
    }
}

pub struct DocumentHtmlParser<'m, 'doc> {
    document_mutator: RefCell<&'m mut DocumentMutator<'doc>>,

    /// Errors that occurred during parsing.
    pub errors: RefCell<Vec<Cow<'static, str>>>,

    /// The document's quirks mode.
    pub quirks_mode: Cell<QuirksMode>,
    pub is_xml: bool,
    // sarko patch: parse a whole document into an element standing for the document
    // (Document.parseHTMLUnsafe): the node used as the document, and where the quirks mode the
    // parser found is reported (instead of being dropped with the sink).
    root_override: Option<NodeId>,
    quirks_out: Option<std::rc::Rc<Cell<QuirksMode>>>,
}

impl<'m, 'doc> DocumentHtmlParser<'m, 'doc> {
    #[track_caller]
    /// Get a mutable borrow of the DocumentMutator
    fn mutr(&self) -> RefMut<'_, &'m mut DocumentMutator<'doc>> {
        self.document_mutator.borrow_mut()
    }
}

impl<'m, 'doc> DocumentHtmlParser<'m, 'doc> {
    pub fn new(mutr: &'m mut DocumentMutator<'doc>) -> DocumentHtmlParser<'m, 'doc> {
        DocumentHtmlParser {
            document_mutator: RefCell::new(mutr),
            errors: RefCell::new(Vec::new()),
            quirks_mode: Cell::new(QuirksMode::NoQuirks),
            is_xml: false,
            root_override: None,
            quirks_out: None,
        }
    }

    /// sarko patch: parse `html` as a whole HTML document whose nodes go under `root` (an
    /// element of this document standing in for a new Document). Returns true in quirks mode.
    pub fn parse_document_into<'a, 'd>(mutr: &'a mut DocumentMutator<'d>, root: NodeId, html: &str, scripting: bool) -> bool {
        let quirks = std::rc::Rc::new(Cell::new(QuirksMode::NoQuirks));
        let mut sink = DocumentHtmlParser::new(mutr);
        sink.root_override = Some(root);
        sink.quirks_out = Some(quirks.clone());
        let opts = ParseOpts {
            tokenizer: TokenizerOpts::default(),
            tree_builder: TreeBuilderOpts { exact_errors: false, scripting_enabled: scripting, iframe_srcdoc: false, drop_doctype: true, quirks_mode: QuirksMode::NoQuirks },
        };
        html5ever::parse_document(sink, opts).from_utf8().read_from(&mut html.as_bytes()).unwrap();
        quirks.get() == QuirksMode::Quirks
    }

    /// sarko patch: [`parse_document_into`](Self::parse_document_into) for XML (DOMParser).
    pub fn parse_xml_document_into<'a, 'd>(mutr: &'a mut DocumentMutator<'d>, root: NodeId, xml: &str) {
        let mut sink = DocumentHtmlParser::new(mutr);
        sink.is_xml = true;
        sink.root_override = Some(root);
        xml5ever::driver::parse_document(sink, Default::default()).from_utf8().read_from(&mut xml.as_bytes()).unwrap();
    }

    /// Detects documents without an XML or DOCTYPE declaration whose root `<html>` element
    /// declares the XHTML namespace (e.g. `<html xmlns="http://www.w3.org/1999/xhtml">`)
    fn root_element_has_xhtml_namespace(html: &str) -> bool {
        let rest = html.trim_start_matches('\u{feff}').trim_start();
        let Some(rest) = rest.strip_prefix("<html") else {
            return false;
        };
        let Some(tag_end) = rest.find('>') else {
            return false;
        };
        rest[..tag_end].contains("xmlns=\"http://www.w3.org/1999/xhtml\"")
            || rest[..tag_end].contains("xmlns='http://www.w3.org/1999/xhtml'")
    }

    pub fn parse_into_mutator<'a, 'd>(mutr: &'a mut DocumentMutator<'d>, html: &str) {
        let is_xhtml_doc = html.starts_with("<?xml")
            // sarko patch: the doctype only, not its whole line: a minified page's first line
            // holds scripts, and one naming "application/xhtml+xml" parsed Google Maps as XML.
            || html.starts_with("<!DOCTYPE") && {
                let doctype = html.split('>').next().unwrap_or("");
                doctype.contains("XHTML") || doctype.contains("xhtml")
            }
            || Self::root_element_has_xhtml_namespace(html);

        if is_xhtml_doc {
            Self::parse_xml_into_mutator(mutr, html);
        } else {
            // Parse as HTML
            let mut sink = DocumentHtmlParser::new(mutr);
            sink.is_xml = false;
            let opts = ParseOpts {
                // sarko patch: the document's decoder already removed its BOM (Encoding
                // "decode"); a second U+FEFF is content (WPT encoding/remove-only-one-bom).
                tokenizer: TokenizerOpts { discard_bom: false, ..TokenizerOpts::default() },
                tree_builder: TreeBuilderOpts {
                    exact_errors: false,
                    scripting_enabled: crate::SARKO_SCRIPTING.load(std::sync::atomic::Ordering::Relaxed), // sarko patch: see SARKO_SCRIPTING
                    iframe_srcdoc: false,
                    drop_doctype: true,
                    quirks_mode: QuirksMode::NoQuirks,
                },
            };
            html5ever::parse_document(sink, opts)
                .from_utf8()
                .read_from(&mut html.as_bytes())
                .unwrap();
        }
    }

    /// Parse the input as XML (XHTML), regardless of its content.
    ///
    /// [`parse_into_mutator`](Self::parse_into_mutator) sniffs the content to decide between HTML
    /// and XML parsing, but the sniffing cannot detect all XHTML documents (e.g. ones with an
    /// `<!DOCTYPE html>` doctype). Callers which know the document is XHTML from out-of-band
    /// information (a `Content-Type` header or an `.xht`/`.xhtml` file extension) should use
    /// this method instead.
    pub fn parse_xml_into_mutator<'a, 'd>(mutr: &'a mut DocumentMutator<'d>, xml: &str) {
        let mut sink = DocumentHtmlParser::new(mutr);
        sink.is_xml = true;
        xml5ever::driver::parse_document(sink, Default::default())
            .from_utf8()
            .read_from(&mut xml.as_bytes())
            .unwrap();
    }

    pub fn parse_inner_html_into_mutator<'a, 'd>(
        mutr: &'a mut DocumentMutator<'d>,
        element_id: NodeId,
        html: &str,
    ) {
        // sarko patch: see fast_inner. Only for an element just emptied by the caller.
        if mutr.child_ids(element_id).is_empty() && crate::fast_inner::parse(mutr, element_id, html) {
            return;
        }
        Self::parse_inner_html_slow(mutr, element_id, html);
    }

    /// The html5ever path, for markup the fast path refuses.
    pub(crate) fn parse_inner_html_slow<'a, 'd>(
        mutr: &'a mut DocumentMutator<'d>,
        element_id: NodeId,
        html: &str,
    ) {
        // sarko patch: html5ever appends its fragment root `<html>` to the document. Appending
        // it to the real document node put a second root element in the document: every
        // innerHTML set restyled the whole document (the old root became a non-last child, so
        // `:last-child`-style flags hinted it with restyle_subtree), and every parsed node was
        // attached, styled-invalidated and moved again. A detached stand-in keeps the parse off
        // the document; the children are attached once, below.
        let stand_in = mutr.create_element(
            QualName::new(None, html5ever::ns!(html), html5ever::local_name!("div")),
            Vec::new(),
        );
        let mut sink = DocumentHtmlParser::new(mutr);
        sink.root_override = Some(stand_in);

        let opts = ParseOpts {
            tokenizer: TokenizerOpts::default(),
            tree_builder: TreeBuilderOpts {
                exact_errors: false,
                scripting_enabled: crate::SARKO_SCRIPTING.load(std::sync::atomic::Ordering::Relaxed), // sarko patch: see SARKO_SCRIPTING
                iframe_srcdoc: false,
                drop_doctype: true,
                quirks_mode: QuirksMode::NoQuirks,
            },
        };
        html5ever::driver::parse_fragment_for_element(sink, opts, element_id, false, None)
            .from_utf8()
            .read_from(&mut html.as_bytes())
            .unwrap();

        // html5ever creates a fragment root under the (stand-in) document and parses the nodes into
        // it. Move its children to element_id, then drop the stand-in with the fragment root.
        let fragment_root_id = mutr.last_child_id(stand_in).unwrap();
        let child_ids = mutr.child_ids(fragment_root_id);
        mutr.append_children(element_id, &child_ids);
        mutr.remove_and_drop_node(stand_in);
    }
}

impl<'m, 'doc> TreeSink for DocumentHtmlParser<'m, 'doc> {
    type Output = ();

    // we use the ID of the nodes in the tree as the handle
    type Handle = NodeId;

    type ElemName<'a>
        = Ref<'a, QualName>
    where
        Self: 'a;

    fn finish(self) -> Self::Output {
        #[cfg(feature = "tracing")]
        for error in self.errors.borrow().iter() {
            tracing::error!("{error}");
        }
    }

    fn parse_error(&self, msg: Cow<'static, str>) {
        self.errors.borrow_mut().push(msg);
    }

    fn get_document(&self) -> Self::Handle {
        if let Some(root) = self.root_override {
            return root; // sarko patch: parse_document_into
        }
        self.document_mutator.borrow().doc.root_node().id
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        Ref::map(self.document_mutator.borrow(), |docm| {
            docm.element_name(*target)
                .expect("TreeSink::elem_name called on a node which is not an element!")
        })
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<html5ever::Attribute>,
        _flags: ElementFlags,
    ) -> Self::Handle {
        let attrs = attrs.into_iter().map(html5ever_to_blitz_attr).collect();
        self.mutr().create_element(name, attrs)
    }

    fn create_comment(&self, text: StrTendril) -> Self::Handle {
        // sarko patch: HTML processing instructions, see html_pi.
        if !self.is_xml {
            if let Some((target, data)) = html_pi(&text) {
                return self.mutr().create_pi_node(target, data);
            }
        }
        self.mutr().create_comment_node(&text)
    }

    // sarko patch: processing instructions of XML documents (the XML declaration is not one).
    fn create_pi(&self, target: StrTendril, data: StrTendril) -> Self::Handle {
        if target.eq_ignore_ascii_case("xml") {
            return self.mutr().create_comment_node("");
        }
        self.mutr().create_pi_node(&target, &data)
    }

    fn append(&self, parent_id: &Self::Handle, child: NodeOrText<Self::Handle>) {
        match child {
            NodeOrText::AppendNode(id) => self.mutr().append_children(*parent_id, &[id]),
            // If content to append is text, first attempt to append it to the last child of parent.
            // Else create a new text node and append it to the parent
            NodeOrText::AppendText(text) => {
                let last_child_id = self.mutr().last_child_id(*parent_id);
                let has_appended = if let Some(id) = last_child_id {
                    self.mutr().append_text_to_node(id, &text).is_ok()
                } else {
                    false
                };
                if !has_appended {
                    let new_child_id = self.mutr().create_text_node(&text);
                    self.mutr().append_children(*parent_id, &[new_child_id]);
                }
            }
        }
    }

    // Note: The tree builder promises we won't have a text node after the insertion point.
    // https://github.com/servo/html5ever/blob/main/rcdom/lib.rs#L338
    fn append_before_sibling(&self, sibling_id: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        match new_node {
            NodeOrText::AppendNode(id) => self.mutr().insert_nodes_before(*sibling_id, &[id]),
            // If content to append is text, first attempt to append it to the node before sibling_node
            // Else create a new text node and insert it before sibling_node
            NodeOrText::AppendText(text) => {
                let previous_sibling_id = self.mutr().previous_sibling_id(*sibling_id);
                let has_appended = if let Some(id) = previous_sibling_id {
                    self.mutr().append_text_to_node(id, &text).is_ok()
                } else {
                    false
                };
                if !has_appended {
                    let new_child_id = self.mutr().create_text_node(&text);
                    self.mutr()
                        .insert_nodes_before(*sibling_id, &[new_child_id]);
                }
            }
        };
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        if self.mutr().node_has_parent(*element) {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
        // Ignore. We don't care about the DOCTYPE for now.
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        // Parse a template element's children into its (detached, inert)
        // "template contents" fragment node rather than into the element itself
        self.mutr().template_contents(*target)
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.quirks_mode.set(mode);
        if let Some(out) = &self.quirks_out {
            out.set(mode); // sarko patch: parse_document_into
        }
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<html5ever::Attribute>) {
        let attrs = attrs.into_iter().map(html5ever_to_blitz_attr).collect();
        self.mutr().add_attrs_if_missing(*target, attrs);
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        self.mutr().remove_node(*target);
    }

    fn reparent_children(&self, old_parent_id: &Self::Handle, new_parent_id: &Self::Handle) {
        self.mutr()
            .reparent_children(*old_parent_id, *new_parent_id);
    }
}

/// sarko patch: `<?target data?>` in HTML (the spec's "processing instruction" tokenizer states).
/// html5ever 0.40 still reads `<?` as a bogus comment ending at the first `>`, so its text is
/// split here: (target, data), or None where the spec keeps a comment. A target is ASCII only and
/// ends at white space, `?` or the end, so lit's `<?lit$123$>` markers stay comments.
// ponytail: a real `<!--?name-->` and `</?name>` become PIs too, and a PI cut off by EOF is kept;
// html5ever with the real tokenizer states fixes all three.
fn html_pi(comment: &str) -> Option<(&str, &str)> {
    const WS: [char; 4] = ['\t', '\n', '\x0c', ' '];
    let text = comment.strip_prefix('?')?;
    if !text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
        return None;
    }
    let end = text.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')).unwrap_or(text.len());
    let (target, rest) = text.split_at(end);
    let ends = rest.is_empty() || rest.starts_with('?') || rest.starts_with(WS);
    if !ends || target.eq_ignore_ascii_case("xml") || target.eq_ignore_ascii_case("xml-stylesheet") {
        return None;
    }
    let data = rest.trim_start_matches(WS);
    Some((target, data.strip_suffix('?').unwrap_or(data)))
}

/// The case table of WPT html/syntax/parsing/processing-instruction-parsing.html.
#[test]
fn processing_instructions() {
    use blitz_dom::{BaseDocument, DocumentConfig, NodeData};

    let config = DocumentConfig { html_parser_provider: Some(std::sync::Arc::new(HtmlProvider)), ..Default::default() };
    let mut doc = BaseDocument::new(config);
    let div = {
        let mut m = doc.mutate();
        let div = m.create_element(QualName::new(None, html5ever::ns!(html), html5ever::local_name!("div")), Vec::new());
        let root = m.doc.root_node().id;
        m.append_children(root, &[div]);
        div
    };
    let cases = [
        ("<?foo bar?>", "pi:foo:bar"),
        ("<?foo  bar ?>", "pi:foo:bar "),
        ("<?foo?>", "pi:foo:"),
        ("<?foo bar>", "pi:foo:bar"),
        ("<?foo>", "pi:foo:"),
        ("<?foo??>", "pi:foo:?"),
        ("<?foo a??>", "pi:foo:a?"),
        ("<?FOO?>", "pi:FOO:"),
        ("<?_foo?>", "pi:_foo:"),
        ("<?foo-2_x y?>", "pi:foo-2_x:y"),
        ("<?foo\nbar?>", "pi:foo:bar"),
        ("<?foo bar\r\nbaz?>", "pi:foo:bar\nbaz"),
        ("<?xmlfoo?>", "pi:xmlfoo:"),
        ("<?xml version=\"1.0\"?>", "comment:?xml version=\"1.0\"?"),
        ("<?XML?>", "comment:?XML?"),
        ("<?Xml-StyleSheet?>", "comment:?Xml-StyleSheet?"),
        ("<? foo?>", "comment:? foo?"),
        ("<?-foo?>", "comment:?-foo?"),
        ("<?f=oo?>", "comment:?f=oo?"),
        ("<??>", "comment:??"),
        ("<?>", "comment:?"),
        ("<?lit$123456789$>", "comment:?lit$123456789$"),
    ];
    for (html, expected) in cases {
        doc.mutate().remove_and_drop_all_children(div);
        doc.mutate().set_inner_html(div, html);
        let first = doc.get_node(div).unwrap().children[0];
        let got = match &doc.get_node(first).unwrap().data {
            NodeData::Comment { contents, pi: Some(target) } => format!("pi:{target}:{contents}"),
            NodeData::Comment { contents, pi: None } => format!("comment:{contents}"),
            _ => String::new(),
        };
        assert_eq!(got, expected, "{html:?}");
    }
}

/// sarko patch: innerHTML parsing must not attach anything to the document node. It used to
/// append html5ever's fragment root there, which made the real root a non-last child and
/// restyled the whole document on every innerHTML set.
#[test]
fn inner_html_leaves_the_document_alone() {
    use blitz_dom::DocumentConfig;

    let html = "<!DOCTYPE html><html><head><style>:last-child { color: red }</style></head><body><ul></ul></body></html>";
    let config = DocumentConfig {
        html_parser_provider: Some(std::sync::Arc::new(HtmlProvider)),
        ..Default::default()
    };
    let mut doc = crate::HtmlDocument::from_html(html, config);
    doc.resolve_at_frame_time();
    let root = doc.root_element().id;
    let ul = doc.query_selector("ul").unwrap().unwrap();
    doc.mutate().set_inner_html(ul, "<li>a</li><li>b</li>");

    let doc_node = doc.root_node();
    let elements = doc_node.children.iter().filter(|id| doc.get_node(**id).unwrap().is_element());
    assert_eq!(elements.count(), 1, "only the root element is a child of the document");
    let root_hint_empty = doc.get_node(root).unwrap().try_stylo_element_data().unwrap().get().unwrap().hint.is_empty();
    assert!(root_hint_empty, "the root element must not be hinted for restyle");
    assert_eq!(doc.get_node(ul).unwrap().children.len(), 2);
    doc.resolve_at_frame_time();
    let li = doc.get_node(ul).unwrap().children[1];
    assert!(doc.get_node(li).unwrap().primary_styles().is_some(), "inserted nodes are styled");
}

#[test]
fn parses_some_html() {
    use blitz_dom::{BaseDocument, DocumentConfig};

    let html = "<!DOCTYPE html><html><body><h1>hello world</h1></body></html>";
    let mut doc = BaseDocument::new(DocumentConfig::default());
    let mut mutr = doc.mutate();
    let sink = DocumentHtmlParser::new(&mut mutr);

    html5ever::parse_document(sink, Default::default())
        .from_utf8()
        .read_from(&mut html.as_bytes())
        .unwrap();

    drop(mutr);
    doc.print_tree()

    // Now our tree should have some nodes in it
}

#[test]
fn a_script_naming_xhtml_on_the_doctype_line_stays_html() {
    let html = "<!DOCTYPE html><body><script>for(;a<b;)x='application/xhtml+xml'</script>";
    use blitz_dom::{BaseDocument, DocumentConfig};

    let mut doc = BaseDocument::new(DocumentConfig::default());
    let mut mutr = doc.mutate();
    DocumentHtmlParser::parse_into_mutator(&mut mutr, html);
    drop(mutr);
    let script = doc.query_selector("script").unwrap().unwrap();
    assert_eq!(doc.get_node(script).unwrap().text_content(), "for(;a<b;)x='application/xhtml+xml'");
}
