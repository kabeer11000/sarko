//! The address bar text drawn on the render thread while the engine is blocked (src/blocked.rs):
//! Parley with the pinned font pack, no Stylo and no arena.

use crate::blocked::Shell;
use crate::render_gpu::target_view;
use parley::style::StyleProperty;
use vello::peniko::{Color, Fill};
use vello::{kurbo, wgpu};

#[derive(Default)]
pub(super) struct Text {
    fonts: Option<(parley::FontContext, parley::LayoutContext<()>)>,
}

fn color(rgb: u32) -> Color {
    Color::from_rgb8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

impl Text {
    /// A texture of the field's size with `text` and the caret (chars; past the end: none).
    pub(super) fn render(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, vello: &mut vello::Renderer, sh: &Shell, text: &str, caret: usize) -> Option<wgpu::Texture> {
        let (_, _, w, h) = sh.field;
        if w == 0 || h == 0 {
            return None;
        }
        // Built at the first block.
        let files = crate::blocked::fonts()?;
        let (fonts, layouts) = self.fonts.get_or_insert_with(|| (crate::common::pack_font_ctx(files), parley::LayoutContext::new()));
        let layout = |fonts: &mut _, layouts: &mut parley::LayoutContext<()>, s: &str| {
            let mut b = layouts.ranged_builder(fonts, s, 1.0, true);
            b.push_default(StyleProperty::FontSize(sh.font));
            b.push_default(StyleProperty::FontFamily(parley::style::FontFamily::Source("Segoe UI, sans-serif".into())));
            let mut l = b.build(s);
            l.break_all_lines(None);
            l
        };
        let whole = layout(fonts, layouts, text);
        let y = ((h as f32 - whole.height()) / 2.0) as f64;
        let before: String = text.chars().take(caret).collect();
        let at = (caret <= text.chars().count()).then(|| layout(fonts, layouts, &before).full_width() as f64);
        // Keep the caret in view.
        let x = at.map_or(0.0, |a| (w as f64 - 2.0 - a).min(0.0));
        let mut scene = vello::Scene::new();
        for line in whole.lines() {
            for item in line.items() {
                if let parley::PositionedLayoutItem::GlyphRun(run) = item {
                    let glyphs = run.positioned_glyphs().map(|g| vello::Glyph { id: g.id, x: g.x, y: g.y });
                    scene.draw_glyphs(run.run().font()).font_size(run.run().font_size()).brush(color(sh.ink)).transform(kurbo::Affine::translate((x, y))).draw(Fill::NonZero, glyphs);
                }
            }
        }
        if let Some(a) = at {
            let caret = kurbo::Rect::new(x + a, y, x + a + 1.0, y + whole.height() as f64);
            scene.fill(Fill::NonZero, kurbo::Affine::IDENTITY, color(sh.ink), None, &caret);
        }
        let view = target_view(device, w, h, wgpu::TextureUsages::COPY_SRC);
        let params = vello::RenderParams { base_color: color(sh.paper), width: w, height: h, antialiasing_method: vello::AaConfig::Area };
        vello.render_to_texture(device, queue, &scene, &view, &params).map_err(|e| log::warn!(target: "ui", "address text: {e}")).ok()?;
        Some(view.texture().clone())
    }
}
