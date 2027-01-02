//! SVG image data and CSS intrinsic sizing for SVG.

use std::sync::Arc;

use blitz_traits::node_id::NodeId;
use markup5ever::local_name;
use usvg::roxmltree;

/// Dimensions declared on the root `<svg>` element, before any resolution.
///
/// Unlike [`usvg::Tree::size`], which always produces a concrete size, this
/// preserves what the SVG actually declared: absent attributes are `None` and
/// percentage lengths are kept unresolved.
#[derive(Debug, Clone, Copy, Default)]
pub struct SvgIntrinsicDimensions {
    /// The root `width` attribute, if declared. Percentages are unresolved.
    pub width: Option<svgtypes::Length>,
    /// The root `height` attribute, if declared. Percentages are unresolved.
    pub height: Option<svgtypes::Length>,
    /// The root `viewBox`, if declared and valid.
    pub view_box: Option<usvg::NonZeroRect>,
    /// The root `preserveAspectRatio` (default `xMidYMid meet`).
    pub preserve_aspect_ratio: svgtypes::AspectRatio,
    /// Whether the root declared a `viewBox` with a zero width or height,
    /// which disables rendering of the element per the SVG spec.
    pub degenerate_view_box: bool,
}

impl SvgIntrinsicDimensions {
    /// Extract the `width`/`height`/`viewBox` attributes declared on the root
    /// element of an already-parsed SVG document, with absent attributes as
    /// `None` and percentages unresolved. [`usvg::Tree`] does not preserve
    /// these (it always resolves to a concrete size), so they are read from
    /// the XML document here.
    pub fn from_xmltree(doc: &roxmltree::Document) -> Self {
        let root = doc.root_element();

        let parse_length = |name: &str| -> Option<svgtypes::Length> {
            root.attribute(name)?.parse::<svgtypes::Length>().ok()
        };
        // Parsed manually rather than via `svgtypes::ViewBox`, which rejects
        // zero sizes: a zero `viewBox` width/height is distinguished from an
        // invalid `viewBox` as it disables rendering of the element.
        let view_box_dims = root.attribute("viewBox").and_then(|s| {
            let mut numbers = svgtypes::NumberListParser::from(s);
            let x = numbers.next()?.ok()? as f32;
            let y = numbers.next()?.ok()? as f32;
            let w = numbers.next()?.ok()? as f32;
            let h = numbers.next()?.ok()? as f32;
            (numbers.next().is_none() && w.is_finite() && h.is_finite() && w >= 0.0 && h >= 0.0)
                .then_some((x, y, w, h))
        });
        let view_box =
            view_box_dims.and_then(|(x, y, w, h)| usvg::NonZeroRect::from_xywh(x, y, w, h));
        let degenerate_view_box = view_box_dims.is_some_and(|(_, _, w, h)| w == 0.0 || h == 0.0);
        let preserve_aspect_ratio = root
            .attribute("preserveAspectRatio")
            .and_then(|s| s.parse().ok())
            .unwrap_or_default();

        Self {
            width: parse_length("width"),
            height: parse_length("height"),
            view_box,
            preserve_aspect_ratio,
            degenerate_view_box,
        }
    }
}

/// A parsed SVG image.
///
/// usvg always resolves the root `<svg>` to a concrete [`usvg::Tree::size`],
/// falling back to the `viewBox` size when `width`/`height` are absent or given
/// as percentages. For CSS sizing purposes, however, such an SVG has *no*
/// intrinsic width/height (only an intrinsic aspect ratio). The accessors on
/// this type resolve the CSS intrinsic dimensions from the declared root
/// attributes, which are captured at parse time.
#[derive(Debug, Clone)]
pub struct SvgImageData {
    /// The parsed SVG tree.
    pub tree: Arc<usvg::Tree>,
    /// The dimensions declared on the root `<svg>` element.
    pub intrinsic_dimensions: SvgIntrinsicDimensions,
    /// sarko patch: the background colour of the root's `style` attribute as sRGB bytes, which
    /// fills the viewport of an SVG image (usvg drops it; an inline `<svg>` has a CSS box).
    /// ponytail: a colour in the attribute only, not `<style>` rules, gradients or images.
    pub background: Option<[u8; 4]>,
}

