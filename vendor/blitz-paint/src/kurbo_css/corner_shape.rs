//! sarko patch: CSS `corner-shape` (css-borders-4 3.9.4 "Rendering corner-shape" and 3.9.5
//! "Constraining opposite radii"), written from the spec algorithms.
//!
//! A shaped box is described once by [`CornerShapes`]: the element's border box, its used radii
//! and one superellipse parameter K per corner. Every other edge (padding/content box, border
//! slices, outline, shadow spread) is the "border contour path" of that geometry at some inset,
//! so they all share one function, [`CornerShapes::contour`].
//!
//! Curves: K = 1 / -1 (round / scoop) and -1 < K < 0 are affine images of a circular arc and
//! are emitted as exact kurbo arcs; other superellipses are sampled about every 2px.

use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, PI, SQRT_2};

use kurbo::{Affine, Arc, BezPath, Insets, Point, Rect, Size, Vec2};

use super::NonUniformRoundedRectRadii;

/// Superellipse parameter of each corner (top-left, top-right, bottom-right, bottom-left) and
/// the geometry the border contour path is defined against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CornerShapes {
    pub k: [f64; 4],
    pub border_box: Rect,
    /// Used radii: already reduced by the adjacent and opposite corner scale factors.
    pub radii: NonUniformRoundedRectRadii,
}

impl CornerShapes {
    /// The border contour path whose target rectangle is `target` (an inset or outset of the
    /// border box), drawn clockwise as one closed subpath. Empty if `target` is empty.
    pub fn contour(&self, target: Rect) -> BezPath {
        let b = self.border_box;
        let insets = Insets {
            x0: target.x0 - b.x0,
            y0: target.y0 - b.y0,
            x1: b.x1 - target.x1,
            y1: b.y1 - target.y1,
        };
        contour_path(b, &self.radii, self.k, insets)
    }
}

/// The border contour path (3.9.4.2) of `border_box` inset by `insets` (negative = outset).
pub fn contour_path(
    border_box: Rect,
    radii: &NonUniformRoundedRectRadii,
    k: [f64; 4],
    insets: Insets,
) -> BezPath {
    let mut path = BezPath::new();
    let t = Rect::new(
        border_box.x0 + insets.x0,
        border_box.y0 + insets.y0,
        border_box.x1 - insets.x1,
        border_box.y1 - insets.y1,
    );
    if !(t.width() > 0.0 && t.height() > 0.0) {
        return path;
    }
    let size = border_box.size();
    let adjusted = |r: Vec2, inset_x: f64, inset_y: f64| {
        r - outset_adjusted_radius(size, r, Vec2::new(-inset_x, -inset_y))
    };
    let r = radii;
    let tr = adjusted(r.top_right, insets.x1, insets.y0);
    let br = adjusted(r.bottom_right, insets.x1, insets.y1);
    let bl = adjusted(r.bottom_left, insets.x0, insets.y1);
    let tl = adjusted(r.top_left, insets.x0, insets.y0);
    // Clockwise from the top edge. Each corner path runs from its start (on the edge before
    // it) to its end (on the edge after it), so the corners chain into the box outline.
    #[rustfmt::skip]
    let corners = [
        (r.top_right.y, r.top_right.x, tr.y, tr.x, Point::new(t.x1, t.y0), (-1.0, 0.0), (0.0, 1.0), k[1]),
        (r.bottom_right.x, r.bottom_right.y, br.x, br.y, Point::new(t.x1, t.y1), (0.0, -1.0), (-1.0, 0.0), k[2]),
        (r.bottom_left.y, r.bottom_left.x, bl.y, bl.x, Point::new(t.x0, t.y1), (1.0, 0.0), (0.0, -1.0), k[3]),
        (r.top_left.x, r.top_left.y, tl.x, tl.y, Point::new(t.x0, t.y0), (0.0, 1.0), (1.0, 0.0), k[0]),
    ];
    for (sr, er, si, ei, outer, v3, v2, k) in corners {
        corner_path(&mut path, sr, er, si, ei, outer, v3.into(), v2.into(), k);
    }
    path.close_path();
    clip_to_rect(path, t)
}

