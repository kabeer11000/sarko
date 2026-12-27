//! The frame as a layer list (tasks/compositor-layers.md, step H0).
//!
//! The main thread (render.rs) no longer paints one scene for the whole window: every paint
//! call adds a layer with its device rectangle, in paint order:
//! - `Scene`: painted with vello (the chrome bar and popups, a page painted as one scene, a
//!   tab's last frame, a content process's scene);
//! - `Page`: the page's retained layers (render_layers.rs), composited on the render side
//!   (render_compose.rs) into a texture of the content region;
//! - `Solid`: an opaque colour (blank tabs, the scrollbar thumb).
//!
//! The render side (render_gpu.rs) composites the list into the shown frame with the guard's
//! copy pass (render_guard.rs): vello renders only the `Scene` layers that changed, the page
//! composite is drawn straight from its texture, and a `Scene` layer that no other layer
//! touches and that draws the same as last frame is not rendered at all (its pixels are still
//! in the shown frame). On a scroll frame of a layered page that leaves vello idle: the chrome
//! bar is unchanged and the page is its composite.
//!
//! Exactly today's pixels: layers render at their window coordinates on the same white base,
//! and the composite is blended over white with vello's own arithmetic (render_guard.rs WGSL).
//! A frame where a layer draws over an earlier one with partial coverage (a popup over the
//! page, the drag image) or a partial repaint is rendered as one scene, as before (`combine`).
//! SARKO_LAYER_LIST=0 renders every frame that way (A/B, pixel comparisons).
//!
//! Hibernation: the list and the render side's `Held` hold scenes of outside blobs and
//! rectangles only; textures are the render side's (invariant 4).

use vello::kurbo::{Affine, Rect as KRect};
use vello::peniko::{Color, Fill, ImageData};

/// Device pixels: x, y, width, height.
pub(crate) type Rect = (u32, u32, u32, u32);

pub(crate) enum Content {
    Scene(vello::Scene),
    Page,
    /// 0RGB.
    Solid(u32),
}

pub(crate) struct Layer {
    pub rect: Rect,
    pub content: Content,
}

#[derive(Default)]
pub(crate) struct LayerList {
    pub layers: Vec<Layer>,
    /// A `Scene` or `Page` layer overlaps an earlier layer: render the frame as one scene.
    pub overlay: bool,
    /// Reset scenes of earlier frames, reused (their allocations keep their capacity).
    spare: Vec<vello::Scene>,
}

pub(crate) fn intersects(a: Rect, b: Rect) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

impl LayerList {
    fn push(&mut self, rect: Rect, content: Content) {
        if !matches!(content, Content::Solid(_)) && self.layers.iter().any(|l| intersects(l.rect, rect)) {
            self.overlay = true;
        }
        self.layers.push(Layer { rect, content });
    }

    /// A new `Scene` layer at `rect` (window coordinates; the caller clips to `rect`).
    pub fn scene(&mut self, rect: Rect) -> &mut vello::Scene {
        let s = self.spare.pop().unwrap_or_default();
        self.push(rect, Content::Scene(s));
        match self.layers.last_mut().map(|l| &mut l.content) {
            Some(Content::Scene(s)) => s,
            _ => unreachable!("a scene layer was just pushed"),
        }
    }

    /// A scene drawn over everything before it, whatever it covers (the drag image).
    pub fn overlay_scene(&mut self, rect: Rect) -> &mut vello::Scene {
        self.overlay = true;
        self.scene(rect)
    }

    pub fn page(&mut self, rect: Rect) {
        self.push(rect, Content::Page);
    }

    pub fn solid(&mut self, rect: Rect, rgb: u32) {
        self.push(rect, Content::Solid(rgb));
    }

    /// Rows at the top of the window above the page (the chrome): where the first layer that
    /// does not start at the top begins. None for a frame with overlays (popups can start
    /// anywhere) or without such a layer: keep the last split (any split shows the same pixels).
    // ponytail: inferred from the rectangles; layer ids (H3) will name the content layer.
    pub fn split(&self) -> Option<u32> {
        if self.overlay {
            return None;
        }
        self.layers.iter().filter(|l| !matches!(l.content, Content::Solid(_)) && l.rect.1 > 0).map(|l| l.rect.1).min()
    }

