use anyrender::NonUniformRoundedRect;
use kurbo::{Arc, BezPath, Insets, PathEl, Point, Rect, Shape as _, Vec2};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};

use super::corner_shape::{CornerShapes, opposite_corner_scale};
use super::non_uniform_radii::NonUniformRoundedRectRadii;
use super::{CssShape, Corner, CssBoxKind, Direction, Edge, add_insets, get_corner_insets};

/// There are several nested boxes at play here:
/// We have 4 boxes, 4 corners, and clockwise/anticlockwise for a total of 16 different options
///
/// ```a
///    *----------------------------------------------*  <--- CssBox::BorderBox
///    |                    Border                    |
///    |    *------------------------------------*    |  <--- CssBox::PaddingBox
///    |    |               Padding              |    |
///    |    |    *--------------------------*    |    |  <--- CssBox::ContentBox
///    |    |    |          Content         |    |    |
///    |    |    |                          |    |    |
///    |    |    |                          |    |    |
///    |    |    |                          |    |    |
///    |    |    *--------------------------*    |    |
///    |    |                                    |    |
///    |    *------------------------------------*    |
///    |                                              |
///    *----------------------------------------------*
/// ```
///
#[derive(Debug, Clone)]
pub struct CssBox {
    pub border_box: Rect,
    pub border_width: Insets,
    pub padding_width: Insets,

    /// Outer (border-box) radii, already scaled down so adjacent corners don't overlap.
    pub border_radii: NonUniformRoundedRectRadii,

    /// sarko patch: `corner-shape`, set when some rounded corner is not `round`. Derived
    /// boxes (slices, outline) keep the element's geometry here and draw insets of it.
    pub corner_shapes: Option<CornerShapes>,
}

impl CssBox {
    pub fn new(
        border_box: Rect,
        border: Insets,
        padding: Insets,
        mut border_radii: NonUniformRoundedRectRadii,
    ) -> Self {
        // Correct the border radii if they are too big if two border radii would intersect, then we need to shrink
        // ALL border radii by the same factor such that they do not
        if border_radii != NonUniformRoundedRectRadii::default() {
            let top_overlap_factor =
                border_box.width() / (border_radii.top_left.x + border_radii.top_right.x);
            let bottom_overlap_factor =
                border_box.width() / (border_radii.bottom_left.x + border_radii.bottom_right.x);
            let left_overlap_factor =
                border_box.height() / (border_radii.top_left.y + border_radii.bottom_left.y);
            let right_overlap_factor =
                border_box.height() / (border_radii.top_right.y + border_radii.bottom_right.y);

            let min_factor = top_overlap_factor
                .min(bottom_overlap_factor)
                .min(left_overlap_factor)
                .min(right_overlap_factor)
                .min(1.0);
            if min_factor < 1.0 {
                border_radii *= min_factor
            }
        }

        Self {
            border_box,
            border_width: border,
            padding_width: padding,
            border_radii,
            corner_shapes: None,
        }
    }

    /// sarko patch: apply `corner-shape` (superellipse K per corner: top-left, top-right,
    /// bottom-right, bottom-left), including the opposite corner radius constraint.
    pub fn with_corner_shapes(mut self, k: [f64; 4]) -> Self {
        // An animation between equal shapes interpolates through the half-corner value and
        // can come back a hair off `round`.
        let k = k.map(|k| if (k - 1.0).abs() < 1e-4 { 1.0 } else { k });
        let r = self.border_radii;
        let corners = [r.top_left, r.top_right, r.bottom_right, r.bottom_left];
        let shaped = k
            .iter()
            .zip(corners)
            .any(|(k, r)| *k != 1.0 && r.x > 0.0 && r.y > 0.0);
        if !shaped {
            return self;
        }
        // The radii already carry the adjacent factor, so this is opposite/adjacent, and the
        // product is min(adjacent, opposite) as the spec asks.
        let factor = opposite_corner_scale(self.border_box.size(), &r, k);
        if factor < 1.0 {
            self.border_radii *= factor;
        }
        self.corner_shapes = Some(CornerShapes {
            k,
            border_box: self.border_box,
            radii: self.border_radii,
        });
        self
    }

