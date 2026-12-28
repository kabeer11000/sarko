//! sarko patch: CSS Anchor Positioning (css-anchor-position-1), resolved while the containing
//! block lays out an absolutely positioned box (Taffy `LayoutContainingBlock::anchor_position`):
//! `anchor()`, `anchor-size()` (also inside `calc()`), `position-area`, `anchor-center`,
//! `anchor-name` / `anchor-scope` / `position-anchor`, and `position-try-fallbacks` made of
//! `position-area` values and flip-block / flip-inline / flip-x / flip-y.
//!
//! The box becomes a plain abspos box with px insets and sizes, handed to Taffy as a style
//! override. All state here lives for one layout pass. A box that uses nothing of the above
//! costs a few discriminant checks; the tree is walked (once per pass) only if one does.
//!
//! ponytail: not done: `@position-try` rules and flip-start (need a re-cascade / axis swap),
//! `position-try-order`, `position-visibility`, non-atomic inline boxes as anchors, scroll and
//! transform adjustment of the anchor's rect, tree scoping of names across shadow roots,
//! vertical writing modes, popover implicit anchors.

use std::collections::HashMap;

use style::Atom;
use style::logical_geometry::{LogicalAxis, PhysicalSide};
use style::properties::ComputedValues;
use style::values::computed::length_percentage::{SarkoAnchorRef, Unpacked};
use style::values::computed::{CSSPixelLength, LengthPercentage, Percentage};
use style::values::generics::NonNegative;
use style::values::generics::length::{
    AnchorSizeKeyword, GenericMargin, GenericMaxSize, GenericSize,
};
use style::values::generics::position::{AnchorSideKeyword, Inset};
use style::values::specified::align::AlignFlags;
use style::values::specified::position::{
    PositionAnchorKeyword, PositionArea, PositionAreaAxis, PositionAreaTrack,
    PositionTryFallbacksItem, PositionTryFallbacksTryTacticKeyword as Tactic,
};
use stylo_taffy::{AnchoredStyle, convert};
use taffy::style_helpers::TaffyAuto as _;
use taffy::{AnchorPosition, CoreStyle as _, Point, Rect, ResolveOrZero as _, Size};

use super::{LayoutPassState, resolve_calc_value};
use crate::{BaseDocument, NodeId};

type InsetValue = Inset<Percentage, LengthPercentage>;
type SizeValue = GenericSize<NonNegative<LengthPercentage>>;
type MaxSizeValue = GenericMaxSize<NonNegative<LengthPercentage>>;
type MarginValue = GenericMargin<LengthPercentage>;

/// The state of one layout pass.
#[derive(Default)]
pub(super) struct AnchorPass {
    /// The override for the box being positioned (read by `get_oof_item_style`).
    pub(super) current: Option<(NodeId, AnchoredStyle)>,
    names: Option<Names>,
}

#[derive(Default)]
struct Names {
    /// Anchor elements by `anchor-name`, in tree order.
    anchors: HashMap<Atom, Vec<NodeId>>,
    /// Tree order of the anchors and the out-of-flow boxes.
    order: HashMap<NodeId, u32>,
}

fn inset_uses_anchor(v: &InsetValue) -> bool {
    !matches!(v, Inset::Auto | Inset::LengthPercentage(_))
}

