//! The GPU half of the renderer (render.rs): device, vello, CSS filter jobs (render_fx.rs), the
//! overflow guard (render_guard.rs) and the window surface. It takes finished frames: the
//! vello scene the main thread painted (through the Mirror, so it holds no arena memory) and
//! the filter regions recorded during that paint.
//!
//! With a window surface (and offscreen without readback, as the bench measures it) it runs on
//! its own thread (`RenderThread`): the main thread hands a frame over and goes back to input,
//! JS and layout while vello encodes, the GPU renders and present waits for vsync. One frame is
//! in flight: handing over the next one waits until the render thread took the last. Readback
//! renderers (probes, tests) run it inline, so their pixels are ready when present() returns.
//! `SARKO_RENDER_THREAD=0` runs it inline everywhere (A/B).
//!
//! Hibernation invariants: the render thread never enters an arena and only sees outside
//! blobs (Mirror copies, pinned font-pack data, filter placeholders). Its allocations land on
//! the system heap; nothing it keeps points into an arena (invariants 2 and 4).

use crate::offthread;
use crate::render_compose::Compositor;
use crate::render_fx::{FxJob, GpuFx};
use crate::render_guard::FrameGuard;
use crate::render_layers::LayerFrame;
use crate::render_list::{self, Held, LayerList, Step};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use vello::peniko::Color;
use vello::wgpu;

#[path = "render/press_mark.rs"]
mod press_mark;

/// One painted frame for the render side.
#[derive(Default)]
pub(crate) struct Frame {
    /// The page's retained layers (render_layers.rs); the list's `Page` layer is their composite.
    pub layers: Option<LayerFrame>,
    /// What was painted, as layers in paint order (render_list.rs).
    pub list: LayerList,
    /// Filtered regions, in paint order (a later region may draw an earlier one's image).
    pub jobs: Vec<FxJob>,
    /// Blob ids of cached filtered images drawn again.
    pub keeps: Vec<u64>,
    pub w: u32,
    pub h: u32,
    /// Only this rectangle (x, y, w, h device px) of the scene is new: a partial repaint
    /// (render.rs paint_document_partial); the rest of the shown frame stays.
    pub partial: Option<(u32, u32, u32, u32)>,
    /// A composited animation frame (render/anim_layer.rs); `list` then holds only overlays.
    pub anim: Option<crate::render::anim_layer::AnimFrame>,
    /// What the engine says about scrolling this page without it (src/offthread.rs).
    pub scroll: Option<offthread::Page>,
    /// `press::taken` when this frame was handed over (src/press.rs).
    pub press_acked: u64,
    /// The tab it shows (src/blocked.rs).
    pub tab: u64,
    /// Render-side phase times of this frame (filled by `GpuRender::frame`).
    pub times: RenderTimes,
}

/// Render-side phase times of one frame, ms (SARKO_FRAME_TRACE in bin/browser.rs): filter jobs,
/// retained-layer composite, vello encode + submit of the frame scene, the wait for a surface
/// image (vsync / frame-latency back-pressure), and blit + present.
#[derive(Clone, Copy, Default, Debug)]
pub struct RenderTimes {
    pub fx: f64,
    pub compose: f64,
    pub vello: f64,
    pub acquire: f64,
    pub present: f64,
}

impl Frame {
    pub(crate) fn new() -> Frame {
        Frame { w: 1, h: 1, ..Default::default() }
    }

    /// Forget what was painted (a region painted twice before present).
    pub(crate) fn clear(&mut self) {
        self.layers = None;
        self.partial = None;
        self.anim = None;
        self.scroll = None;
        self.list.clear();
        self.jobs.clear();
        self.keeps.clear();
    }
}