/// sarko patch: see [`SvgImageData::background`].
fn root_background(style: &str) -> Option<[u8; 4]> {
    let color = style.split(';').filter_map(|declaration| {
        let (name, value) = declaration.split_once(':')?;
        let name = name.trim();
        let background = name.eq_ignore_ascii_case("background") || name.eq_ignore_ascii_case("background-color");
        background.then(|| value.trim().parse::<svgtypes::Color>().ok())?
    });
    let color = color.last()?;
    Some([color.red, color.green, color.blue, color.alpha])
}

/// sarko patch: usvg computes Group/Path bounding boxes lazily (`OnceLock<Box<..>>`) on first
/// use, which is the paint, and painting runs outside every arena: the boxes landed on the
/// system heap while the tree lives in the tab arena, and a tab revived in another process
/// crashed on the dangling pointers (mdn, background SVG). Force every one of them here, at parse
/// time, where the allocation goes to the document's arena.
fn sarko_force_bounding_boxes(tree: &usvg::Tree) {
    fn group(g: &usvg::Group) {
        let _ = (g.bounding_box(), g.abs_bounding_box(), g.stroke_bounding_box(), g.abs_stroke_bounding_box());
        let _ = (g.layer_bounding_box(), g.abs_layer_bounding_box());
        for n in g.children() {
            match n {
                usvg::Node::Group(c) => group(c),
                usvg::Node::Path(p) => {
                    let _ = (p.bounding_box(), p.abs_bounding_box(), p.stroke_bounding_box(), p.abs_stroke_bounding_box());
                }
                usvg::Node::Image(_) | usvg::Node::Text(_) => {}
            }
            // Clip paths, masks, filter images, patterns, nested SVG images, flattened text.
            n.subroots(group);
        }
    }
    group(tree.root());
    tree.clip_paths().iter().for_each(|c| group(c.root()));
    tree.masks().iter().for_each(|m| group(m.root()));
    tree.patterns().iter().for_each(|p| group(p.root()));
}

