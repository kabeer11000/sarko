//! The press outline (src/press.rs) in the shown frame: drawn without a frame from the engine,
//! and taken out again before the next one.

use super::{GpuRender, RenderTimes, Target};
use vello::wgpu;

impl GpuRender {
    /// A press to show without a new frame from the engine.
    pub(super) fn press_tick(&mut self) {
        let want = crate::press::outline(self.acked).map(|o| o.0);
        if want == self.marked.as_ref().map(|m| m.0) {
            return;
        }
        let size = self.shown.texture().size();
        self.unmark();
        self.mark();
        self.show(&mut RenderTimes::default(), (size.width, size.height));
        if let Some((seq, _)) = &self.marked {
            log::info!(target: "ui", "press {seq} outlined {:.1} ms after it arrived", crate::press::age_ms());
        }
    }

    /// Draw the pending press outline into `shown`, keeping what it covers.
    pub(super) fn mark(&mut self) {
        let Some((seq, strips, rgb)) = crate::press::outline(self.acked) else { return };
        let size = self.shown.texture().size();
        let mut enc = self.device.create_command_encoder(&Default::default());
        let mut under = Vec::new();
        for (x, y, w, h) in strips {
            let (w, h) = (w.min(size.width.saturating_sub(x)), h.min(size.height.saturating_sub(y)));
            if w == 0 || h == 0 {
                continue;
            }
            let extent = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
            let save = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("sarko press"),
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
            enc.copy_texture_to_texture(at, save.as_image_copy(), extent);
            under.push(((x, y, w, h), save));
        }
        self.queue.submit([enc.finish()]);
        // Written after the copies above, before whatever is submitted next.
        for &((x, y, w, h), _) in &under {
            let mut at = self.shown.texture().as_image_copy();
            at.origin = wgpu::Origin3d { x, y, z: 0 };
            let pixels = [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255].repeat((w * h) as usize);
            let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: None };
            self.queue.write_texture(at, &pixels, layout, wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 });
        }
        self.queue.submit([]);
        if let Target::Layers { tree, .. } = &mut self.target {
            tree.damage(&under.iter().map(|u| u.0).collect::<Vec<_>>());
        }
        self.marked = Some((seq, under));
    }

    /// Put back what the outline covers.
    pub(super) fn unmark(&mut self) {
        let Some((_, under)) = self.marked.take() else { return };
        let mut enc = self.device.create_command_encoder(&Default::default());
        for ((x, y, w, h), save) in &under {
            let mut at = self.shown.texture().as_image_copy();
            at.origin = wgpu::Origin3d { x: *x, y: *y, z: 0 };
            enc.copy_texture_to_texture(save.as_image_copy(), at, wgpu::Extent3d { width: *w, height: *h, depth_or_array_layers: 1 });
        }
        self.queue.submit([enc.finish()]);
        if let Target::Layers { tree, .. } = &mut self.target {
            tree.damage(&under.iter().map(|u| u.0).collect::<Vec<_>>());
        }
    }
}