pub(crate) enum Target {
    /// vello renders with compute into `view`, which is then blitted onto the swapchain image.
    Surface { surface: wgpu::Surface<'static>, config: wgpu::SurfaceConfiguration, view: wgpu::TextureView, blitter: wgpu::util::TextureBlitter },
    Offscreen { view: wgpu::TextureView, readback: Option<wgpu::Buffer> },
    /// A DirectComposition tree (render/dcomp.rs): vello renders into `view` as for `Surface`,
    /// and the changed rows of the shown frame are copied into the visuals they belong to.
    Layers { tree: Box<crate::render::dcomp::Tree>, view: wgpu::TextureView },
}

/// SARKO_FRAME_LATENCY=1|2|3 (A/B, tasks/compositor.md): frames queued ahead of the display;
/// acquiring the next image waits for vsync once that many are queued.
pub(crate) fn frame_latency() -> u32 {
    std::env::var("SARKO_FRAME_LATENCY").ok().and_then(|v| v.parse().ok()).unwrap_or(2)
}

impl Target {
    pub(crate) fn surface(surface: wgpu::Surface<'static>, adapter: &wgpu::Adapter, device: &wgpu::Device, w: u32, h: u32) -> Result<Target, String> {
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
            desired_maximum_frame_latency: frame_latency(),
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
        };
        surface.configure(device, &config);
        let view = target_view(device, w, h, wgpu::TextureUsages::TEXTURE_BINDING);
        Ok(Target::Surface { surface, config, view, blitter: wgpu::util::TextureBlitter::new(device, format) })
    }

    pub(crate) fn layers(tree: crate::render::dcomp::Tree, device: &wgpu::Device, w: u32, h: u32) -> Target {
        Target::Layers { tree: Box::new(tree), view: target_view(device, w, h, wgpu::TextureUsages::TEXTURE_BINDING) }
    }

