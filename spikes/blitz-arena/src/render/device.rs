//! GPU device selection for the renderer (render.rs): backend order, DXC for D3D12, the
//! Intel/Vulkan rule, device features and limits, then the renderer's GPU half on top of it.
//! `GpuDevice` is the same choice exported, so a canvas host (src/api/canvas) and sarko
//! render on one device; `Renderer::on_device` builds a renderer on a device the host made.
//!
//! Hibernation invariants: devices, queues and surfaces are OS resources outside every arena
//! (invariant 4); everything here runs under `arena::outside`.

use super::{trace, Backend, Gpu, Link, Renderer};
use crate::arena;
use crate::render_gpu::{Frame, GpuRender, RenderThread, Target};
use vello::wgpu;

/// A wgpu device and what made it. Handles are shared (cloning is cheap). A host that makes its
/// own must use `instance_order()`'s backend options (DXC for D3D12: FXC miscompiles vello),
/// `wgpu::Limits::default()` or better, and should enable `CLEAR_TEXTURE` and
/// `TIMESTAMP_QUERY` where the adapter has them.
#[derive(Clone, Debug)]
pub struct GpuDevice {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

impl GpuDevice {
    /// The device the renderer would open for itself (no surface).
    pub fn open() -> Result<GpuDevice, String> {
        arena::outside(|| Gpu::open_device(None).map(|(d, _)| d))
    }
}

impl Renderer {
    /// Inline GPU renderer on `dev` (a canvas host's device) without readback: frames stay in
    /// textures the caller samples (`set_output`), submitted on `dev.queue` in order with the
    /// host's own work, so no fence or copy is needed.
    pub fn on_device(dev: &GpuDevice, w: u32, h: u32) -> Result<Renderer, String> {
        let (w, h) = (w.max(1), h.max(1));
        arena::outside(|| Ok(Self::with(Backend::Gpu(Gpu::build(dev.clone(), None, None, w, h, false, true)?), w, h)))
    }

    /// Render the next frames into `view` (Rgba8Unorm with STORAGE_BINDING, the frame's size)
    /// instead of the renderer's own texture: one texture per embedded view, handed to the host
    /// as is. `on_device` renderers only; false (nothing changed) for any other.
    pub fn set_output(&mut self, view: &wgpu::TextureView) -> bool {
        match &mut self.backend {
            Backend::Gpu(g) => match &mut g.link {
                Link::Inline(r) => {
                    r.set_shown(view);
                    true
                }
                Link::Thread(_) => false,
            },
            Backend::Cpu(_) | Backend::Scene(_) => false,
        }
    }
}

/// Creates the window surface on an instance (Renderer::new); None means offscreen.
/// Backends to try and their options, in the renderer's order (D3D12 with DXC first): for
/// WebGPU devices opened without a GPU renderer (src/gpu/device.rs).
pub fn instance_order() -> Vec<(wgpu::Backends, wgpu::BackendOptions)> {
    let dxc = Gpu::dxc();
    Gpu::backends(dxc.is_some()).into_iter().map(|b| (b, Gpu::backend_options(&dxc))).collect()
}

pub(super) type SurfaceFn<'a> = dyn Fn(&wgpu::Instance) -> Result<wgpu::Surface<'static>, String> + 'a;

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
        // Compiled shaders kept between launches (vendor/wgpu-hal patch); SARKO_SHADER_CACHE=0: off.
        #[cfg(windows)]
        if std::env::var("SARKO_SHADER_CACHE").as_deref() != Ok("0") {
            arena::outside(|| wgpu::hal::dx12::sarko_set_shader_cache_dir(crate::engine::data_dir().join("shader-cache")));
        }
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

