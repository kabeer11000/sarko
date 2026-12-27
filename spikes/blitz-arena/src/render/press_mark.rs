//! What is drawn into the shown frame without a frame from the engine, and taken out again
//! before the next one: the press outline (src/press.rs) and, while the engine is blocked,
//! a clicked tab's last frame, the address bar text, hover and the loading bar (src/blocked.rs).

use super::{GpuRender, RenderTimes, Target};
use crate::blocked::{self, Shell, View};
use crate::press::Rect;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Duration;
use vello::wgpu;

#[path = "field_text.rs"]
mod field_text;

/// Page pictures kept per tab (viewport-sized textures).
const KEPT: usize = 8;

#[derive(Default)]
pub(super) struct Tabs {
    /// The tab `shown` holds, and its URL then.
    now: (u64, String),
    /// Least recently left first.
    kept: Vec<Picture>,
    text: field_text::Text,
}

/// A tab's page as it was last shown. Drawn only while the tab is still at `url`.
struct Picture {
    tab: u64,
    url: String,
    page: wgpu::Texture,
}

/// What goes into one rectangle.
enum Paint {
    Solid(u32),
    Copy(wgpu::Texture),
}

impl GpuRender {
    /// A new frame shows `tab`: keep the page of the one it replaces.
    pub(super) fn keep_tab(&mut self, tab: u64) {
        if self.tabs.now.0 == tab {
            blocked::url(tab, &mut self.tabs.now.1);
            return;
        }
        let mut now = (tab, String::new());
        blocked::url(tab, &mut now.1);
        let (was, url) = std::mem::replace(&mut self.tabs.now, now);
        self.tabs.kept.retain(|k| k.tab != was);
        if was == 0 {
            return;
        }
        // `shown` holds the last frame that passed the guard: maybe the tab before `was`. Its
        // counters tell; waiting for them once a switch is a frame at most.
        self.repaint |= self.overflowed(true);
        if !self.guard.clean() || self.blank {
            return;
        }
        let size = self.shown.texture().size();
        let top = blocked::active().1;
        if top >= size.height {
            return;
        }
        let page = self.save((0, top, size.width, size.height - top));
        self.tabs.kept.retain(|k| k.page.width() == size.width);
        if self.tabs.kept.len() == KEPT {
            self.tabs.kept.remove(0);
        }
        self.tabs.kept.push(Picture { tab: was, url, page });
    }

    /// A copy of `rect` of the shown frame.
    fn save(&self, rect: Rect) -> wgpu::Texture {
        let (x, y, w, h) = rect;
        let extent = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let save = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sarko under"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let mut at = self.shown.texture().as_image_copy();
        at.origin = wgpu::Origin3d { x, y, z: 0 };
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_texture(at, save.as_image_copy(), extent);
        self.queue.submit([enc.finish()]);
        save
    }

