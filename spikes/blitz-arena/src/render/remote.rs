//! The two ends of a content process's frame (tasks/process2.md): the recorder's side
//! (`Renderer::recorder` in the content process) and the broker's, which draws the recorded
//! scenes. A frame with videos is cut at them; the broker hands the cuts to its retained-layer
//! compositor (render_compose.rs), so new video frames are drawn by the render thread alone,
//! zero-copy, as for a page of its own.

use super::{arena, Backend, Renderer};
use crate::ipc::scene::Over;
use crate::render::video::Out;
use crate::ipc::scene::layers::{Page, What};
use crate::render_gpu::Frame;
use crate::render_layers::{self, Body, Draw, Item, LayerFrame};
use std::sync::Arc;
use vello::kurbo::{Affine, Rect};
use vello::peniko::Fill;

/// `State::remote` while the render side holds a page sent as layers.
const PAGE: u64 = u64::MAX;

/// A page's layers as part of the frame's scene, where they cannot be composited (split views,
/// layers off). ponytail: without its backdrop filters and videos.
fn paint_flat(f: &mut Frame, (x, y, w, h): (u32, u32, u32, u32), page: &Page) {
    f.list.solid((x, y, w, h), 0xffffff);
    let into = f.list.scene((x, y, w, h));
    into.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &Rect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64));
    for s in page.strips.iter().filter(|s| matches!(s.what, What::Run)) {
        let up = if s.band { page.shift } else { 0 };
        into.append(&s.whole(), Some(Affine::translate(((x + s.origin[0]) as f64, (y + s.origin[1]) as f64 - up as f64))));
        f.filters.extend(s.draw(None).1);
    }
    into.pop_layer();
}

impl Renderer {
    /// `paint_scene` works here (GPU and recorder).
    pub fn draws_scenes(&self) -> bool {
        !matches!(self.backend, Backend::Cpu(_))
    }

    /// The filtered images the scenes painted next draw (ipc/scene.rs `Rx`): call it with them for
    /// every frame that shows them.
    pub fn use_filters(&mut self, filters: &[Arc<crate::render_fx::FxJob>]) {
        if let Backend::Gpu(g) = &mut self.backend {
            arena::outside(|| g.frame.filters.extend_from_slice(filters));
        }
    }

    /// The recorder: this frame's filter regions, and the ids of earlier ones drawn again.
    pub(crate) fn take_filters(&mut self) -> (Vec<crate::render_fx::FxJob>, Vec<u64>) {
        std::mem::take(&mut self.filters)
    }