    pub(crate) fn offscreen(device: &wgpu::Device, w: u32, h: u32, readback: bool) -> Target {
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

/// The shown frame's texture: read back and, under a press outline, written again.
fn shown_view(device: &wgpu::Device, w: u32, h: u32) -> wgpu::TextureView {
    target_view(device, w, h, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST)
}

/// An Rgba8Unorm texture vello can render into (storage binding), plus `usage`.
pub(crate) fn target_view(device: &wgpu::Device, w: u32, h: u32, usage: wgpu::TextureUsages) -> wgpu::TextureView {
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

pub(crate) struct GpuRender {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub target: Target,
    pub vello: vello::Renderer,
    /// CSS filters on the GPU (render_fx.rs); SARKO_GPU_FX=0 keeps them on the CPU (A/B).
    pub fx: Option<GpuFx>,
    /// vello renders are submitted without waiting; frames that overflowed are not shown.
    pub guard: FrameGuard,
    /// Retained page layers and their composite (render_compose.rs).
    compose: Compositor,
    /// What the shown frame holds of earlier frames' layers (render_list.rs).
    held: Held,
    anim: crate::render::anim_layer::AnimLayers,
    /// A frame rendered as one scene (render_list.rs `combine`), reused.
    combined: vello::Scene,
    /// SARKO_LAYER_LIST=0: every frame as one scene (A/B).
    list_on: bool,
    /// SARKO_ANIM_SKIP=0: render partial repaints that change nothing (A/B).
    skip_on: bool,
    /// Rows above the page (render_list.rs `split`): the top visual of a DirectComposition tree.
    split: u32,
    /// The last frame that rendered without overflow: what the surface / readback shows.
    shown: wgpu::TextureView,
    /// Offscreen without readback (bench): submissions in flight, bounded like a swapchain.
    in_flight: std::collections::VecDeque<wgpu::SubmissionIndex>,
    /// A frame was not shown (overflow found while waiting for a readback, surface rebuilt).
    pub repaint: bool,
    /// On its own thread: only then can it scroll without the engine (src/offthread.rs).
    threaded: bool,
    /// The shown page, if it may be scrolled alone, and `offthread::target` as far as the
    /// smooth scroll has come.
    scrollable: Option<Scrollable>,
    smooth: f64,
    /// What is drawn over `shown` (src/press.rs, src/blocked.rs): a key of it and the pixels
    /// under it, put back before anything else is drawn there.
    marked: Option<(u64, Vec<(render_list::Rect, wgpu::Texture)>)>,
    tabs: press_mark::Tabs,
    /// `press_acked` of the shown frame.
    acked: u64,
    /// `shown` was resized and holds no frame yet: nothing is drawn over it or presented alone.
    blank: bool,
}

/// The shown frame's page, as far as scrolling it alone goes.
struct Scrollable {
    page: offthread::Page,
    /// The page region in the window, the window, the band's height, the painted rows' offset
    /// in it.
    rect: render_list::Rect,
    size: (u32, u32),
    band: u32,
    shift: i64,
    /// Solid layers over the page (the scrollbar thumb).
    fills: Vec<(render_list::Rect, u32)>,
    /// The offset now shown, device px.
    dy: i64,
}

impl Scrollable {
    /// Device px to move the painted page by for `pending` CSS px more scroll: kept inside the
    /// painted band and the page's scroll range.
    fn offset(&self, pending: f64) -> i64 {
        let p = &self.page;
        let room = self.band as i64 - self.rect.3 as i64 - self.shift;
        let css = pending.clamp((-p.scroll).min(0.0), (p.max - p.scroll).max(0.0));
        (((p.scroll + css) * p.k).round() as i64 - (p.scroll * p.k).round() as i64).clamp(-self.shift, room.max(0))
    }

    fn hint(&self) -> offthread::Hint {
        let (x, y, w, h) = (self.rect.0 as f32, self.rect.1 as f32, self.rect.2 as f32, self.rect.3 as f32);
        let dy = self.dy as f32;
        offthread::Hint { rect: [x, y, x + w, y + h], blockers: self.page.blockers.iter().map(|b| [b[0] + x, b[1] + y - dy, b[2] + x, b[3] + y - dy]).collect() }
    }
}

impl GpuRender {
    pub(crate) fn new(device: wgpu::Device, queue: wgpu::Queue, target: Target, vello: vello::Renderer, w: u32, h: u32) -> GpuRender {
        let fx = (std::env::var("SARKO_GPU_FX").as_deref() != Ok("0")).then(|| GpuFx::new(&device));
        let guard = FrameGuard::new(&device, &queue);
        let shown = shown_view(&device, w, h);
        let compose = Compositor::new(&device);
        let list_on = std::env::var("SARKO_LAYER_LIST").as_deref() != Ok("0");
        let skip_on = std::env::var("SARKO_ANIM_SKIP").as_deref() != Ok("0");
        GpuRender { device, queue, target, vello, fx, guard, compose, held: Held::default(), anim: Default::default(), combined: vello::Scene::new(), list_on, skip_on, split: 0, shown, in_flight: Default::default(), repaint: false, threaded: false, scrollable: None, smooth: offthread::target(), marked: None, tabs: Default::default(), acked: 0, blank: true }
    }

    pub(crate) fn resize(&mut self, w: u32, h: u32) {
        self.shown = shown_view(&self.device, w, h);
        self.marked = None;
        self.blank = true;
        self.repaint = true; // the new `shown` is blank until a frame passes the guard
        self.held.clear();
        self.anim.clear();
        self.scrollable = None;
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
            // The visuals are laid out by the next frame.
            Target::Layers { view, .. } => *view = target_view(&self.device, w, h, wgpu::TextureUsages::TEXTURE_BINDING),
        }
    }

    /// Release what is cheap to rebuild (window minimized): pooled filter textures, then let
    /// wgpu free them. Item textures stay: re-rendering them is the restore cost, and dropping
    /// them saved nothing measurable on top (tasks/tab-economy.md R3).
    pub(crate) fn trim(&mut self) {
        if let Some(fx) = &mut self.fx {
            fx.trim();
        }
        self.in_flight.clear();
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }

    /// Frames that pass the guard land in `v` from now on (Renderer::set_output: a canvas
    /// host's per-view texture). Clears the resize repaint: `v` keeps its pixels, and offscreen
    /// targets without readback set `repaint` nowhere else.
    pub(crate) fn set_shown(&mut self, v: &wgpu::TextureView) {
        self.shown = v.clone();
        self.marked = None;
        self.scrollable = None;
        self.held.clear(); // another view's texture
        self.anim.dirty();
        self.repaint = false;
    }

    /// Counters of earlier frames (never blocks): true if one was held back.
    pub(crate) fn take_repaint(&mut self) -> bool {
        self.overflowed(false) | std::mem::take(&mut self.repaint)
    }

    /// The guard's counters (render_guard.rs): true if a frame overflowed and was not shown.
    /// Its layers may then be missing from the shown frame although `held` lists them.
    fn overflowed(&mut self, wait: bool) -> bool {
        let r = self.guard.take_repaint(&self.device, &mut self.vello, wait);
        if r {
            self.held.clear();
            self.anim.clear();
        }
        r
    }

    /// A frame identical to the shown one: nothing to do.
    fn skipped(&self) -> bool {
        match &self.target {
            // `out` still holds the last readback.
            Target::Offscreen { readback, .. } => readback.is_some(),
            // The vsync wait of the skipped present: the main loop is paced by it while
            // only animations run, and would spin without it.
            _ => {
                std::thread::sleep(std::time::Duration::from_secs_f64(crate::vsync::period_ms() / 1e3));
                false
            }
        }
    }

    /// Render `f` (its scene is left reset for reuse); true if `out` (readback) holds the pixels.
    pub(crate) fn frame(&mut self, f: &mut Frame, out: &mut [u32]) -> bool {
        // Grow before this frame renders, and keep ring slots free for callers that never ask
        // take_repaint (bench, probes).
        self.repaint |= self.overflowed(false);
        crate::gpu::sync_overrides(&mut self.vello); // gpu-apis: WebGPU canvases (src/gpu/compose.rs)
        let (w, h) = (f.w, f.h);
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e3;
        f.times = RenderTimes::default();
        let t = std::time::Instant::now();
        let jobs = !f.jobs.is_empty(); // a filter's image may change under its id
        // Filtered regions first: the frame's scene and the layer items draw their images
        // (a filter nested in an item's filter region is a frame job, render_layers.rs).
        if let Some(fx) = &mut self.fx {
            for job in f.jobs.drain(..) {
                fx.run_job(job, &mut self.vello, &mut self.guard, &self.device, &self.queue);
            }
            for id in f.keeps.drain(..) {
                fx.keep(id);
            }
        }
        f.times.fx = ms(t);
        if let Some(rect) = f.partial
            && self.skip_on
            && f.layers.is_none()
            && self.held.repeats(&f.list, rect)
        {
            f.list.clear();
            f.partial = None;
            return self.skipped();
        }
        let marked = self.marked.is_some(); // drawn over the shown frame: that one must go
        self.unmark();
        self.keep_tab(f.tab);
        self.acked = f.press_acked;
        // Scrolled ahead of the engine (src/offthread.rs): show this frame where the page is by
        // now, if it may move alone.
        self.scrollable = None;
        let scrollable = f.scroll.take().filter(|_| self.threaded && self.list_on && f.anim.is_none() && f.partial.is_none() && !f.list.overlay).zip(f.layers.as_ref()).and_then(|(page, lf)| {
            let rect = f.list.layers.iter().find(|l| matches!(l.content, render_list::Content::Page))?.rect;
            if lf.items.iter().any(|i| matches!(i.body, crate::render_layers::Body::Backdrop { .. })) || lf.band <= rect.3 {
                return None;
            }
            let fills = f.list.layers.iter().filter_map(|l| match l.content {
                render_list::Content::Solid(rgb) if render_list::intersects(l.rect, rect) => Some((l.rect, rgb)),
                _ => None,
            }).collect();
            Some(Scrollable { page, rect, size: (w, h), band: lf.band, shift: lf.shift, fills, dy: 0 })
        });
        let scrollable = match scrollable {
            Some(mut s) => {
                self.step();
                s.dy = s.offset(self.smooth - s.page.acked);
                Some(s)
            }
            None => {
                self.smooth = offthread::target();
                None
            }
        };
        let dy = scrollable.as_ref().map_or(0, |s| s.dy);
        // Window targets only: bench and screenshots (offscreen) time and read every frame.
        let key = (self.skip_on && self.list_on && !f.list.overlay && f.partial.is_none() && f.anim.is_none() && !jobs && dy == 0 && !marked && !matches!(self.target, Target::Offscreen { .. }))
            .then(|| render_list::frame_key(&f.list, f.layers.as_ref(), f.press_acked))
            .flatten();
        if self.held.same_frame(key) {
            self.scrollable = scrollable;
            if self.threaded {
                offthread::set_hint(self.scrollable.as_ref().map(Scrollable::hint));
            }
            f.layers = None;
            f.jobs.clear();
            f.keeps.clear();
            f.list.clear();
            return self.skipped();
        }
        let t = std::time::Instant::now();
        // The page's retained layers (render_layers.rs): changed items render, the rest keep
        // their textures, and the composite is the list's `Page` layer.
        let mut layered = None;
        let page = f.layers.take().map(|lf| {
            let n = lf.items.len();
            let changed = lf.items.iter().filter(|i| !matches!(i.draw, crate::render_layers::Draw::Keep)).count();
            layered = Some((n, changed));
            let image = lf.image.clone();
            let t0 = std::time::Instant::now();
            let tex = self.fx.as_mut().and_then(|fx| self.compose.run(lf, dy, fx, &mut self.vello, &mut self.guard, &self.device, &self.queue));
            if crate::render::trace_on() {
                log::info!(target: "render", "compose {changed}/{n} items re-rendered, {:.2} ms on the render thread", t0.elapsed().as_secs_f64() * 1e3);
            }
            (image, tex)
        });
        f.times.compose = ms(t);
        let t = std::time::Instant::now();
        let mut anim = f.anim.take();
        let mut anim_rendered = Ok(());
        if let Some(a) = &anim {
            match self.anim.render(a, &mut self.vello, &mut self.guard, &self.device, &self.queue) {
                Ok(false) if self.skip_on && f.list.layers.is_empty() => {
                    self.mark();
                    return self.skipped();
                }
                Ok(_) => self.held.clear(), // `shown` changes under the held layers
                Err(e) => {
                    anim = None;
                    anim_rendered = Err(e);
                }
            }
        } else if !f.list.layers.is_empty() {
            self.anim.dirty();
        }
        f.jobs.clear();
        f.keeps.clear();
        let (device, queue) = (&self.device, &self.queue);
        let (Target::Surface { view, .. } | Target::Offscreen { view, .. } | Target::Layers { view, .. }) = &self.target;
        let page_view = page.as_ref().and_then(|(_, t)| t.as_ref()).map(|t| t.create_view(&Default::default()));
        let params = |w, h| vello::RenderParams { base_color: Color::WHITE, width: w, height: h, antialiasing_method: vello::AaConfig::Area };
        let trace = |scene: &vello::Scene, what: &str| {
            if crate::render::trace_on() {
                let e = scene.encoding();
                log::info!(target: "render", "{what} {w}x{h}, layers (items, re-rendered) {layered:?}: {} paths, {} path tags, {} path data words, {} draw tags, {} draw data words, {} transforms", e.n_paths, e.path_tags.len(), e.path_data.len(), e.draw_tags.len(), e.draw_data.len(), e.transforms.len());
            }
        };
        let mut steps = Vec::new();
        // No wait for the GPU here (render_guard.rs): vello's work for this frame, then the
        // guard writes the shown frame unless a render overflowed.
        let rendered = if let Some(a) = &anim {
            steps.push(Step::View(a.rect));
            Ok(())
        } else if anim_rendered.is_err() {
            anim_rendered
        } else if self.list_on && !f.list.overlay && f.partial.is_none() {
            // The layer list (render_list.rs): vello renders only the scene layers that changed.
            let plan = self.held.plan(&f.list, (w, h));
            if crate::render::trace_on() {
                let rects: Vec<_> = f.list.layers.iter().map(|l| l.rect).collect();
                log::info!(target: "render", "list {rects:?}: {} rendered (far {:?}), {} steps", plan.render.len(), plan.far, plan.steps.len());
            }
            steps = plan.steps;
            let scene = |i: usize| match &f.list.layers[i].content {
                render_list::Content::Scene(s) => Some(s),
                _ => None,
            };
            let one = match plan.render.as_slice() {
                [] => None,
                [i] => scene(*i),
                many => {
                    self.combined.reset();
                    for s in many.iter().filter_map(|&i| scene(i)) {
                        self.combined.append(s, None);
                    }
                    Some(&self.combined)
                }
            };
            match one {
                Some(s) => {
                    trace(s, "layer scenes");
                    let (fw, fh) = (plan.far.0.min(w), plan.far.1.min(h));
                    self.guard.render(&mut self.vello, device, queue, s, view, &params(fw, fh), crate::render_guard::Part::Frame)
                }
                None => Ok(()),
            }
        } else {
            // One scene for the whole frame, as before layer lists. A partial repaint renders
            // only up to its rectangle's far corner (fewer tiles).
            if let Some((image, Some(tex))) = &page {
                let base = wgpu::TexelCopyTextureInfoBase { texture: tex.clone(), mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All };
                self.vello.override_image(image, Some(base)); // vello copies it into its image atlas
            }
            self.combined.reset();
            f.list.combine(&mut self.combined, page.as_ref().map(|(image, _)| image));
            self.held.after_combined(&f.list, (w, h), f.partial);
            let rect = f.partial.unwrap_or((0, 0, w, h));
            steps.push(Step::View(rect));
            trace(&self.combined, "scene");
            let (rw, rh) = f.partial.map_or((w, h), |(x, y, pw, ph)| ((x + pw).min(w), (y + ph).min(h)));
            self.guard.render(&mut self.vello, device, queue, &self.combined, view, &params(rw, rh), crate::render_guard::Part::Frame)
        };
        self.scrollable = scrollable;
        if self.threaded {
            offthread::set_hint(self.scrollable.as_ref().map(Scrollable::hint));
        }
        self.split = f.list.split().unwrap_or(self.split);
        f.list.clear();
        f.partial = None;
        if let Some(fx) = &mut self.fx {
            fx.end_frame(&mut self.vello);
        }
        let ops: Vec<crate::render_guard::Op> = steps
            .iter()
            .filter_map(|s| match *s {
                Step::View(r) => Some(crate::render_guard::Op::Copy(r, view)),
                Step::Page(r) => page_view.as_ref().map(|v| crate::render_guard::Op::Over(r, v)),
                Step::Fill(r, rgb) => Some(crate::render_guard::Op::Fill(r, rgb, view)),
            })
            .collect();
        let mut enc = device.create_command_encoder(&Default::default());
        // A composite of unchanged parts with no counters outstanding cannot show an
        // overflowed render: it writes the shown frame itself, without the guard's copy,
        // counter readback and timestamps.
        let direct = anim.is_some() && !self.anim.rendered && self.guard.idle();
        if let Some(a) = &anim {
            self.anim.composite(a, &mut enc, if direct { &self.shown } else { view }, device, queue);
        }
        if !direct {
            self.guard.finish(device, queue, &mut enc, &self.shown, (w, h), &ops);
        }
        // A composited animation frame's blit rides in the same submission: acquire first.
        let mut early = None;
        if anim.is_some()
            && let Target::Surface { surface, blitter, .. } = &self.target
        {
            let t = std::time::Instant::now();
            if let wgpu::CurrentSurfaceTexture::Success(tex) | wgpu::CurrentSurfaceTexture::Suboptimal(tex) = surface.get_current_texture() {
                blitter.copy(device, &mut enc, &self.shown, &tex.texture.create_view(&Default::default()));
                early = Some(tex);
            }
            f.times.acquire = ms(t);
        }
        let index = queue.submit([enc.finish()]);
        self.guard.submitted();
        self.blank = false;
        f.times.vello = ms(t) - f.times.acquire;
        if let Some(tex) = early {
            let t = std::time::Instant::now();
            queue.present(tex);
            f.times.present = ms(t);
            crate::framelog::present();
            return false;
        }
        if let Target::Layers { tree, .. } = &mut self.target {
            let rects: Vec<_> = steps.iter().map(|s| match *s {
                Step::View(r) | Step::Page(r) | Step::Fill(r, _) => r,
            }).collect();
            tree.damage(&rects);
        }
        self.mark();
        if rendered.is_err() {
            return false;
        }
        // Readback (probes, tests): the pixels are needed now, so wait for the counters and
        // report an overflowed frame as not shown.
        if matches!(self.target, Target::Offscreen { readback: Some(_), .. }) && self.overflowed(true) {
            self.repaint = true;
            return false;
        }
        if !matches!(self.target, Target::Offscreen { .. }) {
            self.show(&mut f.times, (w, h));
            return false;
        }
        let (device, queue) = (&self.device, &self.queue);
        match &mut self.target {
            Target::Surface { .. } | Target::Layers { .. } => unreachable!("shown above"),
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
                let stride = (w * 4).next_multiple_of(256);
                let mut enc = device.create_command_encoder(&Default::default());
                enc.copy_texture_to_buffer(
                    self.shown.texture().as_image_copy(),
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
                    for (row, px_row) in out.chunks_exact_mut(w as usize).enumerate() {
                        let src = &data[row * stride as usize..][..w as usize * 4];
                        for (px, c) in px_row.iter_mut().zip(src.chunks_exact(4)) {
                            *px = (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
                        }
                    }
                }
                buf.unmap();
                true
            }
        }
    }

    /// Put the shown frame on screen (window targets).
    fn show(&mut self, times: &mut RenderTimes, (w, h): (u32, u32)) {
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e3;
        let (device, queue) = (&self.device, &self.queue);
        match &mut self.target {
            Target::Surface { surface, config, blitter, .. } => {
                let t = std::time::Instant::now();
                let tex = match surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
                    wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                        surface.configure(device, config);
                        self.repaint = true;
                        self.held.clear();
                        return;
                    }
                    _ => {
                        self.held.clear(); // not on screen: a repeat must not be skipped
                        return; // timeout / occluded: skip this frame
                    }
                };
                times.acquire = ms(t);
                let t = std::time::Instant::now();
                let mut enc = device.create_command_encoder(&Default::default());
                blitter.copy(device, &mut enc, &self.shown, &tex.texture.create_view(&Default::default()));
                queue.submit([enc.finish()]);
                queue.present(tex);
                times.present = ms(t);
                crate::framelog::present(); // quality gates: frames that reached the window
            }
            Target::Layers { tree, .. } => {
                if let Err(e) = tree.layout(device, (w, h), self.split) {
                    log::warn!(target: "render", "DirectComposition layout: {e}");
                }
                match tree.present(device, queue, self.shown.texture()) {
                    Some((acquire, present, any)) => {
                        (times.acquire, times.present) = (acquire, present);
                        if any {
                            crate::framelog::present(); // quality gates: frames that reached the window
                        } else {
                            self.held.clear(); // nothing shown: a repeat must not be skipped
                        }
                    }
                    None => self.repaint = true,
                }
            }
            Target::Offscreen { .. } => {}
        }
    }

