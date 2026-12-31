//! The two ends of a content process's frame (tasks/process2.md): the recorder's side
//! (`Renderer::recorder` in the content process) and the broker's, which draws the recorded
//! scenes. A frame with videos is cut at them; the broker hands the cuts to its retained-layer
//! compositor (render_compose.rs), so new video frames are drawn by the render thread alone,
//! zero-copy, as for a page of its own.

use super::{arena, Backend, Renderer};
use crate::ipc::scene::Over;
use crate::render::video::Out;
use crate::render_layers;
use std::sync::Arc;
use vello::kurbo::{Affine, Rect};
use vello::peniko::Fill;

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