/// Whether anything of anchor positioning applies to a box with this style.
fn uses_anchors(style: &ComputedValues) -> bool {
    let pos = style.get_position();
    let size = |v: &SizeValue| {
        matches!(
            v,
            GenericSize::AnchorSizeFunction(_) | GenericSize::AnchorContainingCalcFunction(_)
        )
    };
    let max = |v: &MaxSizeValue| {
        matches!(
            v,
            GenericMaxSize::AnchorSizeFunction(_) | GenericMaxSize::AnchorContainingCalcFunction(_)
        )
    };
    let margin = |v: &MarginValue| {
        matches!(
            v,
            GenericMargin::AnchorSizeFunction(_) | GenericMargin::AnchorContainingCalcFunction(_)
        )
    };
    let m = style.get_margin();
    !pos.position_area.first.is_none()
        || [&pos.left, &pos.right, &pos.top, &pos.bottom]
            .into_iter()
            .any(inset_uses_anchor)
        || [&pos.width, &pos.height, &pos.min_width, &pos.min_height]
            .into_iter()
            .any(size)
        || [&pos.max_width, &pos.max_height].into_iter().any(max)
        || [
            &m.margin_left,
            &m.margin_right,
            &m.margin_top,
            &m.margin_bottom,
        ]
        .into_iter()
        .any(margin)
        || pos.align_self.0.value() == AlignFlags::ANCHOR_CENTER
        || pos.justify_self.0.value() == AlignFlags::ANCHOR_CENTER
        || !pos.position_try_fallbacks.value.0.is_empty()
}

/// A fallback this module can apply.
fn supported(item: &PositionTryFallbacksItem) -> bool {
    match item {
        PositionTryFallbacksItem::PositionArea(_) => true,
        PositionTryFallbacksItem::IdentAndOrTactic(t) => {
            t.ident.is_empty() && t.try_tactic.iter().all(|k| *k != Tactic::FlipStart)
        }
    }
}

/// The containing block of a box's layout: where its `location` is relative to.
fn containing_block(doc: &BaseDocument, id: NodeId, root: NodeId) -> Option<NodeId> {
    let node = doc.nodes.get(id)?;
    let mut parent = node.layout_parent.get();
    if !node.is_out_of_flow() {
        return parent;
    }
    let fixed = node
        .primary_styles()
        .is_some_and(|s| convert::position(s.get_box().position) == taffy::Position::Fixed);
    while let Some(p) = parent {
        let claims = doc.nodes.get(p)?.layout_style().is_containing_block();
        if if fixed { claims.fixed } else { claims.absolute } {
            return Some(p);
        }
        parent = doc.nodes[p].layout_parent.get();
    }
    Some(root)
}

/// The nearest inclusive ancestor whose `anchor-scope` limits `name`.
fn scope_of(doc: &BaseDocument, id: NodeId, name: &Atom) -> Option<NodeId> {
    let mut next = Some(id);
    while let Some(node) = next.and_then(|id| doc.nodes.get(id)) {
        if node
            .primary_styles()
            .is_some_and(|s| s.get_box().anchor_scope.value.sarko_contains(name))
        {
            return Some(node.id);
        }
        next = node.parent;
    }
    None
}

/// The border box of `anchor` relative to the border box of `cb`, if `boxed` may use it: it is
/// laid out inside `cb`, and before `boxed`.
fn anchor_rect(
    doc: &BaseDocument,
    names: &Names,
    anchor: NodeId,
    boxed: NodeId,
    cb: NodeId,
) -> Option<Rect<f32>> {
    let root = doc.root_element().id;
    let layout = doc.nodes.get(anchor)?.try_layout_data()?.unrounded_layout;
    // A non-atomic inline box has no layout box of its own.
    if layout.size.width == 0.0
        && layout.size.height == 0.0
        && doc.nodes[anchor]
            .primary_styles()
            .is_some_and(|s| s.get_box().display == style::values::specified::box_::Display::Inline)
    {
        return None;
    }
    let (mut x, mut y) = (0.0, 0.0);
    let mut id = anchor;
    loop {
        if id == boxed {
            return None; // the box itself or inside it
        }
        let node = doc.nodes.get(id)?;
        let location = node.try_layout_data()?.unrounded_layout.location;
        x += location.x;
        y += location.y;
        let next = containing_block(doc, id, root)?;
        if next == cb {
            // An out-of-flow box of the same containing block is laid out in tree order.
            if node.is_out_of_flow() && names.order.get(&id) > names.order.get(&boxed) {
                return None;
            }
            break;
        }
        id = next;
    }
    Some(Rect {
        left: x,
        right: x + layout.size.width,
        top: y,
        bottom: y + layout.size.height,
    })
}