    /// One more step of the smooth scroll towards what the wheel asked for.
    fn step(&mut self) {
        let left = offthread::target() - self.smooth;
        self.smooth += if left.abs() < 4.0 { left } else { (left / 3.0).round() };
    }

    /// The wheel is ahead of what is shown.
    fn scrolling(&self) -> bool {
        self.scrollable.is_some() && self.smooth != offthread::target()
    }

    /// Redraw the shown page further scrolled, without a new frame from the engine: the layers
    /// composite at another offset, over the page region. Present paces it.
    fn scroll_tick(&mut self) {
        let Some(mut s) = self.scrollable.take() else { return };
        self.step();
        self.unmark();
        let dy = s.offset(self.smooth - s.page.acked);
        if dy != s.dy
            && let Some(page) = self.fx.as_ref().and_then(|fx| self.compose.record(dy, fx, &mut self.guard, &self.device, &self.queue))
        {
            s.dy = dy;
            self.held.moved();
            let view = page.create_view(&Default::default());
            let mut ops = vec![crate::render_guard::Op::Over(s.rect, &view)];
            ops.extend(s.fills.iter().map(|&(r, rgb)| crate::render_guard::Op::Fill(r, rgb, &view)));
            let mut enc = self.device.create_command_encoder(&Default::default());
            self.guard.finish(&self.device, &self.queue, &mut enc, &self.shown, s.size, &ops);
            self.queue.submit([enc.finish()]);
            self.guard.submitted();
            drop(ops);
            if let Target::Layers { tree, .. } = &mut self.target {
                tree.damage(&[s.rect]);
            }
            offthread::set_hint(Some(s.hint()));
            self.mark();
            self.show(&mut RenderTimes::default(), s.size);
            offthread::redrawn();
        } else {
            self.mark();
        }
        self.scrollable = Some(s);
    }
}