    /// Write `paint` into `rect` of the shown frame.
    fn put(&self, rect: Rect, paint: &Paint) {
        let (x, y, w, h) = rect;
        let extent = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let mut at = self.shown.texture().as_image_copy();
        at.origin = wgpu::Origin3d { x, y, z: 0 };
        match paint {
            Paint::Solid(rgb) => {
                let pixels = [(rgb >> 16) as u8, (rgb >> 8) as u8, *rgb as u8, 255].repeat((w * h) as usize);
                let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: None };
                self.queue.write_texture(at, &pixels, layout, extent);
                self.queue.submit([]);
            }
            Paint::Copy(from) => {
                let mut enc = self.device.create_command_encoder(&Default::default());
                enc.copy_texture_to_texture(from.as_image_copy(), at, extent);
                self.queue.submit([enc.finish()]);
            }
        }
    }

    /// What to draw now, in order, and a key that changes when it does.
    fn overlay(&mut self) -> (u64, Vec<(Rect, Paint)>, Shell, View) {
        let (shell, view) = blocked::view(self.acked, self.tabs.now.0, self.marked.is_some());
        let size = self.shown.texture().size();
        let mut out = Vec::new();
        let outline = crate::press::outline(self.acked);
        if self.blank {
            return (0, out, shell, view);
        }
        let mut h = DefaultHasher::new();
        (outline.as_ref().map(|o| o.0), view.tab, &view.field, view.hover, view.bar).hash(&mut h);
        if let Some(tab) = view.tab {
            let url = shell.tabs.iter().find(|t| t.id == tab).map(|t| t.url.as_str());
            let page = self.tabs.kept.iter().find(|k| k.tab == tab && Some(k.url.as_str()) == url && k.page.width() == size.width && k.page.height() + shell.page_top == size.height);
            // No picture: a blank page, never the one of the tab left behind.
            let paint = page.map_or(Paint::Solid(0xffffff), |k| Paint::Copy(k.page.clone()));
            out.push(((0, shell.page_top, size.width, size.height.saturating_sub(shell.page_top)), paint));
        }
        if let Some((text, caret)) = &view.field
            && let Some(tex) = self.tabs.text.render(&self.device, &self.queue, &mut self.vello, &shell, text, *caret)
        {
            out.push((shell.field, Paint::Copy(tex)));
        }
        if let Some((row, filled)) = view.bar {
            out.push(((row.0, row.1, filled.min(row.2), row.3), Paint::Solid(shell.accent)));
        }
        let strips = |(x, y, w, h): Rect, t: u32| [(x, y, w, t), (x, (y + h).saturating_sub(t), w, t), (x, y, t, h), ((x + w).saturating_sub(t), y, t, h)];
        if let Some(r) = view.hover {
            out.extend(strips(r, 1).map(|s| (s, Paint::Solid(shell.accent))));
        }
        if let Some((_, s, rgb)) = outline {
            out.extend(s.map(|s| (s, Paint::Solid(rgb))));
        }
        for (r, _) in &mut out {
            r.2 = r.2.min(size.width.saturating_sub(r.0));
            r.3 = r.3.min(size.height.saturating_sub(r.1));
        }
        out.retain(|(r, _)| r.2 > 0 && r.3 > 0);
        let key = if out.is_empty() { 0 } else { h.finish() };
        (key, out, shell, view)
    }

    /// Bring what is drawn over the shown frame up to date and present it.
    pub(super) fn press_tick(&mut self) {
        let (key, paints, _, view) = self.overlay();
        if key == self.marked.as_ref().map_or(0, |m| m.0) {
            return;
        }
        let size = self.shown.texture().size();
        self.unmark();
        self.draw(key, paints);
        self.show(&mut RenderTimes::default(), (size.width, size.height));
        let pressed = self.marked.is_some() && crate::press::outline(self.acked).is_some();
        if view.tab.is_some() || view.field.is_some() {
            log::info!(target: "ui", "shown while blocked: tab {:?} field {:?}, {:.1} ms after the oldest input", view.tab, view.field, blocked::oldest_ms());
        } else if pressed {
            log::info!(target: "ui", "press outlined {:.1} ms after it arrived", crate::press::age_ms());
        }
    }

    /// Draw over a frame just written.
    pub(super) fn mark(&mut self) {
        let (key, paints, ..) = self.overlay();
        self.draw(key, paints);
    }

    fn draw(&mut self, key: u64, paints: Vec<(Rect, Paint)>) {
        if paints.is_empty() {
            return;
        }
        let mut under = Vec::new();
        for (rect, paint) in &paints {
            under.push((*rect, self.save(*rect)));
            self.put(*rect, paint);
        }
        if let Target::Layers { tree, .. } = &mut self.target {
            tree.damage(&under.iter().map(|u| u.0).collect::<Vec<_>>());
        }
        self.marked = Some((key, under));
    }

    /// Put back what is drawn over (newest first: the rectangles may overlap).
    pub(super) fn unmark(&mut self) {
        let Some((_, under)) = self.marked.take() else { return };
        for (rect, save) in under.iter().rev() {
            self.put(*rect, &Paint::Copy(save.clone()));
        }
        if let Target::Layers { tree, .. } = &mut self.target {
            tree.damage(&under.iter().map(|u| u.0).collect::<Vec<_>>());
        }
    }

    /// How long the render thread may sleep before looking again; None: until a message.
    pub(super) fn overlay_wait(&self) -> Option<Duration> {
        let loading = blocked::view(self.acked, 0, false).0.bar.is_some();
        if !blocked::in_turn() && !loading {
            return self.marked.is_some().then_some(Duration::from_millis(16));
        }
        (self.marked.is_some() || loading || blocked::oldest_ms() > 0.0).then_some(Duration::from_millis(if blocked::blocked() { 33 } else { 10 }))
    }
}
