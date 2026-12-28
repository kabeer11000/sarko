//! sarko patch: the geometry of SVG elements and hit testing inside an `<svg>`. usvg keeps no
//! node identity, so the DOM subtree is walked: shapes from their attributes, transforms as
//! computed, `pointer-events` as SVG 2 says (https://svgwg.org/svg2-draft/interact.html).
//! ponytail: geometry from attributes only (no CSS `d`, `r`, `cx`, percentages), text is a box
//! estimated from the font size, `<foreignObject>` content is not hit, `clip-path` only as a
//! `url()` of a `<clipPath>` of shapes.

use kurbo::{Affine, BezPath, Circle, Ellipse, ParamCurveNearest, Point, Rect, RoundedRect, Shape};
use markup5ever::{LocalName, local_name, ns};
use style::computed_values::pointer_events::T as PointerEvents;
use style::computed_values::visibility::T as Visibility;
use stylo_taffy::CopyStyleGetters;

use super::Node;

/// Flattening tolerance for circles/ellipses/rounded corners turned into Béziers (user units).
const TOLERANCE: f64 = 1e-3;

fn text_attr<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    node.attr(LocalName::from(name)).map(str::trim)
}

fn num(node: &Node, name: &str) -> f64 {
    let v = text_attr(node, name).unwrap_or("");
    let v = v.strip_suffix("px").unwrap_or(v);
    v.parse::<f64>().ok().filter(|x| x.is_finite()).unwrap_or(0.0)
}

/// "x,y x,y ..." (commas and/or whitespace) of polyline/polygon.
fn points(s: &str) -> Vec<Point> {
    let nums: Vec<f64> = s.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|t| !t.is_empty()).map_while(|t| t.parse().ok()).collect();
    nums.chunks_exact(2).map(|c| Point::new(c[0], c[1])).collect()
}

/// The element's path (its own `d`, or the equivalent path of a basic shape).
pub fn svg_path(node: &Node) -> Option<BezPath> {
    let el = node.element_data()?;
    let tag: &str = &el.name.local;
    let v = |k: &str| num(node, k);
    match tag {
        "path" => BezPath::from_svg(text_attr(node, "d")?).ok(),
        "line" => {
            let mut p = BezPath::new();
            p.move_to((v("x1"), v("y1")));
            p.line_to((v("x2"), v("y2")));
            Some(p)
        }
        "polyline" | "polygon" => {
            let pts = points(text_attr(node, "points")?);
            let (first, rest) = pts.split_first()?;
            let mut p = BezPath::new();
            p.move_to(*first);
            for q in rest {
                p.line_to(*q);
            }
            if tag == "polygon" {
                p.close_path();
            }
            Some(p)
        }
        "rect" => {
            let (w, h) = (v("width"), v("height"));
            if w <= 0.0 || h <= 0.0 {
                return None; // "disables rendering" (no path)
            }
            let r = Rect::new(v("x"), v("y"), v("x") + w, v("y") + h);
            let rx = if text_attr(node, "rx").is_some() { v("rx") } else { v("ry") };
            let rx = rx.clamp(0.0, w.min(h) / 2.0);
            Some(if rx > 0.0 { RoundedRect::from_rect(r, rx).to_path(TOLERANCE) } else { r.to_path(TOLERANCE) })
        }
        "circle" => {
            let r = v("r");
            (r > 0.0).then(|| Circle::new((v("cx"), v("cy")), r).to_path(TOLERANCE))
        }
        "ellipse" => {
            let (rx, ry) = (v("rx"), v("ry"));
            (rx > 0.0 && ry > 0.0).then(|| Ellipse::new((v("cx"), v("cy")), (rx, ry), 0.0).to_path(TOLERANCE))
        }
        _ => None,
    }
}

/// The geometry box of `node` in its own user space (SVG 2 "bounding box", `getBBox()`): the
/// shape's, or the union of the rendered children's under their transforms.
pub fn svg_bbox(node: &Node) -> Option<Rect> {
    bbox(node, 32)
}