fn collect_names(doc: &BaseDocument) -> Names {
    let mut names = Names::default();
    let mut order = 0;
    let mut stack = vec![doc.root_element().id];
    while let Some(id) = stack.pop() {
        let Some(node) = doc.nodes.get(id) else {
            continue;
        };
        order += 1;
        if let Some(style) = node.primary_styles() {
            let anchor_names = &style.get_box().anchor_name.value.0;
            for name in anchor_names.iter() {
                names.anchors.entry(name.0.clone()).or_default().push(id);
            }
            if !anchor_names.is_empty() || node.is_out_of_flow() {
                names.order.insert(id, order);
            }
        }
        if let Some(children) = node.layout_children.borrow().as_ref() {
            stack.extend(children.iter().rev().copied());
        }
    }
    names
}

/// What anchor functions resolve against.
struct Resolver<'a> {
    doc: &'a BaseDocument,
    names: &'a Names,
    boxed: NodeId,
    cb: NodeId,
    default: Option<Rect<f32>>,
    /// The inset-resolution area, as edges relative to the containing block's border box.
    area: Rect<f32>,
    cb_rtl: bool,
    self_rtl: bool,
}

impl Resolver<'_> {
    fn named(&self, name: &Atom) -> Option<Rect<f32>> {
        let scope = scope_of(self.doc, self.boxed, name);
        self.names
            .anchors
            .get(name)?
            .iter()
            .rev()
            .copied()
            .filter(|&a| scope_of(self.doc, a, name) == scope)
            .find_map(|a| anchor_rect(self.doc, self.names, a, self.boxed, self.cb))
    }

    /// The px value of one anchor function in a property of `side` (insets only) on `axis`.
    fn lookup(
        &self,
        what: SarkoAnchorRef<'_>,
        side: Option<PhysicalSide>,
        horizontal: bool,
    ) -> Option<f32> {
        let rect = |name: &Atom, empty: bool| {
            if empty {
                self.default
            } else {
                self.named(name)
            }
        };
        match what {
            SarkoAnchorRef::Size(target, keyword) => {
                let r = rect(&target.value.0, target.value.is_empty())?;
                let width = match keyword {
                    AnchorSizeKeyword::None => horizontal,
                    AnchorSizeKeyword::Width
                    | AnchorSizeKeyword::Inline
                    | AnchorSizeKeyword::SelfInline => true,
                    AnchorSizeKeyword::Height
                    | AnchorSizeKeyword::Block
                    | AnchorSizeKeyword::SelfBlock => false,
                };
                Some(if width {
                    r.right - r.left
                } else {
                    r.bottom - r.top
                })
            }
            SarkoAnchorRef::Offset(target, anchor_side) => {
                let side = side?;
                let r = rect(&target.value.0, target.value.is_empty())?;
                let far = matches!(side, PhysicalSide::Right | PhysicalSide::Bottom);
                let (lo, hi) = if horizontal {
                    (r.left, r.right)
                } else {
                    (r.top, r.bottom)
                };
                // The point `p` of the way from the start edge in a direction.
                let from_start = |rtl: bool, p: f32| {
                    if rtl && horizontal {
                        hi - p * (hi - lo)
                    } else {
                        lo + p * (hi - lo)
                    }
                };
                let (keyword, percentage) = anchor_side.keyword_and_percentage();
                let at = match keyword {
                    AnchorSideKeyword::Left if horizontal => lo,
                    AnchorSideKeyword::Right if horizontal => hi,
                    AnchorSideKeyword::Top if !horizontal => lo,
                    AnchorSideKeyword::Bottom if !horizontal => hi,
                    AnchorSideKeyword::Inside => {
                        if far {
                            hi
                        } else {
                            lo
                        }
                    }
                    AnchorSideKeyword::Outside => {
                        if far {
                            lo
                        } else {
                            hi
                        }
                    }
                    AnchorSideKeyword::Start => from_start(self.cb_rtl, percentage.0),
                    AnchorSideKeyword::End => from_start(self.cb_rtl, 1.0),
                    AnchorSideKeyword::SelfStart => from_start(self.self_rtl, 0.0),
                    AnchorSideKeyword::SelfEnd => from_start(self.self_rtl, 1.0),
                    _ => return None,
                };
                let (start, end) = if horizontal {
                    (self.area.left, self.area.right)
                } else {
                    (self.area.top, self.area.bottom)
                };
                Some(if far { end - at } else { at - start })
            }
        }
    }

    fn calc(
        &self,
        lp: &LengthPercentage,
        side: Option<PhysicalSide>,
        horizontal: bool,
    ) -> Option<f32> {
        let basis = if horizontal {
            self.area.right - self.area.left
        } else {
            self.area.bottom - self.area.top
        };
        match lp.unpack() {
            Unpacked::Calc(calc) => calc
                .sarko_resolve_anchors(CSSPixelLength::new(basis), &|what| {
                    self.lookup(what, side, horizontal)
                }),
            _ => Some(lp.resolve(CSSPixelLength::new(basis)).px()),
        }
    }

    /// An inset; `None` is `auto` (also an invalid anchor function without fallback).
    fn inset(&self, v: &InsetValue, side: PhysicalSide) -> Option<taffy::LengthPercentageAuto> {
        let horizontal = matches!(side, PhysicalSide::Left | PhysicalSide::Right);
        let px = taffy::LengthPercentageAuto::length;
        match v {
            Inset::Auto => None,
            Inset::LengthPercentage(_) => Some(convert::inset(v)),
            Inset::AnchorFunction(f) => self
                .lookup(
                    SarkoAnchorRef::Offset(&f.target_element, f.side.clone()),
                    Some(side),
                    horizontal,
                )
                .map(px)
                .or_else(|| self.inset(f.fallback.as_ref()?, side)),
            Inset::AnchorSizeFunction(f) => self
                .lookup(
                    SarkoAnchorRef::Size(&f.target_element, f.size),
                    Some(side),
                    horizontal,
                )
                .map(px)
                .or_else(|| self.inset(f.fallback.as_ref()?, side)),
            Inset::AnchorContainingCalcFunction(lp) => {
                self.calc(lp, Some(side), horizontal).map(px)
            }
        }
    }

    fn size(&self, v: &SizeValue, horizontal: bool) -> taffy::Dimension {
        match v {
            GenericSize::AnchorSizeFunction(f) => {
                match self.lookup(
                    SarkoAnchorRef::Size(&f.target_element, f.size),
                    None,
                    horizontal,
                ) {
                    Some(px) => taffy::Dimension::length(px),
                    None => f
                        .fallback
                        .as_ref()
                        .map_or(taffy::Dimension::AUTO, |fb| self.size(fb, horizontal)),
                }
            }
            GenericSize::AnchorContainingCalcFunction(lp) => self
                .calc(&lp.0, None, horizontal)
                .map_or(taffy::Dimension::AUTO, |px| {
                    taffy::Dimension::length(px.max(0.0))
                }),
            _ => convert::dimension(v),
        }
    }

    fn min_size(&self, v: &SizeValue, horizontal: bool) -> taffy::LengthPercentageAuto {
        match v {
            GenericSize::AnchorSizeFunction(f) => {
                match self.lookup(
                    SarkoAnchorRef::Size(&f.target_element, f.size),
                    None,
                    horizontal,
                ) {
                    Some(px) => taffy::LengthPercentageAuto::length(px),
                    None => f
                        .fallback
                        .as_ref()
                        .map_or(taffy::LengthPercentageAuto::AUTO, |fb| {
                            self.min_size(fb, horizontal)
                        }),
                }
            }
            GenericSize::AnchorContainingCalcFunction(lp) => self
                .calc(&lp.0, None, horizontal)
                .map_or(taffy::LengthPercentageAuto::AUTO, |px| {
                    taffy::LengthPercentageAuto::length(px.max(0.0))
                }),
            _ => convert::min_size(v),
        }
    }

    fn max_size(&self, v: &MaxSizeValue, horizontal: bool) -> taffy::LengthPercentageAuto {
        match v {
            GenericMaxSize::AnchorSizeFunction(f) => {
                match self.lookup(
                    SarkoAnchorRef::Size(&f.target_element, f.size),
                    None,
                    horizontal,
                ) {
                    Some(px) => taffy::LengthPercentageAuto::length(px),
                    None => f
                        .fallback
                        .as_ref()
                        .map_or(taffy::LengthPercentageAuto::AUTO, |fb| {
                            self.max_size(fb, horizontal)
                        }),
                }
            }
            GenericMaxSize::AnchorContainingCalcFunction(lp) => self
                .calc(&lp.0, None, horizontal)
                .map_or(taffy::LengthPercentageAuto::AUTO, |px| {
                    taffy::LengthPercentageAuto::length(px.max(0.0))
                }),
            _ => convert::max_size(v),
        }
    }

    fn margin(&self, v: &MarginValue, horizontal: bool) -> taffy::LengthPercentageAuto {
        let zero = taffy::LengthPercentageAuto::length(0.0);
        match v {
            GenericMargin::AnchorSizeFunction(f) => {
                match self.lookup(
                    SarkoAnchorRef::Size(&f.target_element, f.size),
                    None,
                    horizontal,
                ) {
                    Some(px) => taffy::LengthPercentageAuto::length(px),
                    None => f
                        .fallback
                        .as_ref()
                        .map_or(zero, |fb| self.margin(fb, horizontal)),
                }
            }
            GenericMargin::AnchorContainingCalcFunction(lp) => self
                .calc(lp, None, horizontal)
                .map_or(zero, taffy::LengthPercentageAuto::length),
            _ => convert::margin(v),
        }
    }
}

