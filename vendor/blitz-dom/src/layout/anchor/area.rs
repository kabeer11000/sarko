//! sarko patch: the per-axis geometry of `position-area` and `anchor-center`.

use super::*;

/// The part of one axis of the 3x3 grid that `track` selects. `area` and `anchor` are
/// (start, end) on that axis.
pub(super) fn region(area: (f32, f32), anchor: (f32, f32), track: PositionAreaTrack) -> (f32, f32) {
    let lines = [
        area.0.min(anchor.0),
        anchor.0,
        anchor.1,
        area.1.max(anchor.1),
    ];
    let (from, to) = match track {
        PositionAreaTrack::Start => (0, 1),
        PositionAreaTrack::Center => (1, 2),
        PositionAreaTrack::End => (2, 3),
        PositionAreaTrack::SpanStart => (0, 2),
        PositionAreaTrack::SpanEnd => (1, 3),
        PositionAreaTrack::SpanAll => (0, 3),
    };
    (lines[from], lines[to])
}

/// The insets of an `anchor-center` box: the widest range of `area` centered on `anchor`.
pub(super) fn center_on(area: (f32, f32), anchor: (f32, f32)) -> (f32, f32) {
    let center = (anchor.0 + anchor.1) / 2.0;
    let half = (center - area.0).min(area.1 - center).max(0.0);
    (center - half - area.0, area.1 - center - half)
}
