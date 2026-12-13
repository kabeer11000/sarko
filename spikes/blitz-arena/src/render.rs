//! Renderer for sarko tabs: paints a blitz document that lives in a tab arena into a window,
//! on the GPU (vello 0.12 + wgpu 30) when available, else with vello_cpu, without allocating
//! in the arena. Design and numbers: tasks/gpu-render.md.
//!
//! Invariant 3 (GPU/OS resources outside arenas, rebuildable):
//! - The Renderer (device, surface, textures, scene, glyph/image caches, pixel buffers) is
//!   created and used with no arena active.
//! - blitz-paint 0.3.0-beta.7 (without its `custom-widget` feature) takes `&mut BaseDocument`
//!   but only reads it, so painting runs outside the arena and records into a scene on the
//!   system heap. The document stays untouched (arena `used()` does not move).
//! - Nothing the renderer keeps across frames points into an arena: font and image blobs
//!   reach the backends through `Mirror`, which swaps arena blobs for outside ones. (vello's
//!   image atlas holds strong `ImageData`s and vello_cpu's image cache holds weak ones; both
//!   would dangle once the tab hibernates.) This also keeps arena blob ids out of the caches:
//!   ids restart in every process, so a revived tab's ids collide with fresh ones.

use crate::arena::{self, Arena};
use crate::common::pack;
use anyrender::{
    AntiAliasing, BoxShadowKind, Filter, Glyph, GlyphPixelSnap, ImageRenderer, MaskMode,
    NonUniformRoundedRect, NormalizedCoord, Paint, PaintRef, PaintScene, RenderContext,
};
use anyrender_vello::VelloScenePainter;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::BaseDocument;
use std::collections::HashMap;
use std::sync::Arc;
use vello::kurbo::{Affine, Rect, Shape, Stroke, Vec2};
use vello::peniko::{Blob, BlendMode, Color, Fill, FontData, ImageBrush, ImageData, StyleRef};
use vello::util::{RenderContext as GpuContext, RenderSurface};
use vello::wgpu;
use wgpu::rwh::{HasDisplayHandle, HasWindowHandle};

/// Which backend `Renderer::offscreen` should build (benchmarks and the minifb fallback).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Want {
    Cpu,
    /// GPU raster, read back into `present()`'s frame.
    Gpu,
    /// GPU raster without readback (`present()` waits for the GPU, returns None).
    GpuNoReadback,
}

pub struct Renderer {
    backend: Backend,
    mirror: Mirror,
    /// 0RGB frame for the CPU and GPU-readback paths (minifb's format).
    frame: Vec<u32>,
    w: u32,
    h: u32,
    name: &'static str,
}

enum Backend {
    Gpu(Box<Gpu>),
    Cpu(Cpu),
}

struct Gpu {
    ctx: GpuContext,
    dev: usize,
    target: Target,
    vello: vello::Renderer,
    scene: vello::Scene,
}

enum Target {
    Surface(RenderSurface<'static>),
    Offscreen { view: wgpu::TextureView, readback: Option<wgpu::Buffer> },
}

struct Cpu {
    /// One persistent vello_cpu renderer per region size (chrome, content). Building one per
    /// frame, as `render_to_buffer` does, costs a full RenderContext + pixmap every frame.
    by_size: Vec<((u32, u32), VelloCpuImageRenderer)>,
    rgba: Vec<u8>,
    glyph_cache: bool,
}

impl Renderer {
    /// GPU surface on `window` if possible, else GPU with readback, else CPU. `SARKO_RENDER=cpu`
    /// forces the CPU path. `window` must outlive the Renderer (drop the Renderer first).
    pub fn new(window: &(impl HasWindowHandle + HasDisplayHandle), w: u32, h: u32) -> Self {
        let (w, h) = (w.max(1), h.max(1));
        arena::outside(|| {
            if std::env::var("SARKO_RENDER").is_ok_and(|v| v == "cpu") {
                return Self::offscreen(Want::Cpu, w, h);
            }
            let mut ctx = GpuContext::new();
            // SAFETY: the caller keeps the window alive for the Renderer's lifetime.
            let surface = unsafe { wgpu::SurfaceTargetUnsafe::from_display_and_window(window, window) }
                .map_err(|e| e.to_string())
                .and_then(|t| unsafe { ctx.instance.create_surface_unsafe(t) }.map_err(|e| e.to_string()))
                .and_then(|s| pollster::block_on(ctx.create_render_surface(s, w, h, wgpu::PresentMode::AutoVsync)).map_err(|e| e.to_string()));
            match surface {
                Ok(rs) => {
                    let dev = rs.dev_id;
                    Gpu::build(ctx, dev, Target::Surface(rs)).map_or_else(|| Self::offscreen(Want::Cpu, w, h), |g| Self::with(Backend::Gpu(g), w, h))
                }
                Err(e) => {
                    eprintln!("render: no window surface ({e}); using offscreen GPU + readback");
                    Self::offscreen(Want::Gpu, w, h)
                }
            }
        })
    }