/// The spec clips each corner out of `target`; chaining the corner paths gives the same
/// outline except where a corner path leaves `target` (offset bevels and concave corners on
/// inner contours), which is cut back to `target` here. Paths fully inside keep their curves.
fn clip_to_rect(path: BezPath, t: Rect) -> BezPath {
    let eps = 1e-6;
    let inside = |p: Point| {
        p.x >= t.x0 - eps && p.x <= t.x1 + eps && p.y >= t.y0 - eps && p.y <= t.y1 + eps
    };
    if path.elements().iter().filter_map(|el| el.end_point()).all(inside) {
        return path;
    }
    let mut poly = Vec::new();
    kurbo::flatten(&path, 0.05, |el| {
        if let Some(p) = el.end_point() {
            poly.push(p);
        }
    });
    // Sutherland-Hodgman against the four edges (the rect is convex; the outline need not be).
    let half_planes: [fn(Point, Rect) -> f64; 4] = [
        |p, t| p.x - t.x0,
        |p, t| t.x1 - p.x,
        |p, t| p.y - t.y0,
        |p, t| t.y1 - p.y,
    ];
    for dist in half_planes {
        if poly.is_empty() {
            break;
        }
        let mut out = Vec::with_capacity(poly.len() + 4);
        for i in 0..poly.len() {
            let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
            let (da, db) = (dist(a, t), dist(b, t));
            if da >= 0.0 {
                out.push(a);
            }
            if (da >= 0.0) != (db >= 0.0) {
                out.push(a.lerp(b, da / (da - db)));
            }
        }
        poly = out;
    }
    let mut clipped = BezPath::new();
    for p in poly {
        push_point(&mut clipped, p);
    }
    if !clipped.elements().is_empty() {
        clipped.close_path();
    }
    clipped
}

/// The outset-adjusted border radius (css-borders-4 3, used for spread and margins).
fn outset_adjusted_radius(size: Size, radius: Vec2, outset: Vec2) -> Vec2 {
    let coverage = 2.0 * (radius.x / size.width).min(radius.y / size.height);
    let dim = |r: f64, o: f64| {
        if r > o || coverage > 1.0 || o == 0.0 || !coverage.is_finite() {
            r + o
        } else {
            let ratio = r / o;
            r + o * (1.0 - (1.0 - ratio).powi(3) * (1.0 - coverage.powi(3)))
        }
    };
    Vec2::new(dim(radius.x, outset.x), dim(radius.y, outset.y))
}

/// The normalized superellipse half corner (3.9.6).
pub fn half_corner(k: f64) -> f64 {
    if k == f64::NEG_INFINITY {
        return 0.0;
    }
    if k == f64::INFINITY {
        return 1.0;
    }
    let convex = 0.5f64.powf(1.0 / 2f64.powf(k.abs()));
    if k < 0.0 { 1.0 - convex } else { convex }
}

fn push_point(path: &mut BezPath, p: Point) {
    if path.elements().is_empty() {
        path.move_to(p);
    } else {
        path.line_to(p);
    }
}

fn normalize(v: Vec2) -> Vec2 {
    let l = v.hypot();
    if l == 0.0 { v } else { v / l }
}

fn perpendicular(v: Vec2) -> Vec2 {
    Vec2::new(-v.y, v.x)
}

/// Intersection of the infinite lines through `a` and `b`; `None` if parallel.
fn line_intersection(a: (Point, Point), b: (Point, Point)) -> Option<Point> {
    let (da, db) = (a.1 - a.0, b.1 - b.0);
    let denom = da.cross(db);
    if denom.abs() < 1e-6 {
        return None;
    }
    Some(a.0 + da * ((b.0 - a.0).cross(db) / denom))
}