    /// The first backend in `backends` order with a usable adapter and device, and the window
    /// surface on its instance if `surface` is given.
    fn open_device(surface: Option<&SurfaceFn>) -> Result<(GpuDevice, Option<wgpu::Surface<'static>>), String> {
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
            crate::stats::stage("instance", t0.elapsed());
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
                required_features: adapter.features() & (wgpu::Features::FLOAT32_FILTERABLE | wgpu::Features::CLEAR_TEXTURE | wgpu::Features::PIPELINE_CACHE | wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS),
                // WebGL's eight draw buffers (gpu::gl shares this device).
                required_limits: wgpu::Limits { max_color_attachment_bytes_per_sample: crate::render::color_bytes(&adapter), ..crate::render::device_limits() },
                // render::memory_hints: the default reserved 128-256 MB device blocks (-270 MB
                // private on the GTX 1070 when changed).
                memory_hints: crate::render::memory_hints(),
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
            crate::stats::stage("adapter and device", t0.elapsed());
            return Ok((GpuDevice { instance, adapter, device, queue }, surf));
        }
        Err(err)
    }

    /// `hwnd` (`dcomp_hwnd`): the window of `surface`, presented through a DirectComposition
    /// tree (render/dcomp.rs) where the device is D3D12, else through `surface`.
    pub(super) fn open(w: u32, h: u32, surface: Option<&SurfaceFn>, hwnd: Option<isize>, readback: bool) -> Result<Box<Gpu>, String> {
        let (dev, surf) = Self::open_device(surface)?;
        // A software adapter (WARP: VMs, RDP, no driver) runs vello's compute shaders on the
        // same cores vello_cpu uses, far slower: stay on the CPU renderer.
        // SARKO_SOFT_GPU=1 keeps the GPU path testable there.
        if dev.adapter.get_info().device_type == wgpu::DeviceType::Cpu && std::env::var("SARKO_SOFT_GPU").as_deref() != Ok("1") {
            return Err(format!("{} is a software adapter", dev.adapter.get_info().name));
        }
        Self::build(dev, surf, hwnd, w, h, readback, false)
    }

    /// vello and the render side on `dev`. `inline`: never on its own thread (canvas hosts:
    /// their loop decides when frames render, and the frame texture must be final when
    /// `present()` returns).
    fn build(dev: GpuDevice, surf: Option<wgpu::Surface<'static>>, hwnd: Option<isize>, w: u32, h: u32, readback: bool, inline: bool) -> Result<Box<Gpu>, String> {
        let t0 = std::time::Instant::now();
        let GpuDevice { instance, adapter, device, queue } = dev;
        // A driver reset otherwise shows only as a window that flashes or stops painting.
        device.set_device_lost_callback(|reason, message| {
            if reason != wgpu::DeviceLostReason::Destroyed {
                log::error!(target: "render", "GPU device lost: {message}");
            }
        });
        let tree = hwnd.and_then(|hwnd| match super::dcomp::Tree::new(&instance, &adapter, hwnd) {
            Ok(t) => {
                log::info!(target: "startup", "presenting through DirectComposition");
                Some(t)
            }
            Err(e) => {
                log::info!(target: "startup", "no DirectComposition tree ({e}); one swapchain");
                None
            }
        });
        let target = match (tree, surf) {
            (Some(tree), _) => Target::layers(tree, &device, w, h),
            (None, Some(s)) => Target::surface(s, &adapter, &device, w, h)?,
            (None, None) => Target::offscreen(&device, w, h, readback),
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
        crate::stats::stage("vello pipelines", t0.elapsed());
        let info = adapter.get_info();
        let mode = match target {
            Target::Surface { .. } => "",
            Target::Layers { .. } => " (DirectComposition)",
            Target::Offscreen { .. } => " (offscreen)",
        };
        let name = format!("gpu: {} [{:?}]{mode}", info.name, info.backend);
        let surface = !matches!(target, Target::Offscreen { .. });
        crate::gpu::share(&instance, &adapter, &device, &queue); // gpu-apis: WebGPU on this device
        let r = GpuRender::new(instance.clone(), device.clone(), queue, target, vello, w, h);
        let fx = r.fx.is_some();
        // Readback needs the pixels when present() returns: inline. Otherwise the render
        // side runs on its own thread (render_gpu.rs); SARKO_RENDER_THREAD=0: inline (A/B).
        let thread = !inline && (surface || !readback) && std::env::var("SARKO_RENDER_THREAD").as_deref() != Ok("0");
        let link = if thread { Link::Thread(RenderThread::spawn(r)) } else { Link::Inline(Box::new(r)) };
        Ok(Box::new(Gpu { frame: Frame::new(), painted: Vec::new(), fx, readback, layers_on: std::env::var("SARKO_LAYERS").as_deref() != Ok("0"), layer_state: Default::default(), anim_on: std::env::var("SARKO_ANIM_LAYER").as_deref() != Ok("0"), anim_rect: None, name, device, link, tab: 0, switched: false, scroll_page: None }))
    }
}