    /// Renderer without a window. Falls back to CPU if no GPU adapter is found.
    pub fn offscreen(want: Want, w: u32, h: u32) -> Self {
        let (w, h) = (w.max(1), h.max(1));
        arena::outside(|| {
            if want != Want::Cpu {
                let mut ctx = GpuContext::new();
                if let Some(dev) = pollster::block_on(ctx.device(None)) {
                    let target = Gpu::offscreen_target(&ctx.devices[dev].device, w, h, want == Want::Gpu);
                    if let Some(g) = Gpu::build(ctx, dev, target) {
                        return Self::with(Backend::Gpu(g), w, h);
                    }
                }
            }
            // vello_cpu's glyph atlas (experimental upstream; pixel-identical here, ~30% faster).
            // Safe across tabs because Mirror gives each font one stable, process-local blob id.
            let glyph_cache = std::env::var("SARKO_GLYPH_CACHE").map_or(true, |v| v != "0");
            Self::with(Backend::Cpu(Cpu { by_size: Vec::new(), rgba: Vec::new(), glyph_cache }), w, h)
        })
    }

    fn with(backend: Backend, w: u32, h: u32) -> Self {
        let name = match &backend {
            Backend::Gpu(g) => {
                let info = g.ctx.devices[g.dev].adapter().get_info();
                let mode = if matches!(g.target, Target::Surface(_)) { "" } else { " (offscreen)" };
                // Leaked once per Renderer so backend() can return &'static str.
                Box::leak(format!("gpu: {} [{:?}]{mode}", info.name, info.backend).into_boxed_str())
            }
            Backend::Cpu(_) if cfg!(feature = "mt") => "cpu (vello_cpu, multithreaded)",
            Backend::Cpu(_) => "cpu (vello_cpu)",
        };
        Renderer { backend, mirror: Mirror::default(), frame: vec![0xffffff; (w * h) as usize], w, h, name }
    }

