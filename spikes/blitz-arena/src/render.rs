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
use crate::render_gpu::{Frame, GpuRender, RenderThread};
pub use crate::render_gpu::RenderTimes;
use crate::render_mirror::Outside;
use crate::render_layers;
use anyrender::{ImageRenderer, PaintScene};
use anyrender_vello::VelloScenePainter;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::BaseDocument;
use vello::kurbo::{Affine, Rect};
use vello::peniko::{Color, Fill};
use vello::wgpu;
use wgpu::rwh::{HasDisplayHandle, HasWindowHandle};

#[cfg_attr(not(windows), path = "render/dcomp_stub.rs")]
pub(crate) mod dcomp;
mod device;
pub(crate) mod anim_layer;
pub mod video;
#[cfg(windows)]
pub(crate) mod video_share;
pub(crate) mod scroll;
#[cfg(test)]
mod scroll_check;
#[cfg(test)]
mod tab_check;
pub use device::{instance_order, GpuDevice, PendingGpu};
mod drag;
mod stats;
pub(crate) use stats::trace_on;
pub use stats::{FrameStats, process_memory, stats_line, trace};
mod last;
mod remote;
pub use last::LastState;

/// Which backend `Renderer::offscreen` should build (benchmarks and the minifb fallback).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Want {
    Cpu,
    /// GPU raster, read back into `present()`'s frame.
    Gpu,
    /// GPU raster without readback (`present()` waits for the GPU, returns None).
    GpuNoReadback,
}

/// The recorder paints pages as layers (SARKO_LAYERS=0, SARKO_GPU_FX=0: as one scene, A/B).
static PAGE_LAYERS: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| crate::render_fx::on() && std::env::var("SARKO_LAYERS").as_deref() != Ok("0"));

/// Compositor animation (render/anim_layer.rs); SARKO_ANIM_LAYER=0 turns it off (A/B).
static ANIM_LAYER: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var("SARKO_ANIM_LAYER").as_deref() != Ok("0"));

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
    /// The frame being painted is a partial repaint (`paint_document_partial`): present() keeps
    /// the Mirror's images the culled paint did not draw.
    partial_frame: bool,
    /// Partial repaints so far (tests, diagnostics).
    pub partial_frames: u64,
    /// Of those, composited animation frames (render/anim_layer.rs).
    pub composited_frames: u64,
    /// The element of the last composited frame, until the browser takes it (anim/throttle.rs).
    pub motion: Option<crate::anim::throttle::Motion>,
    /// Last frames of hibernated tabs (render/last.rs).
    kept: Vec<last::Last>,
    /// The recorder's frame cut at its videos (render/remote.rs).
    video_cut: Option<(vello::Scene, Vec<crate::ipc::scene::Over>)>,
    /// The recorder's filter regions, new ones and cached ones drawn again (`take_filters`).
    filters: (Vec<crate::render_fx::FxJob>, Vec<u64>),
    /// The recorder's page as layers, with its place in the window (render/remote.rs `take_page`).
    page: Option<(render_layers::LayerFrame, (u32, u32))>,
    page_state: render_layers::State,
    /// The recorder's composited animation frame (`take_anim`), and the page region and rectangle
    /// of the last one.
    anim: Option<anim_layer::AnimFrame>,
    anim_last: Option<((u32, u32, u32, u32), (u32, u32, u32, u32))>,
}

enum Backend {
    Gpu(Box<Gpu>),
    Cpu(Cpu),
    /// Process mode: only records the vello scene (no device); the broker rasters it on its GPU
    /// (ipc/scene.rs, tasks/process2.md), which also runs the filters and holds the retained layers.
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
    /// Compositor animation (SARKO_ANIM_LAYER=0 off), and the content region and rectangle of
    /// the last composited frame.
    anim_on: bool,
    anim_rect: Option<((u32, u32, u32, u32), (u32, u32, u32, u32))>,
    name: String,
    /// For gpu_report (wgpu devices are shared handles).
    device: wgpu::Device,
    link: Link,
    /// The tab being painted (`set_tab`), and whether the last presented frame showed another.
    tab: u64,
    switched: bool,
    /// For the next presented frame (`set_scroll_page`).
    scroll_page: Option<Result<crate::offthread::Page, &'static str>>,
}

