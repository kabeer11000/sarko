//! Renderer for sarko tabs: paints a blitz document that lives in a tab arena into a window,
//! on the GPU (vello 0.12 + wgpu 30) when available, else with vello_cpu, without allocating
//! in the arena. Design and numbers: tasks/gpu-render.md, tasks/perf-plan.md.
//!
//! On the GPU this file is the main-thread half: painting into a vello scene (and recording
//! CSS filter regions as jobs, render_fx.rs). present() hands the frame to the render side
//! (render_gpu.rs), which runs on its own thread for window surfaces, so vello encoding, GPU
//! submission and the vsync wait leave the main thread.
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
pub(crate) use crate::render_mirror::Mirror;
use crate::render_gpu::{Frame, GpuRender, RenderThread, Target};
pub use crate::render_gpu::RenderTimes;
use crate::render_mirror::Outside;
use crate::render_layers;
use anyrender::{ImageRenderer, PaintScene};
use anyrender_vello::VelloScenePainter;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::BaseDocument;
use vello::kurbo::{Affine, Rect};
use vello::peniko::{Blob, Color, Fill, ImageAlphaType, ImageBrushRef, ImageData, ImageFormat};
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

/// Phase times of one frame in ms. `scene` is blitz-paint's walk (building the vello scene, or
/// vello_cpu's command list) without `effects` (software filters, measured separately);
/// `raster` is the backend raster plus present/blit. `resolve` (style + layout) is filled in by
/// the caller (engine::App::render_content).
#[derive(Clone, Copy, Default, Debug)]
pub struct FrameStats {
    pub resolve: f64,
    pub scene: f64,
    pub effects: f64,
    pub raster: f64,
}

impl FrameStats {
    pub fn total(&self) -> f64 {
        self.resolve + self.scene + self.effects + self.raster
    }
}

/// One line of medians over `frames` ((ms since the previous painted frame, phases)), for the
/// browser's `SARKO_FRAME_STATS=1` overlay. Gaps over 100 ms (idle, no repaint) are left out
/// of the interval median.
pub fn stats_line(frames: &[(f64, FrameStats)]) -> String {
    let med = |f: &dyn Fn(&(f64, FrameStats)) -> f64| {
        let mut v: Vec<f64> = frames.iter().map(f).filter(|x| x.is_finite()).collect();
        v.sort_by(|a, b| a.total_cmp(b));
        v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
    };
    let worst = frames.iter().map(|f| f.1.total()).fold(0.0, f64::max);
    let gaps = || frames.iter().map(|f| f.0).filter(|&g| g <= 100.0);
    let interval = med(&|f| if f.0 > 100.0 { f64::NAN } else { f.0 });
    format!(
        "frame {:.1} ms (worst {:.1}): resolve {:.1} scene {:.1} fx {:.1} raster {:.1} | interval {:.1} ms, max {:.1}, {} long",
        med(&|f| f.1.total()),
        worst,
        med(&|f| f.1.resolve),
        med(&|f| f.1.scene),
        med(&|f| f.1.effects),
        med(&|f| f.1.raster),
        interval,
        gaps().fold(0.0, f64::max),
        gaps().filter(|&g| g > interval * 1.5).count(),
    )
}

pub struct Renderer {
    /// The frame being built (`resolve` is added by the caller); moved to `last` by present().
    pub stats: FrameStats,
    /// Phase times of the last presented frame.
    pub last: FrameStats,
    /// Render-side phase times of the last frame the render side finished (on the render
    /// thread that is usually the frame before `last`).
    pub render_last: RenderTimes,
    backend: Backend,
    /// Shared by the frame's painter and the GPU filter replays (render_fx.rs): one at a time.
    mirror: std::cell::RefCell<Mirror>,
    /// Filtered images (CSS filter / backdrop-filter) reused while their region draws the same
    /// commands (blitz-paint effects.rs). System heap, filtered pixels only (no document blobs),
    /// so tab switches, hibernation and revive need nothing; unused entries go after 2 frames.
    fx: std::cell::RefCell<blitz_paint::EffectsCache>,
    /// 0RGB frame for the CPU and GPU-readback paths (minifb's format).
    frame: Vec<u32>,
    w: u32,
    h: u32,
    /// Device pixels per CSS pixel (monitor DPI / 96). Regions passed in are CSS pixels; the
    /// frame, `resize` and `present` are device pixels.
    scale: f64,
    name: &'static str,
}

