//! sarko patch: the shape of a CSS box edge. Usually a (non-uniform) rounded rect, which
//! backends recognise and draw with fast paths; a path when `corner-shape` is in play.

use anyrender::NonUniformRoundedRect;
use kurbo::{BezPath, PathEl, Point, Rect, RoundedRect, Shape};

#[derive(Debug, Clone)]
pub enum CssShape {
    Rounded(NonUniformRoundedRect),
    Path(BezPath),
}

impl From<Rect> for CssShape {
    fn from(rect: Rect) -> Self {
        Self::Rounded(rect.into())
    }
}

impl From<NonUniformRoundedRect> for CssShape {
    fn from(rect: NonUniformRoundedRect) -> Self {
        Self::Rounded(rect)
    }
}

pub enum CssShapeIter<'a> {
    Rounded(<NonUniformRoundedRect as Shape>::PathElementsIter<'a>),
    Path(<BezPath as Shape>::PathElementsIter<'a>),
}

impl Iterator for CssShapeIter<'_> {
    type Item = PathEl;
    fn next(&mut self) -> Option<PathEl> {
        match self {
            Self::Rounded(it) => it.next(),
            Self::Path(it) => it.next(),
        }
    }
}

impl Shape for CssShape {
    type PathElementsIter<'iter> = CssShapeIter<'iter>;

    fn path_elements(&self, tolerance: f64) -> CssShapeIter<'_> {
        match self {
            Self::Rounded(r) => CssShapeIter::Rounded(r.path_elements(tolerance)),
            Self::Path(p) => CssShapeIter::Path(p.path_elements(tolerance)),
        }
    }
    fn area(&self) -> f64 {
        match self {
            Self::Rounded(r) => r.area(),
            Self::Path(p) => p.area(),
        }
    }
    fn perimeter(&self, accuracy: f64) -> f64 {
        match self {
            Self::Rounded(r) => r.perimeter(accuracy),
            Self::Path(p) => p.perimeter(accuracy),
        }
    }
    fn winding(&self, pt: Point) -> i32 {
        match self {
            Self::Rounded(r) => r.winding(pt),
            Self::Path(p) => p.winding(pt),
        }
    }
    fn bounding_box(&self) -> Rect {
        match self {
            Self::Rounded(r) => r.bounding_box(),
            Self::Path(p) => p.bounding_box(),
        }
    }
    fn as_rect(&self) -> Option<Rect> {
        match self {
            Self::Rounded(r) => r.as_rect(),
            Self::Path(_) => None,
        }
    }
    fn as_rounded_rect(&self) -> Option<RoundedRect> {
        match self {
            Self::Rounded(r) => r.as_rounded_rect(),
            Self::Path(_) => None,
        }
    }
    fn as_path_slice(&self) -> Option<&[PathEl]> {
        match self {
            Self::Rounded(_) => None,
            Self::Path(p) => Some(p.elements()),
        }
    }
}