enum Link {
    Inline(Box<GpuRender>),
    Thread(RenderThread),
}

impl Link {
    /// The render side shows nothing until a whole frame comes (render_guard.rs).
    fn poisoned(&self) -> bool {
        match self {
            Link::Inline(r) => r.guard.poisoned(),
            Link::Thread(t) => t.poisoned(),
        }
    }
}

struct Cpu {
    /// One persistent vello_cpu renderer per region size (chrome, content). Building one per
    /// frame, as `render_to_buffer` does, costs a full RenderContext + pixmap every frame.
    by_size: Vec<((u32, u32), VelloCpuImageRenderer)>,
    /// Rastered chrome documents by (content key, device size): paint_chrome_document.
    chrome: Vec<((u64, u32, u32), Vec<u8>)>,
    rgba: Vec<u8>,
    glyph_cache: bool,
    /// Painting a popup: no white base, blended over the frame.
    overlay: bool,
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
            let hwnd = window.window_handle().ok().and_then(|h| device::dcomp_hwnd(h.as_raw()));
            match Gpu::open(w, h, Some(&surface), hwnd, false) {
                Ok(g) => Self::with(Backend::Gpu(g), w, h),
                Err(e) => {
                    log::warn!(target: "render", "no GPU window surface ({e}); using offscreen GPU + readback");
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
                match Gpu::open(w, h, None, None, want == Want::Gpu) {
                    Ok(g) => return Self::with(Backend::Gpu(g), w, h),
                    Err(e) => log::warn!(target: "render", "no GPU ({e}); using vello_cpu"),
                }
            }
            // vello_cpu's glyph atlas (experimental upstream; pixel-identical here, ~30% faster).
            // Safe across tabs because Mirror gives each font one stable, process-local blob id.
            let glyph_cache = std::env::var("SARKO_GLYPH_CACHE").map_or(true, |v| v != "0");
            Self::with(Backend::Cpu(Cpu { by_size: Vec::new(), chrome: Vec::new(), rgba: Vec::new(), glyph_cache, overlay: false }), w, h)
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

    fn with(backend: Backend, w: u32, h: u32) -> Self {
        let name = match &backend {
            // Leaked once per Renderer so backend() can return &'static str.
            Backend::Gpu(g) => Box::leak(g.name.clone().into_boxed_str()),
            Backend::Cpu(_) if cfg!(feature = "mt") => "cpu (vello_cpu, multithreaded)",
            Backend::Cpu(_) => "cpu (vello_cpu)",
            Backend::Scene(_) => "scene (rastered by the broker)",
        };
        let mut r = Renderer { stats: FrameStats::default(), last: FrameStats::default(), render_last: RenderTimes::default(), backend, mirror: Default::default(), fx: Default::default(), frame: Vec::new(), w, h, scale: 1.0, name, partial_frame: false, partial_frames: 0, composited_frames: 0, motion: None, kept: Vec::new(), video_cut: None, filters: Default::default(), page: None, page_state: Default::default(), anim: None, anim_last: None };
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
            Backend::Gpu(g) => {
                let repaint = match &mut g.link {
                    Link::Inline(r) => arena::outside(|| r.take_repaint()),
                    Link::Thread(t) => t.take_repaint(),
                };
                if repaint {
                    // An overflowed render may sit in an item texture or a filtered image.
                    g.layer_state.reset();
                    *self.fx.get_mut() = Default::default();
                }
                repaint
            }
            Backend::Cpu(_) | Backend::Scene(_) => false,
        }
    }

    /// A frame was hidden and the caller may not have asked (`take_repaint`): paint everything.
    /// True if so.
    fn forget_failed(&mut self) -> bool {
        let Backend::Gpu(g) = &mut self.backend else { return false };
        if !g.link.poisoned() {
            return false;
        }
        g.layer_state.reset();
        *self.fx.get_mut() = Default::default();
        true
    }