/// sarko patch: the source usvg gets for an SVG image whose root size it mishandles, else None.
/// A zero or negative `width`/`height` is still an image (of natural size 0, or with no natural
/// size) but usvg rejects it: blank it. With no `width`, `height` or `viewBox` usvg resolves
/// percentages against 100x100 (whatever `default_size` says): give it the CSS default object
/// size. The declared dimensions are read from the original.
fn sarko_resized(text: &str, doc: &roxmltree::Document) -> Option<String> {
    let root = doc.root_element();
    let mut source = text.as_bytes().to_vec();
    let (mut changed, mut sized) = (false, root.attribute("viewBox").is_some());
    for name in ["width", "height"] {
        let Some(attribute) = root.attribute_node(name) else { continue };
        if attribute.value().parse::<svgtypes::Length>().is_ok_and(|l| l.number <= 0.0) {
            source[attribute.range()].fill(b' ');
            changed = true;
        } else {
            sized = true;
        }
    }
    let mut source = String::from_utf8(source).ok()?;
    if !sized {
        // Right after the root's tag name.
        let start = root.range().start;
        let at = start + text[start..].find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')?;
        source.insert_str(at, r#" width="300" height="150""#);
    }
    (changed || !sized).then_some(source)
}

impl SvgImageData {
    /// Parse an SVG image from raw data, capturing both the rendered
    /// [`usvg::Tree`] and the declared root dimensions from a single XML
    /// parse.
    ///
    /// Like [`usvg::Tree::from_data`], gzip-compressed data (SVGZ) is
    /// decompressed first.
    pub fn from_data(
        data: &[u8],
        options: &usvg::Options,
        resolvers: &usvg::Resolvers,
        standalone: bool,
    ) -> Result<Self, usvg::Error> {
        // Gzip magic bytes, matching the SVGZ detection in `usvg::Tree::from_data`.
        let decompressed;
        let data = if data.starts_with(&[0x1f, 0x8b]) {
            decompressed = usvg::decompress_svgz(data)?;
            decompressed.as_slice()
        } else {
            data
        };

        let text = std::str::from_utf8(data).map_err(|_| usvg::Error::NotAnUtf8Str)?;
        // A function, not a closure: the options' lifetime follows each parsed text.
        fn xml_options<'a>() -> roxmltree::ParsingOptions<'a> {
            roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() }
        }
        let doc = roxmltree::Document::parse_with_options(text, xml_options())
            .map_err(usvg::Error::ParsingFailed)?;
        // Images only: an inline `<svg width="0">` sprite sheet has nothing to paint.
        let tree = match standalone.then(|| sarko_resized(text, &doc)).flatten() {
            Some(resized) => {
                let resized = roxmltree::Document::parse_with_options(&resized, xml_options())
                    .map_err(usvg::Error::ParsingFailed)?;
                let tree = usvg::Tree::from_xmltree(&resized, options, resolvers)?;
                tree
            }
            None => usvg::Tree::from_xmltree(&doc, options, resolvers)?,
        };
        sarko_force_bounding_boxes(&tree);
        Ok(Self {
            tree: Arc::new(tree),
            intrinsic_dimensions: SvgIntrinsicDimensions::from_xmltree(&doc),
            background: doc.root_element().attribute("style").and_then(root_background),
        })
    }

    /// The intrinsic width in CSS px, present only when the root `<svg>`
    /// declared an absolute (non-percentage, non-negative) `width`.
    pub fn intrinsic_width(&self) -> Option<f32> {
        Self::absolute(self.intrinsic_dimensions.width, self.tree.size().width())
    }

    /// The intrinsic height in CSS px, present only when the root `<svg>`
    /// declared an absolute (non-percentage, non-negative) `height`.
    pub fn intrinsic_height(&self) -> Option<f32> {
        Self::absolute(self.intrinsic_dimensions.height, self.tree.size().height())
    }

    /// sarko patch: a negative length is no dimension, zero is one (usvg's size says neither).
    fn absolute(declared: Option<svgtypes::Length>, resolved: f32) -> Option<f32> {
        let len = declared.filter(|l| l.unit != svgtypes::LengthUnit::Percent && l.number >= 0.0)?;
        Some(if len.number == 0.0 { 0.0 } else { resolved })
    }

    /// The aspect ratio of the root `<svg>`'s `viewBox`, if it declares one.
    pub fn viewbox_aspect_ratio(&self) -> Option<f32> {
        self.intrinsic_dimensions
            .view_box
            .map(|view_box| view_box.width() / view_box.height())
    }

    /// The transform from the rendered tree (in [`usvg::Tree::size`] units) to a
    /// viewport of the given size, applying the root `viewBox` and
    /// `preserveAspectRatio`. Without a `viewBox` the tree is stretched to fill it.
    pub fn viewport_transform(&self, width: f32, height: f32) -> usvg::Transform {
        let size = self.tree.size();
        let stretch = usvg::Transform::from_scale(width / size.width(), height / size.height());
        let Some(view_box) = self.intrinsic_dimensions.view_box else {
            return stretch;
        };
        let aspect = self.intrinsic_dimensions.preserve_aspect_ratio;
        // usvg has already mapped the `viewBox` onto `Tree::size`, so undo that first.
        let view_box_to_tree = view_box_transform(view_box, aspect, size.width(), size.height());
        match view_box_to_tree.invert() {
            Some(tree_to_view_box) => {
                view_box_transform(view_box, aspect, width, height).pre_concat(tree_to_view_box)
            }
            None => stretch,
        }
    }

    /// The root `width` attribute resolved against a containing block width:
    /// percentages resolve against the containing block (`None` if it is
    /// indefinite) and an absent attribute is `None`.
    ///
    /// This is only appropriate for an inline `<svg>` element, where the
    /// attributes behave as presentation attributes. SVG used as an image
    /// (e.g. `<img src>` or a background) must use [`Self::intrinsic_width`],
    /// as its intrinsic dimensions are context-free per CSS.
    pub fn resolved_width(&self, container_width: Option<f32>) -> Option<f32> {
        use svgtypes::LengthUnit;
        match self.intrinsic_dimensions.width {
            Some(len) if len.unit != LengthUnit::Percent => Some(self.tree.size().width()),
            Some(len) => container_width.map(|cw| cw * (len.number as f32) / 100.0),
            None => None,
        }
    }

    /// The root `height` attribute resolved against a containing block height.
    /// See [`Self::resolved_width`].
    pub fn resolved_height(&self, container_height: Option<f32>) -> Option<f32> {
        use svgtypes::LengthUnit;
        match self.intrinsic_dimensions.height {
            Some(len) if len.unit != LengthUnit::Percent => Some(self.tree.size().height()),
            Some(len) => container_height.map(|ch| ch * (len.number as f32) / 100.0),
            None => None,
        }
    }

    /// The intrinsic aspect ratio of the SVG: the ratio of its declared
    /// `width`/`height` when both are absolute lengths, otherwise the
    /// `viewBox` ratio, otherwise the ratio of the resolved
    /// [`usvg::Tree::size`] (which is always non-zero).
    pub fn aspect_ratio(&self) -> f32 {
        match (self.intrinsic_width(), self.intrinsic_height()) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => w / h,
            _ => self.viewbox_aspect_ratio().unwrap_or_else(|| {
                let size = self.tree.size();
                size.width() / size.height()
            }),
        }
    }

    /// The intrinsic dimensions of the SVG resolved per CSS replaced element
    /// sizing: a missing dimension is computed from the declared one and the
    /// intrinsic aspect ratio; if neither is declared, the resolved
    /// [`usvg::Tree::size`] is used as a fallback.
    pub fn intrinsic_size(&self) -> (f32, f32) {
        let aspect_ratio = self.aspect_ratio();
        match (self.intrinsic_width(), self.intrinsic_height()) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, w / aspect_ratio),
            (None, Some(h)) => (h * aspect_ratio, h),
            (None, None) => {
                // No intrinsic dimensions. If there is an intrinsic aspect ratio, apply
                // the CSS default sizing algorithm: contain within the default object
                // size of 300x150. Otherwise fall back to the resolved tree size.
                if self.viewbox_aspect_ratio().is_some() {
                    let scale = (300.0 / aspect_ratio).min(150.0);
                    (scale * aspect_ratio, scale)
                } else {
                    let size = self.tree.size();
                    (size.width(), size.height())
                }
            }
        }
    }
}

