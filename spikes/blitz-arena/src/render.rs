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
pub(crate) use crate::render_mirror::{Mirror, replay_outside};
use crate::render_mirror::Outside;
use anyrender::{ImageRenderer, PaintScene};
use anyrender_vello::VelloScenePainter;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::BaseDocument;
use vello::kurbo::{Affine, Rect};
use vello::peniko::{Color, Fill};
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
}

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    target: Target,
    vello: vello::Renderer,
    scene: vello::Scene,
    name: String,
    /// CSS filters on the GPU (render_fx.rs); SARKO_GPU_FX=0 keeps them on the CPU (A/B).
    fx: Option<crate::render_fx::GpuFx>,
    /// vello renders are submitted without waiting; frames that overflowed are not shown
    /// (render_guard.rs).
    guard: crate::render_guard::FrameGuard,
    /// The last frame that rendered without overflow: what the surface / readback shows.
    shown: wgpu::TextureView,
    /// Offscreen without readback (bench): submissions in flight, bounded like a swapchain.
    in_flight: std::collections::VecDeque<wgpu::SubmissionIndex>,
    /// A frame was not shown (overflow found while waiting for a readback): repaint.
    repaint: bool,
    /// Regions painted into `scene` since the last present.
    painted: Vec<(u32, u32, u32, u32)>,
}

enum Target {
    /// vello renders with compute into `view`, which is then blitted onto the swapchain image.
    Surface { surface: wgpu::Surface<'static>, config: wgpu::SurfaceConfiguration, view: wgpu::TextureView, blitter: wgpu::util::TextureBlitter },
    Offscreen { view: wgpu::TextureView, readback: Option<wgpu::Buffer> },
}

impl Target {
    fn surface(surface: wgpu::Surface<'static>, adapter: &wgpu::Adapter, device: &wgpu::Device, w: u32, h: u32) -> Result<Target, String> {
        let format = surface
            .get_capabilities(adapter)
            .formats
            .into_iter()
            .find(|f| matches!(f, wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm))
            .ok_or("no Rgba8Unorm/Bgra8Unorm surface format")?;
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: w,
            height: h,
            present_mode: wgpu::PresentMode::AutoVsync,
            color_space: wgpu::SurfaceColorSpace::Auto,
            desired_maximum_frame_latency: 2,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
        };
        surface.configure(device, &config);
        let view = target_view(device, w, h, wgpu::TextureUsages::TEXTURE_BINDING);
        Ok(Target::Surface { surface, config, view, blitter: wgpu::util::TextureBlitter::new(device, format) })
    }

    fn offscreen(device: &wgpu::Device, w: u32, h: u32, readback: bool) -> Target {
        let readback = readback.then(|| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sarko readback"),
                size: (w * 4).next_multiple_of(256) as u64 * h as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        Target::Offscreen { view: target_view(device, w, h, wgpu::TextureUsages::TEXTURE_BINDING), readback }
    }
}

/// An Rgba8Unorm texture vello can render into (storage binding), plus `usage`.
fn target_view(device: &wgpu::Device, w: u32, h: u32, usage: wgpu::TextureUsages) -> wgpu::TextureView {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("sarko target"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        usage: wgpu::TextureUsages::STORAGE_BINDING | usage,
        format: wgpu::TextureFormat::Rgba8Unorm,
        view_formats: &[],
    });
    tex.create_view(&Default::default())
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

    fn with(backend: Backend, w: u32, h: u32) -> Self {
        let name = match &backend {
            // Leaked once per Renderer so backend() can return &'static str.
            Backend::Gpu(g) => Box::leak(g.name.clone().into_boxed_str()),
            Backend::Cpu(_) if cfg!(feature = "mt") => "cpu (vello_cpu, multithreaded)",
            Backend::Cpu(_) => "cpu (vello_cpu)",
        };
        let mut r = Renderer { stats: FrameStats::default(), last: FrameStats::default(), backend, mirror: Default::default(), fx: Default::default(), frame: Vec::new(), w, h, scale: 1.0, name };
        r.frame = r.new_frame();
        r
    }

