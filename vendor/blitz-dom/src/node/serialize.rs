//! Serialization of nodes to HTML, and of inline `<svg>` subtrees to SVG source for usvg.

use html_escape::{encode_quoted_attribute_to_string, encode_text_to_string};
use markup5ever::{Namespace, QualName, local_name, ns};
use style_traits::values::ToCss;
use stylo_taffy::CopyStyleGetters;

use super::{Node, NodeData};

#[derive(Clone, Copy)]
enum OutputStyle {
    Normal,
    Pretty,
}

#[derive(Clone, Copy)]
struct SerializeOpts {
    style: OutputStyle,
    /// Replace `currentColor` in attribute values with the element's computed `color`
    resolve_current_color: bool,
    /// Write the `xmlns` declarations that XML needs and HTML serialization leaves out, so that
    /// the element and attribute namespaces in the output match the DOM
    xml_namespaces: bool,
    /// Leave out the root element's `transform` attribute, which is applied as a CSS transform
    skip_root_transform: bool,
    /// Leave the root background to CSS box painting rather than usvg
    skip_root_background: bool,
    /// sarko patch: write SVG elements' computed paint properties as their `style` attribute.
    /// usvg sees only the serialized subtree, not the page's stylesheets, so rules such as
    /// `.trail path { fill: none; stroke: ... }` were lost (paths filled black). The computed
    /// values already include presentation attributes and the inline style.
    computed_paint: bool,
    /// sarko patch: leave the children out (`Node::svg_shell_source`).
    root_only: bool,
}

impl SerializeOpts {
    const fn html(style: OutputStyle) -> Self {
        Self {
            style,
            resolve_current_color: false,
            xml_namespaces: false,
            skip_root_transform: false,
            skip_root_background: false,
            computed_paint: false,
            root_only: false,
        }
    }
}