/// Not painted where it stands: children of these add nothing to a container's box.
fn never_rendered(tag: &str) -> bool {
    matches!(tag, "defs" | "symbol" | "clipPath" | "mask" | "marker" | "pattern" | "style" | "script" | "title" | "desc" | "metadata" | "filter" | "linearGradient" | "radialGradient")
}

fn bbox(node: &Node, depth: u8) -> Option<Rect> {
    if depth == 0 || !is_svg(node) {
        return None;
    }
    let tag: &str = &node.element_data()?.name.local;
    let v = |k: &str| num(node, k);
    // A shape without a size is not rendered: it has no box (svgwg issue 1018).
    let sized = |x: f64, y: f64, w: f64, h: f64| (w > 0.0 && h > 0.0).then(|| Rect::new(x, y, x + w, y + h));
    match tag {
        "rect" | "image" | "foreignObject" | "foreignobject" => sized(v("x"), v("y"), v("width"), v("height")),
        "circle" => sized(v("cx") - v("r"), v("cy") - v("r"), 2.0 * v("r"), 2.0 * v("r")),
        "ellipse" => sized(v("cx") - v("rx"), v("cy") - v("ry"), 2.0 * v("rx"), 2.0 * v("ry")),
        "text" | "tspan" | "textPath" | "textpath" => text_box(node),
        "use" => {
            let href = node.attr(local_name!("href")).or_else(|| text_attr(node, "xlink:href"))?;
            let target = find_id(node, href.trim().strip_prefix('#')?)?;
            let symbol = target.element_data().is_some_and(|el| matches!(&*el.name.local, "symbol" | "svg"));
            let inner = if symbol { children_bbox(target, depth - 1) } else { bbox(target, depth - 1) }?;
            Some(Affine::translate((v("x"), v("y"))).transform_rect_bbox(inner))
        }
        "g" | "a" | "switch" | "svg" | "defs" | "symbol" | "marker" | "clipPath" | "mask" | "pattern" => children_bbox(node, depth),
        _ => svg_path(node).map(|p| p.bounding_box()),
    }
}

fn children_bbox(node: &Node, depth: u8) -> Option<Rect> {
    node.children
        .iter()
        .filter_map(|&id| {
            let child = node.with(id);
            let tag: &str = &child.element_data()?.name.local;
            if never_rendered(tag) || computed(child, "display") == "none" {
                return None;
            }
            let b = bbox(child, depth.saturating_sub(1))?;
            let b = match tag {
                // A nested viewport: its content, placed by x/y and viewBox.
                "svg" => viewport_transform(child, None).transform_rect_bbox(b),
                _ => super::serialize::svg_transform(child).flatten().map_or(b, |t| t.transform_rect_bbox(b)),
            };
            Some(b)
        })
        .reduce(|a, b| a.union(b))
}

/// The `viewBox` mapping of an `<svg>`: the outermost one uses its laid out content box (given
/// as `content`), a nested one its x, y, width and height.
fn viewport_transform(svg: &Node, content: Option<(f64, f64)>) -> Affine {
    let (x, y) = if content.is_some() { (0.0, 0.0) } else { (num(svg, "x"), num(svg, "y")) };
    let (w, h) = content.unwrap_or_else(|| {
        let l = svg.final_layout();
        let size = |name: &str, laid: f32| Some(num(svg, name)).filter(|v| *v > 0.0).unwrap_or(laid as f64);
        (size("width", l.size.width), size("height", l.size.height))
    });
    Affine::translate((x, y)) * view_box(svg, w, h)
}