    /// sarko patch: the region an edge's border colour owns on a shaped box: the band from
    /// the edge to the diagonals through its outer and inner corners, reaching past the
    /// corner curves.
    pub(crate) fn edge_wedge(&self, edge: Edge) -> BezPath {
        use {Corner::*, CssBoxKind::*};
        let (c0, c1) = match edge {
            Edge::Top => (TopLeft, TopRight),
            Edge::Right => (TopRight, BottomRight),
            Edge::Bottom => (BottomRight, BottomLeft),
            Edge::Left => (BottomLeft, TopLeft),
        };
        // ponytail: the diagonals are extended by radius/width; on boxes whose corners fill
        // most of the box the wedges of opposite edges can overlap.
        let far = |corner: Corner| {
            let outer = self.corner(corner, BorderBox);
            let inner = self.corner(corner, PaddingBox);
            let radius = match corner {
                TopLeft => self.border_radii.top_left,
                TopRight => self.border_radii.top_right,
                BottomLeft => self.border_radii.bottom_left,
                BottomRight => self.border_radii.bottom_right,
            };
            let width = get_corner_insets(self.border_width, corner);
            let reach = [radius.x / width.x, radius.y / width.y]
                .into_iter()
                .filter(|s| s.is_finite())
                .fold(1.0f64, f64::max);
            outer + (inner - outer) * (reach + 1.0)
        };
        let mut path = BezPath::new();
        path.move_to(self.corner(c0, BorderBox));
        path.line_to(self.corner(c1, BorderBox));
        path.line_to(far(c1));
        path.line_to(far(c0));
        path.close_path();
        path
    }

    /// sarko patch: the contour of a box edge when shaped.
    fn shaped_path(&self, kind: CssBoxKind) -> Option<BezPath> {
        self.corner_shapes.map(|cs| cs.contour(self.rect(kind)))
    }

    /// The border width (in device pixels) of a single edge.
    pub(crate) fn edge_width(&self, edge: Edge) -> f64 {
        match edge {
            Edge::Top => self.border_width.y0,
            Edge::Bottom => self.border_width.y1,
            Edge::Left => self.border_width.x0,
            Edge::Right => self.border_width.x1,
        }
    }

    pub fn padding_box(&self) -> Rect {
        self.border_box - self.border_width
    }

    pub fn content_box(&self) -> Rect {
        self.padding_box() - self.padding_width
    }

    fn rect(&self, kind: CssBoxKind) -> Rect {
        match kind {
            CssBoxKind::BorderBox => self.border_box,
            CssBoxKind::PaddingBox => self.padding_box(),
            CssBoxKind::ContentBox => self.content_box(),
        }
    }

    /// Construct a BezPath representing one edge of a box's border.
    /// Takes into account border-radius and the possibility that the edges
    /// are different colors.
    ///
    /// Will construct the border by:
    /// - drawing an inner arc
    /// - jumping to an outer arc
    /// - jumping to the next outer arc (completing the edge with the previous)
    /// - drawing an inner arc
    pub fn border_edge_shape(&self, edge: Edge) -> BezPath {
        use {Corner::*, CssBoxKind::*, Direction::*, Edge::*};

        // sarko patch: on a shaped box, the whole border ring; callers clip it per edge.
        if let Some(mut path) = self.shaped_path(BorderBox) {
            if let Some(inner) = self.shaped_path(PaddingBox) {
                path.extend(inner.reverse_subpaths());
            }
            return path;
        }

        let mut path = BezPath::new();

        let (c0, c1) = match edge {
            Top => (TopLeft, TopRight),
            Right => (TopRight, BottomRight),
            Bottom => (BottomRight, BottomLeft),
            Left => (BottomLeft, TopLeft),
        };

        // 1. First corner
        // if the radius is bigger than the border, we need to draw the inner arc to fill in the gap
        if self.is_sharp(c0, BorderBox) {
            path.move_to(self.corner(c0, PaddingBox));
            path.line_to(self.corner(c0, BorderBox));
        } else {
            match self.corner_needs_infill(c0) {
                true => {
                    path.insert_arc(self.partial_corner_arc(c0, PaddingBox, edge, Anticlockwise))
                }
                false => path.move_to(self.corner(c0, PaddingBox)),
            }
            path.insert_arc(self.partial_corner_arc(c0, BorderBox, edge, Clockwise));
        }

        // 2. Second corner
        if self.is_sharp(c1, BorderBox) {
            path.line_to(self.corner(c1, BorderBox));
            path.line_to(self.corner(c1, PaddingBox));
        } else {
            path.insert_arc(self.partial_corner_arc(c1, BorderBox, edge, Clockwise));
            match self.corner_needs_infill(c1) {
                true => {
                    path.insert_arc(self.partial_corner_arc(c1, PaddingBox, edge, Anticlockwise))
                }
                false => path.line_to(self.corner(c1, PaddingBox)),
            }
        }

        path
    }