const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// sarko patch: HTML fragment serialization's "escaping a string": `&`, U+00A0, `<`, `>`, and
/// in attribute mode `"`. https://html.spec.whatwg.org/multipage/parsing.html#escapingString
fn escape_html(s: &str, attr: bool, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '"' if attr => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

/// sarko patch (SerializeOpts::computed_paint): an SVG element's computed paint properties as a
/// `style` attribute value. `url()` paints keep their attribute (Stylo serializes the absolute
/// URL; usvg resolves only `#id`). The outermost `<svg>`'s opacity and display belong to its
/// CSS box.
fn svg_paint_style(node: &Node, root: bool) -> Option<String> {
    use style::properties::PropertyId;
    let style = node.primary_styles()?;
    let mut out = String::new();
    for name in [
        "fill", "fill-opacity", "fill-rule", "stroke", "stroke-width", "stroke-opacity", "stroke-linecap",
        "stroke-linejoin", "stroke-miterlimit", "stroke-dasharray", "stroke-dashoffset", "opacity", "visibility",
        "display",
    ] {
        if root && matches!(name, "opacity" | "display") {
            continue;
        }
        let Ok(id) = PropertyId::parse_enabled_for_all_content(name) else { continue };
        let Err(longhand) = id.as_shorthand() else { continue };
        let value = style.computed_value_to_string(longhand);
        if value.contains("url(") {
            continue;
        }
        if name == "display" {
            if value == "none" {
                out.push_str("display:none;");
            }
            continue;
        }
        out.push_str(name);
        out.push(':');
        out.push_str(&value);
        out.push(';');
    }
    Some(out)
}

/// sarko patch (SerializeOpts::computed_paint): an element's `width` and `height` when both are
/// CSS px lengths.
fn css_px_size(node: &Node) -> (Option<f32>, Option<f32>) {
    let Some(style) = node.primary_styles() else { return (None, None) };
    let position = style.get_position();
    let px = |size: &style::values::computed::Size| match size {
        style::values::computed::Size::LengthPercentage(l) => l.0.to_length().map(|l| l.px()),
        _ => None,
    };
    (px(&position.width), px(&position.height))
}

/// sarko patch (SerializeOpts::computed_paint): the computed transform (the `transform`
/// attribute and any CSS over it, with `translate`, `rotate`, `scale`, `transform-origin` and
/// `transform-box`) of an element inside an `<svg>`, which usvg reads only as an attribute.
/// `None` when the element has no style (the attribute is then kept).
pub(crate) fn svg_transform(node: &Node) -> Option<Option<kurbo::Affine>> {
    use style::computed_values::transform_box::T as TransformBox;
    use style::values::computed::CSSPixelLength;
    let style = node.primary_styles()?;
    let styles = style.get_box();
    let number = |n: &Node, name: &str, basis: f32| -> Option<f32> {
        let value = n.element_data()?.attrs().iter().find(|a| &*a.name.local == name)?.value.trim();
        match value.strip_suffix('%') {
            Some(percent) => percent.parse::<f32>().ok().map(|p| p * basis / 100.0),
            None => value.trim_end_matches("px").parse().ok(),
        }
    };
    // The nearest viewport: its `viewBox` size, else its own size.
    let (mut width, mut height) = (300.0, 150.0);
    let mut ancestor = node.parent.map(|id| node.with(id));
    while let Some(a) = ancestor {
        if a.data.is_element_with_tag_name(&local_name!("svg")) {
            let view_box = a.element_data().and_then(|el| {
                let attr = el.attrs().iter().find(|x| &*x.name.local == "viewBox")?;
                let v: Vec<f32> = attr.value.split([' ', ',']).filter_map(|n| n.parse().ok()).collect();
                (v.len() == 4).then(|| (v[2], v[3]))
            });
            (width, height) = view_box.unwrap_or_else(|| {
                let (w, h) = css_px_size(a);
                (
                    w.or_else(|| number(a, "width", 300.0)).unwrap_or(width),
                    h.or_else(|| number(a, "height", 150.0)).unwrap_or(height),
                )
            });
            break;
        }
        ancestor = a.parent.map(|id| a.with(id));
    }
    // ponytail: `fill-box` (and `stroke-box`) of shapes with their geometry in attributes;
    // other elements (paths, groups) use the view box, as their bounds are only known to usvg.
    let (mut x, mut y) = (0.0, 0.0);
    if matches!(styles.transform_box, TransformBox::FillBox | TransformBox::ContentBox | TransformBox::StrokeBox) {
        let n = |name: &str, basis: f32| number(node, name, basis).unwrap_or(0.0);
        match node.element_data().map(|el| &*el.name.local) {
            Some("rect" | "image" | "foreignObject") => {
                (x, y) = (n("x", width), n("y", height));
                (width, height) = (n("width", width), n("height", height));
            }
            Some(tag @ ("circle" | "ellipse")) => {
                let (rx, ry) = match tag {
                    "circle" => (n("r", width), n("r", height)),
                    _ => (n("rx", width), n("ry", height)),
                };
                (x, y) = (n("cx", width) - rx, n("cy", height) - ry);
                (width, height) = (2.0 * rx, 2.0 * ry);
            }
            _ => {}
        }
    }
    let reference = euclid::default::Rect::new(
        euclid::default::Point2D::new(CSSPixelLength::new(0.0), CSSPixelLength::new(0.0)),
        euclid::default::Size2D::new(CSSPixelLength::new(width), CSSPixelLength::new(height)),
    );
    let offset = kurbo::Vec2::new(x as f64, y as f64);
    Some(
        crate::resolve_2d_transform(styles, reference)
            .map(|m| kurbo::Affine::translate(offset) * m * kurbo::Affine::translate(-offset)),
    )
}

/// Writes an attribute's serialized name, per the HTML fragment serialization algorithm
fn write_attr_name(name: &QualName, writer: &mut String) {
    match name.ns {
        ns!() | ns!(html) => {}
        ns!(xml) => writer.push_str("xml:"),
        ns!(xmlns) if name.local.as_str() == "xmlns" => {}
        ns!(xmlns) => writer.push_str("xmlns:"),
        ns!(xlink) => writer.push_str("xlink:"),
        _ => {
            if let Some(prefix) = &name.prefix {
                writer.push_str(prefix);
                writer.push(':');
            }
        }
    }
    writer.push_str(&name.local);
}

/// Writes an attribute's name for XML output. An attribute in a namespace other than the
/// predeclared `xml` and `xlink` ones gets a prefix declared on its element, recorded in
/// `declared` so that each prefix is declared once per element. Returns `false` for attributes
/// that can't be written as XML: namespace declarations, which are written from the element and
/// attribute namespaces instead, and names that aren't valid XML names.
fn write_xml_attr_name(
    name: &QualName,
    declared: &mut Vec<(String, Namespace)>,
    writer: &mut String,
) -> bool {
    match name.ns {
        ns!(xmlns) => return false,
        ns!() if name.local.contains(':') || name.local.as_str() == "xmlns" => return false,
        ns!() => {}
        ns!(xml) => writer.push_str("xml:"),
        ns!(xlink) => writer.push_str("xlink:"),
        _ => {
            let prefix = match declared.iter().find(|(_, ns)| *ns == name.ns) {
                Some((prefix, _)) => prefix.clone(),
                None => {
                    let mut prefix = name
                        .prefix
                        .as_deref()
                        .filter(|prefix| !matches!(*prefix, "xml" | "xmlns" | "xlink"))
                        .unwrap_or("ns")
                        .to_string();
                    let base_len = prefix.len();
                    let mut suffix = 0;
                    while declared.iter().any(|(declared, _)| *declared == prefix) {
                        suffix += 1;
                        prefix.truncate(base_len);
                        prefix.push_str(&suffix.to_string());
                    }
                    writer.push_str("xmlns:");
                    writer.push_str(&prefix);
                    writer.push_str("=\"");
                    encode_quoted_attribute_to_string(&name.ns, writer);
                    writer.push_str("\" ");
                    declared.push((prefix.clone(), name.ns.clone()));
                    prefix
                }
            };
            writer.push_str(&prefix);
            writer.push(':');
        }
    }
    writer.push_str(&name.local);
    true
}

impl Node {
    /// Renders the HTML of this node and all its children as a `String` without extra whitespace.
    ///
    /// Example output:
    ///
    /// ```text
    /// <html><head /><body><main id="main"><div class="arbitrary-class" /></main></body></html>
    /// ```
    pub fn outer_html(&self) -> String {
        let mut output = String::new();
        self.write_outer_html(&mut output);
        output
    }

    /// Renders the HTML of this node and all its children as a `String` with whitespace for human
    /// readability.
    ///
    /// Example output:
    ///
    /// ```text
    /// <html>
    ///   <head />
    ///   <body>
    ///     <main id="main">
    ///       <div class="arbitrary-class" />
    ///     </main>
    ///   </body>
    /// </html>
    /// ```
    pub fn outer_html_pretty(&self) -> String {
        let mut output = String::new();
        self.write_outer_html_pretty(&mut output);
        output
    }

    pub fn write_outer_html(&self, writer: &mut String) {
        self.write_outer_html_in_style(writer, SerializeOpts::html(OutputStyle::Normal), 0);
    }

    pub fn write_outer_html_pretty(&self, writer: &mut String) {
        self.write_outer_html_in_style(writer, SerializeOpts::html(OutputStyle::Pretty), 0);
    }

    /// Serializes this `<svg>` subtree as a standalone SVG document for usvg, with
    /// `currentColor` resolved against each element's computed `color`.
    #[cfg(feature = "svg")]
    pub fn svg_source(&self) -> String {
        self.svg_source_in(false)
    }

    /// sarko patch: `svg_source` without the children: all that sizes the box of an `<svg>`
    /// whose root declares its dimensions or a `viewBox` (`BaseDocument::sarko_build_svg`).
    #[cfg(feature = "svg")]
    pub(crate) fn svg_shell_source(&self) -> String {
        self.svg_source_in(true)
    }

    #[cfg(feature = "svg")]
    fn svg_source_in(&self, root_only: bool) -> String {
        let mut output = String::new();
        let opts = SerializeOpts {
            style: OutputStyle::Normal,
            resolve_current_color: true,
            xml_namespaces: true,
            skip_root_transform: true,
            skip_root_background: true,
            computed_paint: true,
            root_only,
        };
        self.write_outer_html_in_style(&mut output, opts, 0);
        output
    }

    /// `svg_source` plus copies of the elements it references by `href="#id"` / `url(#id)` that
    /// live outside this subtree, in a trailing `<defs>`.
    // sarko patch: icon sprites keep `<symbol>`s (and gradients) in one hidden `<svg>` and every
    // icon is `<svg><use href="#icon"/></svg>`; usvg only sees the icon's own subtree, so those
    // icons drew nothing. `currentColor` inside a copied element takes this `<svg>`'s colour
    // (what `<use>` inherits in browsers). Ceiling: a sprite inserted after this `<svg>` was
    // built is not picked up until the `<svg>` is rebuilt.
    #[cfg(feature = "svg")]
    pub fn svg_source_with_external_refs(
        &self,
        by_id: impl Fn(&str) -> Option<blitz_traits::node_id::NodeId>,
    ) -> String {
        let mut source = self.svg_source();
        let color = self
            .primary_styles()
            .map(|s| s.clone_color().to_css_string())
            .unwrap_or_else(|| "black".into());
        let opts = SerializeOpts {
            xml_namespaces: true,
            ..SerializeOpts::html(OutputStyle::Normal)
        };
        let mut defs = String::new();
        let mut seen: Vec<String> = Vec::new();
        let mut pending = svg_fragment_refs(&source);
        while let Some(id) = pending.pop() {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id.clone());
            let Some(target) = by_id(&id)
                .filter(|&t| self.tree()[t].element_data().is_some_and(|e| e.name.ns == ns!(svg)))
            else {
                continue;
            };
            let mut ancestor = Some(target);
            while let Some(a) = ancestor {
                if a == self.id {
                    break;
                }
                ancestor = self.tree()[a].parent;
            }
            if ancestor.is_some() {
                continue; // defined inside this subtree
            }
            let mut copy = String::new();
            self.tree()[target].write_outer_html_in_style(&mut copy, opts, 0);
            let copy = copy.replace("currentColor", &color);
            pending.extend(svg_fragment_refs(&copy));
            defs.push_str(&copy);
        }
        if !defs.is_empty() {
            if let Some(end) = source.rfind("</") {
                source.insert_str(end, &format!("<defs>{defs}</defs>"));
            }
        }
        source
    }

    fn write_outer_html_in_style(&self, writer: &mut String, opts: SerializeOpts, nesting: usize) {
        const INDENT: &str = "  ";
        let style = opts.style;
        let has_children = !opts.root_only && !self.children.is_empty();
        let current_color = opts
            .resolve_current_color
            .then(|| self.primary_styles())
            .flatten()
            .map(|style| style.clone_color())
            .map(|color| color.to_css_string());

        match &self.data {
            NodeData::Document(_) => {}
            // sarko patch: comments serialize as `<!--data-->` (HTML fragment serialization).
            NodeData::Comment { contents, pi } => {
                if let Some(target) = pi {
                    writer.push_str("<?");
                    writer.push_str(target);
                    writer.push(' ');
                    writer.push_str(contents);
                    writer.push_str("?>"); // sarko patch: HTML serializes `?>` too
                } else if !opts.xml_namespaces && !matches!(style, OutputStyle::Pretty) {
                    writer.push_str("<!--");
                    writer.push_str(contents);
                    writer.push_str("-->");
                }
            }
            NodeData::AnonymousBlock(_) => {}
            // NodeData::Doctype { name, .. } => write!(s, "DOCTYPE {name}"),
            NodeData::Text(data) => {
                if matches!(style, OutputStyle::Pretty) {
                    for _ in 0..nesting {
                        writer.push_str(INDENT);
                    }
                }
                let in_raw_text_element = self
                    .parent
                    .and_then(|id| self.tree()[id].data.downcast_element())
                    .is_some_and(|el| {
                        // Documents are parsed with scripting disabled, so `<noscript>` is not raw text
                        el.name.ns == ns!(html)
                            && matches!(
                                el.name.local.as_ref(),
                                "style"
                                    | "script"
                                    | "xmp"
                                    | "iframe"
                                    | "noembed"
                                    | "noframes"
                                    | "plaintext"
                            )
                    });
                if in_raw_text_element {
                    writer.push_str(data.content.as_str());
                } else if !opts.xml_namespaces {
                    escape_html(data.content.as_str(), false, writer);
                } else {
                    encode_text_to_string(data.content.as_str(), writer);
                }
                if matches!(style, OutputStyle::Pretty) {
                    writer.push('\n');
                }
            }
            NodeData::Element(data) => {
                if matches!(style, OutputStyle::Pretty) {
                    for _ in 0..nesting {
                        writer.push_str(INDENT);
                    }
                }
                writer.push('<');
                writer.push_str(&data.name.local);

                if opts.xml_namespaces {
                    let parent_ns = (nesting > 0)
                        .then(|| self.parent.and_then(|id| self.tree()[id].element_data()))
                        .flatten()
                        .map(|parent| &parent.name.ns);
                    if data.name.ns != *parent_ns.unwrap_or(&ns!()) {
                        writer.push_str(" xmlns=\"");
                        encode_quoted_attribute_to_string(&data.name.ns, writer);
                        writer.push('"');
                    }
                    if nesting == 0 {
                        writer.push_str(" xmlns:xlink=\"");
                        writer.push_str(XLINK_NS);
                        writer.push('"');
                    }
                }

                let paint_style = (opts.computed_paint && data.name.ns == ns!(svg))
                    .then(|| svg_paint_style(self, nesting == 0))
                    .flatten();
                // sarko patch: the computed transform replaces the `transform` attribute.
                let transform = (opts.computed_paint
                    && data.name.ns == ns!(svg)
                    && nesting > 0
                    && !matches!(&*data.name.local, "pattern" | "linearGradient" | "radialGradient"))
                .then(|| svg_transform(self))
                .flatten();
                // sarko patch: an outer `<svg>` without a `viewBox` is as large as CSS makes it,
                // and its content is in CSS px; usvg would size it by its content and the box
                // would stretch that.
                let root_size = (opts.computed_paint
                    && nesting == 0
                    && data.name.ns == ns!(svg)
                    // ponytail: under CSS `zoom` the box keeps stretching the content
                    && self.primary_styles().is_some_and(|s| s.effective_zoom.is_one())
                    && !data.attrs().iter().any(|a| &*a.name.local == "viewBox"))
                .then(|| css_px_size(self))
                .and_then(|(w, h)| w.zip(h));
                let mut declared_prefixes = Vec::new();
                for attr in data.attrs() {
                    // sarko patch: the computed paint style replaces the `style` attribute below.
                    if paint_style.is_some() && attr.name.ns == ns!() && attr.name.local == local_name!("style") {
                        continue;
                    }
                    if root_size.is_some() && attr.name.ns == ns!() && matches!(&*attr.name.local, "width" | "height") {
                        continue;
                    }
                    // usvg would apply a `transform-origin` attribute on top.
                    if transform.is_some() && attr.name.ns == ns!() && matches!(&*attr.name.local, "transform" | "transform-origin") {
                        continue;
                    }
                    if opts.skip_root_transform
                        && nesting == 0
                        && attr.name.ns == ns!()
                        && attr.name.local == local_name!("transform")
                    {
                        continue;
                    }
                    writer.push(' ');
                    if opts.xml_namespaces {
                        if !write_xml_attr_name(&attr.name, &mut declared_prefixes, writer) {
                            writer.pop();
                            continue;
                        }
                    } else {
                        write_attr_name(&attr.name, writer);
                    }
                    writer.push_str("=\"");
                    #[allow(clippy::unnecessary_unwrap)] // Convert to if-let chain once stabilised
                    if current_color.is_some() && attr.value.contains("currentColor") {
                        let value = attr
                            .value
                            .replace("currentColor", current_color.as_ref().unwrap());
                        encode_quoted_attribute_to_string(&value, writer);
                    } else if !opts.xml_namespaces {
                        escape_html(&attr.value, true, writer);
                    } else {
                        encode_quoted_attribute_to_string(&attr.value, writer);
                    }
                    if opts.skip_root_background
                        && nesting == 0
                        && attr.name.ns == ns!()
                        && attr.name.local == local_name!("style")
                    {
                        if !attr.value.trim().is_empty() {
                            writer.push(';');
                        }
                        writer.push_str("background-color:initial!important");
                    }
                    writer.push('"');
                }
                if let Some((width, height)) = root_size {
                    writer.push_str(&format!(" width=\"{width}\" height=\"{height}\""));
                }
                if let Some(Some(matrix)) = transform {
                    let [a, b, c, d, e, f] = matrix.as_coeffs();
                    writer.push_str(&format!(" transform=\"matrix({a} {b} {c} {d} {e} {f})\""));
                }
                if let Some(paint) = &paint_style {
                    writer.push_str(" style=\"");
                    encode_quoted_attribute_to_string(paint, writer);
                    if opts.skip_root_background && nesting == 0 {
                        writer.push_str("background-color:initial!important");
                    }
                    writer.push('"');
                } else if opts.skip_root_background
                    && nesting == 0
                    && data.attr(local_name!("style")).is_none()
                {
                    writer.push_str(" style=\"background-color:initial!important\"");
                }
                // sarko patch: HTML serialization (innerHTML) writes `<br>` for void elements
                // and `<p></p>` for empty ones; the self-closing form stays for XML output.
                // https://html.spec.whatwg.org/multipage/parsing.html#serialising-html-fragments
                let void = data.name.ns == ns!(html)
                    && matches!(
                        data.name.local.as_ref(),
                        "area" | "base" | "basefont" | "bgsound" | "br" | "col" | "embed" | "frame" | "hr" | "img" | "input" | "keygen" | "link" | "meta" | "param" | "source" | "track" | "wbr"
                    );
                if !has_children && opts.xml_namespaces {
                    writer.push_str(" /");
                }
                writer.push('>');
                if matches!(style, OutputStyle::Pretty) {
                    writer.push('\n');
                }

                if !has_children && !opts.xml_namespaces && !void {
                    writer.push_str("</");
                    writer.push_str(&data.name.local);
                    writer.push('>');
                }
                if has_children {
                    for &child_id in &self.children {
                        self.tree()[child_id].write_outer_html_in_style(writer, opts, nesting + 1);
                    }

                    if matches!(style, OutputStyle::Pretty) {
                        for _ in 0..nesting {
                            writer.push_str(INDENT);
                        }
                    }
                    writer.push_str("</");
                    writer.push_str(&data.name.local);
                    writer.push('>');
                    if matches!(style, OutputStyle::Pretty) {
                        writer.push('\n');
                    }
                }
            }
        }
    }
}