/// Intersection of the segment `seg` with the infinite line `line`.
fn segment_line_intersection(seg: (Point, Point), line: (Point, Point)) -> Option<Point> {
    let (ds, dl) = (seg.1 - seg.0, line.1 - line.0);
    let denom = ds.cross(dl);
    if denom.abs() < 1e-6 {
        return None;
    }
    let t = (line.0 - seg.0).cross(dl) / denom;
    (0.0..=1.0).contains(&t).then(|| seg.0 + ds * t)
}

/// The border-aligned corner clip-out path (3.9.4.2), appended to the box outline: the part of
/// the outline from the corner's start edge to its end edge. A corner with nothing clipped out
/// contributes its target corner point.
#[allow(clippy::too_many_arguments)]
fn corner_path(
    path: &mut BezPath,
    sr: f64,
    er: f64,
    si: f64,
    ei: f64,
    outer: Point,
    v3: Vec2,
    v2: Vec2,
    k: f64,
) {
    if !(sr > 0.0 && er > 0.0) || k == f64::INFINITY {
        return push_point(path, outer);
    }
    let original_outer = outer + v3 * -ei + v2 * -si;
    let original_start = original_outer + v3 * er;
    let original_end = original_outer + v2 * sr;
    let control = (half_corner(k) / (SQRT_2 - 1.0) - FRAC_1_SQRT_2).clamp(0.0, 1.0);
    let diff = (ei - si).clamp(-sr, er);
    if k <= 0.0 && (diff == -sr || diff == er) {
        return push_point(path, outer);
    }
    let (mut start_cp, mut end_cp) = (control, control);
    if diff != 0.0 {
        let d = (sr * sr + er * er - diff * diff).sqrt();
        let nx = er * diff + sr * d;
        let ny = -sr * diff + er * d;
        let bevel_cp = sr * ny / (sr * ny + er * nx);
        start_cp = if k < 0.0 {
            bevel_cp * (2.0 * control)
        } else {
            1.0 - (1.0 - bevel_cp) * (2.0 * (1.0 - control))
        };
        end_cp = 2.0 * control - start_cp;
    }
    let us = normalize(Vec2::new((1.0 - start_cp) * sr, start_cp * er));
    let ue = normalize(Vec2::new(end_cp * sr, (1.0 - end_cp) * er));
    let start_normal = v3 * us.x + v2 * us.y;
    let end_normal = v3 * ue.x + v2 * ue.y;
    let mut start = original_start + start_normal * si;
    let mut end = original_end + end_normal * ei;
    let start_tangent = -perpendicular(start_normal);
    let end_tangent = perpendicular(end_normal);
    let (mut miter_start, mut miter_end) = (start, end);
    if si < 0.0 {
        miter_start =
            line_intersection((start, start + start_tangent), (outer + v3, outer)).unwrap_or(start);
        if k >= 0.0 {
            start = miter_start;
        }
    }
    if ei < 0.0 {
        miter_end = line_intersection((end, end + end_tangent), (outer + v2, outer)).unwrap_or(end);
        if k >= 0.0 {
            end = miter_end;
        }
    }
    let diagonal = end - start;
    let height = diagonal.dot(v2);
    // An inner contour whose inset passed the radius has no curve left: its start overtook its
    // end. CSS draws such an inner corner sharp.
    if (si > 0.0 || ei > 0.0) && (height <= 0.0 || diagonal.dot(v3) >= 0.0) {
        return push_point(path, outer);
    }
    let corner_outer = end - v2 * height;
    let corner_center = start + v2 * height;

    let mut self_intersection = None;
    if k < 0.0 && si < 0.0 && ei < 0.0 {
        if -ei >= sr {
            self_intersection =
                segment_line_intersection((miter_start, start), (miter_end, end));
        }
        if -si >= er && self_intersection.is_none() {
            self_intersection =
                segment_line_intersection((miter_end, end), (miter_start, start));
        }
    }

    push_point(path, miter_start);
    if let Some(p) = self_intersection {
        path.line_to(p);
    } else if k == f64::NEG_INFINITY {
        path.line_to(corner_center);
    } else if k > 0.0 || k <= -1.0 {
        let center = if k < 0.0 { corner_outer } else { corner_center };
        superellipse(path, 2f64.powf(k.abs()), start, end, center);
    } else if k < 0.0 {
        let ti = line_intersection((start, start + start_tangent), (end, end + end_tangent))
            .unwrap_or(start);
        // (1 - x)^2 + (1 - y)^2 = 1 in the corner frame at `ti`: a quarter circle about (1, 1).
        let arc = Arc::new((1.0, 1.0), (1.0, 1.0), PI, FRAC_PI_2, 0.0);
        append_mapped_arc(path, arc, start, end, ti);
    }
    path.line_to(miter_end);
}