enum Msg {
    Frame(Frame),
    Resize(u32, u32),
    Trim,
    /// The wheel moved or a press landed (src/offthread.rs, src/press.rs).
    Wake,
}

/// What the render thread reports back without blocking the main thread.
#[derive(Default)]
struct Shared {
    repaint: AtomicBool,
    /// f64 bits of the last GPU frame time, ms, and its parts (render_guard::Part).
    gpu_ms: AtomicU64,
    gpu_parts: [AtomicU64; 4],
}

/// `GpuRender` on its own thread.
pub(crate) struct RenderThread {
    tx: Option<mpsc::Sender<Msg>>,
    /// The render thread took the frame sent.
    taken: mpsc::Receiver<()>,
    /// Rendered frames come back for reuse (scene and job vectors keep their capacity).
    back: mpsc::Receiver<Frame>,
    shared: Arc<Shared>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl RenderThread {
    pub(crate) fn spawn(mut r: GpuRender) -> RenderThread {
        // Sending a frame completes when the render thread takes it (`taken`), so at most one
        // frame waits while another renders (the main thread is never more than a frame ahead).
        // The channel itself never blocks: the window thread sends scroll wakes through it.
        let (tx, rx) = mpsc::channel::<Msg>();
        let (took, taken) = mpsc::channel();
        let wake = std::sync::Mutex::new(tx.clone());
        offthread::set_wake(Some(Box::new(move || {
            let _ = wake.lock().map(|tx| tx.send(Msg::Wake));
        })));
        r.threaded = true;
        let (back_tx, back) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let sh = shared.clone();
        let handle = std::thread::Builder::new()
            .name("sarko-render".into())
            .spawn(move || {
                // SARKO_PROF_RENDER=<file>: sample this thread (src/prof.rs) for SARKO_PROF_SECS
                // (default 20) s, then write the samples (scripts/perf/prof.py, tasks/gpu-cost.md).
                let secs = std::env::var("SARKO_PROF_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(20u64);
                let mut prof = std::env::var_os("SARKO_PROF_RENDER").and_then(|p| Some((crate::prof::Prof::start()?, std::path::PathBuf::from(p), std::time::Instant::now() + std::time::Duration::from_secs(secs))));
                // A message read while collapsing wakes.
                let mut held_back = None;
                loop {
                    if prof.as_ref().is_some_and(|(_, _, end)| std::time::Instant::now() >= *end)
                        && let Some((p, path, _)) = prof.take()
                    {
                        let _ = p.finish(&path);
                    }
                    // While frames are in flight, still read their counters: a held-back frame
                    // must be repainted even if nothing else changes. With none in flight
                    // (idle) wait for the next message without waking.
                    let msg = if let Some(m) = held_back.take() {
                        Ok(m)
                    } else if r.scrolling() {
                        // Present paces the steps; a new frame or resize goes first.
                        rx.try_recv().map_err(|e| match e {
                            mpsc::TryRecvError::Empty => {
                                r.scroll_tick();
                                mpsc::RecvTimeoutError::Timeout
                            }
                            mpsc::TryRecvError::Disconnected => mpsc::RecvTimeoutError::Disconnected,
                        })
                    } else if let Some(wait) = r.overlay_wait() {
                        rx.recv_timeout(wait)
                    } else if r.in_flight.is_empty() {
                        rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                    } else {
                        rx.recv_timeout(std::time::Duration::from_millis(16))
                    };
                    match msg {
                        Ok(Msg::Wake) => {
                            held_back = std::iter::from_fn(|| rx.try_recv().ok()).find(|m| !matches!(m, Msg::Wake));
                            r.press_tick();
                        }
                        Ok(Msg::Frame(mut f)) => {
                            let _ = took.send(());
                            r.frame(&mut f, &mut []);
                            let _ = back_tx.send(f);
                        }
                        Ok(Msg::Resize(w, h)) => r.resize(w, h),
                        Ok(Msg::Trim) => r.trim(),
                        Err(mpsc::RecvTimeoutError::Timeout) => r.press_tick(),
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    if r.take_repaint() {
                        sh.repaint.store(true, Ordering::Release);
                    }
                    sh.gpu_ms.store(r.guard.gpu_ms.to_bits(), Ordering::Relaxed);
                    for (a, v) in sh.gpu_parts.iter().zip(r.guard.gpu_parts) {
                        a.store(v.to_bits(), Ordering::Relaxed);
                    }
                }
            })
            .expect("spawn render thread");
        RenderThread { tx: Some(tx), taken, back, shared, handle: Some(handle) }
    }

    /// A frame to paint into: one the render thread finished with, or a new one.
    pub(crate) fn recycled(&self) -> Option<Frame> {
        self.back.try_recv().ok()
    }

    /// Hand `f` over; false if the render thread is gone.
    pub(crate) fn send(&self, f: Frame) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(Msg::Frame(f)).is_ok() && self.taken.recv().is_ok())
    }

    pub(crate) fn resize(&self, w: u32, h: u32) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Resize(w, h));
        }
    }

    pub(crate) fn trim(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Trim);
        }
    }

    pub(crate) fn take_repaint(&self) -> bool {
        self.shared.repaint.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn gpu_ms(&self) -> f64 {
        f64::from_bits(self.shared.gpu_ms.load(Ordering::Relaxed))
    }

    pub(crate) fn gpu_parts(&self) -> [f64; 4] {
        self.shared.gpu_parts.each_ref().map(|a| f64::from_bits(a.load(Ordering::Relaxed)))
    }
}

impl Drop for RenderThread {
    /// Stop the thread and wait for it: the surface it owns must go before the window.
    fn drop(&mut self) {
        offthread::set_wake(None); // holds a sender
        offthread::set_hint(None);
        self.tx = None;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