    /// Draw a recorded `scene` (frame coordinates) clipped to `region` (CSS px) of this frame:
    /// the broker drawing a content process's frame. GPU and recorder only.
    pub fn paint_scene(&mut self, scene: &vello::Scene, region: (u32, u32, u32, u32)) {
        let (x, y, w, h) = self.device(region);
        let scale = self.scale;
        let into = match &mut self.backend {
            Backend::Gpu(g) => g.frame.list.scene((x, y, w, h)),
            Backend::Scene(s) => s,
            Backend::Cpu(_) => return,
        };
        let clip = Rect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64);
        arena::outside(|| {
            into.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
            into.append(scene, Some(Affine::scale(scale)));
            into.pop_layer();
        })
    }

    /// The broker: draw a frame with videos into `region` as layers. `frame` names the scenes:
    /// the same number again only moves the videos. False where there is no compositor for it
    /// (CPU, layers off, a layered page in this frame already).
    pub(crate) fn paint_remote(&mut self, region: (u32, u32, u32, u32), frame: u64, base: &vello::Scene, overs: &[(&Over, Arc<Out>)]) -> bool {
        use std::hash::{BuildHasher, Hasher};
        let (x, y, w, h) = self.device(region);
        let scale = self.scale;
        let Backend::Gpu(g) = &mut self.backend else { return false };
        if !g.layers_on || !g.fx || g.frame.layers.is_some() || w == 0 || h == 0 {
            return false;
        }
        arena::outside(|| {
            let mut hs = foldhash::fast::FixedState::default().build_hasher();
            hs.write_u64(frame);
            [x, y, w, h].iter().for_each(|v| hs.write_u32(*v));
            hs.write_u64(scale.to_bits());
            let key = hs.finish();
            let new = g.layer_state.remote != Some(key);
            if new {
                g.layer_state.reset(); // the render side's items become this frame's
                g.layer_state.remote = Some(key);
            }
            // Scenes are in window CSS px; items in the region's device px.
            let to = Affine::translate((-(x as f64), -(y as f64))) * Affine::scale(scale);
            let lf = render_layers::remote_frame(&mut g.layer_state, (w, h), base, overs, to, new);
            g.painted.push((x, y, w, h));
            g.anim_rect = None;
            g.frame.list.page((x, y, w, h));
            g.frame.layers = Some(lf);
        });
        true
    }

    /// The recorder: the page as layers, with what was painted after it on top. None: it could not
    /// be layered (`take_video_parts`, `scene`).
    pub(crate) fn take_page(&mut self) -> Option<render_layers::LayerFrame> {
        let (mut page, (x, y)) = self.page.take()?;
        let Backend::Scene(after) = &self.backend else { return None };
        if !after.encoding().is_empty() {
            let (w, h) = page.size;
            let mut s = vello::Scene::new();
            s.append(after, Some(Affine::translate((-(x as f64), -(y as f64)))));
            page.items.push(Item { band: false, cols: w, rows: h, origin: [0, 0], bounds: [0, 0, w, h], offset: 0, draw: Draw::Full(s), body: Body::Run });
        }
        Some(page)
    }

    /// The recorder: the animation frame `paint_document_partial` made, relative to the page.
    pub(crate) fn take_anim(&mut self) -> Option<super::anim_layer::AnimFrame> {
        self.anim.take()
    }

    /// The broker: of the page shown in `region` only the animated element moved; the rest of
    /// the shown frame stays. False, with nothing painted, where that does not apply.
    pub fn paint_page_anim(&mut self, region: (u32, u32, u32, u32), page: &Page) -> bool {
        let (x, y, w, h) = self.device(region);
        let Some(a) = page.anim.as_ref() else { return false };
        if self.forget_failed() || page.size != (w, h) {
            return false;
        }
        let Backend::Gpu(g) = &mut self.backend else { return false };
        // As `paint_document_partial`; and the page shown must be this one, as layers.
        if !g.anim_on || !g.fx || !g.layers_on || g.switched || !g.painted.is_empty() || g.layer_state.remote != Some(PAGE) || super::video::any_live() {
            return false;
        }
        g.painted.push((x, y, w, h));
        g.frame.anim = Some(arena::outside(|| a.clone().moved((0, 0), (x, y))));
        self.partial_frame = true;
        self.partial_frames += 1;
        self.composited_frames += 1;
        true
    }

    /// The broker: draw the page of content process `pid` into `region`, as layers where there is
    /// a compositor for them.
    pub fn paint_page(&mut self, region: (u32, u32, u32, u32), page: &Page, pid: u32) {
        let (x, y, w, h) = self.device(region);
        if w == 0 || h == 0 {
            return;
        }
        let Backend::Gpu(g) = &mut self.backend else { return };
        arena::outside(|| {
            if g.painted.contains(&(x, y, w, h)) {
                // The same region again before present(), as in `paint_document`.
                if g.frame.layers.take().is_some() {
                    g.layer_state.reset();
                }
                g.frame.clear();
                g.painted.clear();
            }
            g.painted.push((x, y, w, h));
            g.anim_rect = None;
            if !g.layers_on || !g.fx || g.frame.layers.is_some() {
                return paint_flat(&mut g.frame, (x, y, w, h), page);
            }
            // The page is of the last size it was told: the rest shows white.
            let (pw, ph) = (w.min(page.size.0), h.min(page.size.1));
            for rest in [(x + pw, y, w - pw, h), (x, y + ph, pw, h - ph)] {
                if rest.2 > 0 && rest.3 > 0 {
                    g.frame.list.solid(rest, 0xffffff);
                }
            }
            if pw == 0 || ph == 0 {
                return;
            }
            let state = &mut g.layer_state;
            if state.remote != Some(PAGE) {
                state.reset(); // the render side's items become this page's
                state.remote = Some(PAGE);
            }
            let old = std::mem::take(&mut state.strips);
            let mut items = Vec::with_capacity(page.strips.len());
            for s in &page.strips {
                let body = match &s.what {
                    What::Run => Body::Run,
                    What::Backdrop { region, w, h, k, ops } => Body::Backdrop { region: *region, w: *w, h: *h, k: *k, ops: ops.clone() },
                    What::Video { handle, rect } => {
                        let want = (rect.width().round() as u32, rect.height().round() as u32);
                        let Some(out) = crate::media::remote_out(pid, *handle, want) else { continue };
                        Body::Video { out, rect: *rect }
                    }
                };
                let (draw, filters) = s.draw(old.get(items.len()).copied());
                g.frame.filters.extend(filters);
                state.strips.push(s.held());
                items.push(Item { band: s.band, cols: s.cols, rows: s.rows, origin: s.origin, bounds: s.bounds, offset: s.offset, draw, body });
            }
            let image = render_layers::page_image(state, page.size);
            g.frame.list.page((x, y, pw, ph));
            g.frame.layers = Some(LayerFrame { shift: page.shift, band: page.band, items, size: page.size, image });
            if let Some(a) = page.anim.as_ref().filter(|_| page.size == (w, h)) {
                let a = a.clone().moved((0, 0), (x, y));
                a.flat(g.frame.list.scene(a.rect));
            }
        });
    }

    /// Tests: the frame painted and not yet presented holds a compositor page that goes to the
    /// screen by itself, not through vello with the rest of the frame.
    pub fn composites_alone(&self) -> bool {
        matches!(&self.backend, Backend::Gpu(g) if g.frame.layers.is_some() && !g.frame.list.overlay)
    }

    /// The recorder: the frame's scenes cut at its videos, if it has any. What was painted
    /// after the document (in `scene()`) goes above the last one. None: `scene()` is all.
    pub(crate) fn take_video_parts(&mut self) -> Option<(vello::Scene, Vec<Over>)> {
        let (base, mut overs) = self.video_cut.take()?;
        if let (Backend::Scene(after), Some(last)) = (&mut self.backend, overs.last_mut()) {
            last.above.append(after, None);
        }
        Some((base, overs))
    }
}