/// The affine map of the corner frame: (x, y) -> center + x (end - center) + y (start - center).
fn corner_frame(start: Point, end: Point, center: Point) -> Affine {
    let (e, s) = (end - center, start - center);
    Affine::new([e.x, e.y, s.x, s.y, center.x, center.y])
}

/// Append `arc` (in the corner frame, starting at (0, 1) = `start`) mapped onto the corner.
fn append_mapped_arc(path: &mut BezPath, arc: Arc, start: Point, end: Point, center: Point) {
    let frame = corner_frame(start, end, center);
    let extent = (end - center).hypot().max((start - center).hypot()).max(1.0);
    path.line_to(start);
    for el in arc.append_iter(0.1 / extent) {
        path.push(frame * el);
    }
}

/// Append the superellipse x^n + y^n = 1 from `start` (0, 1) to `end` (1, 0) in the corner frame
/// at `center`.
fn superellipse(path: &mut BezPath, n: f64, start: Point, end: Point, center: Point) {
    if n == 2.0 {
        let arc = Arc::new((0.0, 0.0), (1.0, 1.0), FRAC_PI_2, -FRAC_PI_2, 0.0);
        return append_mapped_arc(path, arc, start, end, center);
    }
    let frame = corner_frame(start, end, center);
    let extent = (end - center).hypot().max((start - center).hypot());
    let h = 0.5f64.powf(1.0 / n);
    // Sample each half uniformly along its flatter axis, about every 2px.
    let m = ((extent * h / 2.0).ceil() as usize).clamp(2, 32);
    let other = |a: f64| (1.0 - a.powf(n)).max(0.0).powf(1.0 / n);
    path.line_to(start);
    for i in 1..=m {
        let x = h * i as f64 / m as f64;
        path.line_to(frame * Point::new(x, other(x)));
    }
    for i in (0..m).rev() {
        let y = h * i as f64 / m as f64;
        path.line_to(frame * Point::new(other(y), y));
    }
}

/// The opposite corner scale factor (3.9.5) for a box of `size` with `radii` and shapes `k`.
pub fn opposite_corner_scale(size: Size, radii: &NonUniformRoundedRectRadii, k: [f64; 4]) -> f64 {
    // Convex hulls are the triangles on the corner side of each corner's chord; with radii no
    // longer than the box, opposite triangles cannot overlap, so the factor is 1.
    if k.iter().all(|k| *k >= 0.0) {
        return 1.0;
    }
    let (w, h) = (size.width, size.height);
    let r = radii;
    let p = Point::new;
    let tr = hull(k[1], p(w - r.top_right.x, 0.0), p(w, r.top_right.y), p(w - r.top_right.x, r.top_right.y));
    let br = hull(
        k[2],
        p(w, h - r.bottom_right.y),
        p(w - r.bottom_right.x, h),
        p(w - r.bottom_right.x, h - r.bottom_right.y),
    );
    let bl = hull(k[3], p(r.bottom_left.x, h), p(0.0, h - r.bottom_left.y), p(r.bottom_left.x, h - r.bottom_left.y));
    let tl = hull(k[0], p(0.0, r.top_left.y), p(r.top_left.x, 0.0), p(r.top_left.x, r.top_left.y));
    // A corner without radius has an empty hull, which overlaps nothing.
    let pair = |a: Vec2, b: Vec2, ha: &[Point], hb: &[Point]| {
        if a.x > 0.0 && a.y > 0.0 && b.x > 0.0 && b.y > 0.0 { max_disjoint_scale(ha, hb) } else { 1.0 }
    };
    let a = pair(r.top_left, r.bottom_right, &tl, &br);
    let b = pair(r.top_right, r.bottom_left, &tr, &bl);
    1f64.min(a).min(b)
}