    pub fn clear(&mut self) {
        for l in self.layers.drain(..) {
            if let Content::Scene(mut s) = l.content {
                s.reset();
                self.spare.push(s);
            }
        }
        self.overlay = false;
    }

    /// The whole list as one scene (the frame before layer lists): `page` is the composite's
    /// image (bound to its texture by the caller).
    pub fn combine(&self, into: &mut vello::Scene, page: Option<&ImageData>) {
        for l in &self.layers {
            let (x, y, w, h) = l.rect;
            match &l.content {
                Content::Scene(s) => into.append(s, None),
                Content::Page => {
                    if let Some(image) = page {
                        crate::render_layers::draw(into, image, x, y);
                    }
                }
                Content::Solid(rgb) => {
                    let c = Color::from_rgb8((rgb >> 16) as u8, (rgb >> 8) as u8, *rgb as u8);
                    into.fill(Fill::NonZero, Affine::IDENTITY, c, None, &KRect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64));
                }
            }
        }
    }
}

/// What the shown frame holds that a later frame may keep: `Scene` layers no other layer of
/// their frame touched, by rectangle and scene hash. Cleared whenever the shown frame may not
/// hold them (overflowed frame, resize, a new output texture).
#[derive(Default)]
pub(crate) struct Held(Vec<(Rect, u64)>, Option<(Rect, u64)>, Option<u64>);

/// One step of the copy into the shown frame (render_guard.rs `Op`), before textures are bound.
pub(crate) enum Step {
    /// From vello's target at the same coordinates.
    View(Rect),
    /// The page composite, blended over white.
    Page(Rect),
    Fill(Rect, u32),
}

pub(crate) struct Plan {
    /// `Scene` layers to render with vello (indices), and the far corner they reach.
    pub render: Vec<usize>,
    pub far: (u32, u32),
    pub steps: Vec<Step>,
    /// `Scene` layers left as they are in the shown frame.
    pub kept: usize,
}

/// Hash of what a scene draws; None when it draws an image whose pixels change under a stable
/// id (a WebGPU canvas stand-in, src/gpu/compose.rs), so the scene cannot be kept.
fn hash(s: &vello::Scene, rect: Rect) -> Option<u64> {
    use std::hash::{BuildHasher, Hasher};
    for p in &s.encoding().resources.patches {
        if let vello::low_level::vello_encoding::Patch::Image { image, .. } = p
            && crate::gpu::is_stand_in(image.data.id())
        {
            return None;
        }
    }
    let mut h = foldhash::fast::FixedState::default().build_hasher();
    crate::render_layers::scene_hash(&mut h, s);
    for v in [rect.0, rect.1, rect.2, rect.3] {
        h.write_u32(v);
    }
    Some(h.finish())
}

/// Hash of everything a full frame shows; None when it cannot be told (items to render, a
/// backdrop, an image whose pixels change under its id). `acked`: the frame's `press_acked`.
pub(crate) fn frame_key(list: &LayerList, page: Option<&crate::render_layers::LayerFrame>, acked: u64) -> Option<u64> {
    use std::hash::{BuildHasher, Hasher};
    let mut h = foldhash::fast::FixedState::default().build_hasher();
    h.write_u64(acked);
    for l in &list.layers {
        let r = l.rect;
        for v in [r.0, r.1, r.2, r.3] {
            h.write_u32(v);
        }
        match &l.content {
            Content::Scene(s) => h.write_u64(hash(s, r)?),
            Content::Page => h.write_u8(1),
            Content::Solid(rgb) => h.write_u32(*rgb),
        }
    }
    if let Some(p) = page {
        h.write_i64(p.shift);
        for v in [p.band, p.size.0, p.size.1] {
            h.write_u32(v);
        }
        h.write_u64(p.image.data.id());
        for i in &p.items {
            if !matches!((&i.draw, &i.body), (crate::render_layers::Draw::Keep, crate::render_layers::Body::Run)) {
                return None;
            }
            h.write_u8(i.band as u8);
            h.write_u32(i.rows);
            h.write_u32(i.offset);
        }
    }
    Some(h.finish())
}

