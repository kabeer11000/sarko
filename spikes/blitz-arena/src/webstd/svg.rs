//! SVGGeometryElement path measurement, natively on kurbo (op 62).
//! https://svgwg.org/svg2-draft/types.html#InterfaceSVGGeometryElement
//!
//! getTotalLength(): "the user agent's computed value for the total length of the path, in user
//! units". getPointAtLength(distance): the point at `distance` along the path, `distance`
//! clamped to [0, total length]; InvalidStateError when the element has no path to measure.
//! Basic shapes are measured along their equivalent path
//! (https://svgwg.org/svg2-draft/shapes.html, "equivalent path" of rect, circle, ellipse, line,
//! polyline, polygon). Lengths come from kurbo's arc length (Gauss-Legendre for curves).
//! ponytail: geometry from attributes only (not the CSS `d`, `r`, `cx`... properties), user
//! units only (percentages and other units read as 0), rect with rx != ry uses rx.

use blitz_dom::{BaseDocument, LocalName, NodeId};
use kurbo::{BezPath, Circle, Ellipse, ParamCurve, ParamCurveArclen, Point, Rect, RoundedRect, Shape};

const ACCURACY: f64 = 1e-4;
/// Flattening tolerance for circles/ellipses/rounded corners turned into Béziers (user units).
const TOLERANCE: f64 = 1e-3;

fn num(doc: &BaseDocument, n: NodeId, name: &str) -> f64 {
    let v = doc.get_node(n).and_then(|x| x.attr(LocalName::from(name))).unwrap_or("");
    let v = v.trim();
    let v = v.strip_suffix("px").unwrap_or(v);
    v.parse::<f64>().ok().filter(|x| x.is_finite()).unwrap_or(0.0)
}

/// "x,y x,y ..." (commas and/or whitespace) of polyline/polygon.
fn points(s: &str) -> Vec<Point> {
    let nums: Vec<f64> = s.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|t| !t.is_empty()).map_while(|t| t.parse().ok()).collect();
    nums.chunks_exact(2).map(|c| Point::new(c[0], c[1])).collect()
}

/// The element's path (its own `d`, or the equivalent path of a basic shape).
fn path_of(doc: &BaseDocument, n: NodeId) -> Option<BezPath> {
    let el = doc.get_node(n)?.element_data()?;
    let tag: &str = &el.name.local;
    let attr = |k: &str| el.attr(LocalName::from(k)).map(str::to_string);
    let v = |k: &str| num(doc, n, k);
    match tag {
        "path" => BezPath::from_svg(&attr("d")?).ok(),
        "line" => {
            let mut p = BezPath::new();
            p.move_to((v("x1"), v("y1")));
            p.line_to((v("x2"), v("y2")));
            Some(p)
        }
        "polyline" | "polygon" => {
            let pts = points(&attr("points")?);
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
            let rx = if attr("rx").is_some() { v("rx") } else { v("ry") };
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

fn total(path: &BezPath) -> f64 {
    path.segments().map(|s| s.arclen(ACCURACY)).sum()
}

fn point_at(path: &BezPath, distance: f64) -> Point {
    let mut left = distance.max(0.0);
    let mut last = Point::ZERO;
    for seg in path.segments() {
        let len = seg.arclen(ACCURACY);
        if left <= len {
            return seg.eval(seg.inv_arclen(left, ACCURACY));
        }
        left -= len;
        last = seg.end();
    }
    last // clamped to the end of the path
}

/// Op 62: (node, mode, distance). Mode 0: total length. Mode 1: [x, y] at `distance`. Null
/// when the element has no path (the binding throws InvalidStateError).
/// The element's path bounding box in user units (ResizeObserver sizes of SVG elements).
pub(super) fn bbox(doc: &BaseDocument, n: NodeId) -> Option<Rect> {
    path_of(doc, n).map(|p| p.bounding_box())
}

pub fn geometry(doc: &BaseDocument, n: NodeId, mode: i64, distance: f64) -> crate::js::Ret {
    use crate::js::Ret;
    let Some(path) = path_of(doc, n) else { return Ret::Null };
    match mode {
        0 => Ret::Num(total(&path)),
        _ => {
            let p = point_at(&path, distance);
            Ret::List(vec![p.x, p.y])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_and_points() {
        let p = BezPath::from_svg("M0,0 L30,40 L30,0").unwrap();
        assert!((total(&p) - 90.0).abs() < 1e-6);
        assert_eq!(point_at(&p, 25.0), Point::new(15.0, 20.0));
        assert_eq!(point_at(&p, 1e9), Point::new(30.0, 0.0));
        let c = Circle::new((0.0, 0.0), 10.0).to_path(TOLERANCE);
        assert!((total(&c) - 2.0 * std::f64::consts::PI * 10.0).abs() < 0.01);
        assert_eq!(points("1,2 3 4,5,6"), vec![Point::new(1.0, 2.0), Point::new(3.0, 4.0), Point::new(5.0, 6.0)]);
    }
}