    /// Whether any corner of this box has a non-zero border radius.
    pub fn has_border_radius(&self) -> bool {
        let r = &self.border_radii;
        [r.top_left, r.top_right, r.bottom_right, r.bottom_left]
            .iter()
            .any(|radius| radius.x > 0.0 || radius.y > 0.0)
    }

    /// Construct a new [`CssBox`] representing a "slice" of this box's border,
    /// running from `start_frac` to `end_frac` of the border width (measured as
    /// a fraction from the outer border-box edge inwards).
    ///
    /// The returned box's border region is exactly the requested slice, so
    /// [`CssBox::border_edge_shape`] can then be used to render it. This is used
    /// to draw the two lines of a `double` border.
    pub fn border_slice(&self, start_frac: f64, end_frac: f64) -> CssBox {
        use Corner::*;

        let scale_insets = |frac: f64| Insets {
            x0: self.border_width.x0 * frac,
            y0: self.border_width.y0 * frac,
            x1: self.border_width.x1 * frac,
            y1: self.border_width.y1 * frac,
        };

        let start_insets = scale_insets(start_frac);
        let slice_border = scale_insets(end_frac - start_frac);

        // Move the outer edge of the box inwards to the start of the slice.
        let slice_border_box = self.border_box - start_insets;

        // Border radii shrink as we move inwards through the border, matching the
        // model used when computing inner (padding/content) box radii.
        let reduce = |radius: Vec2, corner: Corner| {
            let inset = get_corner_insets(start_insets, corner);
            Vec2 {
                x: (radius.x - inset.x).max(0.0),
                y: (radius.y - inset.y).max(0.0),
            }
        };
        let slice_radii = NonUniformRoundedRectRadii {
            top_left: reduce(self.border_radii.top_left, TopLeft),
            top_right: reduce(self.border_radii.top_right, TopRight),
            bottom_right: reduce(self.border_radii.bottom_right, BottomRight),
            bottom_left: reduce(self.border_radii.bottom_left, BottomLeft),
        };

        // sarko patch: a slice keeps the element's corner shapes (it draws insets of them).
        CssBox {
            corner_shapes: self.corner_shapes,
            ..CssBox::new(slice_border_box, slice_border, Insets::ZERO, slice_radii)
        }
    }

    /// Represent the outline as a uniform border so it can use the border edge painters.
    pub(crate) fn outline_as_border(&self, width: f64, offset: f64) -> Self {
        // Even a large negative offset must leave room for both sides of the outline.
        let dx = offset.max(-self.border_box.width() / 2.0) + width;
        let dy = offset.max(-self.border_box.height() / 2.0) + width;
        let outer_radius = |r: Vec2| {
            if r.x == 0.0 || r.y == 0.0 {
                Vec2::ZERO
            } else {
                Vec2::new((r.x + dx).max(0.0), (r.y + dy).max(0.0))
            }
        };
        let radii = self.border_radii;
        let outline = Self::new(
            self.border_box.inflate(dx, dy),
            Insets::uniform(width),
            Insets::ZERO,
            NonUniformRoundedRectRadii {
                top_left: outer_radius(radii.top_left),
                top_right: outer_radius(radii.top_right),
                bottom_right: outer_radius(radii.bottom_right),
                bottom_left: outer_radius(radii.bottom_left),
            },
        );
        // sarko patch: the outline follows the element's shaped outer contour.
        Self {
            corner_shapes: self.corner_shapes,
            ..outline
        }
    }

    /// The frame's border box as a shape that backends can recognise as a (rounded) rect
    pub fn border_box_shape(&self) -> CssShape {
        self.box_shape(CssBoxKind::BorderBox)
    }

    /// The frame's padding box as a shape that backends can recognise as a (rounded) rect
    pub fn padding_box_shape(&self) -> CssShape {
        self.box_shape(CssBoxKind::PaddingBox)
    }

