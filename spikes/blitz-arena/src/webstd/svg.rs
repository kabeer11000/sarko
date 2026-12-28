//! SVGGeometryElement path measurement, natively on kurbo (op 62).
//! https://svgwg.org/svg2-draft/types.html#InterfaceSVGGeometryElement
//!
//! getTotalLength(): "the user agent's computed value for the total length of the path, in user
//! units". getPointAtLength(distance): the point at `distance` along the path, `distance`
//! clamped to [0, total length]; InvalidStateError when the element has no path to measure.
//! Basic shapes are measured along their equivalent path
//! (https://svgwg.org/svg2-draft/shapes.html, "equivalent path" of rect, circle, ellipse, line,
//! polyline, polygon). Lengths come from kurbo's arc length (Gauss-Legendre for curves).
//! The paths themselves (and their limits) are blitz-dom's node/svg_hit.rs.

use blitz_dom::{BaseDocument, NodeId};
use kurbo::{BezPath, ParamCurve, ParamCurveArclen, Point, Rect, Shape};

const ACCURACY: f64 = 1e-4;

fn path_of(doc: &BaseDocument, n: NodeId) -> Option<BezPath> {
    blitz_dom::node::svg_path(doc.get_node(n)?)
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
    // 2: getBBox [x, y, width, height]; 3, 4: getCTM, and on to the outermost <svg> [a..f].
    if mode >= 2 {
        let Some(node) = doc.get_node(n) else { return Ret::Null };
        return Ret::List(if mode == 2 {
            let b = blitz_dom::node::svg_bbox(node).unwrap_or_default();
            vec![b.x0, b.y0, b.width(), b.height()]
        } else {
            match blitz_dom::node::svg_ctm(node, mode == 4) {
                Some(t) => t.as_coeffs().to_vec(),
                None => return Ret::Null,
            }
        });
    }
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
        let c = kurbo::Circle::new((0.0, 0.0), 10.0).to_path(1e-3);
        assert!((total(&c) - 2.0 * std::f64::consts::PI * 10.0).abs() < 0.01);
    }
}