    /// The 0RGB frame, only where `present()` returns one (CPU, GPU readback): 3.5 MB at
    /// 1100x800 that a window surface does not need.
    fn new_frame(&self) -> Vec<u32> {
        let used = match &self.backend {
            Backend::Cpu(_) => true,
            Backend::Gpu(g) => matches!(g.target, Target::Offscreen { readback: Some(_), .. }),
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
                let Gpu { guard, device, vello, repaint, .. } = &mut **g;
                let r = guard.take_repaint(device, vello, false);
                r | std::mem::take(repaint)
            }
            Backend::Cpu(_) => false,
        }
    }

    /// GPU time of a recent frame in ms (timestamp queries, read back a frame or two late
    /// without waiting); 0 on the CPU or without timestamp support.
    pub fn gpu_ms(&self) -> f64 {
        match &self.backend {
            Backend::Gpu(g) => g.guard.gpu_ms,
            Backend::Cpu(_) => 0.0,
        }
    }

    pub fn backend(&self) -> &'static str {
        self.name
    }

    /// wgpu's GPU-allocator report (largest `top` allocations), for memory diagnostics.
    pub fn gpu_report(&self, top: usize) -> Option<String> {
        match &self.backend {
            Backend::Gpu(g) => g.device.generate_allocator_report().map(|r| format!("{r:.top$?}\nvello buffer capacities: {:?}", g.vello.dynamic_sizes)),
            Backend::Cpu(_) => None,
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
                g.resize(w, h);
            }
            self.frame = self.new_frame();
        })
    }

    /// Paint `doc` into the region (x, y, w, h) of the frame. `arena` is the tab arena that owns
    /// `doc`; style and layout must be resolved (and the scroll set) beforehand, inside it. Call
    /// once per visible document per frame, then `present()`.
    pub fn paint_document(&mut self, arena: &Arena, doc: &mut BaseDocument, region: (u32, u32, u32, u32)) {
        let (x, y, w, h) = self.device(region);
        let scale = doc.viewport().scale_f64(); // DPI x page zoom (src/chrome)
        if w == 0 || h == 0 {
            return;
        }
        let before = arena.used();
        let (t0, fx0) = (std::time::Instant::now(), blitz_paint::effects_time());
        // CPU: time inside the paint closure (the rest of render() is raster).
        let mut walk = std::time::Duration::ZERO;
        let gpu = matches!(self.backend, Backend::Gpu(_));
        arena::outside(|| match &mut self.backend {
            Backend::Gpu(g) => {
                // The same region painted again before present(): the earlier paint is stale.
                // Without this the scene grows with every unpresented paint (a probe loading for
                // 25 s reached a 400 MB scene buffer and wgpu aborted).
                if g.painted.contains(&(x, y, w, h)) {
                    g.scene.reset();
                    g.painted.clear();
                }
                g.painted.push((x, y, w, h));
                let Gpu { scene, fx, device, queue, vello, guard, .. } = &mut **g;
                let mut vp = VelloScenePainter::new(scene);
                let mut p = Outside { inner: &mut vp, mirror: &self.mirror };
                let clip = Rect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64);
                p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
                // Media frames are painted inside paint_scene via blitz_paint::EXTERNAL_CONTENT.
                match fx {
                    // Filters run on the GPU (render_fx.rs) while this document paints.
                    Some(fx) => {
                        let mut gp = crate::render_fx::Paint { fx, device, queue, vello, guard, mirror: &self.mirror };
                        blitz_paint::with_gpu_filters(&mut gp, || blitz_paint::paint_scene_cached(&mut p, doc, scale, w, h, x, y, &self.fx));
                    }
                    None => blitz_paint::paint_scene_cached(&mut p, doc, scale, w, h, x, y, &self.fx),
                }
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
        debug_assert_eq!(arena.used(), before, "painting allocated in the tab arena");
    }

    /// Fill a region with a 0RGB colour (blank or loading tabs).
    pub fn fill(&mut self, region: (u32, u32, u32, u32), rgb: u32) {
        let (x, y, w, h) = self.device(region);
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
        let t0 = std::time::Instant::now();
        let shown = arena::outside(|| match &mut self.backend {
            Backend::Gpu(g) => g.present(self.w, self.h, &mut self.frame),
            Backend::Cpu(_) => true,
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
type SurfaceFn<'a> = dyn Fn(&wgpu::Instance) -> Result<wgpu::Surface<'static>, String> + 'a;

impl Gpu {
    /// Backends to try, in order, one Instance each. An all-backends Instance also loads the
    /// DX12 and GL drivers (+24 MB private, +2.7 s startup on the GTX 1070), and DX12 there
    /// costs +330 MB and 5 s of shader compiles over Vulkan (tasks/render-memory.md).
    /// `WGPU_BACKEND` overrides.
    fn backends() -> Vec<wgpu::Backends> {
        if let Some(b) = wgpu::Backends::from_env() {
            return vec![b];
        }
        if cfg!(windows) { vec![wgpu::Backends::VULKAN, wgpu::Backends::DX12, wgpu::Backends::GL] } else { vec![wgpu::Backends::all()] }
    }

    fn open(w: u32, h: u32, surface: Option<&SurfaceFn>, readback: bool) -> Result<Box<Gpu>, String> {
        let t0 = std::time::Instant::now();
        let mut err = String::from("no adapter");
        for backends in Self::backends() {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                display: None,
                backends,
                flags: wgpu::InstanceFlags::from_build_config().with_env(),
                memory_budget_thresholds: Default::default(),
                backend_options: wgpu::BackendOptions::from_env_or_default(),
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
                antialiasing_support: vello::AaSupport::area_only(),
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
            let fx = (std::env::var("SARKO_GPU_FX").as_deref() != Ok("0")).then(|| crate::render_fx::GpuFx::new(&device));
            let guard = crate::render_guard::FrameGuard::new(&device, &queue);
            let shown = target_view(&device, w, h, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC);
            return Ok(Box::new(Gpu { device, queue, target, vello, scene: vello::Scene::new(), name, fx, guard, shown, in_flight: Default::default(), repaint: false, painted: Vec::new() }));
        }
        Err(err)
    }

    fn resize(&mut self, w: u32, h: u32) {
        self.shown = target_view(&self.device, w, h, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC);
        self.repaint = true; // the new `shown` is blank until a frame passes the guard
        match &mut self.target {
            Target::Surface { surface, config, view, .. } => {
                *view = target_view(&self.device, w, h, wgpu::TextureUsages::TEXTURE_BINDING);
                (config.width, config.height) = (w, h);
                surface.configure(&self.device, config);
            }
            Target::Offscreen { readback, .. } => {
                let rb = readback.is_some();
                self.target = Target::offscreen(&self.device, w, h, rb);
            }
        }
    }

    /// Render the recorded scene; returns true if `frame` now holds the pixels.
    fn present(&mut self, w: u32, h: u32, frame: &mut [u32]) -> bool {
        // Counters of earlier frames (never blocks): grow before this frame renders, and keep
        // ring slots free for callers that never ask take_repaint (bench, probes).
        self.repaint |= self.guard.take_repaint(&self.device, &mut self.vello, false);
        let (device, queue) = (&self.device, &self.queue);
        let params = vello::RenderParams { base_color: Color::WHITE, width: w, height: h, antialiasing_method: vello::AaConfig::Area };
        let (Target::Surface { view, .. } | Target::Offscreen { view, .. }) = &self.target;
        if std::env::var_os("SARKO_RENDER_TRACE").is_some() {
            let e = self.scene.encoding();
            eprintln!("render: scene {w}x{h}: {} paths, {} path tags, {} path data words, {} draw tags, {} draw data words, {} transforms", e.n_paths, e.path_tags.len(), e.path_data.len(), e.draw_tags.len(), e.draw_data.len(), e.transforms.len());
        }
        // No wait for the GPU here (render_guard.rs): vello's work for this frame, then the
        // guard copies it to `shown` unless it overflowed.
        let rendered = self.guard.render(&mut self.vello, device, queue, &self.scene, view, &params);
        self.scene.reset();
        self.painted.clear();
        if let Some(fx) = &mut self.fx {
            fx.end_frame(&mut self.vello);
        }
        let mut enc = device.create_command_encoder(&Default::default());
        self.guard.finish(device, &mut enc, view, &self.shown, (w, h));
        let index = queue.submit([enc.finish()]);
        self.guard.submitted();
        if rendered.is_err() {
            return false;
        }
        match &self.target {
            Target::Surface { surface, config, blitter, .. } => {
                let tex = match surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
                    wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                        surface.configure(device, config);
                        self.repaint = true;
                        return false;
                    }
                    _ => return false, // timeout / occluded: skip this frame
                };
                let mut enc = device.create_command_encoder(&Default::default());
                blitter.copy(device, &mut enc, &self.shown, &tex.texture.create_view(&Default::default()));
                queue.submit([enc.finish()]);
                queue.present(tex);
                false
            }
            Target::Offscreen { readback: None, .. } => {
                // Like a swapchain with two frames of latency: wait only for the frame before
                // the last one, so CPU and GPU overlap as they do on screen.
                self.in_flight.push_back(index);
                if self.in_flight.len() > 2
                    && let Some(old) = self.in_flight.pop_front()
                {
                    let _ = device.poll(wgpu::PollType::Wait { submission_index: Some(old), timeout: None });
                }
                false
            }
            Target::Offscreen { readback: Some(buf), .. } => {
                // Readback (probes, tests): the pixels are needed now, so wait for the counters
                // and report an overflowed frame as not shown.
                if self.guard.take_repaint(device, &mut self.vello, true) {
                    self.repaint = true;
                    return false;
                }
                let view = &self.shown;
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

/// `SARKO_RENDER_TRACE=1`: print elapsed time and process memory after a GPU init stage.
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