    /// The frame's content box as a shape that backends can recognise as a (rounded) rect
    pub fn content_box_shape(&self) -> CssShape {
        self.box_shape(CssBoxKind::ContentBox)
    }

    // sarko patch: box shapes are `CssShape`s so a shaped box can return its contour path.
    fn box_shape(&self, kind: CssBoxKind) -> CssShape {
        match self.shaped_path(kind) {
            Some(path) => CssShape::Path(path),
            None => CssShape::Rounded(self.rounded_box_shape(kind)),
        }
    }

    /// The box as a rounded rect, ignoring `corner-shape` (for blurred shadows).
    pub(crate) fn rounded_box_shape(&self, kind: CssBoxKind) -> NonUniformRoundedRect {
        use Corner::*;
        let rect = self.rect(kind);
        if !self.has_border_radius() {
            return rect.into();
        }
        let radii = |corner| {
            if self.is_sharp(corner, kind) {
                Vec2::ZERO
            } else {
                self.ellipse(corner, kind).1
            }
        };
        NonUniformRoundedRect::new(
            rect,
            anyrender::NonUniformRoundedRectRadii {
                top_left: radii(TopLeft),
                top_right: radii(TopRight),
                bottom_right: radii(BottomRight),
                bottom_left: radii(BottomLeft),
            },
        )
    }

    /// Construct a bezpath drawing the frame border
    pub fn border_box_path(&self) -> BezPath {
        let mut path = BezPath::new();
        self.shape(&mut path, CssBoxKind::BorderBox, Direction::Clockwise);
        path
    }

    /// Construct a bezpath drawing the frame padding
    pub fn padding_box_path(&self) -> BezPath {
        let mut path = BezPath::new();
        self.shape(&mut path, CssBoxKind::PaddingBox, Direction::Clockwise);
        path
    }

    /// Construct a bezpath drawing the frame content
    pub fn content_box_path(&self) -> BezPath {
        let mut path = BezPath::new();
        self.shape(&mut path, CssBoxKind::ContentBox, Direction::Clockwise);
        path
    }

    /// Construct a bezpath for clipping the contents of a text input: the content box
    /// horizontally (so scrolled text doesn't paint over the inline padding) and the
    /// padding box vertically (so glyphs overflowing a short line box aren't cut off).
    pub fn text_input_clip_shape(&self) -> CssShape {
        let content_box = self.content_box();
        let padding_box = self.padding_box();
        Rect::new(
            content_box.x0,
            padding_box.y0,
            content_box.x1,
            padding_box.y1,
        )
        .into()
    }

    /// Whether the border box is a full ellipse (which includes a circle): every
    /// corner radius equals half the box in that axis, i.e. `border-radius: 50%`.
    /// Such a border is a single continuous curve with no straight edges; it is best
    /// drawn as a stroked ellipse rather than a filled two-contour annulus
    /// (see `draw_border`), which otherwise leaves seam notches on a thin ring where
    /// the quarter-arcs meet. Circles are already covered by the stroked-rounded-rect
    /// path (see [`Self::is_uniform_corner_border`]); this catches the true ellipses
    /// (unequal axes) that a rounded rect can't represent.
    pub fn is_elliptical_border(&self) -> bool {
        let (rx, ry) = (
            self.border_box.width() / 2.0,
            self.border_box.height() / 2.0,
        );
        let is_half = |c: Vec2| (c.x - rx).abs() < 0.01 && (c.y - ry).abs() < 0.01;
        let radii = &self.border_radii;
        is_half(radii.top_left)
            && is_half(radii.top_right)
            && is_half(radii.bottom_right)
            && is_half(radii.bottom_left)
    }

    /// Whether every corner has an equal x and y radius, i.e. each corner is a
    /// circular (not elliptical) arc. Corners may still differ from one another, so
    /// this also covers plain rectangles (radius 0) and ordinary rounded rectangles,
    /// not just circles. Such a border can be drawn as a single stroked
    /// `kurbo::RoundedRect` rather than the filled per-edge annulus in
    /// `draw_border` — simpler and faster, since it avoids building and filling a
    /// separate path per edge. (`draw_border` additionally requires uniform border
    /// width/color and each radius to be 0 or ≥ the border width for the stroke to
    /// reproduce the CSS shape exactly.)
    pub fn is_uniform_corner_border(&self) -> bool {
        let is_circular = |c: Vec2| (c.x - c.y).abs() < 0.01;
        let radii = &self.border_radii;
        is_circular(radii.top_left)
            && is_circular(radii.top_right)
            && is_circular(radii.bottom_right)
            && is_circular(radii.bottom_left)
    }