impl Held {
    pub fn clear(&mut self) {
        self.0.clear();
        self.1 = None;
        self.2 = None;
    }

    /// The shown page was moved without a new frame (a scroll step on the render side).
    pub fn moved(&mut self) {
        self.2 = None;
    }

    /// Whether the frame `key` (`frame_key`) is the one already shown: a script that changed
    /// nothing visible repainted and presented it again (a loader chaining scripts after load).
    /// Call for every frame that reaches the shown texture.
    pub fn same_frame(&mut self, key: Option<u64>) -> bool {
        std::mem::replace(&mut self.2, key) == key && key.is_some()
    }

    /// Whether the partial repaint of `rect` in `list` draws exactly what the last frame's did:
    /// the shown frame then already holds its pixels and nothing needs rendering (an animation
    /// between two visible steps). Any full frame forgets the last partial one.
    pub fn repeats(&mut self, list: &LayerList, rect: Rect) -> bool {
        let key = match list.layers.as_slice() {
            [Layer { content: Content::Scene(s), .. }] => hash(s, rect).map(|h| (rect, h)),
            _ => None,
        };
        std::mem::replace(&mut self.1, key) == key && key.is_some()
    }

    /// The layers drawn alone this frame (nothing else in `list` touches them), with hashes.
    fn alone(list: &LayerList) -> Vec<(usize, Option<u64>)> {
        let ls = &list.layers;
        (0..ls.len())
            .filter(|&i| matches!(ls[i].content, Content::Scene(_)) && !ls.iter().enumerate().any(|(j, o)| j != i && intersects(o.rect, ls[i].rect)))
            .map(|i| (i, if let Content::Scene(s) = &ls[i].content { hash(s, ls[i].rect) } else { None }))
            .collect()
    }

    /// After a frame rendered as one scene: its lone layers are in the shown frame as they
    /// would be alone; a partial repaint (`partial`) keeps what lies outside its rectangle.
    pub fn after_combined(&mut self, list: &LayerList, size: (u32, u32), partial: Option<Rect>) {
        if let Some(p) = partial {
            self.0.retain(|(r, _)| !intersects(*r, p));
            return;
        }
        self.1 = None;
        self.0 = Self::alone(list).into_iter().filter_map(|(i, h)| Some((list.layers[i].rect, h?))).filter(|(r, _)| r.0 + r.2 <= size.0 && r.1 + r.3 <= size.1).collect();
    }

    /// The fast path for `list` (no overlay, no partial repaint) on a frame of `size`.
    pub fn plan(&mut self, list: &LayerList, size: (u32, u32)) -> Plan {
        let alone = Self::alone(list);
        let mut held = Vec::with_capacity(alone.len());
        let mut plan = Plan { render: Vec::new(), far: (0, 0), steps: Vec::new(), kept: 0 };
        // Window area no layer covers is white, as vello's base colour made it.
        for r in uncovered(size, list.layers.iter().map(|l| l.rect)) {
            plan.steps.push(Step::Fill(r, 0xffffff));
        }
        for (i, l) in list.layers.iter().enumerate() {
            let r = l.rect;
            match l.content {
                Content::Scene(_) => {
                    let h = alone.iter().find(|(j, _)| *j == i).and_then(|(_, h)| *h);
                    if let Some(h) = h {
                        held.push((r, h));
                        if self.0.contains(&(r, h)) {
                            plan.kept += 1;
                            continue; // still in the shown frame
                        }
                    }
                    plan.render.push(i);
                    plan.far = (plan.far.0.max(r.0 + r.2), plan.far.1.max(r.1 + r.3));
                    plan.steps.push(Step::View(r));
                }
                Content::Page => plan.steps.push(Step::Page(r)),
                Content::Solid(rgb) => plan.steps.push(Step::Fill(r, rgb)),
            }
        }
        (self.0, self.1) = (held, None);
        plan
    }
}