    pub fn backend(&self) -> &'static str {
        self.name
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(1), h.max(1));
        if (w, h) == (self.w, self.h) {
            return;
        }
        arena::outside(|| {
            (self.w, self.h) = (w, h);
            self.frame = vec![0xffffff; (w * h) as usize];
            if let Backend::Gpu(g) = &mut self.backend {
                match &mut g.target {
                    Target::Surface(s) => g.ctx.resize_surface(s, w, h),
                    Target::Offscreen { readback, .. } => {
                        let rb = readback.is_some();
                        g.target = Gpu::offscreen_target(&g.ctx.devices[g.dev].device, w, h, rb);
                    }
                }
            }
        })
    }

    /// Paint `doc` into the region (x, y, w, h) of the frame. `arena` is the tab arena that owns
    /// `doc`; style and layout must be resolved (and the scroll set) beforehand, inside it. Call
    /// once per visible document per frame, then `present()`.
    pub fn paint_document(&mut self, arena: &Arena, doc: &mut BaseDocument, region: (u32, u32, u32, u32)) {
        let (x, y, w, h) = region;
        if w == 0 || h == 0 {
            return;
        }
        let before = arena.used();
        arena::outside(|| match &mut self.backend {
            Backend::Gpu(g) => {
                let mut vp = VelloScenePainter::new(&mut g.scene);
                let mut p = Outside { inner: &mut vp, mirror: &mut self.mirror };
                let clip = Rect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64);
                p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
                blitz_paint::paint_scene(&mut p, doc, 1.0, w, h, x, y);
                p.pop_layer();
            }
            Backend::Cpu(c) => {
                let i = match c.by_size.iter().position(|(s, _)| *s == (w, h)) {
                    Some(i) => i,
                    None => {
                        if c.by_size.len() == 4 {
                            c.by_size.remove(0);
                        }
                        let mut r = VelloCpuImageRenderer::new(w, h);
                        r.set_glyph_caching(c.glyph_cache);
                        c.by_size.push(((w, h), r));
                        c.by_size.len() - 1
                    }
                };
                c.rgba.resize((w * h * 4) as usize, 0);
                c.by_size[i].1.reset(); // render() leaves last frame's commands in place
                let mirror = &mut self.mirror;
                c.by_size[i].1.render(|s| blitz_paint::paint_scene(&mut Outside { inner: s, mirror }, doc, 1.0, w, h, 0, 0), &mut c.rgba);
                blit(&c.rgba, w, h, &mut self.frame, self.w, self.h, x, y);
            }
        });
        debug_assert_eq!(arena.used(), before, "painting allocated in the tab arena");
    }

    /// Fill a region with a 0RGB colour (blank or loading tabs).
    pub fn fill(&mut self, region: (u32, u32, u32, u32), rgb: u32) {
        let (x, y, w, h) = region;
        arena::outside(|| match &mut self.backend {
            Backend::Gpu(g) => {
                let c = Color::from_rgb8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
                g.scene.fill(Fill::NonZero, Affine::IDENTITY, c, None, &Rect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64));
            }
            Backend::Cpu(_) => {
                for row in y.min(self.h)..(y + h).min(self.h) {
                    let start = (row * self.w + x.min(self.w)) as usize;
                    let end = (row * self.w + (x + w).min(self.w)) as usize;
                    self.frame[start..end].fill(rgb);
                }
            }
        })
    }

    /// Show the frame. GPU surface: presents and returns None. CPU and GPU readback: returns
    /// the 0RGB frame (w * h) for the caller to show (e.g. minifb `update_with_buffer`).
    pub fn present(&mut self) -> Option<&[u32]> {
        let shown = arena::outside(|| match &mut self.backend {
            Backend::Gpu(g) => g.present(self.w, self.h, &mut self.frame),
            Backend::Cpu(_) => true,
        });
        self.mirror.end_frame();
        shown.then_some(&self.frame[..])
    }
}

impl Gpu {
    fn build(ctx: GpuContext, dev: usize, target: Target) -> Option<Box<Gpu>> {
        let device = &ctx.devices[dev].device;
        let opts = vello::RendererOptions {
            use_cpu: false,
            antialiasing_support: vello::AaSupport::area_only(),
            num_init_threads: None,
            pipeline_cache: None,
        };
        let vello = vello::Renderer::new(device, opts).ok()?;
        Some(Box::new(Gpu { ctx, dev, target, vello, scene: vello::Scene::new() }))
    }