enum Backend {
    Gpu(Box<Gpu>),
    Cpu(Cpu),
    /// Process mode: only records the vello scene (no device); the broker rasters it on its GPU
    /// (ipc/scene.rs, tasks/process2.md). Filters run on the CPU, no retained layers.
    Scene(vello::Scene),
}

/// The main-thread half of the GPU renderer: the frame being painted, and the render side
/// (render_gpu.rs) inline or on its thread.
struct Gpu {
    /// Scene and filter jobs of the frame being painted.
    frame: Frame,
    /// Regions painted into `frame` since the last present.
    painted: Vec<(u32, u32, u32, u32)>,
    /// Filters on the GPU (else blitz-paint's CPU path); SARKO_GPU_FX=0 (A/B).
    fx: bool,
    /// Pixels are read back into the 0RGB frame (probes, tests, minifb fallback).
    readback: bool,
    /// The page as retained layers (render_layers.rs); SARKO_LAYERS=0 paints it as one scene
    /// every frame (A/B).
    layers_on: bool,
    layer_state: render_layers::State,
    name: String,
    /// For gpu_report (wgpu devices are shared handles).
    device: wgpu::Device,
    link: Link,
}

enum Link {
    Inline(Box<GpuRender>),
    Thread(RenderThread),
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
            let surface = |i: &wgpu::Instance| {
                // SAFETY: the caller keeps the window alive for the Renderer's lifetime.
                let t = unsafe { wgpu::SurfaceTargetUnsafe::from_display_and_window(window, window) }.map_err(|e| e.to_string())?;
                unsafe { i.create_surface_unsafe(t) }.map_err(|e| e.to_string())
            };
            match Gpu::open(w, h, Some(&surface), false) {
                Ok(g) => Self::with(Backend::Gpu(g), w, h),
                Err(e) => {
                    eprintln!("render: no GPU window surface ({e}); using offscreen GPU + readback");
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
                match Gpu::open(w, h, None, want == Want::Gpu) {
                    Ok(g) => return Self::with(Backend::Gpu(g), w, h),
                    Err(e) => eprintln!("render: no GPU ({e}); using vello_cpu"),
                }
            }
            // vello_cpu's glyph atlas (experimental upstream; pixel-identical here, ~30% faster).
            // Safe across tabs because Mirror gives each font one stable, process-local blob id.
            let glyph_cache = std::env::var("SARKO_GLYPH_CACHE").map_or(true, |v| v != "0");
            Self::with(Backend::Cpu(Cpu { by_size: Vec::new(), rgba: Vec::new(), glyph_cache }), w, h)
        })
    }

    /// Renderer that records each frame as a vello scene (`scene()`) instead of rastering it:
    /// the content process when its broker rasters on the GPU.
    pub fn recorder(w: u32, h: u32) -> Self {
        Self::with(Backend::Scene(vello::Scene::new()), w.max(1), h.max(1))
    }

    /// The frame painted since the last `present()` (recorder only).
    pub fn scene(&self) -> Option<&vello::Scene> {
        match &self.backend {
            Backend::Scene(s) => Some(s),
            _ => None,
        }
    }

    /// Draw a recorded `scene` (frame coordinates) clipped to `region` (CSS px) of this frame:
    /// the broker drawing a content process's frame. GPU and recorder only.
    pub fn paint_scene(&mut self, scene: &vello::Scene, region: (u32, u32, u32, u32)) {
        let (x, y, w, h) = self.device(region);
        let scale = self.scale;
        let into = match &mut self.backend {
            Backend::Gpu(g) => &mut g.frame.scene,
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

    fn with(backend: Backend, w: u32, h: u32) -> Self {
        let name = match &backend {
            // Leaked once per Renderer so backend() can return &'static str.
            Backend::Gpu(g) => Box::leak(g.name.clone().into_boxed_str()),
            Backend::Cpu(_) if cfg!(feature = "mt") => "cpu (vello_cpu, multithreaded)",
            Backend::Cpu(_) => "cpu (vello_cpu)",
            Backend::Scene(_) => "scene (rastered by the broker)",
        };
        let mut r = Renderer { stats: FrameStats::default(), last: FrameStats::default(), render_last: RenderTimes::default(), backend, mirror: Default::default(), fx: Default::default(), frame: Vec::new(), w, h, scale: 1.0, name };
        r.frame = r.new_frame();
        r
    }

    /// The 0RGB frame, only where `present()` returns one (CPU, GPU readback): 3.5 MB at
    /// 1100x800 that a window surface does not need.
    fn new_frame(&self) -> Vec<u32> {
        let used = match &self.backend {
            Backend::Cpu(_) => true,
            Backend::Gpu(g) => g.readback,
            Backend::Scene(_) => false,
        };
        if used { vec![0xffffff; (self.w * self.h) as usize] } else { Vec::new() }
    }

    /// True if painted regions keep their pixels across presents (CPU): a frame then only needs
    /// to repaint the regions that changed. On the GPU every region is painted every frame.
    pub fn retains_regions(&self) -> bool {
        matches!(self.backend, Backend::Cpu(_))
    }

    /// True if the screen does not show the latest frame (a GPU frame overflowed vello's
    /// buffers and was held back, or the surface was rebuilt): paint again. Never blocks; call
    /// on every loop iteration, painting or not, so a held-back frame is noticed while idle.
    pub fn take_repaint(&mut self) -> bool {
        match &mut self.backend {
            Backend::Gpu(g) => match &mut g.link {
                Link::Inline(r) => arena::outside(|| r.take_repaint()),
                Link::Thread(t) => t.take_repaint(),
            },
            Backend::Cpu(_) | Backend::Scene(_) => false,
        }
    }

    /// GPU time of a recent frame in ms (timestamp queries, read back a frame or two late
    /// without waiting); 0 on the CPU or without timestamp support.
    pub fn gpu_ms(&self) -> f64 {
        match &self.backend {
            Backend::Gpu(g) => match &g.link {
                Link::Inline(r) => r.guard.gpu_ms,
                Link::Thread(t) => t.gpu_ms(),
            },
            Backend::Cpu(_) | Backend::Scene(_) => 0.0,
        }
    }

    /// `gpu_ms` by part (render_guard::Part): vello renders of layer items and filter regions,
    /// the layer composite, the frame scene's render and guard copy, filter chains.
    pub fn gpu_parts(&self) -> [f64; 4] {
        match &self.backend {
            Backend::Gpu(g) => match &g.link {
                Link::Inline(r) => r.guard.gpu_parts,
                Link::Thread(t) => t.gpu_parts(),
            },
            Backend::Cpu(_) | Backend::Scene(_) => [0.0; 4],
        }
    }

    pub fn backend(&self) -> &'static str {
        self.name
    }

    /// wgpu's GPU-allocator report (largest `top` allocations), for memory diagnostics.
    pub fn gpu_report(&self, top: usize) -> Option<String> {
        match &self.backend {
            Backend::Gpu(g) => g.device.generate_allocator_report().map(|r| match &g.link {
                Link::Inline(gr) => format!("{r:.top$?}\nvello buffer capacities: {:?}", gr.vello.dynamic_sizes),
                Link::Thread(_) => format!("{r:.top$?}"),
            }),
            Backend::Cpu(_) | Backend::Scene(_) => None,
        }
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// Set the device scale (DPI / 96). Callers lay documents out at the matching
    /// `Viewport` scale (engine.rs `App::viewport`).
    pub fn set_scale(&mut self, scale: f64) {
        self.scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    }

    /// A CSS-pixel region in device pixels, clamped to the frame. Edges are rounded (not the
    /// size) so adjacent regions (chrome, content) tile without gaps or overlap.
    fn device(&self, (x, y, w, h): (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
        let d = |v: u32, max: u32| ((v as f64 * self.scale).round() as u32).min(max);
        let (x0, y0) = (d(x, self.w), d(y, self.h));
        (x0, y0, d(x + w, self.w) - x0, d(y + h, self.h) - y0)
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(1), h.max(1));
        if (w, h) == (self.w, self.h) {
            return;
        }
        arena::outside(|| {
            (self.w, self.h) = (w, h);
            if let Backend::Gpu(g) = &mut self.backend {
                match &mut g.link {
                    Link::Inline(r) => r.resize(w, h),
                    Link::Thread(t) => t.resize(w, h),
                }
            }
            self.frame = self.new_frame();
        })
    }

    /// Paint `doc` into the region (x, y, w, h) of the frame. `arena` is the tab arena that owns
    /// `doc`; style and layout must be resolved (and the scroll set) beforehand, inside it. Call
    /// once per visible document per frame, then `present()`.
    #[cfg_attr(not(debug_assertions), allow(unused_variables))]
    pub fn paint_document(&mut self, arena: &Arena, doc: &mut BaseDocument, region: (u32, u32, u32, u32)) {
        let (x, y, w, h) = self.device(region);
        let scale = doc.viewport().scale_f64(); // DPI x page zoom (src/chrome)
        if w == 0 || h == 0 {
            return;
        }
        // Debug builds only: used() walks the slot's pages with VirtualQuery (4-10% of the main
        // thread on animated pages when it ran in release).
        #[cfg(debug_assertions)]
        let before = arena.used();
        let (t0, fx0) = (std::time::Instant::now(), blitz_paint::effects_time());
        // CPU: time inside the paint closure (the rest of render() is raster).
        let mut walk = std::time::Duration::ZERO;
        let gpu = !matches!(self.backend, Backend::Cpu(_));
        arena::outside(|| match &mut self.backend {
            Backend::Gpu(g) => {
                // The same region painted again before present(): the earlier paint is stale.
                // Without this the scene grows with every unpresented paint (a probe loading for
                // 25 s reached a 400 MB scene buffer and wgpu aborted).
                if g.painted.contains(&(x, y, w, h)) {
                    // Its filter jobs still run: the EffectsCache holds their images and the
                    // next paint draws them without a job (render_layers::paint).
                    let mut jobs = std::mem::take(&mut g.frame.jobs);
                    if let Some(lf) = g.frame.layers.take() {
                        g.layer_state.reset(); // its items never reach the render side
                        jobs.extend(lf.items.into_iter().flat_map(|i| i.jobs));
                    }
                    g.frame.clear();
                    g.frame.jobs = jobs;
                    g.painted.clear();
                }
                g.painted.push((x, y, w, h));
                let clip = Rect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64);
                // Media frames are painted inside paint_scene via blitz_paint::EXTERNAL_CONTENT.
                if g.fx {
                    // The page (the frame's first large region) as retained layers
                    // (render_layers.rs); anything else, or a page that cannot be layered this
                    // frame, as part of the frame's scene with filter regions as jobs.
                    let layered = g.layers_on
                        && h >= render_layers::MIN_HEIGHT
                        && g.frame.layers.is_none()
                        && match render_layers::paint(&mut g.layer_state, doc, scale, (w, h), &self.mirror, &self.fx, &mut g.frame.keeps, &mut g.frame.jobs) {
                            Some(lf) => {
                                render_layers::draw(&mut g.frame.scene, &lf, x, y);
                                g.frame.layers = Some(lf);
                                true
                            }
                            None => false,
                        };
                    if !layered {
                        let Frame { scene, jobs, keeps, .. } = &mut g.frame;
                        let mut vp = VelloScenePainter::new(scene);
                        let mut p = Outside { inner: &mut vp, mirror: &self.mirror };
                        p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
                        render_layers::with_filter_jobs(&self.mirror, jobs, keeps, || blitz_paint::paint_scene_cached(&mut p, doc, scale, w, h, x, y, &self.fx));
                        p.pop_layer();
                    }
                } else {
                    let mut vp = VelloScenePainter::new(&mut g.frame.scene);
                    let mut p = Outside { inner: &mut vp, mirror: &self.mirror };
                    p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
                    blitz_paint::paint_scene_cached(&mut p, doc, scale, w, h, x, y, &self.fx);
                    p.pop_layer();
                }
            }
            Backend::Scene(scene) => {
                let mut vp = VelloScenePainter::new(scene);
                let mut p = Outside { inner: &mut vp, mirror: &self.mirror };
                p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &Rect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64));
                blitz_paint::paint_scene_cached(&mut p, doc, scale, w, h, x, y, &self.fx);
                p.pop_layer();
            }
            Backend::Cpu(c) => {
                let i = match c.by_size.iter().position(|(s, _)| *s == (w, h)) {
                    Some(i) => i,
                    None => {
                        if c.by_size.len() == 8 {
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
                let (mirror, fx) = (&self.mirror, &self.fx);
                c.by_size[i].1.render(
                    |s| {
                        let t = std::time::Instant::now();
                        blitz_paint::paint_scene_cached(&mut Outside { inner: s, mirror }, doc, scale, w, h, 0, 0, fx);
                        walk = t.elapsed();
                    },
                    &mut c.rgba,
                );
                blit(&c.rgba, w, h, &mut self.frame, self.w, self.h, x, y);
            }
        });
        let total = t0.elapsed().as_secs_f64() * 1e3;
        let fx = (blitz_paint::effects_time() - fx0).as_secs_f64() * 1e3;
        let walk = if gpu { total } else { walk.as_secs_f64() * 1e3 };
        self.stats.effects += fx;
        self.stats.scene += walk - fx;
        self.stats.raster += total - walk;
        #[cfg(debug_assertions)]
        assert_eq!(arena.used(), before, "painting allocated in the tab arena");
    }

    /// Fill a region with a 0RGB colour (blank or loading tabs).
    pub fn fill(&mut self, region: (u32, u32, u32, u32), rgb: u32) {
        let (x, y, w, h) = self.device(region);
        arena::outside(|| match &mut self.backend {
            b @ (Backend::Gpu(_) | Backend::Scene(_)) => {
                let scene = match b {
                    Backend::Gpu(g) => &mut g.frame.scene,
                    Backend::Scene(s) => s,
                    Backend::Cpu(_) => return,
                };
                let c = Color::from_rgb8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
                scene.fill(Fill::NonZero, Affine::IDENTITY, c, None, &Rect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64));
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

    /// Raster the page area `rect` (page CSS px: x, y, width, height) of `doc` on the CPU, at
    /// the document's scale and faded to `alpha`: the dnd drag image (src/dnd). Style and layout
    /// must be current. Premultiplied RGBA on the system heap, at most 1024 px a side.
    pub fn snapshot(&mut self, doc: &BaseDocument, rect: (f64, f64, f64, f64), alpha: f32) -> Option<ImageData> {
        let scale = doc.viewport().scale_f64();
        let side = |v: f64| ((v * scale).ceil() as u32).min(1024);
        let (w, h) = (side(rect.2), side(rect.3));
        if w == 0 || h == 0 {
            return None;
        }
        arena::outside(|| {
            let mut r = VelloCpuImageRenderer::new(w, h);
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            let (mirror, fx) = (&self.mirror, &self.fx);
            let scroll = Some(blitz_dom::Point { x: rect.0, y: rect.1 });
            // Fixed backgrounds sit against the document's own viewport (device px tall).
            let view_h = doc.viewport().window_size.1;
            r.render(|s| blitz_paint::paint_scene_scrolled(&mut Outside { inner: s, mirror }, doc, scale, w, h, 0, 0, fx, scroll, view_h), &mut rgba);
            for c in &mut rgba {
                *c = (*c as f32 * alpha) as u8;
            }
            Some(ImageData { data: Blob::from(rgba), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::AlphaPremultiplied, width: w, height: h })
        })
    }

    /// Draw a premultiplied RGBA image (from `snapshot`) with its top-left corner at device
    /// pixel (x, y), over everything painted so far this frame (the dnd drag image).
    pub fn draw_image(&mut self, img: &ImageData, x: f64, y: f64) {
        let (x, y) = (x.round(), y.round());
        let (fw, fh) = (self.w as i64, self.h as i64);
        arena::outside(|| match &mut self.backend {
            Backend::Gpu(g) => g.frame.scene.draw_image(ImageBrushRef { image: img, sampler: Default::default() }, Affine::translate((x, y))),
            Backend::Scene(s) => s.draw_image(ImageBrushRef { image: img, sampler: Default::default() }, Affine::translate((x, y))),
            Backend::Cpu(_) => {
                let (iw, d) = (img.width as i64, img.data.data());
                for row in 0..img.height as i64 {
                    let fy = y as i64 + row;
                    if fy < 0 || fy >= fh {
                        continue;
                    }
                    for col in 0..iw {
                        let fx = x as i64 + col;
                        if fx < 0 || fx >= fw {
                            continue;
                        }
                        let p = &d[((row * iw + col) * 4) as usize..][..4];
                        let keep = 255 - p[3] as u32;
                        let dst = &mut self.frame[(fy * fw + fx) as usize];
                        let ch = |shift: u32, c: u8| (((*dst >> shift) & 255) * keep / 255 + c as u32).min(255) << shift;
                        *dst = ch(16, p[0]) | ch(8, p[1]) | ch(0, p[2]);
                    }
                }
            }
        })
    }

    /// Show the frame. GPU surface: presents and returns None. CPU and GPU readback: returns
    /// the 0RGB frame (w * h) for the caller to show (e.g. minifb `update_with_buffer`).
    pub fn present(&mut self) -> Option<&[u32]> {
        let t0 = std::time::Instant::now();
        let (w, h) = (self.w, self.h);
        let shown = arena::outside(|| match &mut self.backend {
            Backend::Gpu(g) => {
                g.painted.clear();
                match &mut g.link {
                    Link::Inline(r) => {
                        (g.frame.w, g.frame.h) = (w, h);
                        let shown = r.frame(&mut g.frame, &mut self.frame);
                        self.render_last = g.frame.times;
                        shown
                    }
                    Link::Thread(t) => {
                        // Hand the frame over and paint the next one into a frame the render
                        // thread is done with (its allocations are reused).
                        let back = t.recycled();
                        if let Some(b) = &back {
                            self.render_last = b.times;
                        }
                        let mut f = std::mem::replace(&mut g.frame, back.unwrap_or_else(Frame::new));
                        (f.w, f.h) = (w, h);
                        if !t.send(f) {
                            eprintln!("render: the render thread is gone");
                        }
                        false
                    }
                }
            }
            Backend::Cpu(_) => true,
            Backend::Scene(s) => {
                s.reset();
                false
            }
        });
        self.stats.raster += t0.elapsed().as_secs_f64() * 1e3;
        self.last = std::mem::take(&mut self.stats);
        self.mirror.get_mut().end_frame();
        let fx = self.fx.get_mut();
        fx.end_frame();
        // SARKO_FX_CACHE=0 (A/B): forget every filtered image each frame.
        if std::env::var_os("SARKO_FX_CACHE").is_some_and(|v| v == "0") {
            *fx = Default::default();
        }
        shown.then_some(&self.frame[..])
    }
}

/// Creates the window surface on an instance (Renderer::new); None means offscreen.
/// Backends to try and their options, in the renderer's order (D3D12 with DXC first): for
/// WebGPU devices opened without a GPU renderer (src/gpu/device.rs).
pub(crate) fn instance_order() -> Vec<(wgpu::Backends, wgpu::BackendOptions)> {
    let dxc = Gpu::dxc();
    Gpu::backends(dxc.is_some()).into_iter().map(|b| (b, Gpu::backend_options(&dxc))).collect()
}

type SurfaceFn<'a> = dyn Fn(&wgpu::Instance) -> Result<wgpu::Surface<'static>, String> + 'a;

impl Gpu {
    /// Backends to try, in order, one Instance each. An all-backends Instance also loads the
    /// DX12 and GL drivers (+24 MB private, +2.7 s startup on the GTX 1070).
    /// `WGPU_BACKEND` overrides.
    fn backends(dxc: bool) -> Vec<wgpu::Backends> {
        if let Some(b) = wgpu::Backends::from_env() {
            return vec![b];
        }
        // D3D12 first on Windows, as Chrome and Firefox render through D3D: GPU vendors test
        // their D3D drivers far more (Intel's Vulkan driver crashes on UHD Graphics, see
        // GpuGuard in bin/browser.rs). But only with DXC: D3D12 through FXC is wrong and slow
        // (`dxc`), so without it Vulkan goes first, except on Intel (skipped in `open`).
        match (cfg!(windows), dxc) {
            (true, true) => vec![wgpu::Backends::DX12, wgpu::Backends::VULKAN, wgpu::Backends::GL],
            (true, false) => vec![wgpu::Backends::VULKAN, wgpu::Backends::DX12, wgpu::Backends::GL],
            _ => vec![wgpu::Backends::all()],
        }
    }

    /// DXC for D3D12 shaders. Without it wgpu uses FXC, which takes ~9 s to compile vello's
    /// shaders on a GTX 1070 (DXC 0.6 s, Vulkan 0.5 s) and miscompiles vello's fine shader: its
    /// optimizer folds the bilinear (Medium) and bicubic (High) image weights to constants, so
    /// every scaled image and canvas was drawn nearest-neighbour or blank
    /// (tasks/render-quality.md). An explicit path, never the DLL search order (no
    /// dxcompiler.dll from the cwd or PATH): beside the exe if present (dev override), else the
    /// copy compiled into the exe (build.rs, `sarko_dxc`), written once to the data folder so
    /// the download stays one file. wgpu's static-dxc would avoid the file but needs ATL
    /// (atls.lib), which VS Build Tools lack. `WGPU_DX12_COMPILER` overrides (None here:
    /// from_env_or_default picks it up).
    fn dxc() -> Option<wgpu::Dx12Compiler> {
        static PATH: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        if !cfg!(windows) || wgpu::Dx12Compiler::from_env().is_some() {
            return None;
        }
        // Outside: WebGPU device creation (gpu/device.rs) may run from page code in a tab arena.
        let p = PATH.get_or_init(|| arena::outside(Self::dxc_file)).clone()?;
        Some(wgpu::Dx12Compiler::DynamicDxc { dxc_path: p })
    }

    fn dxc_file() -> Option<String> {
        let beside = std::env::current_exe().ok()?.with_file_name("dxcompiler.dll");
        if beside.is_file() {
            return Some(beside.to_string_lossy().into_owned());
        }
        #[cfg(sarko_dxc)]
        {
            static DLL: &[u8] = include_bytes!(env!("SARKO_DXC_DLL"));
            // One folder per DLL build (its length), so an upgrade never loads a stale copy
            // and a running process never has its DLL replaced underneath it.
            let dir = crate::engine::data_dir().join(format!("dxc-{}", DLL.len()));
            let path = dir.join("dxcompiler.dll");
            if std::fs::metadata(&path).is_ok_and(|m| m.len() == DLL.len() as u64) {
                return Some(path.to_string_lossy().into_owned());
            }
            let tmp = dir.join(format!("dxcompiler.{}.tmp", std::process::id()));
            let ok = std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&tmp, DLL).is_ok() && (std::fs::rename(&tmp, &path).is_ok() || path.is_file());
            let _ = std::fs::remove_file(&tmp);
            return ok.then(|| path.to_string_lossy().into_owned());
        }
        #[allow(unreachable_code)]
        None
    }

    fn backend_options(dxc: &Option<wgpu::Dx12Compiler>) -> wgpu::BackendOptions {
        let mut o = wgpu::BackendOptions::from_env_or_default();
        if let Some(c) = dxc {
            o.dx12.shader_compiler = c.clone();
        }
        o
    }

    fn open(w: u32, h: u32, surface: Option<&SurfaceFn>, readback: bool) -> Result<Box<Gpu>, String> {
        let t0 = std::time::Instant::now();
        let mut err = String::from("no adapter");
        let dxc = Self::dxc();
        let order = Self::backends(dxc.is_some());
        for (k, &backends) in order.iter().enumerate() {
            let backend_options = Self::backend_options(&dxc);
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                display: None,
                backends,
                flags: wgpu::InstanceFlags::from_build_config().with_env(),
                memory_budget_thresholds: Default::default(),
                backend_options,
            });
            trace("instance", t0);
            let surf = match surface.map(|f| f(&instance)).transpose() {
                Ok(s) => s,
                Err(e) => {
                    err = e;
                    continue;
                }
            };
            let Ok(adapter) = pollster::block_on(wgpu::util::initialize_adapter_from_env_or_default(&instance, surf.as_ref())) else {
                continue;
            };
            // Vulkan first only stands in for D3D12 without DXC: not on Intel (see `backends`).
            if backends == wgpu::Backends::VULKAN && k == 0 && order.len() > 1 && adapter.get_info().vendor == 0x8086 {
                continue;
            }
            let desc = wgpu::DeviceDescriptor {
                label: None,
                // What vello::util::RenderContext asks for.
                // Timestamps: the frame's GPU time (render_guard.rs) where supported.
                required_features: adapter.features() & (wgpu::Features::CLEAR_TEXTURE | wgpu::Features::PIPELINE_CACHE | wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS),
                required_limits: wgpu::Limits::default(),
                // The default (Performance) reserves 128-256 MB device blocks; on the GTX 1070
                // (Vulkan, WDDM) reserved GPU memory is charged to the process: -270 MB private.
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                ..Default::default()
            };
            let (device, queue) = match pollster::block_on(adapter.request_device(&desc)) {
                Ok(d) => d,
                Err(e) => {
                    err = e.to_string();
                    continue;
                }
            };
            trace("adapter + device", t0);
            let target = match surf {
                Some(s) => Target::surface(s, &adapter, &device, w, h)?,
                None => Target::offscreen(&device, w, h, readback),
            };
            let opts = vello::RendererOptions {
                use_cpu: false,
                antialiasing_support: if crate::render_guard::aa_from_env() == vello::AaConfig::Area { vello::AaSupport::area_only() } else { vello::AaSupport::all() },
                num_init_threads: None,
                pipeline_cache: None,
            };
            let mut vello = vello::Renderer::new(&device, opts).map_err(|e| e.to_string())?;
            // Start the bump-allocated buffers small (vendor/vello patch); present() grows them
            // on overflow. Upstream's fixed sizes are ~165 MB. SARKO_VELLO_SIZES=fixed: upstream;
            // =tiny: start so small that first frames overflow (tests render_guard.rs).
            let sizes = std::env::var("SARKO_VELLO_SIZES").unwrap_or_default();
            if sizes != "fixed" {
                let k = if sizes == "tiny" { 64 } else { 1 << 16 };
                vello.dynamic_sizes = Some(vello::low_level::vello_encoding::BumpAllocators { failed: 0, binning: k, ptcl: 8 * k, tile: k, seg_counts: k, segments: k, blend: k, lines: k });
            }
            trace("vello pipelines", t0);
            let info = adapter.get_info();
            let mode = if matches!(target, Target::Surface { .. }) { "" } else { " (offscreen)" };
            let name = format!("gpu: {} [{:?}]{mode}", info.name, info.backend);
            let surface = matches!(target, Target::Surface { .. });
            crate::gpu::share(&instance, &adapter, &device, &queue); // gpu-apis: WebGPU on this device
            let r = GpuRender::new(device.clone(), queue, target, vello, w, h);
            let fx = r.fx.is_some();
            // Readback needs the pixels when present() returns: inline. Otherwise the render
            // side runs on its own thread (render_gpu.rs); SARKO_RENDER_THREAD=0: inline (A/B).
            let thread = (surface || !readback) && std::env::var("SARKO_RENDER_THREAD").as_deref() != Ok("0");
            let link = if thread { Link::Thread(RenderThread::spawn(r)) } else { Link::Inline(Box::new(r)) };
            return Ok(Box::new(Gpu { frame: Frame::new(), painted: Vec::new(), fx, readback, layers_on: std::env::var("SARKO_LAYERS").as_deref() != Ok("0"), layer_state: Default::default(), name, device, link }));
        }
        Err(err)
    }
}

/// `SARKO_RENDER_TRACE=1`: print elapsed time and process memory after a GPU init stage.
/// SARKO_RENDER_TRACE is set.
pub(crate) fn trace_on() -> bool {
    std::env::var_os("SARKO_RENDER_TRACE").is_some()
}

pub fn trace(stage: &str, t0: std::time::Instant) {
    if std::env::var_os("SARKO_RENDER_TRACE").is_none() {
        return;
    }
    let (private, ws) = process_memory();
    eprintln!("render: {stage:<22} {:6.0} ms  private {:6.1} MB  ws {:6.1} MB", t0.elapsed().as_secs_f64() * 1e3, private as f64 / 1048576.0, ws as f64 / 1048576.0);
}

/// (private bytes, working set) of this process.
#[cfg(windows)]
pub fn process_memory() -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: c is a correctly sized PROCESS_MEMORY_COUNTERS_EX; the pseudo handle needs no close.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb) };
    (c.PrivateUsage, c.WorkingSetSize)
}

#[cfg(not(windows))]
pub fn process_memory() -> (usize, usize) {
    (0, 0)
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