/// `getCTM()` (`screen`: false) maps `node`'s user space to the viewport of its nearest `<svg>`
/// ancestor; `screen` goes on to the outermost `<svg>`, in CSS px from its border box.
pub fn svg_ctm(node: &Node, screen: bool) -> Option<Affine> {
    if !is_svg(node) {
        return None;
    }
    let mut t = Affine::IDENTITY;
    let mut n = node;
    loop {
        let parent = n.parent.map(|id| n.with(id));
        if n.data.is_element_with_tag_name(&local_name!("svg")) {
            if parent.is_some_and(is_svg) {
                t = viewport_transform(n, None) * t;
                if !screen && n.id != node.id {
                    return Some(t);
                }
            } else {
                let l = n.final_layout();
                let (left, top) = (l.border.left + l.padding.left, l.border.top + l.padding.top);
                let size = (l.size.width - left - l.border.right - l.padding.right, l.size.height - top - l.border.bottom - l.padding.bottom);
                let v = viewport_transform(n, Some((size.0 as f64, size.1 as f64)));
                let v = if screen { Affine::translate((left as f64, top as f64)) * v } else { v };
                return Some(v * t);
            }
        } else if let Some(Some(own)) = super::serialize::svg_transform(n) {
            t = own * t;
        }
        n = parent.filter(|p| is_svg(p))?;
    }
}

fn computed(node: &Node, name: &str) -> String {
    use style::properties::PropertyId;
    let Some(style) = node.primary_styles() else { return String::new() };
    let Ok(id) = PropertyId::parse_enabled_for_all_content(name) else { return String::new() };
    match id.as_shorthand() {
        Err(longhand) => style.computed_value_to_string(longhand),
        Ok(_) => String::new(),
    }
}

/// Whether a shape (or text box, stroked like its outline) is hit at `p` in its user space.
fn shape_hit(node: &Node, path: &BezPath, p: Point) -> bool {
    let Some(style) = node.primary_styles() else { return false };
    let events = style.clone_pointer_events();
    if events == PointerEvents::None {
        return false;
    }
    let visible = style.clone_visibility() == Visibility::Visible;
    // (fill, stroke): None = never, Some(true) = only with a paint.
    let (fill, stroke) = match events {
        PointerEvents::Auto | PointerEvents::Visiblepainted => {
            if !visible {
                return false;
            }
            (Some(true), Some(true))
        }
        PointerEvents::Visiblefill if visible => (Some(false), None),
        PointerEvents::Visiblestroke if visible => (None, Some(false)),
        PointerEvents::Visible if visible => (Some(false), Some(false)),
        PointerEvents::Visiblefill | PointerEvents::Visiblestroke | PointerEvents::Visible => return false,
        PointerEvents::Painted => (Some(true), Some(true)),
        PointerEvents::Fill => (Some(false), None),
        PointerEvents::Stroke => (None, Some(false)),
        _ => (Some(false), Some(false)),
    };
    // The cheap test first: paint and width are read only near the shape.
    let bounds = path.bounding_box();
    if let Some(painted) = fill
        && bounds.contains(p)
        && (!painted || computed(node, "fill") != "none")
    {
        let winding = path.winding(p);
        let inside = if computed(node, "fill-rule") == "evenodd" { winding % 2 != 0 } else { winding != 0 };
        if inside {
            return true;
        }
    }
    let Some(painted) = stroke else { return false };
    if painted && matches!(computed(node, "stroke").as_str(), "none" | "") {
        return false;
    }
    let width = computed(node, "stroke-width");
    let half = width.trim_end_matches("px").parse::<f64>().unwrap_or(1.0) / 2.0;
    bounds.inflate(half, half).contains(p) && path.segments().any(|s| s.nearest(p, 1e-3).distance_sq <= half * half)
}

/// The box of a `<text>`: estimated, shaping is usvg's.
fn text_box(node: &Node) -> Option<Rect> {
    let mut chars = 0;
    let mut stack = vec![node.id];
    while let Some(id) = stack.pop() {
        let n = node.with(id);
        if let super::NodeData::Text(text) = &n.data {
            chars += text.content.trim().chars().count();
        }
        stack.extend(n.children.iter().copied());
    }
    if chars == 0 {
        return None;
    }
    let size = computed(node, "font-size").trim_end_matches("px").parse::<f64>().unwrap_or(16.0);
    let width = 0.6 * size * chars as f64;
    let x = num(node, "x") + num(node, "dx")
        - match text_attr(node, "text-anchor") {
            Some("middle") => width / 2.0,
            Some("end") => width,
            _ => 0.0,
        };
    let y = num(node, "y") + num(node, "dy");
    Some(Rect::new(x, y - 0.8 * size, x + width, y + 0.2 * size))
}