    fn shape(&self, path: &mut BezPath, line: CssBoxKind, direction: Direction) {
        use Corner::*;

        // sarko patch: a shaped box traces its border contour path instead.
        if let Some(shaped) = self.shaped_path(line) {
            match direction {
                Direction::Clockwise => path.extend(shaped),
                Direction::Anticlockwise => path.extend(shaped.reverse_subpaths()),
            }
            return;
        }

        let route = match direction {
            Direction::Clockwise => [TopLeft, TopRight, BottomRight, BottomLeft],
            Direction::Anticlockwise => [TopLeft, BottomLeft, BottomRight, TopRight],
        };

        for corner in route {
            if self.is_sharp(corner, line) {
                path.insert_point(self.corner(corner, line));
            } else {
                path.insert_arc(self.corner_arc(corner, line, direction));
            }
        }
    }

    fn corner(&self, corner: Corner, css_box: CssBoxKind) -> Point {
        let Rect { x0, y0, x1, y1 } = self.rect(css_box);
        match corner {
            Corner::TopLeft => Point { x: x0, y: y0 },
            Corner::TopRight => Point { x: x1, y: y0 },
            Corner::BottomLeft => Point { x: x0, y: y1 },
            Corner::BottomRight => Point { x: x1, y: y1 },
        }
    }

    /// Check if the corner width is smaller than the radius.
    /// If it is, we need to fill in the gap with an arc
    fn corner_needs_infill(&self, corner: Corner) -> bool {
        match corner {
            Corner::TopLeft => {
                self.border_radii.top_left.x > self.border_width.x0
                    && self.border_radii.top_left.y > self.border_width.y0
            }
            Corner::TopRight => {
                self.border_radii.top_right.x > self.border_width.x1
                    && self.border_radii.top_right.y > self.border_width.y0
            }
            Corner::BottomRight => {
                self.border_radii.bottom_right.x > self.border_width.x1
                    && self.border_radii.bottom_right.y > self.border_width.y1
            }
            Corner::BottomLeft => {
                self.border_radii.bottom_left.x > self.border_width.x0
                    && self.border_radii.bottom_left.y > self.border_width.y1
            }
        }
    }

    /// Get the complete arc for a corner, skipping the need for splitting the arc into pieces
    fn corner_arc(&self, corner: Corner, css_box: CssBoxKind, direction: Direction) -> Arc {
        let (center, radii) = self.ellipse(corner, css_box);

        // Sweep clockwise for outer arcs, counter clockwise for inner arcs
        let sweep_direction = match direction {
            Direction::Anticlockwise => -1.0,
            Direction::Clockwise => 1.0,
        };

        let offset = match corner {
            Corner::TopLeft => -FRAC_PI_2,
            Corner::TopRight => 0.0,
            Corner::BottomRight => FRAC_PI_2,
            Corner::BottomLeft => PI,
        };

        let offset = match direction {
            Direction::Clockwise => offset,
            Direction::Anticlockwise => offset + FRAC_PI_2,
        };

        Arc::new(
            center,
            radii,
            // Note that we apply a fixed offset to get us in the unit circle coordinate system
            // vello chooses the x axis as the start of the arc, so we need to offset by 3pi/2
            offset + PI + FRAC_PI_2,
            FRAC_PI_2 * sweep_direction,
            0.0,
        )
    }