/// Map a `viewBox` onto a viewport of the given size per `preserveAspectRatio`.
pub(crate) fn view_box_transform(
    view_box: usvg::NonZeroRect,
    aspect: svgtypes::AspectRatio,
    width: f32,
    height: f32,
) -> usvg::Transform {
    use svgtypes::Align;

    let sx = width / view_box.width();
    let sy = height / view_box.height();
    let (sx, sy) = if aspect.align == Align::None {
        (sx, sy)
    } else if aspect.slice {
        (sx.max(sy), sx.max(sy))
    } else {
        (sx.min(sy), sx.min(sy))
    };
    let (align_x, align_y) = match aspect.align {
        Align::None | Align::XMinYMin => (0.0, 0.0),
        Align::XMidYMin => (0.5, 0.0),
        Align::XMaxYMin => (1.0, 0.0),
        Align::XMinYMid => (0.0, 0.5),
        Align::XMidYMid => (0.5, 0.5),
        Align::XMaxYMid => (1.0, 0.5),
        Align::XMinYMax => (0.0, 1.0),
        Align::XMidYMax => (0.5, 1.0),
        Align::XMaxYMax => (1.0, 1.0),
    };
    let tx = (width - view_box.width() * sx) * align_x - view_box.x() * sx;
    let ty = (height - view_box.height() * sy) * align_y - view_box.y() * sy;
    usvg::Transform::from_row(sx, 0.0, 0.0, sy, tx, ty)
}