    fn offscreen_target(device: &wgpu::Device, w: u32, h: u32, readback: bool) -> Target {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sarko offscreen"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            format: wgpu::TextureFormat::Rgba8Unorm,
            view_formats: &[],
        });
        let readback = readback.then(|| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sarko readback"),
                size: (w * 4).next_multiple_of(256) as u64 * h as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        Target::Offscreen { view: tex.create_view(&Default::default()), readback }
    }

    /// Render the recorded scene; returns true if `frame` now holds the pixels.
    fn present(&mut self, w: u32, h: u32, frame: &mut [u32]) -> bool {
        let dh = &self.ctx.devices[self.dev];
        let (device, queue) = (&dh.device, &dh.queue);
        let params = vello::RenderParams { base_color: Color::WHITE, width: w, height: h, antialiasing_method: vello::AaConfig::Area };
        let view = match &self.target {
            Target::Surface(s) => &s.target_view,
            Target::Offscreen { view, .. } => view,
        };
        let ok = self.vello.render_to_texture(device, queue, &self.scene, view, &params).is_ok();
        self.scene.reset();
        if !ok {
            return false;
        }
        match &self.target {
            Target::Surface(s) => {
                let tex = match s.surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
                    wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                        self.ctx.configure_surface(s);
                        return false;
                    }
                    _ => return false, // timeout / occluded: skip this frame
                };
                let mut enc = device.create_command_encoder(&Default::default());
                s.blitter.copy(device, &mut enc, &s.target_view, &tex.texture.create_view(&Default::default()));
                queue.submit([enc.finish()]);
                queue.present(tex);
                false
            }
            Target::Offscreen { view, readback: None } => {
                let _ = view;
                let _ = device.poll(wgpu::PollType::wait_indefinitely());
                false
            }
            Target::Offscreen { view, readback: Some(buf) } => {
                let stride = (w * 4).next_multiple_of(256);
                let mut enc = device.create_command_encoder(&Default::default());
                enc.copy_texture_to_buffer(
                    view.texture().as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: buf,
                        layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None },
                    },
                    wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                );
                queue.submit([enc.finish()]);
                let slice = buf.slice(..);
                slice.map_async(wgpu::MapMode::Read, |_| {});
                let _ = device.poll(wgpu::PollType::wait_indefinitely());
                {
                    let Ok(data) = slice.get_mapped_range() else { return false };
                    for (row, out) in frame.chunks_exact_mut(w as usize).enumerate() {
                        let src = &data[row * stride as usize..][..w as usize * 4];
                        for (px, c) in out.iter_mut().zip(src.chunks_exact(4)) {
                            *px = (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
                        }
                    }
                }
                buf.unmap();
                true
            }
        }
    }
}

