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

use crate::render_compose::Compositor;
use crate::render_fx::{FxJob, GpuFx};
use crate::render_guard::FrameGuard;
use crate::render_layers::LayerFrame;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use vello::peniko::Color;
use vello::wgpu;

/// One painted frame for the render side.
#[derive(Default)]
pub(crate) struct Frame {
    /// The page's retained layers (render_layers.rs); the scene draws their composite.
    pub layers: Option<LayerFrame>,
    pub scene: vello::Scene,
    /// Filtered regions, in paint order (a later region may draw an earlier one's image).
    pub jobs: Vec<FxJob>,
    /// Blob ids of cached filtered images drawn again.
    pub keeps: Vec<u64>,
    pub w: u32,
    pub h: u32,
    /// Only this rectangle (x, y, w, h device px) of the scene is new: a partial repaint
    /// (render.rs paint_document_partial); the rest of the shown frame stays.
    pub partial: Option<(u32, u32, u32, u32)>,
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
        self.scene.reset();
        self.jobs.clear();
        self.keeps.clear();
    }
}

pub(crate) enum Target {
    /// vello renders with compute into `view`, which is then blitted onto the swapchain image.
    Surface { surface: wgpu::Surface<'static>, config: wgpu::SurfaceConfiguration, view: wgpu::TextureView, blitter: wgpu::util::TextureBlitter },
    Offscreen { view: wgpu::TextureView, readback: Option<wgpu::Buffer> },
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
            // SARKO_FRAME_LATENCY=1|2|3 (A/B, tasks/compositor.md): frames queued ahead of the
            // display; acquiring the next image waits for vsync once that many are queued.
            desired_maximum_frame_latency: std::env::var("SARKO_FRAME_LATENCY").ok().and_then(|v| v.parse().ok()).unwrap_or(2),
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
        };
        surface.configure(device, &config);
        let view = target_view(device, w, h, wgpu::TextureUsages::TEXTURE_BINDING);
        Ok(Target::Surface { surface, config, view, blitter: wgpu::util::TextureBlitter::new(device, format) })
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
    /// The last frame that rendered without overflow: what the surface / readback shows.
    shown: wgpu::TextureView,
    /// Offscreen without readback (bench): submissions in flight, bounded like a swapchain.
    in_flight: std::collections::VecDeque<wgpu::SubmissionIndex>,
    /// A frame was not shown (overflow found while waiting for a readback, surface rebuilt).
    pub repaint: bool,
}

impl GpuRender {
    pub(crate) fn new(device: wgpu::Device, queue: wgpu::Queue, target: Target, vello: vello::Renderer, w: u32, h: u32) -> GpuRender {
        let fx = (std::env::var("SARKO_GPU_FX").as_deref() != Ok("0")).then(|| GpuFx::new(&device));
        let guard = FrameGuard::new(&device, &queue);
        let shown = target_view(&device, w, h, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC);
        let compose = Compositor::new(&device);
        GpuRender { device, queue, target, vello, fx, guard, compose, shown, in_flight: Default::default(), repaint: false }
    }

    pub(crate) fn resize(&mut self, w: u32, h: u32) {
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
        self.repaint = false;
    }

    /// Counters of earlier frames (never blocks): true if one was held back.
    pub(crate) fn take_repaint(&mut self) -> bool {
        let r = self.guard.take_repaint(&self.device, &mut self.vello, false);
        r | std::mem::take(&mut self.repaint)
    }