    /// Get the arc for a half of a corner.
    /// This handles the case where adjacent border sides have different colors and thus
    /// the corner between the side changes color in the middle. We draw these as separate shapes
    /// and thus need to to get the arc up to the "middle point".
    ///
    /// The angle at which the color changes depends on the ratio of the border widths and radii of the corner
    fn partial_corner_arc(
        &self,
        corner: Corner,
        css_box: CssBoxKind,
        edge: Edge,
        direction: Direction,
    ) -> Arc {
        use Corner::*;
        use CssBoxKind::*;
        use Edge::*;

        let (center, radii) = self.ellipse(corner, css_box);

        // We solve a tiny system of equations to find the start angle
        // This is fixed to a single coordinate system, so we need to adjust the start angle
        let theta = self.start_angle(corner, radii);

        // Sweep clockwise for outer arcs, counter clockwise for inner arcs
        let sweep_direction = match direction {
            Direction::Anticlockwise => -1.0,
            Direction::Clockwise => 1.0,
        };

        // Easier to reason about if we think about just offsetting the turns from the start
        let offset = match edge {
            Top => 0.0,
            Right => FRAC_PI_2,
            Bottom => PI,
            Left => PI + FRAC_PI_2,
        };

        // On left/right gets theta, on top/bottom gets pi/2 - theta
        let theta = match edge {
            Top | Bottom => FRAC_PI_2 - theta,
            Right | Left => theta,
        };

        // Depededning on the edge, we need to adjust the start angle
        // We still sweep the same, but the theta split is different since we're cutting in half
        // I imagine you could mnake this simpler using a bit more math
        let start = match (edge, corner, css_box) {
            // Top Edge
            (Top, TopLeft, PaddingBox) => 0.0,
            (Top, TopLeft, BorderBox) => -theta,
            (Top, TopRight, BorderBox) => 0.0,
            (Top, TopRight, PaddingBox) => theta,

            // Right Edge
            (Right, TopRight, PaddingBox) => 0.0,
            (Right, TopRight, BorderBox) => -theta,
            (Right, BottomRight, BorderBox) => 0.0,
            (Right, BottomRight, PaddingBox) => theta,

            // Bottom Edge
            (Bottom, BottomRight, PaddingBox) => 0.0,
            (Bottom, BottomRight, BorderBox) => -theta,
            (Bottom, BottomLeft, BorderBox) => 0.0,
            (Bottom, BottomLeft, PaddingBox) => theta,

            // Left Edge
            (Left, BottomLeft, PaddingBox) => 0.0,
            (Left, BottomLeft, BorderBox) => -theta,
            (Left, TopLeft, BorderBox) => 0.0,
            (Left, TopLeft, PaddingBox) => theta,

            _ => unreachable!("Invalid edge/corner combination"),
        };

        Arc::new(
            center,
            radii,
            // Note that we apply a fixed offset to get us in the unit circle coordinate system
            // vello chooses the x axis as the start of the arc, so we need to offset by 3pi/2
            start + offset + PI + FRAC_PI_2,
            theta * sweep_direction,
            0.0,
        )
    }

    /// Check if a corner is sharp (IE the absolute radius is 0)
    fn is_sharp(&self, corner: Corner, side: CssBoxKind) -> bool {
        use Corner::*;
        use CssBoxKind::*;

        let corner_radii = match corner {
            TopLeft => self.border_radii.top_left,
            TopRight => self.border_radii.top_right,
            BottomLeft => self.border_radii.bottom_left,
            BottomRight => self.border_radii.bottom_right,
        };
        let is_sharp = (corner_radii.x == 0.0) | (corner_radii.y == 0.0);
        if is_sharp {
            return true;
        }

        let css_box: Insets = match side {
            BorderBox => return false,
            PaddingBox => self.border_width,
            ContentBox => add_insets(self.border_width, self.padding_width),
        };
        match corner {
            TopLeft => (corner_radii.x <= css_box.x0) | (corner_radii.y <= css_box.y0),
            TopRight => (corner_radii.x <= css_box.x1) | (corner_radii.y <= css_box.y0),
            BottomLeft => (corner_radii.x <= css_box.x0) | (corner_radii.y <= css_box.y1),
            BottomRight => (corner_radii.x <= css_box.x1) | (corner_radii.y <= css_box.y1),
        }
    }

