//! Last frames of hibernated tabs (GPU backend): the page painted once more into a standalone
//! vello scene when its tab hibernates, so a click on the tab shows it in the very next frame,
//! before the revive and before the images decode again (engine.rs `activate`, `render_tab`;
//! tasks/revive-quality.md). System heap only: the scene holds outside blobs (Mirror copies,
//! the pinned font pack), never arena memory, so it survives the tab's arena being unmapped.
//! At most LAST_MAX scenes, least recently captured dropped first.

use super::{Backend, Outside, Renderer};
use crate::arena;
use anyrender::PaintScene;
use anyrender_vello::VelloScenePainter;
use blitz_dom::BaseDocument;
use vello::kurbo::{Affine, Rect};
use vello::peniko::Fill;

const LAST_MAX: usize = 4;

/// Where a kept last frame is in a wake.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum LastState {
    /// Captured at hibernation.
    Kept,
    /// Drawn in place of the asleep tab: wake it now.
    Shown,
    /// The tab is live again; drawn while its visible images decode (since then).
    Swapping(std::time::Instant),
}

pub(super) struct Last {
    tab: u64,
    /// Content size in device px it was painted at.
    size: (u32, u32),
    scene: vello::Scene,
    state: LastState,
}

impl Renderer {
    /// Paint `doc` (laid out, outside its arena's allocations) as tab `tab`'s last frame at
    /// `region`'s size. GPU backend only (no-op otherwise).
    pub fn capture_last(&mut self, tab: u64, doc: &mut BaseDocument, region: (u32, u32, u32, u32)) {
        let (_, _, w, h) = self.device(region);
        if !matches!(self.backend, Backend::Gpu(_)) || w == 0 || h == 0 {
            return;
        }
        let scale = doc.viewport().scale_f64();
        arena::outside(|| {
            let mut scene = vello::Scene::new();
            {
                let mut vp = VelloScenePainter::new(&mut scene);
                let mut p = Outside { inner: &mut vp, mirror: &self.mirror };
                p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &Rect::new(0.0, 0.0, w as f64, h as f64));
                blitz_paint::paint_scene_cached(&mut p, doc, scale, w, h, 0, 0, &self.fx);
                p.pop_layer();
            }
            self.kept.retain(|l| l.tab != tab);
            if self.kept.len() == LAST_MAX {
                self.kept.remove(0);
            }
            self.kept.push(Last { tab, size: (w, h), scene, state: LastState::Kept });
        });
    }

    /// State of tab `tab`'s last frame if it fits `region` (a resized view drops it).
    pub fn last_state(&mut self, tab: u64, region: (u32, u32, u32, u32)) -> Option<LastState> {
        let (_, _, w, h) = self.device(region);
        let i = self.kept.iter().position(|l| l.tab == tab)?;
        if self.kept[i].size != (w, h) {
            self.kept.remove(i);
            return None;
        }
        Some(self.kept[i].state)
    }

    pub fn set_last_state(&mut self, tab: u64, state: LastState) {
        if let Some(l) = self.kept.iter_mut().find(|l| l.tab == tab) {
            l.state = state;
        }
    }

    pub fn drop_last(&mut self, tab: u64) {
        arena::outside(|| self.kept.retain(|l| l.tab != tab));
    }

    /// Draw tab `tab`'s last frame into `region` of the frame being built. False if there is
    /// none (or it no longer fits).
    pub fn draw_last(&mut self, tab: u64, region: (u32, u32, u32, u32)) -> bool {
        let (x, y, w, h) = self.device(region);
        let Backend::Gpu(g) = &mut self.backend else { return false };
        let Some(l) = self.kept.iter().find(|l| l.tab == tab && l.size == (w, h)) else { return false };
        arena::outside(|| {
            g.painted.push((x, y, w, h));
            g.frame.list.scene((x, y, w, h)).append(&l.scene, Some(Affine::translate((x as f64, y as f64))));
        });
        true
    }
}