/// sarko patch: at most this many parsed inline SVGs per document.
/// ponytail: cleared when full instead of LRU; an LRU if pages cycle through more distinct icons.
const SVG_CACHE_MAX: usize = 256;

/// sarko patch: at most this many `<svg>`s wait for the next frame: a page that never gets one
/// (a hidden tab) can build and drop charts forever.
const UNPARSED_MAX: usize = 1024;

impl crate::BaseDocument {
    /// sarko patch: (re)build the image of the inline `<svg>` `id`. Parsing one costs in
    /// proportion to its content, and a chart library that measures its labels while it draws
    /// forces a layout per label, each after a change inside the `<svg>` (Speedometer's
    /// Stockcharts: ten parses of the whole chart per step, over half of its time). A forced
    /// layout reads boxes only, so where the root alone decides the size, parse just the root
    /// and leave the content to the next frame (`sarko_parse_svgs`).
    pub(crate) fn sarko_build_svg(&mut self, id: NodeId) {
        if self.sarko_forced {
            let shell = self.nodes[id].svg_shell_source();
            if let Ok(svg) = self.parse_inline_svg(&shell) {
                let sized = svg.intrinsic_dimensions.view_box.is_some()
                    || svg.intrinsic_width().is_some() && svg.intrinsic_height().is_some();
                if sized {
                    self.set_svg(id, svg);
                    self.sarko_unparsed_svgs.insert(id);
                    if self.sarko_unparsed_svgs.len() > UNPARSED_MAX {
                        self.sarko_parse_svgs();
                    }
                    return;
                }
            }
        }
        self.sarko_unparsed_svgs.remove(&id);
        // Include `<use>` targets from other `<svg>`s (icon sprites).
        let source = self.nodes[id].svg_source_with_external_refs(|id| self.get_element_by_id(id));
        match self.parse_inline_svg(&source) {
            Ok(svg) => self.set_svg(id, svg),
            Err(_err) => {
                #[cfg(feature = "tracing")]
                tracing::warn!(node_id = ?id, html = source, error = ?_err, "SVG parse failed");
            }
        }
    }

    /// sarko patch: parse what forced layouts left unparsed, before it is painted.
    pub(crate) fn sarko_parse_svgs(&mut self) {
        let forced = std::mem::replace(&mut self.sarko_forced, false);
        for id in std::mem::take(&mut self.sarko_unparsed_svgs) {
            // Skips nodes removed since.
            if self.nodes.get(id).is_some_and(|n| n.flags.is_in_document() && n.data.is_element_with_tag_name(&local_name!("svg"))) {
                self.sarko_build_svg(id);
            }
        }
        self.sarko_forced = forced;
    }

    fn set_svg(&mut self, id: NodeId, svg: SvgImageData) {
        if let Some(el) = self.nodes[id].element_data_mut() {
            el.special_data = crate::node::SpecialElementData::Image(Box::new(crate::node::ImageData::Svg(svg)));
        }
    }