/// The `viewBox` of an `<svg>` or `<symbol>` mapped onto a `width` by `height` viewport.
fn view_box(node: &Node, width: f64, height: f64) -> Affine {
    let Some(v) = text_attr(node, "viewBox").or_else(|| text_attr(node, "viewbox")) else { return Affine::IDENTITY };
    let n: Vec<f32> = v.split([' ', ',']).filter_map(|n| n.parse().ok()).collect();
    let [x, y, w, h] = n[..] else { return Affine::IDENTITY };
    let Some(rect) = usvg::NonZeroRect::from_xywh(x, y, w, h) else { return Affine::IDENTITY };
    let aspect = text_attr(node, "preserveAspectRatio").and_then(|a| a.parse().ok()).unwrap_or_default();
    let t = super::svg::view_box_transform(rect, aspect, width as f32, height as f32);
    Affine::new([t.sx as f64, t.ky as f64, t.kx as f64, t.sy as f64, t.tx as f64, t.ty as f64])
}

fn is_svg(node: &Node) -> bool {
    node.element_data().is_some_and(|el| el.name.ns == ns!(svg))
}

/// The topmost element under `p` (in the user space of `parent`'s children).
fn hit_children(parent: &Node, p: Point, depth: u8) -> Option<&Node> {
    parent.children.iter().rev().find_map(|&id| hit_element(parent.with(id), p, depth))
}

fn hit_element(node: &Node, p: Point, depth: u8) -> Option<&Node> {
    if depth == 0 || !is_svg(node) {
        return None;
    }
    let el = node.element_data()?;
    let tag: &str = &el.name.local;
    if matches!(tag, "defs" | "symbol" | "clipPath" | "mask" | "marker" | "pattern" | "style" | "script" | "title" | "desc" | "metadata" | "filter" | "linearGradient" | "radialGradient")
        || computed(node, "display") == "none"
        || node.attr(local_name!("inert")).is_some()
    {
        return None;
    }
    let mut p = p;
    if let Some(Some(t)) = super::serialize::svg_transform(node) {
        if t.determinant() == 0.0 {
            return None;
        }
        p = t.inverse() * p;
    }
    if !inside_clip(node, p, depth - 1) {
        return None;
    }
    match tag {
        "g" | "a" | "switch" => hit_children(node, p, depth - 1),
        "svg" => {
            let p = Point::new(p.x - num(node, "x"), p.y - num(node, "y"));
            let size = |name: &str| if text_attr(node, name).is_some() { num(node, name) } else { f64::MAX };
            let (w, h) = (size("width"), size("height"));
            if p.x < 0.0 || p.y < 0.0 || p.x > w || p.y > h {
                return None;
            }
            let t = view_box(node, w.min(f32::MAX as f64), h.min(f32::MAX as f64));
            hit_children(node, t.inverse() * p, depth - 1)
        }
        // A hit in the used subtree is a hit on the `<use>` (events are retargeted to it).
        "use" => {
            let href = node.attr(local_name!("href")).or_else(|| text_attr(node, "xlink:href"))?;
            let id = href.trim().strip_prefix('#')?;
            let target = find_id(node, id)?;
            let p = Point::new(p.x - num(node, "x"), p.y - num(node, "y"));
            if target.element_data().is_some_and(|el| matches!(&*el.name.local, "symbol" | "svg")) {
                let size = |name: &str| {
                    Some(num(node, name)).filter(|v| *v > 0.0).or_else(|| Some(num(target, name)).filter(|v| *v > 0.0))
                };
                let t = match (size("width"), size("height")) {
                    (Some(w), Some(h)) => view_box(target, w, h),
                    _ => Affine::IDENTITY,
                };
                hit_children(target, t.inverse() * p, depth - 1).map(|_| node)
            } else {
                hit_element(target, p, depth - 1).map(|_| node)
            }
        }
        "image" => {
            let r = Rect::new(num(node, "x"), num(node, "y"), num(node, "x") + num(node, "width"), num(node, "y") + num(node, "height"));
            let style = node.primary_styles()?;
            (r.contains(p) && style.clone_pointer_events() != PointerEvents::None && style.clone_visibility() == Visibility::Visible)
                .then_some(node)
        }
        "text" => shape_hit(node, &text_box(node)?.to_path(TOLERANCE), p).then_some(node),
        _ => shape_hit(node, &svg_path(node)?, p).then_some(node),
    }
}