/// Ids referenced as `href="#id"` (also `xlink:href`) or `url(#id)` in serialized SVG source.
// sarko patch: see `svg_source_with_external_refs`.
#[cfg(feature = "svg")]
fn svg_fragment_refs(source: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for (pat, quoted) in [("href=\"#", false), ("url(#", false), ("url(", true)] {
        for (at, _) in source.match_indices(pat) {
            let mut rest = &source[at + pat.len()..];
            if quoted {
                let Some(r) = ["&quot;#", "'#", "&#x27;#", "&#39;#"]
                    .iter()
                    .find_map(|q| rest.strip_prefix(q))
                else {
                    continue;
                };
                rest = r;
            }
            let end = rest.find(['"', ')', '\'', '&', ' ']).unwrap_or(rest.len());
            if end > 0 {
                ids.push(rest[..end].to_string());
            }
        }
    }
    ids
}

#[cfg(all(test, feature = "svg"))]
mod tests {
    #[test]
    fn svg_fragment_refs_finds_href_and_url() {
        let ids = super::svg_fragment_refs(
            r##"<use href="#a"/><use xlink:href="#b"/><rect fill="url(#c)" stroke="url(&quot;#d&quot;)"/>"##,
        );
        assert_eq!(ids, ["a", "b", "c", "d"]);
    }