/// The parts of the `size` window none of `rects` covers.
fn uncovered(size: (u32, u32), rects: impl Iterator<Item = Rect>) -> Vec<Rect> {
    let mut left = vec![(0, 0, size.0, size.1)];
    for c in rects {
        let mut next = Vec::with_capacity(left.len() + 4);
        for r in left {
            if !intersects(r, c) {
                next.push(r);
                continue;
            }
            let (rx1, ry1, cx1, cy1) = (r.0 + r.2, r.1 + r.3, c.0 + c.2, c.1 + c.3);
            let (top, bottom) = (c.1.max(r.1), cy1.min(ry1));
            if c.1 > r.1 {
                next.push((r.0, r.1, r.2, c.1 - r.1));
            }
            if cy1 < ry1 {
                next.push((r.0, cy1, r.2, ry1 - cy1));
            }
            if c.0 > r.0 {
                next.push((r.0, top, c.0 - r.0, bottom - top));
            }
            if cx1 < rx1 {
                next.push((cx1, top, rx1 - cx1, bottom - top));
            }
        }
        left = next;
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(v: &[Rect]) -> u32 {
        v.iter().map(|r| r.2 * r.3).sum()
    }

    #[test]
    fn uncovered_parts() {
        assert!(uncovered((100, 80), [(0, 0, 100, 20), (0, 20, 100, 60)].into_iter()).is_empty());
        // Chrome bar, content narrower and shorter than the window: right strip and bottom strip.
        let u = uncovered((100, 80), [(0, 0, 100, 20), (0, 20, 90, 50)].into_iter());
        assert_eq!(area(&u), 100 * 80 - 100 * 20 - 90 * 50);
        // A hole in the middle.
        let u = uncovered((10, 10), [(2, 2, 3, 3)].into_iter());
        assert_eq!(area(&u), 100 - 9);
        assert!(u.iter().all(|r| !intersects(*r, (2, 2, 3, 3))));
    }

    #[test]
    fn identical_full_frames() {
        let frame = |w: f64, acked| {
            let mut l = LayerList::default();
            let r = KRect::new(0.0, 0.0, w, 10.0);
            l.scene((0, 0, 100, 20)).fill(Fill::NonZero, Affine::IDENTITY, Color::BLACK, None, &r);
            l.solid((0, 20, 5, 5), 0xff0000);
            frame_key(&l, None, acked)
        };
        let mut h = Held::default();
        assert!(!h.same_frame(frame(10.0, 0)));
        assert!(h.same_frame(frame(10.0, 0)));
        assert!(!h.same_frame(frame(11.0, 0)));
        assert!(!h.same_frame(frame(11.0, 1)));
        h.clear(); // the shown texture was lost
        assert!(!h.same_frame(frame(11.0, 1)));
        assert!(!h.same_frame(None));
        assert!(!h.same_frame(None));
    }

    #[test]
    fn repeated_partial_frames() {
        let frame = |w: f64| {
            let mut l = LayerList::default();
            let r = KRect::new(0.0, 0.0, w, 10.0);
            l.scene((0, 0, 100, 80)).fill(Fill::NonZero, Affine::IDENTITY, Color::BLACK, None, &r);
            l
        };
        let mut h = Held::default();
        assert!(!h.repeats(&frame(5.0), (0, 0, 20, 20)));
        assert!(h.repeats(&frame(5.0), (0, 0, 20, 20)));
        assert!(!h.repeats(&frame(6.0), (0, 0, 20, 20))); // drawn differently
        assert!(!h.repeats(&frame(6.0), (0, 0, 30, 20))); // another rectangle
        h.plan(&frame(6.0), (100, 80)); // a whole frame in between
        assert!(!h.repeats(&frame(6.0), (0, 0, 30, 20)));
        h.clear();
        assert!(!h.repeats(&frame(6.0), (0, 0, 30, 20)));
    }

    #[test]
    fn overlay_detection() {
        let mut l = LayerList::default();
        l.scene((0, 0, 100, 20));
        l.page((0, 20, 100, 60));
        l.solid((90, 30, 5, 10), 0x808080); // scrollbar over the page: fine
        assert!(!l.overlay);
        assert_eq!(l.split(), Some(20));
        l.scene((10, 10, 50, 50)); // a popup over the bar and the page
        assert!(l.overlay);
        assert_eq!(l.split(), None);
        l.clear();
        assert!(!l.overlay && l.layers.is_empty());
    }
}