/// The normalized inner corner hull of `k`, mapped onto a corner. The first point is the
/// box corner.
fn hull(k: f64, start: Point, end: Point, center: Point) -> Vec<Point> {
    let unit: Vec<Point> = if k >= 0.0 {
        vec![Point::new(1.0, 1.0), Point::new(1.0, 0.0), Point::new(0.0, 1.0)]
    } else {
        // The tangent at the half corner point (h, h) is x + y = 2h.
        let d = 2.0 * half_corner(k);
        vec![
            Point::new(1.0, 1.0),
            Point::new(1.0, 0.0),
            Point::new(d, 0.0),
            Point::new(0.0, d),
            Point::new(0.0, 1.0),
        ]
    };
    let frame = corner_frame(start, end, center);
    unit.into_iter().map(|q| frame * q).collect()
}

/// The highest scale in [0, 1] (each polygon about its first point) at which the convex
/// polygons `a` and `b` do not overlap.
fn max_disjoint_scale(a: &[Point], b: &[Point]) -> f64 {
    let scaled = |poly: &[Point], s: f64| -> Vec<Point> {
        poly.iter().map(|q| poly[0] + (*q - poly[0]) * s).collect()
    };
    if !convex_overlap(a, b) {
        return 1.0;
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..30 {
        let mid = (lo + hi) / 2.0;
        if convex_overlap(&scaled(a, mid), &scaled(b, mid)) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    lo
}

/// Whether the interiors of two convex polygons overlap (separating axis test; touching does
/// not count).
fn convex_overlap(a: &[Point], b: &[Point]) -> bool {
    let separated_by_edges_of = |poly: &[Point]| {
        (0..poly.len()).any(|i| {
            let edge = poly[(i + 1) % poly.len()] - poly[i];
            if edge.hypot() < 1e-9 {
                return false;
            }
            let axis = perpendicular(edge);
            let range = |ps: &[Point]| {
                ps.iter().map(|q| q.to_vec2().dot(axis)).fold((f64::MAX, f64::MIN), |(lo, hi), v| {
                    (lo.min(v), hi.max(v))
                })
            };
            let ((a0, a1), (b0, b1)) = (range(a), range(b));
            let eps = 1e-7 * axis.hypot();
            a1 <= b0 + eps || b1 <= a0 + eps
        })
    };
    !separated_by_edges_of(a) && !separated_by_edges_of(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kurbo::Shape;

    fn radii(r: f64) -> NonUniformRoundedRectRadii {
        let v = Vec2::new(r, r);
        NonUniformRoundedRectRadii { top_left: v, top_right: v, bottom_right: v, bottom_left: v }
    }

    #[test]
    fn half_corner_matches_keywords() {
        assert_eq!(half_corner(f64::INFINITY), 1.0);
        assert_eq!(half_corner(f64::NEG_INFINITY), 0.0);
        assert!((half_corner(0.0) - 0.5).abs() < 1e-12);
        assert!((half_corner(1.0) - FRAC_1_SQRT_2).abs() < 1e-12);
        assert!((half_corner(-1.0) - (1.0 - FRAC_1_SQRT_2)).abs() < 1e-12);
    }

    #[test]
    fn bevel_corner_is_a_chord() {
        let b = Rect::new(0.0, 0.0, 100.0, 100.0);
        let path = contour_path(b, &radii(20.0), [0.0; 4], Insets::ZERO);
        // Area of the square minus four right triangles with legs 20.
        assert!((path.area().abs() - (10000.0 - 4.0 * 200.0)).abs() < 1e-6);
    }

    #[test]
    fn notch_corner_passes_through_the_center() {
        let b = Rect::new(0.0, 0.0, 100.0, 100.0);
        let path = contour_path(b, &radii(20.0), [f64::NEG_INFINITY; 4], Insets::ZERO);
        assert!((path.area().abs() - (10000.0 - 4.0 * 400.0)).abs() < 1e-6);
    }

    #[test]
    fn round_and_scoop_areas() {
        let b = Rect::new(0.0, 0.0, 100.0, 100.0);
        let quarter = 400.0 - PI * 100.0; // the part of a 20px corner square outside the arc
        let round = contour_path(b, &radii(20.0), [1.0; 4], Insets::ZERO).area().abs();
        assert!((round - (10000.0 - 4.0 * quarter)).abs() < 0.5, "{round}");
        let scoop = contour_path(b, &radii(20.0), [-1.0; 4], Insets::ZERO).area().abs();
        assert!((scoop - (10000.0 - 4.0 * PI * 100.0)).abs() < 0.5, "{scoop}");
    }

    #[test]
    fn squircle_matches_the_wpt_reference_midpoint() {
        // corner-shape-squircle-ref.html: the outer top-right corner passes (96.022, 3.978).
        let b = Rect::new(0.0, 0.0, 100.0, 100.0);
        let path = contour_path(b, &radii(25.0), [2.0; 4], Insets::ZERO);
        let hit = path.elements().iter().filter_map(|el| el.end_point()).any(|p| {
            (p.x - 96.022).abs() < 0.01 && (p.y - 3.978).abs() < 0.01
        });
        assert!(hit);
        // Its inner contour (5px border) starts straight below the outer one: the spec's normal
        // at a convex start is the edge normal. (The reference, drawn by Chromium's cubic
        // approximation, has it at (74.533, 4.978), inside the test's fuzz.)
        let inner = contour_path(b, &radii(25.0), [2.0; 4], Insets::uniform(5.0));
        let hit = inner.elements().iter().filter_map(|el| el.end_point()).any(|p| {
            (p.x - 75.0).abs() < 1e-9 && (p.y - 5.0).abs() < 1e-9
        });
        assert!(hit);
    }

    #[test]
    fn inner_bevel_is_cut_back_to_the_padding_edge() {
        // corner-shape-border-side-colors.html: a 10px border keeps its full width mid-edge.
        let b = Rect::new(0.0, 0.0, 200.0, 100.0);
        let inner = contour_path(b, &radii(20.0), [0.0; 4], Insets::uniform(10.0));
        let bbox = inner.bounding_box();
        assert!((bbox.y0 - 10.0).abs() < 1e-9 && (bbox.x0 - 10.0).abs() < 1e-9, "{bbox:?}");
        // A scoop's inner contour is a radius-30 concave arc about the box corner, cut at x = 10.
        let scoop = contour_path(b, &radii(20.0), [-1.0; 4], Insets::uniform(10.0));
        assert!(scoop.winding(Point::new(15.0, 50.0)) != 0);
        assert!(scoop.winding(Point::new(15.0, 15.0)) == 0);
    }

    #[test]
    fn empty_target_gives_empty_path() {
        let b = Rect::new(0.0, 0.0, 10.0, 10.0);
        assert!(contour_path(b, &radii(2.0), [0.0; 4], Insets::uniform(6.0)).elements().is_empty());
    }

    #[test]
    fn opposite_scale_for_notch_diagonal() {
        // corner-shape-opposite-scale-notch.html: 220px notches on a 240px box meet at 120px.
        let mut r = NonUniformRoundedRectRadii::default();
        r.top_left = Vec2::new(220.0, 220.0);
        r.bottom_right = Vec2::new(220.0, 220.0);
        let inf = f64::NEG_INFINITY;
        let s = opposite_corner_scale(Size::new(240.0, 240.0), &r, [inf, 1.0, inf, 1.0]);
        assert!((s * 220.0 - 120.0).abs() < 1e-3, "{s}");
        assert_eq!(opposite_corner_scale(Size::new(240.0, 240.0), &r, [2.0; 4]), 1.0);
    }
}