    /// The `(center, radii)` of the ellipse that a given corner traces along the
    /// given box edge.
    ///
    /// The radii are returned as an axis-aligned `(x, y)` pair, matching the CSS
    /// `border-radius` horizontal/vertical radii. We deliberately do *not* return
    /// a [`kurbo::Ellipse`]: `Ellipse::radii()` canonicalises the ellipse via an
    /// SVD, which swaps the axes and introduces a `π/2` rotation whenever the
    /// vertical radius exceeds the horizontal one (`ry > rx`). Callers here build
    /// [`kurbo::Arc`]s with a fixed `x_rotation` of `0`, so that swap would draw
    /// the corner with its axes transposed. Returning the raw radii avoids the
    /// round-trip entirely.
    fn ellipse(&self, corner: Corner, side: CssBoxKind) -> (Point, Vec2) {
        use {Corner::*, CssBoxKind::*};
        let CssBox {
            border_box,
            padding_width,
            border_width,
            border_radii,
            ..
        } = self;

        let corner_radii = match corner {
            TopLeft => border_radii.top_left,
            TopRight => border_radii.top_right,
            BottomLeft => border_radii.bottom_left,
            BottomRight => border_radii.bottom_right,
        };

        let center = match corner {
            TopLeft => corner_radii,
            TopRight => Vec2 {
                x: border_box.width() - corner_radii.x,
                y: corner_radii.y,
            },
            BottomLeft => Vec2 {
                x: corner_radii.x,
                y: border_box.height() - corner_radii.y,
            },
            BottomRight => Vec2 {
                x: border_box.width() - corner_radii.x,
                y: border_box.height() - corner_radii.y,
            },
        };

        let radii: Vec2 = match side {
            BorderBox => corner_radii,
            PaddingBox => corner_radii - get_corner_insets(*border_width, corner),
            ContentBox => {
                corner_radii - get_corner_insets(add_insets(*border_width, *padding_width), corner)
            }
        };

        (border_box.origin() + center, radii)
    }

    fn start_angle(&self, corner: Corner, radii: Vec2) -> f64 {
        let corner_insets = get_corner_insets(self.border_width, corner);
        start_angle(corner_insets.y, corner_insets.x, radii)
    }
}

/// Makes it easier to insert objects into a bezpath without having to do checks
/// Mostly because I consider the vello api slightly defficient
trait BuildBezpath {
    const TOLERANCE: f64;
    fn insert_arc(&mut self, arc: Arc);
    fn insert_point(&mut self, point: Point);
}

impl BuildBezpath for BezPath {
    /// Vello uses an inner tolerance for creating segments
    /// We're just reusing the value here
    const TOLERANCE: f64 = 0.1;

    fn insert_arc(&mut self, arc: Arc) {
        let mut elements = arc.path_elements(Self::TOLERANCE);
        match elements.next().unwrap() {
            PathEl::MoveTo(a) if !self.elements().is_empty() => self.push(PathEl::LineTo(a)),
            el => self.push(el),
        }
        self.extend(elements)
    }

    fn insert_point(&mut self, point: Point) {
        if self.elements().is_empty() {
            self.push(PathEl::MoveTo(point));
        } else {
            self.push(PathEl::LineTo(point));
        }
    }
}

/// Get the start angle of the arc based on the border width and the radii
fn start_angle(bt_width: f64, br_width: f64, radii: Vec2) -> f64 {
    // Neither side has a border, so there is no split to find.
    if bt_width == 0.0 && br_width == 0.0 {
        return FRAC_PI_4;
    }

    /*
    Any point on an ellipse is given by:
    x = a cos(t)
    y = b sin(t)

    The equation of the border intersect is:
    y = w (x - a) + b

    where w is the ratio of the width to the height of the border
    and b is the y intercept of the border
    and x is the x intercept of the border

    This formula is the result of solving the system of equations:
    x = a cos(t)
    y = b sin(t)
    y = w (x - a) + b

    b/(w*a) = (cos(t) - 1)/(sin(t) - 1)

    Substituting s = tan(t/2) turns this into the quadratic

        (k - 2) s² - 2k s + k = 0     where k = b/(w*a) = x

    whose relevant root can be written (after rationalising to remove the
    catastrophic cancellation / removable singularity the naive quadratic
    formula has at k == 2) as:

        s = √k / (√k + √2)

    This form is well behaved for all k >= 0 (in particular around k == 2,
    which occurs for perfectly ordinary elliptical corners, e.g. a 80px/30px
    radius with 40px/10px border widths), always yielding t in [0, π/2).

    We evaluate it as s = 1 / (1 + √(2/k)), with 2/k = 2 * bt * a / (br * b),
    so a zero-width side gives s = 1 (bt == 0) or s = 0 (br == 0) rather than
    a NaN that would erase every edge filled in the same path.
    */

    let two_over_k = 2.0 * bt_width * radii.x / (br_width * radii.y);
    let s = 1.0 / (1.0 + two_over_k.sqrt());
    s.atan() * 2.0
}

#[cfg(test)]
#[path = "css_box_tests.rs"]
mod tests;