/// The window to hang a DirectComposition tree on, with SARKO_DCOMP=1. Opt-in until the video
/// layer (H2) exists: alone it costs 30-47 MB of private memory for no visible gain.
pub(super) fn dcomp_hwnd(handle: wgpu::rwh::RawWindowHandle) -> Option<isize> {
    match handle {
        wgpu::rwh::RawWindowHandle::Win32(h) if std::env::var("SARKO_DCOMP").as_deref() == Ok("1") => Some(h.hwnd.get()),
        _ => None,
    }
}

/// A window's handles moved to the helper thread of `Renderer::open_window_async`.
struct WindowRef(wgpu::rwh::RawWindowHandle, wgpu::rwh::RawDisplayHandle);
// SAFETY: the handles are plain OS values (HWND, ...); the caller of open_window_async keeps the
// window alive until the result is taken or dropped, as Renderer::new requires.
unsafe impl Send for WindowRef {}

impl wgpu::rwh::HasWindowHandle for WindowRef {
    fn window_handle(&self) -> Result<wgpu::rwh::WindowHandle<'_>, wgpu::rwh::HandleError> {
        // SAFETY: the window is alive (see WindowRef).
        Ok(unsafe { wgpu::rwh::WindowHandle::borrow_raw(self.0) })
    }
}

impl wgpu::rwh::HasDisplayHandle for WindowRef {
    fn display_handle(&self) -> Result<wgpu::rwh::DisplayHandle<'_>, wgpu::rwh::HandleError> {
        // SAFETY: as above.
        Ok(unsafe { wgpu::rwh::DisplayHandle::borrow_raw(self.1) })
    }
}

/// A GPU window renderer being opened on a helper thread: device, surface and vello's
/// pipelines take 0.2-1.5 s (DXC extraction and shader compiles on a new build, driver
/// start-up), which blocked the window's message loop at startup. The browser paints with the
/// CPU renderer meanwhile and swaps when `poll` has the GPU one.
pub struct PendingGpu(std::sync::mpsc::Receiver<Result<Box<Gpu>, String>>, (u32, u32));

impl Renderer {
    /// Start opening a GPU renderer for `window` on a helper thread. The window must outlive the
    /// returned value and the renderer it yields.
    pub fn open_window_async(window: &(impl wgpu::rwh::HasWindowHandle + wgpu::rwh::HasDisplayHandle), w: u32, h: u32) -> Option<PendingGpu> {
        let win = WindowRef(window.window_handle().ok()?.as_raw(), window.display_handle().ok()?.as_raw());
        let (tx, rx) = std::sync::mpsc::channel();
        let (w, h) = (w.max(1), h.max(1));
        std::thread::Builder::new()
            .name("gpu-open".into())
            .spawn(move || {
                let win = win;
                let res = arena::outside(|| {
                    let surface = |i: &wgpu::Instance| {
                        // SAFETY: the window outlives this (see WindowRef).
                        let t = unsafe { wgpu::SurfaceTargetUnsafe::from_display_and_window(&win, &win) }.map_err(|e| e.to_string())?;
                        unsafe { i.create_surface_unsafe(t) }.map_err(|e| e.to_string())
                    };
                    Gpu::open(w, h, Some(&surface), dcomp_hwnd(win.0), false)
                });
                let _ = tx.send(res);
            })
            .ok()?;
        Some(PendingGpu(rx, (w, h)))
    }
}

impl PendingGpu {
    /// None while opening; then the GPU renderer, or why there is none (keep the CPU one).
    /// `w`, `h`: the window's size now (it may have changed while the device opened).
    pub fn poll(&self, w: u32, h: u32) -> Option<Result<Renderer, String>> {
        match self.0.try_recv() {
            Ok(res) => Some(res.map(|g| {
                let mut r = Renderer::with(Backend::Gpu(g), self.1.0, self.1.1);
                r.resize(w.max(1), h.max(1));
                r
            })),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err("GPU start-up thread ended".into())),
        }
    }
}