    /// The tab (or view) whose page the frame being painted shows; call before painting it.
    /// Nothing of another tab's page is kept for it.
    pub fn set_tab(&mut self, tab: u64) {
        if let Backend::Gpu(g) = &mut self.backend
            && std::mem::replace(&mut g.tab, tab) != tab
        {
            g.layer_state.reset();
            g.anim_rect = None;
            g.switched = true;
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

    /// Release render memory that is cheap to rebuild, for a minimized window: pooled filter
    /// textures on the GPU, the CPU renderer's per-size pixmaps. The next frame rebuilds them;
    /// the caller repaints on restore.
    pub fn trim(&mut self) {
        arena::outside(|| {
            match &mut self.backend {
                Backend::Gpu(g) => {
                    match &mut g.link {
                        Link::Inline(r) => r.trim(),
                        Link::Thread(t) => t.trim(),
                    }
                }
                Backend::Cpu(c) => {
                    c.by_size.clear();
                    c.rgba = Vec::new();
                }
                Backend::Scene(_) => {}
            }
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
        self.forget_failed();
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
                    let jobs = std::mem::take(&mut g.frame.jobs);
                    if g.frame.layers.take().is_some() {
                        g.layer_state.reset(); // its items never reach the render side
                    }
                    g.frame.clear();
                    g.frame.jobs = jobs;
                    g.painted.clear();
                }
                g.painted.push((x, y, w, h));
                g.anim_rect = None;
                let clip = Rect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64);
                // Media frames are painted inside paint_scene via blitz_paint::EXTERNAL_CONTENT.
                if g.fx {
                    // The page (the frame's first large region) as retained layers
                    // (render_layers.rs); anything else, or a page that cannot be layered this
                    // frame, as part of the frame's scene with filter regions as jobs.
                    let layered = g.layers_on
                        && h >= render_layers::MIN_HEIGHT
                        && g.frame.layers.is_none()
                        && match render_layers::paint(&mut g.layer_state, doc, scale, (w, h), &self.mirror, &self.fx, &mut g.frame.keeps, &mut g.frame.jobs, false) {
                            Some(lf) => {
                                g.frame.list.page((x, y, w, h));
                                g.frame.layers = Some(lf);
                                true
                            }
                            None => false,
                        };
                    if !layered {
                        let Frame { list, jobs, keeps, .. } = &mut g.frame;
                        let mut vp = VelloScenePainter::new(list.scene((x, y, w, h)));
                        let mut p = Outside { inner: &mut vp, mirror: &self.mirror };
                        p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
                        render_layers::with_filter_jobs(&self.mirror, jobs, keeps, || blitz_paint::paint_scene_cached(&mut p, doc, scale, w, h, x, y, &self.fx));
                        p.pop_layer();
                    }
                } else {
                    let mut vp = VelloScenePainter::new(g.frame.list.scene((x, y, w, h)));
                    let mut p = Outside { inner: &mut vp, mirror: &self.mirror };
                    p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
                    blitz_paint::paint_scene_cached(&mut p, doc, scale, w, h, x, y, &self.fx);
                    p.pop_layer();
                }
            }
            Backend::Scene(scene) => {
                if self.page.take().is_some() {
                    self.page_state.reset(); // never sent
                }
                (self.anim, self.anim_last) = (None, None);
                if *PAGE_LAYERS && h >= render_layers::MIN_HEIGHT {
                    let (jobs, keeps) = &mut self.filters;
                    self.page = render_layers::paint(&mut self.page_state, doc, scale, (w, h), &self.mirror, &self.fx, keeps, jobs, true).map(|p| (p, (x, y)));
                    if self.page.is_some() {
                        return;
                    }
                }
                let clip = Rect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64);
                let video_cut = &mut self.video_cut;
                let mut paint = || {
                    if crate::media::cuts_videos() {
                        let (base, overs) = render_layers::video_parts(&self.mirror, |p| {
                            p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
                            blitz_paint::paint_scene_cached(p, doc, scale, w, h, x, y, &self.fx);
                            p.pop_layer();
                        });
                        scene.append(&base, None);
                        *video_cut = (!overs.is_empty()).then(|| (std::mem::take(scene), overs));
                    } else {
                        let mut vp = VelloScenePainter::new(scene);
                        let mut p = Outside { inner: &mut vp, mirror: &self.mirror };
                        p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
                        blitz_paint::paint_scene_cached(&mut p, doc, scale, w, h, x, y, &self.fx);
                        p.pop_layer();
                    }
                };
                if crate::render_fx::on() {
                    render_layers::with_filter_jobs(&self.mirror, &mut self.filters.0, &mut self.filters.1, paint);
                } else {
                    paint();
                }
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
                let (mirror, fx, overlay) = (&self.mirror, &self.fx, c.overlay);
                c.by_size[i].1.render(
                    |s| {
                        let t = std::time::Instant::now();
                        // The base is white under everything: blended here, text on a page without a
                        // background rounds once, as text over an opaque white box does.
                        if !overlay {
                            s.fill(Fill::NonZero, Affine::IDENTITY, Color::WHITE, None, &Rect::new(0.0, 0.0, w as f64, h as f64), anyrender::AntiAliasing::Disabled);
                        }
                        blitz_paint::paint_scene_cached(&mut Outside { inner: s, mirror }, doc, scale, w, h, 0, 0, fx);
                        walk = t.elapsed();
                    },
                    &mut c.rgba,
                );
                blit(&c.rgba, w, h, &mut self.frame, self.w, self.h, x, y, c.overlay);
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

    /// Paint a browser chrome document; `key` names its content. Never as retained layers: a
    /// panel over 300 device px (150% scale) took the page's layer state and was recorded and
    /// hashed command by command. On the CPU an unchanged document is blitted from its last
    /// raster: an open panel was rastered again with every content frame (tens of ms).
    pub fn paint_chrome_document(&mut self, arena: &Arena, doc: &mut BaseDocument, region: (u32, u32, u32, u32), key: u64) {
        let (x, y, w, h) = self.device(region);
        let was = match &mut self.backend {
            Backend::Gpu(g) => std::mem::replace(&mut g.layers_on, false),
            Backend::Cpu(c) => {
                if let Some((_, rgba)) = c.chrome.iter().find(|(k, _)| *k == (key, w, h)) {
                    blit(rgba, w, h, &mut self.frame, self.w, self.h, x, y, true);
                    return;
                }
                false
            }
            Backend::Scene(_) => false,
        };
        if let Backend::Cpu(c) = &mut self.backend {
            c.overlay = true; // popups keep what is under their corners and shadows
        }
        self.paint_document(arena, doc, region);
        if let Backend::Cpu(c) = &mut self.backend {
            c.overlay = false;
        }
        match &mut self.backend {
            Backend::Gpu(g) => g.layers_on = was,
            // Not with an image still decoding (a favicon): the raster would keep its gap.
            Backend::Cpu(c) if w > 0 && h > 0 && crate::imagecodec::pending() == 0 => arena::outside(|| {
                if c.chrome.len() == 8 {
                    c.chrome.remove(0);
                }
                c.chrome.push(((key, w, h), c.rgba.clone()));
            }),
            _ => {}
        }
    }

    /// Fill a region with a 0RGB colour (blank or loading tabs).
    pub fn fill(&mut self, region: (u32, u32, u32, u32), rgb: u32) {
        let (x, y, w, h) = self.device(region);
        arena::outside(|| match &mut self.backend {
            Backend::Gpu(g) => g.frame.list.solid((x, y, w, h), rgb),
            Backend::Scene(scene) => {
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

    /// The 0RGB frame `present()` last returned (CPU, GPU readback); empty elsewhere.
    pub fn pixels(&self) -> &[u32] {
        &self.frame
    }

    /// Show the frame. GPU surface: presents and returns None. CPU and GPU readback: returns
    /// the 0RGB frame (w * h) for the caller to show (e.g. minifb `update_with_buffer`).
    /// Repaint only `damage` (CSS px, viewport coordinates: where running CSS animations paint,
    /// anim/damage.rs) of the page in `region`: the elements touching it are painted (blitz-paint
    /// culled paint) and the render side replaces only that rectangle of the shown frame
    /// (render_guard.rs). False, with nothing painted, where it does not apply (CPU and scene
    /// backends, a region painted already this frame, a rectangle over half the region): paint
    /// the whole page then. The caller paints nothing else into the frame but overlays that the
    /// rectangle covers (chrome unchanged).
    pub fn paint_document_partial(&mut self, doc: &mut BaseDocument, region: (u32, u32, u32, u32), damage: [f64; 4]) -> bool {
        let (x, y, w, h) = self.device(region);
        let scale = doc.viewport().scale_f64();
        if self.forget_failed() {
            return false;
        }
        let free = match &self.backend {
            Backend::Gpu(g) => !g.switched && g.painted.is_empty(),
            Backend::Scene(s) => s.encoding().is_empty() && self.page.is_none(),
            Backend::Cpu(_) => false,
        };
        // ponytail: a partial repaint drops the video from the render thread's composite until
        // the next whole frame, so pages playing video repaint whole.
        if w == 0 || h == 0 || !free || video::any_live() {
            return false;
        }
        // Device px relative to the region, a pixel of margin, inside the region.
        let x0 = ((damage[0] * scale).floor() - 1.0).max(0.0);
        let y0 = ((damage[1] * scale).floor() - 1.0).max(0.0);
        let x1 = ((damage[2] * scale).ceil() + 1.0).min(w as f64);
        let y1 = ((damage[3] * scale).ceil() + 1.0).min(h as f64);
        if x1 <= x0 || y1 <= y0 || (x1 - x0) * (y1 - y0) * 2.0 > w as f64 * h as f64 {
            return false;
        }
        let t0 = std::time::Instant::now();
        let (cx, cy, cw, ch) = (x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32);
        // The union with the last frame's rectangle: it settles after one cycle, and the parts
        // are then painted the same every frame.
        let grown = |last: Option<((u32, u32, u32, u32), (u32, u32, u32, u32))>| {
            let dmg = (x + cx, y + cy, cw, ch);
            let Some((_, (ax, ay, aw, ah))) = last.filter(|(r, _)| *r == (x, y, w, h)) else { return dmg };
            let (l, t) = (dmg.0.min(ax), dmg.1.min(ay));
            (l, t, (dmg.0 + dmg.2).max(ax + aw) - l, (dmg.1 + dmg.3).max(ay + ah) - t)
        };
        // A page process composites nothing itself: its broker does (ipc/scene/layers.rs).
        if let Backend::Scene(_) = &self.backend {
            let Some((node, grow)) = crate::anim::damage::composited(doc).filter(|_| *ANIM_LAYER && crate::render_fx::on()) else { return false };
            let a = arena::outside(|| {
                // Filter jobs stay for the whole frame painted instead, which draws their images.
                let (jobs, keeps) = &mut self.filters;
                let a = anim_layer::paint(doc, scale, (x, y, w, h), grown(self.anim_last), node, grow * scale, &self.mirror, &self.fx, jobs, keeps)?;
                // ponytail: an element with filtered images near it goes as a whole frame.
                (jobs.is_empty() && keeps.is_empty()).then_some(a)
            });
            let Some(a) = a else { return false };
            self.anim_last = Some(((x, y, w, h), a.rect));
            self.anim = Some(arena::outside(|| a.moved((x, y), (0, 0))));
            self.partial_frame = true;
            self.partial_frames += 1;
            self.composited_frames += 1;
            return true;
        }
        let Backend::Gpu(g) = &mut self.backend else { return false };
        if g.anim_on
            && g.fx
            && let Some((node, grow)) = crate::anim::damage::composited(doc)
        {
            let composited = arena::outside(|| {
                let dmg = grown(g.anim_rect);
                let Frame { jobs, keeps, .. } = &mut g.frame;
                let a = anim_layer::paint(doc, scale, (x, y, w, h), dmg, node, grow * scale, &self.mirror, &self.fx, jobs, keeps)?;
                g.anim_rect = Some(((x, y, w, h), a.rect));
                g.painted.push((x, y, w, h));
                self.motion = Some(a.motion);
                g.frame.anim = Some(a);
                Some(())
            });
            if trace_on() {
                log::info!(target: "render", "animated node {node:?}: composited {}", composited.is_some());
            }
            if composited.is_some() {
                self.partial_frame = true;
                self.partial_frames += 1;
                self.composited_frames += 1;
                self.stats.scene += t0.elapsed().as_secs_f64() * 1e3;
                return true;
            }
        }
        g.anim_rect = None;
        arena::outside(|| {
            g.painted.push((x, y, w, h));
            let Frame { list, jobs, keeps, partial, .. } = &mut g.frame;
            *partial = Some((x + cx, y + cy, cw, ch));
            let mut vp = VelloScenePainter::new(list.scene((x, y, w, h)));
            let mut p = Outside { inner: &mut vp, mirror: &self.mirror };
            // The region's clip, as a whole-page paint has: the same pixels inside the rectangle.
            p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &Rect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64));
            let cull = Rect::new(cx as f64, cy as f64, (cx + cw) as f64, (cy + ch) as f64);
            if g.fx {
                render_layers::with_filter_jobs(&self.mirror, jobs, keeps, || blitz_paint::paint_scene_culled(&mut p, doc, scale, w, h, x, y, &self.fx, cull));
            } else {
                blitz_paint::paint_scene_culled(&mut p, doc, scale, w, h, x, y, &self.fx, cull);
            }
            p.pop_layer();
        });
        self.partial_frame = true;
        self.partial_frames += 1;
        self.stats.scene += t0.elapsed().as_secs_f64() * 1e3;
        true
    }

    /// Of the frame painted next, only `region` changes (the load line and spinners over the
    /// toolbar): the render side keeps the rest of the shown frame, so the page is not painted
    /// for them. Call before painting. False, where that does not apply: paint everything.
    pub fn only_region(&mut self, region: (u32, u32, u32, u32)) -> bool {
        if self.forget_failed() {
            return false;
        }
        let rect = self.device(region);
        let Backend::Gpu(g) = &mut self.backend else { return false };
        // A video is dropped from a partial frame's composite (paint_document_partial).
        if rect.2 == 0 || rect.3 == 0 || g.switched || !g.painted.is_empty() || video::any_live() {
            return false;
        }
        g.frame.partial = Some(rect);
        true
    }

    /// Paint pages as one scene (tests: retained layers rendered while vello's buffers were
    /// still growing keep their wrong pixels).
    pub(crate) fn without_layers(mut self) -> Self {
        if let Backend::Gpu(g) = &mut self.backend {
            g.layers_on = false;
        }
        self
    }

    /// The frame being painted is a partial repaint: only its rectangle of the content region
    /// will change (regions outside it need not be painted).
    pub fn partial_pending(&self) -> bool {
        self.partial_frame
    }

    /// The render side has its own thread, which can scroll the page alone (src/offthread.rs).
    pub fn scrolls_alone(&self) -> bool {
        matches!(&self.backend, Backend::Gpu(g) if matches!(g.link, Link::Thread(_)))
    }

    /// `present()` would not wait for the render thread. False: paint later (the render thread
    /// wakes the window when it takes the queued frame).
    pub fn frame_ready(&self) -> bool {
        match &self.backend {
            Backend::Gpu(g) => match &g.link {
                Link::Thread(t) => t.ready(),
                Link::Inline(_) => true,
            },
            Backend::Cpu(_) | Backend::Scene(_) => true,
        }
    }

    /// Whether and how the page painted this frame may be scrolled without the engine.
    pub fn set_scroll_page(&mut self, page: Result<crate::offthread::Page, &'static str>) {
        if let Backend::Gpu(g) = &mut self.backend {
            g.scroll_page = Some(page);
        }
    }

    pub fn present(&mut self) -> Option<&[u32]> {
        let t0 = std::time::Instant::now();
        let (w, h) = (self.w, self.h);
        let shown = arena::outside(|| match &mut self.backend {
            Backend::Gpu(g) => {
                g.painted.clear();
                g.frame.scroll = g.scroll_page.take();
                g.frame.press_acked = crate::press::taken();
                g.frame.tab = g.tab;
                g.switched = false;
                self.partial_frame |= g.frame.partial.is_some(); // only_region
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
                            log::error!(target: "render", "the render thread is gone");
                        }
                        false
                    }
                }
            }
            Backend::Cpu(_) => true,
            Backend::Scene(s) => {
                s.reset();
                self.video_cut = None;
                self.filters = Default::default();
                self.anim = None;
                if self.page.take().is_some() {
                    self.page_state.reset();
                }
                false
            }
        });
        self.stats.raster += t0.elapsed().as_secs_f64() * 1e3;
        self.last = std::mem::take(&mut self.stats);
        // A partial repaint drew few images: the rest are not idle (evicting them would give
        // them new ids, re-uploaded by the next whole frame).
        if !std::mem::take(&mut self.partial_frame) {
            self.mirror.get_mut().end_frame();
        }
        let fx = self.fx.get_mut();
        fx.end_frame();
        // SARKO_FX_CACHE=0 (A/B): forget every filtered image each frame.
        if std::env::var_os("SARKO_FX_CACHE").is_some_and(|v| v == "0") {
            *fx = Default::default();
        }
        shown.then_some(&self.frame[..])
    }
}

/// Limits of the renderer's device (shared with WebGPU, gpu/device.rs): WebGPU's defaults
/// with a 64k-descriptor view heap. wgpu sizes D3D12's shader-visible CBV/SRV/UAV heap (and
/// its CPU copy) by `max_non_sampler_bindings`, default 1M; a native-only limit pages cannot
/// request or see. vello binds a few dozen descriptors per frame.
pub fn color_bytes(adapter: &wgpu::Adapter) -> u32 {
    adapter.limits().max_color_attachment_bytes_per_sample.min(64)
}

pub fn device_limits() -> wgpu::Limits {
    // Sixteen vertex buffers: WebGL has an array per attribute (Metal's older families have 8).
    wgpu::Limits { max_non_sampler_bindings: 1 << 16, max_vertex_buffers: if cfg!(target_os = "macos") { 8 } else { 16 }, ..wgpu::Limits::default() }
}

/// Suballocation blocks of the renderer's device (and WebGPU devices): `MemoryUsage`, but
/// device blocks from 4 MB instead of 8. The default (Performance) reserves 128-256 MB blocks;
/// on WDDM reserved GPU memory is charged to the process. At most 16 MB: a texture that size gets
/// its own, where two of 22 MB (2048 x 2048 with mips) left a third of a 64 MB block empty.
pub fn memory_hints() -> wgpu::MemoryHints {
    const MB: u64 = 1 << 20;
    wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: 4 * MB..16 * MB }
}

/// Copy a premultiplied RGBA region onto the 0RGB frame at (x, y), composited over white.
#[allow(clippy::too_many_arguments)]
/// `over`: blend onto what the frame holds (premultiplied) instead of onto white.
#[allow(clippy::too_many_arguments)]
fn blit(rgba: &[u8], w: u32, h: u32, frame: &mut [u32], fw: u32, fh: u32, x: u32, y: u32, over: bool) {
    let cols = w.min(fw.saturating_sub(x)) as usize;
    for row in 0..h.min(fh.saturating_sub(y)) as usize {
        let src = &rgba[row * w as usize * 4..][..cols * 4];
        let dst = &mut frame[(y as usize + row) * fw as usize + x as usize..][..cols];
        for (px, c) in dst.iter_mut().zip(src.chunks_exact(4)) {
            let bg = 255 - c[3] as u32;
            let under = if over { *px } else { 0x00ff_ffff };
            let mix = |src: u8, shift: u32| (src as u32 + ((under >> shift) & 255) * bg / 255).min(255) << shift;
            *px = mix(c[0], 16) | mix(c[1], 8) | mix(c[2], 0);
        }
    }
}