    /// sarko patch: parse an inline `<svg>` from its serialized source, through a per-document
    /// cache keyed by that source. Box construction re-parsed every rebuilt `<svg>` (moves,
    /// re-renders, ancestors' display changes) and icon-heavy shells hold hundreds of copies of
    /// a few icons. Any change in the subtree changes the source, so the key is its own
    /// invalidation. Sources that depend on more than their text (`<image>` waiting for a load,
    /// `<text>` waiting for a web font) are not cached. The cache is document data in the tab
    /// arena, like the parsed trees the nodes already hold (bounding boxes forced at parse).
    pub(crate) fn parse_inline_svg(&mut self, source: &str) -> Result<SvgImageData, usvg::Error> {
        if let Some(svg) = self.svg_cache.get(source) {
            return Ok(svg.clone());
        }
        let svg = crate::util::parse_svg(
            source.as_bytes(),
            &self.font_ctx,
            Some((&self.sarko_base, &self.image_cache)),
        )?;
        if !source.contains("<image") && !source.contains("<text") {
            if self.svg_cache.len() >= SVG_CACHE_MAX {
                self.svg_cache.clear();
            }
            self.svg_cache.insert(source.into(), svg.clone());
        }
        Ok(svg)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use blitz_traits::node_id::NodeId;
    use blitz_traits::shell::{ColorScheme, Viewport};
    use markup5ever::{LocalName, QualName, ns};

    use crate::node::ImageData;
    use crate::{Attribute, BaseDocument, DocumentConfig};

    fn tree(doc: &BaseDocument, id: NodeId) -> Arc<usvg::Tree> {
        match doc.nodes[id].element_data().and_then(|e| e.image_data()) {
            Some(ImageData::Svg(svg)) => svg.tree.clone(),
            _ => panic!("no parsed svg"),
        }
    }

    /// Identical inline SVGs share one parse; a change inside one gets its own.
    #[test]
    fn root_background_is_the_last_colour() {
        assert_eq!(super::root_background("background: green"), Some([0, 128, 0, 255]));
        assert_eq!(super::root_background("fill:red; background-color:#fff;background:blue"), Some([0, 0, 255, 255]));
        assert_eq!(super::root_background("color: red; background: url(x)"), None);
    }

    #[test]
    fn inline_svgs_with_the_same_source_share_a_parse() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        doc.add_user_agent_stylesheet(crate::UserAgentStylesheet::parse("html { display: block }"));
        let q = |ns, name: &str| QualName::new(None, ns, LocalName::from(name));
        let root = doc.root_node().id;
        let (a, b, rect_b) = {
            let mut m = doc.mutate();
            let html = m.create_element(q(ns!(html), "html"), vec![]);
            m.append_children(root, &[html]);
            let mut icon = || {
                let svg = m.create_element(q(ns!(svg), "svg"), vec![Attribute { name: q(ns!(), "viewBox"), value: "0 0 10 10".into() }]);
                let rect = m.create_element(q(ns!(svg), "rect"), vec![Attribute { name: q(ns!(), "width"), value: "5".into() }, Attribute { name: q(ns!(), "height"), value: "5".into() }]);
                m.append_children(svg, &[rect]);
                m.append_children(html, &[svg]);
                (svg, rect)
            };
            let ((a, _), (b, rect_b)) = (icon(), icon());
            (a, b, rect_b)
        };
        doc.resolve_at_frame_time();
        assert!(Arc::ptr_eq(&tree(&doc, a), &tree(&doc, b)));
        doc.mutate().set_attribute(rect_b, q(ns!(), "width"), "7");
        doc.resolve_at_frame_time();
        assert!(!Arc::ptr_eq(&tree(&doc, a), &tree(&doc, b)), "a changed icon kept the old parse");
        // A forced layout sizes the box from the root and leaves the content to the frame.
        let size = doc.nodes[b].final_layout().size;
        doc.mutate().set_attribute(rect_b, q(ns!(), "width"), "9");
        doc.sarko_resolve_forced();
        assert_eq!(doc.nodes[b].final_layout().size, size);
        assert!(tree(&doc, b).root().children().is_empty(), "a forced layout parsed the content");
        doc.resolve_at_frame_time();
        let parsed = tree(&doc, b);
        assert_eq!(parsed.root().abs_bounding_box().map(|b| b.width()), Some(9.0 * parsed.size().width() / 10.0));
        // Without dimensions or a `viewBox` the content decides the size.
        doc.mutate().clear_attribute(b, q(ns!(), "viewBox"));
        doc.sarko_resolve_forced();
        assert!(!tree(&doc, b).root().children().is_empty(), "the content sizes this one");
    }
}