    use markup5ever::{LocalName, Namespace, Prefix, QualName, local_name, ns};

    use crate::{Attribute, BaseDocument, DocumentConfig, ElementData, NodeData};

    fn qual_name(prefix: Option<&str>, ns: Namespace, local: &str) -> QualName {
        QualName::new(prefix.map(Prefix::from), ns, LocalName::from(local))
    }

    #[test]
    fn svg_source_declares_namespaces() {
        let mut doc = BaseDocument::new(DocumentConfig::default());
        let mut element = |name: QualName, attrs: Vec<Attribute>| {
            doc.create_node(NodeData::Element(Box::new(ElementData::new(name, attrs))))
        };
        let svg = element(qual_name(None, ns!(svg), "svg"), vec![]);
        let foreign = element(
            qual_name(None, Namespace::from("urn:notsvg"), "rect"),
            vec![],
        );
        let rect = element(
            QualName::new(None, ns!(svg), local_name!("rect")),
            vec![
                Attribute {
                    name: qual_name(Some("svg"), ns!(svg), "href"),
                    value: "#a".into(),
                },
                Attribute {
                    name: qual_name(Some("xlink"), Namespace::from("urn:notxlink"), "href"),
                    value: "#b".into(),
                },
            ],
        );
        doc.mutate().append_children(svg, &[foreign, rect]);

        let source = doc.get_node(svg).unwrap().svg_source();
        assert_eq!(
            source,
            concat!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" style="background-color:initial!important">"#,
                r#"<rect xmlns="urn:notsvg" />"#,
                r##"<rect xmlns:svg="http://www.w3.org/2000/svg" svg:href="#a" xmlns:ns="urn:notxlink" ns:href="#b" />"##,
                "</svg>",
            )
        );
        assert!(crate::util::parse_svg(source.as_bytes(), &Default::default(), None).is_ok());
    }

    #[test]
    fn svg_source_leaves_root_background_to_css() {
        for background in [None, Some(""), Some("background-color:red")] {
            let mut doc = BaseDocument::new(DocumentConfig::default());
            let mut attrs = vec![Attribute {
                name: qual_name(None, ns!(), "background-color"),
                value: "blue".into(),
            }];
            if let Some(value) = background {
                attrs.push(Attribute {
                    name: qual_name(None, ns!(), "style"),
                    value: value.into(),
                });
            }
            let svg = doc.create_node(NodeData::Element(Box::new(ElementData::new(
                qual_name(None, ns!(svg), "svg"),
                attrs,
            ))));
            let style = doc.create_node(NodeData::Element(Box::new(ElementData::new(
                qual_name(None, ns!(svg), "style"),
                vec![],
            ))));
            let text = doc.create_text_node("svg { background-color: green }");
            doc.mutate().append_children(style, &[text]);
            doc.mutate().append_children(svg, &[style]);

            let source = doc.get_node(svg).unwrap().svg_source();
            let image =
                crate::util::parse_svg(source.as_bytes(), &Default::default(), None).unwrap();
            assert!(image.tree.root().children().is_empty(), "{source}");
        }
    }
}