/// The part of one axis of the 3x3 grid that `track` selects. `area` and `anchor` are
/// (start, end) on that axis.
fn region(area: (f32, f32), anchor: (f32, f32), track: PositionAreaTrack) -> (f32, f32) {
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
fn center_on(area: (f32, f32), anchor: (f32, f32)) -> (f32, f32) {
    let center = (anchor.0 + anchor.1) / 2.0;
    let half = (center - area.0).min(area.1 - center).max(0.0);
    (center - half - area.0, area.1 - center - half)
}

impl LayoutPassState<'_> {
    /// Set up the style override for out-of-flow box `boxed` of containing block `cb`, for the
    /// `attempt`th of its position options (0: its own style, then its fallbacks).
    pub(super) fn resolve_anchor_position(
        &mut self,
        cb: NodeId,
        boxed: NodeId,
        area_size: Size<f32>,
        area_offset: Point<f32>,
        attempt: usize,
    ) -> Option<AnchorPosition> {
        self.anchor.current = None;
        let doc: &BaseDocument = self.doc;
        let node = doc.nodes.get(boxed)?;
        let style = node.primary_styles()?;
        if !uses_anchors(&style) {
            return None;
        }
        let cb_style = doc.nodes.get(cb)?.primary_styles()?;
        let (cb_wm, self_wm) = (cb_style.writing_mode, style.writing_mode);
        if cb_wm.is_vertical() || self_wm.is_vertical() {
            return None;
        }
        let names = self.anchor.names.get_or_insert_with(|| collect_names(doc));
        let pos = style.get_position();

        let fallbacks: Vec<&PositionTryFallbacksItem> = pos
            .position_try_fallbacks
            .value
            .0
            .iter()
            .filter(|item| supported(item))
            .collect();
        let fallback = attempt
            .checked_sub(1)
            .and_then(|i| fallbacks.get(i).copied());

        let margin = style.get_margin();
        let mut insets = [
            pos.left.clone(),
            pos.right.clone(),
            pos.top.clone(),
            pos.bottom.clone(),
        ];
        let mut margins = [
            margin.margin_left.clone(),
            margin.margin_right.clone(),
            margin.margin_top.clone(),
            margin.margin_bottom.clone(),
        ];
        let mut align = [pos.justify_self.0, pos.align_self.0];
        let mut position_area: PositionArea = pos.position_area;
        match fallback {
            Some(PositionTryFallbacksItem::PositionArea(area)) => position_area = *area,
            Some(PositionTryFallbacksItem::IdentAndOrTactic(t)) => {
                use PhysicalSide::{Bottom, Left, Right, Top};
                for &tactic in t.try_tactic.iter() {
                    if !position_area.first.is_none() {
                        position_area = position_area.with_tactic(cb_wm, tactic);
                    }
                    let (axis, a, b) = match tactic {
                        Tactic::FlipInline | Tactic::FlipX => (0, Left, Right),
                        Tactic::FlipBlock | Tactic::FlipY => (1, Top, Bottom),
                        Tactic::FlipStart => continue,
                    };
                    let i = axis * 2;
                    insets.swap(i, i + 1);
                    margins.swap(i, i + 1);
                    insets[i].sarko_flip(b, a);
                    insets[i + 1].sarko_flip(a, b);
                    let flags = align[axis].flags();
                    align[axis] = match align[axis].value() {
                        AlignFlags::START => AlignFlags::END | flags,
                        AlignFlags::END => AlignFlags::START | flags,
                        AlignFlags::SELF_START => AlignFlags::SELF_END | flags,
                        AlignFlags::SELF_END => AlignFlags::SELF_START | flags,
                        AlignFlags::LEFT => AlignFlags::RIGHT | flags,
                        AlignFlags::RIGHT => AlignFlags::LEFT | flags,
                        _ => align[axis],
                    };
                }
            }
            None => {}
        }

        let mut resolver = Resolver {
            doc,
            names,
            boxed,
            cb,
            default: None,
            area: Rect {
                left: area_offset.x,
                right: area_offset.x + area_size.width,
                top: area_offset.y,
                bottom: area_offset.y + area_size.height,
            },
            cb_rtl: !cb_style.writing_mode.is_bidi_ltr(),
            self_rtl: !self_wm.is_bidi_ltr(),
        };

        // The default anchor: `position-anchor`, or a pseudo-element's originating element.
        let implicit = node.parent.filter(|&p| {
            doc.nodes
                .get(p)
                .is_some_and(|p| p.before() == Some(boxed) || p.after() == Some(boxed))
        });
        let implicit_rect = || anchor_rect(doc, resolver.names, implicit?, boxed, cb);
        resolver.default = match &pos.position_anchor.value {
            PositionAnchorKeyword::Ident(name) => resolver.named(&name.0),
            PositionAnchorKeyword::Auto => implicit_rect(),
            PositionAnchorKeyword::Normal if !position_area.first.is_none() => implicit_rect(),
            _ => None,
        };

        // `position-area` replaces the area; insets that are `auto` become 0.
        let mut replaces_area = false;
        if let Some(anchor) = resolver.default
            && !position_area.first.is_none()
        {
            let physical = position_area.to_physical(cb_wm, self_wm);
            let (mut kx, mut ky) = (physical.first, physical.second);
            if kx.axis() == PositionAreaAxis::Vertical || ky.axis() == PositionAreaAxis::Horizontal
            {
                std::mem::swap(&mut kx, &mut ky);
            }
            if let (Some(tx), Some(ty)) = (kx.track(), ky.track()) {
                let area = resolver.area;
                let (left, right) =
                    region((area.left, area.right), (anchor.left, anchor.right), tx);
                let (top, bottom) =
                    region((area.top, area.bottom), (anchor.top, anchor.bottom), ty);
                resolver.area = Rect {
                    left,
                    right,
                    top,
                    bottom,
                };
                replaces_area = true;
                for (i, (keyword, axis)) in [(kx, LogicalAxis::Inline), (ky, LogicalAxis::Block)]
                    .into_iter()
                    .enumerate()
                {
                    if matches!(align[i].value(), AlignFlags::NORMAL | AlignFlags::AUTO)
                        && let Some(default) = keyword.to_self_alignment(axis, &cb_wm)
                    {
                        align[i] = default;
                    }
                }
            }
        }

        use PhysicalSide::{Bottom, Left, Right, Top};
        let mut inset = [
            resolver.inset(&insets[0], Left),
            resolver.inset(&insets[1], Right),
            resolver.inset(&insets[2], Top),
            resolver.inset(&insets[3], Bottom),
        ];
        let area = resolver.area;
        let zero = taffy::LengthPercentageAuto::length(0.0);
        let mut alignment = [None, None];
        for axis in 0..2 {
            let i = axis * 2;
            let flags = align[axis];
            if flags.value() == AlignFlags::ANCHOR_CENTER
                && inset[i].is_none()
                && inset[i + 1].is_none()
                && let Some(anchor) = resolver.default
            {
                let (start, end) = if axis == 0 {
                    center_on((area.left, area.right), (anchor.left, anchor.right))
                } else {
                    center_on((area.top, area.bottom), (anchor.top, anchor.bottom))
                };
                inset[i] = Some(taffy::LengthPercentageAuto::length(start));
                inset[i + 1] = Some(taffy::LengthPercentageAuto::length(end));
            }
            if replaces_area {
                inset[i] = inset[i].or(Some(zero));
                inset[i + 1] = inset[i + 1].or(Some(zero));
            }
            alignment[axis] = convert::item_alignment(flags, false);
        }

        let (width, height) = (area.right - area.left, area.bottom - area.top);
        let px = |v: Option<taffy::LengthPercentageAuto>, basis: f32| {
            v.map_or(0.0, |v| v.resolve_or_zero(Some(basis), resolve_calc_value))
        };
        let imcb = Rect {
            left: area.left + px(inset[0], width),
            right: area.right - px(inset[1], width),
            top: area.top + px(inset[2], height),
            bottom: area.bottom - px(inset[3], height),
        };
        let auto = taffy::LengthPercentageAuto::AUTO;
        let anchored = AnchoredStyle {
            inset: Rect {
                left: inset[0].unwrap_or(auto),
                right: inset[1].unwrap_or(auto),
                top: inset[2].unwrap_or(auto),
                bottom: inset[3].unwrap_or(auto),
            },
            size: Size {
                width: resolver.size(&pos.width, true),
                height: resolver.size(&pos.height, false),
            },
            min_size: Size {
                width: resolver.min_size(&pos.min_width, true),
                height: resolver.min_size(&pos.min_height, false),
            },
            max_size: Size {
                width: resolver.max_size(&pos.max_width, true),
                height: resolver.max_size(&pos.max_height, false),
            },
            margin: Rect {
                left: resolver.margin(&margins[0], true),
                right: resolver.margin(&margins[1], true),
                top: resolver.margin(&margins[2], false),
                bottom: resolver.margin(&margins[3], false),
            },
            justify_self: alignment[0],
            align_self: alignment[1],
        };
        let more = attempt < fallbacks.len();
        self.anchor.current = Some((boxed, anchored));
        Some(AnchorPosition {
            area_size: Size { width, height },
            area_offset: Point {
                x: area.left,
                y: area.top,
            },
            replaces_area,
            imcb,
            more,
        })
    }
}