    /// Render `f` (its scene is left reset for reuse); true if `out` (readback) holds the pixels.
    pub(crate) fn frame(&mut self, f: &mut Frame, out: &mut [u32]) -> bool {
        // Grow before this frame renders, and keep ring slots free for callers that never ask
        // take_repaint (bench, probes).
        self.repaint |= self.guard.take_repaint(&self.device, &mut self.vello, false);
        crate::gpu::sync_overrides(&mut self.vello); // gpu-apis: WebGPU canvases (src/gpu/compose.rs)
        let (w, h) = (f.w, f.h);
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e3;
        f.times = RenderTimes::default();
        let t = std::time::Instant::now();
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
        let t = std::time::Instant::now();
        // The page's retained layers (render_layers.rs): changed items render, the rest keep
        // their textures, and the composite becomes the image the frame's scene draws.
        let layered = f.layers.take().map(|lf| {
            let n = lf.items.len();
            let changed = lf.items.iter().filter(|i| i.scene.is_some()).count();
            if let Some(fx) = &mut self.fx {
                let t0 = std::time::Instant::now();
                self.compose.run(lf, fx, &mut self.vello, &mut self.guard, &self.device, &self.queue);
                if crate::render::trace_on() {
                    log::info!(target: "render", "compose {changed}/{n} items re-rendered, {:.2} ms on the render thread", t0.elapsed().as_secs_f64() * 1e3);
                }
            }
            (n, changed)
        });
        f.times.compose = ms(t);
        let t = std::time::Instant::now();
        f.jobs.clear();
        f.keeps.clear();
        let (device, queue) = (&self.device, &self.queue);
        // A partial repaint renders only up to its rectangle's far corner (fewer tiles).
        let (rw, rh) = f.partial.map_or((w, h), |(x, y, pw, ph)| ((x + pw).min(w), (y + ph).min(h)));
        let params = vello::RenderParams { base_color: Color::WHITE, width: rw, height: rh, antialiasing_method: vello::AaConfig::Area };
        let (Target::Surface { view, .. } | Target::Offscreen { view, .. }) = &self.target;
        if std::env::var_os("SARKO_RENDER_TRACE").is_some() {
            let e = f.scene.encoding();
            log::info!(target: "render", "scene {w}x{h}, layers (items, re-rendered) {layered:?}: {} paths, {} path tags, {} path data words, {} draw tags, {} draw data words, {} transforms", e.n_paths, e.path_tags.len(), e.path_data.len(), e.draw_tags.len(), e.draw_data.len(), e.transforms.len());
        }
        // No wait for the GPU here (render_guard.rs): vello's work for this frame, then the
        // guard copies it to `shown` unless it overflowed.
        let rendered = self.guard.render(&mut self.vello, device, queue, &f.scene, view, &params, crate::render_guard::Part::Frame);
        f.scene.reset();
        if let Some(fx) = &mut self.fx {
            fx.end_frame(&mut self.vello);
        }
        let mut enc = device.create_command_encoder(&Default::default());
        let rect = f.partial.take().unwrap_or((0, 0, w, h));
        self.guard.finish(device, queue, &mut enc, view, &self.shown, (w, h), rect);
        let index = queue.submit([enc.finish()]);
        self.guard.submitted();
        f.times.vello = ms(t);
        if rendered.is_err() {
            return false;
        }
        match &self.target {
            Target::Surface { surface, config, blitter, .. } => {
                let t = std::time::Instant::now();
                let tex = match surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
                    wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                        surface.configure(device, config);
                        self.repaint = true;
                        return false;
                    }
                    _ => return false, // timeout / occluded: skip this frame
                };
                f.times.acquire = ms(t);
                let t = std::time::Instant::now();
                let mut enc = device.create_command_encoder(&Default::default());
                blitter.copy(device, &mut enc, &self.shown, &tex.texture.create_view(&Default::default()));
                queue.submit([enc.finish()]);
                queue.present(tex);
                f.times.present = ms(t);
                crate::framelog::present(); // quality gates: frames that reached the window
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
}

enum Msg {
    Frame(Frame),
    Resize(u32, u32),
    Trim,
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
    tx: Option<mpsc::SyncSender<Msg>>,
    /// Rendered frames come back for reuse (scene and job vectors keep their capacity).
    back: mpsc::Receiver<Frame>,
    shared: Arc<Shared>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl RenderThread {
    pub(crate) fn spawn(mut r: GpuRender) -> RenderThread {
        // Rendezvous: a send completes when the render thread takes the frame, so at most one
        // frame waits while another renders (the main thread is never more than a frame ahead).
        let (tx, rx) = mpsc::sync_channel::<Msg>(0);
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
                loop {
                    if prof.as_ref().is_some_and(|(_, _, end)| std::time::Instant::now() >= *end)
                        && let Some((p, path, _)) = prof.take()
                    {
                        let _ = p.finish(&path);
                    }
                    // While frames are in flight, still read their counters: a held-back frame
                    // must be repainted even if nothing else changes. With none in flight
                    // (idle) wait for the next message without waking.
                    let msg = if r.in_flight.is_empty() { rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected) } else { rx.recv_timeout(std::time::Duration::from_millis(16)) };
                    match msg {
                        Ok(Msg::Frame(mut f)) => {
                            r.frame(&mut f, &mut []);
                            let _ = back_tx.send(f);
                        }
                        Ok(Msg::Resize(w, h)) => r.resize(w, h),
                        Ok(Msg::Trim) => r.trim(),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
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
        RenderThread { tx: Some(tx), back, shared, handle: Some(handle) }
    }

    /// A frame to paint into: one the render thread finished with, or a new one.
    pub(crate) fn recycled(&self) -> Option<Frame> {
        self.back.try_recv().ok()
    }

    /// Hand `f` over; false if the render thread is gone.
    pub(crate) fn send(&self, f: Frame) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(Msg::Frame(f)).is_ok())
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
        self.tx = None;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