/// Copy a premultiplied RGBA region onto the 0RGB frame at (x, y), composited over white.
#[allow(clippy::too_many_arguments)]
fn blit(rgba: &[u8], w: u32, h: u32, frame: &mut [u32], fw: u32, fh: u32, x: u32, y: u32) {
    let cols = w.min(fw.saturating_sub(x)) as usize;
    for row in 0..h.min(fh.saturating_sub(y)) as usize {
        let src = &rgba[row * w as usize * 4..][..cols * 4];
        let dst = &mut frame[(y as usize + row) * fw as usize + x as usize..][..cols];
        for (px, c) in dst.iter_mut().zip(src.chunks_exact(4)) {
            let bg = 255 - c[3] as u32;
            *px = (c[0] as u32 + bg) << 16 | (c[1] as u32 + bg) << 8 | (c[2] as u32 + bg);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Mirror: outside copies of arena blobs

/// Frames a mirrored blob survives without being painted.
const KEEP_FRAMES: u64 = 300;

/// Outside stand-ins for blobs (fonts, decoded images) that live in tab arenas. Pinned font
/// pack data is borrowed (mapped forever at the same address, shared by every tab, so all tabs
/// share one glyph cache entry per font); anything else is copied once.
#[derive(Default)]
struct Mirror {
    /// (data address, length, arena blob id or 0 for pack data) -> (outside blob, last frame used)
    map: HashMap<(usize, usize, u64), (Blob<u8>, u64)>,
    frame: u64,
}

struct Pinned(&'static [u8]);
impl AsRef<[u8]> for Pinned {
    fn as_ref(&self) -> &[u8] {
        self.0
    }
}

impl Mirror {
    fn blob(&mut self, b: &Blob<u8>) -> Blob<u8> {
        let d = b.data();
        let addr = d.as_ptr() as usize;
        let pinned = (pack::PACK_BASE..pack::PACK_BASE + pack::FILES.len() * (32 << 20)).contains(&addr);
        // The id tells apart two blobs that reuse an address after a navigation reset.
        let key = (addr, d.len(), if pinned { 0 } else { b.id() });
        let frame = self.frame;
        let e = self.map.entry(key).or_insert_with(|| {
            let blob = if pinned {
                // SAFETY: the pack is mapped for the life of the process and never written.
                Blob::new(Arc::new(Pinned(unsafe { std::slice::from_raw_parts(d.as_ptr(), d.len()) })))
            } else {
                Blob::from(d.to_vec())
            };
            (blob, frame)
        });
        e.1 = frame;
        e.0.clone()
    }

    fn font(&mut self, f: &FontData) -> FontData {
        FontData::new(self.blob(&f.data), f.index)
    }

    fn image(&mut self, i: &ImageData) -> ImageData {
        ImageData { data: self.blob(&i.data), format: i.format, alpha_type: i.alpha_type, width: i.width, height: i.height }
    }

    fn end_frame(&mut self) {
        self.frame += 1;
        let f = self.frame;
        self.map.retain(|_, (_, used)| f - *used <= KEEP_FRAMES);
    }
}

/// PaintScene adapter that forwards to `inner`, swapping arena fonts and images for mirrors.
// ponytail: Paint::Pattern scenes pass through unmirrored; blitz-paint 0.3.0-beta.7 never
// emits patterns. Mirror pattern scenes (replay through Outside) if it starts to.
struct Outside<'m, S> {
    inner: &'m mut S,
    mirror: &'m mut Mirror,
}

fn swap<'b>(m: &mut Mirror, p: PaintRef<'b>, keep: &'b mut Option<ImageData>) -> PaintRef<'b> {
    match p {
        Paint::Image(b) => Paint::Image(ImageBrush { image: &*keep.insert(m.image(b.image)), sampler: b.sampler }),
        p => p,
    }
}

impl<S: PaintScene> RenderContext for Outside<'_, S> {}

impl<S: PaintScene> PaintScene for Outside<'_, S> {
    fn reset(&mut self) {
        self.inner.reset()
    }
    fn push_layer(&mut self, fill: Fill, blend: impl Into<BlendMode>, alpha: f32, transform: Affine, clip: &impl Shape, filter: Option<Arc<Filter>>, backdrop: Option<Arc<Filter>>) {
        self.inner.push_layer(fill, blend, alpha, transform, clip, filter, backdrop)
    }
    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        self.inner.push_clip_layer(fill, transform, clip)
    }
    fn push_mask_layer(&mut self, fill: Fill, mode: MaskMode, transform: Affine, clip: &impl Shape) {
        self.inner.push_mask_layer(fill, mode, transform, clip)
    }
    fn pop_layer(&mut self) {
        self.inner.pop_layer()
    }
    fn stroke<'a>(&mut self, style: &Stroke, transform: Affine, brush: impl Into<PaintRef<'a>>, brush_transform: Option<Affine>, shape: &impl Shape, aa: AntiAliasing) {
        let mut keep = None;
        let brush = swap(self.mirror, brush.into(), &mut keep);
        self.inner.stroke(style, transform, brush, brush_transform, shape, aa)
    }
    fn fill<'a>(&mut self, style: Fill, transform: Affine, brush: impl Into<PaintRef<'a>>, brush_transform: Option<Affine>, shape: &impl Shape, aa: AntiAliasing) {
        let mut keep = None;
        let brush = swap(self.mirror, brush.into(), &mut keep);
        self.inner.fill(style, transform, brush, brush_transform, shape, aa)
    }
    fn draw_glyphs<'a, 's: 'a>(
        &'s mut self,
        font: &'a FontData,
        font_size: f32,
        pixel_snap: GlyphPixelSnap,
        normalized_coords: &'a [NormalizedCoord],
        embolden: Vec2,
        style: impl Into<StyleRef<'a>>,
        brush: impl Into<PaintRef<'a>>,
        brush_alpha: f32,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = Glyph> + Clone,
        aa: AntiAliasing,
    ) {
        let font = self.mirror.font(font);
        let style: StyleRef = style.into();
        let mut keep = None;
        let brush = swap(self.mirror, brush.into(), &mut keep);
        self.inner.draw_glyphs(&font, font_size, pixel_snap, normalized_coords, embolden, style, brush, brush_alpha, transform, glyph_transform, glyphs, aa)
    }
    fn draw_box_shadow(&mut self, transform: Affine, box_shape: &NonUniformRoundedRect, offset: Vec2, spread: f64, std_dev: f64, color: Color, kind: BoxShadowKind) {
        self.inner.draw_box_shadow(transform, box_shape, offset, spread, std_dev, color, kind)
    }
}