/// Whether `clip-path: url(#id)` of a `<clipPath>` leaves `p` (the element's user space)
/// visible. Basic shapes and other values do not clip hits.
fn inside_clip(node: &Node, p: Point, depth: u8) -> bool {
    let value = computed(node, "clip-path");
    let Some(id) = value.strip_prefix("url(").and_then(|v| v.split_once('#')).map(|(_, id)| id.trim_end_matches([')', '"'])) else {
        return true;
    };
    let Some(clip) = find_id(node, id).filter(|c| c.data.is_element_with_tag_name(&LocalName::from("clipPath"))) else {
        return true;
    };
    let mut p = p;
    if text_attr(clip, "clipPathUnits") == Some("objectBoundingBox") {
        let Some(b) = svg_path(node).map(|path| path.bounding_box()) else { return true };
        if b.width() <= 0.0 || b.height() <= 0.0 {
            return false;
        }
        p = Point::new((p.x - b.x0) / b.width(), (p.y - b.y0) / b.height());
    }
    if let Some(Some(t)) = super::serialize::svg_transform(clip) {
        p = t.inverse() * p;
    }
    depth > 0
        && clip.children.iter().any(|&child| {
            let child = clip.with(child);
            let q = super::serialize::svg_transform(child).flatten().map_or(p, |t| t.inverse() * p);
            svg_path(child).is_some_and(|path| path.winding(q) != 0) && inside_clip(child, q, depth - 1)
        })
        && inside_clip(clip, p, depth - 1)
}

/// The element with this id anywhere in the document (`<use>` targets are often in another
/// `<svg>`, an icon sprite).
fn find_id<'a>(from: &'a Node, id: &str) -> Option<&'a Node> {
    let mut root = from;
    while let Some(parent) = root.parent {
        root = from.with(parent);
    }
    let mut stack = vec![root.id];
    while let Some(n) = stack.pop() {
        let node = from.with(n);
        if node.attr(local_name!("id")) == Some(id) {
            return Some(node);
        }
        stack.extend(node.children.iter().copied());
    }
    None
}

impl Node {
    /// For an `<svg>` element: the descendant element under `(x, y)`, in CSS px from the
    /// element's border box.
    pub(crate) fn svg_child_at(&self, x: f32, y: f32) -> Option<&Node> {
        if !(is_svg(self) && self.data.is_element_with_tag_name(&local_name!("svg"))) {
            return None;
        }
        // An inert `<svg>`, or one inside an inert element, keeps its content out of reach.
        if std::iter::successors(Some(self), |n| n.parent.map(|id| n.with(id))).any(|n| n.attr(local_name!("inert")).is_some()) {
            return None;
        }
        let l = self.final_layout();
        let (left, top) = (l.border.left + l.padding.left, l.border.top + l.padding.top);
        let width = l.size.width - left - l.border.right - l.padding.right;
        let height = l.size.height - top - l.border.bottom - l.padding.bottom;
        let t = view_box(self, width as f64, height as f64);
        if t.determinant() == 0.0 {
            return None;
        }
        hit_children(self, t.inverse() * Point::new((x - left) as f64, (y - top) as f64), 32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polygon_points() {
        assert_eq!(points("1,2 3 4,5,6"), vec![Point::new(1.0, 2.0), Point::new(3.0, 4.0), Point::new(5.0, 6.0)]);
    }
}
