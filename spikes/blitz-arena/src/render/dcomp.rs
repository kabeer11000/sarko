//! DirectComposition presentation (Windows, D3D12; tasks/compositor-layers.md step H1).
//!
//! The window gets a DirectComposition tree instead of one swapchain: a root visual with a
//! `top` visual (the rows above the page: chrome) and a `content` visual under it, each the
//! content of its own wgpu DX12 surface (`SurfaceTargetUnsafe::CompositionVisual`, a flip-model
//! composition swapchain). The render side still builds the whole window in its shown texture
//! (render_gpu.rs, the guard); a frame copies into a visual only the rows it changed, so a
//! scroll frame presents the content swapchain alone and the chrome one is left as it is. The
//! OS compositor keeps showing the visual that was not presented, at no cost.
//!
//! Later steps hang more visuals on the same root: a video visual (H2), content larger than
//! the viewport moved by offset (H3). Vulkan, GL and the CPU renderer present through one
//! swapchain (render_gpu.rs `Target::Surface`), the same pixels.
//!
//! Hibernation: COM objects and swapchains are OS resources outside every arena, owned by the
//! render side and rebuilt with it (invariant 4); nothing here is reachable from a tab.

use crate::render_list::{self, Rect};
use vello::wgpu;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::DirectComposition::{DCompositionCreateDevice2, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual};
use windows::core::Interface;

struct Visual {
    visual: IDCompositionVisual,
    surface: wgpu::Surface<'static>,
    /// None until the visual has a size (a 0-row top visual stays unconfigured and detached).
    config: Option<wgpu::SurfaceConfiguration>,
    /// Window rectangle (device px) the visual shows.
    rect: Rect,
    /// Rows of it changed since it was last presented.
    stale: bool,
}

pub(crate) struct Tree {
    device: IDCompositionDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual,
    top: Visual,
    content: Visual,
    top_attached: bool,
}

// SAFETY: the tree is built on the thread that owns the window and from then on used by one
// thread at a time (the render thread, or inline renderers on the main thread). DirectComposition
// device objects are not tied to the creating thread, and wgpu surfaces are Send.
unsafe impl Send for Tree {}

fn hr(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

impl Tree {
    /// A tree for `hwnd` on `instance` (a D3D12 instance), or why not (the caller presents
    /// through a plain swapchain then).
    pub(crate) fn new(instance: &wgpu::Instance, adapter: &wgpu::Adapter, hwnd: isize) -> Result<Tree, String> {
        if adapter.get_info().backend != wgpu::Backend::Dx12 {
            return Err("not D3D12".into());
        }
        // SAFETY: plain COM calls on objects created here; `hwnd` is the live window the
        // renderer was made for (it outlives the renderer, render.rs `Renderer::new`).
        unsafe {
            let device: IDCompositionDevice = DCompositionCreateDevice2(None::<&windows::core::IUnknown>).map_err(hr("DCompositionCreateDevice2"))?;
            let target = device.CreateTargetForHwnd(HWND(hwnd as *mut _), false).map_err(hr("CreateTargetForHwnd"))?;
            let root = device.CreateVisual().map_err(hr("CreateVisual"))?;
            target.SetRoot(&root).map_err(hr("SetRoot"))?;
            let visual = |above: bool| -> Result<Visual, String> {
                let visual = device.CreateVisual().map_err(hr("CreateVisual"))?;
                // SAFETY: a valid IDCompositionVisual; wgpu takes its own reference.
                let surface = instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(visual.as_raw())).map_err(|e| e.to_string())?;
                let caps = surface.get_capabilities(adapter);
                if !caps.formats.contains(&wgpu::TextureFormat::Rgba8Unorm) || !caps.usages.contains(wgpu::TextureUsages::COPY_DST) {
                    return Err("composition swapchain without Rgba8Unorm copy target".into());
                }
                if !above {
                    root.AddVisual(&visual, false, None).map_err(hr("AddVisual"))?;
                }
                Ok(Visual { visual, surface, config: None, rect: (0, 0, 0, 0), stale: false })
            };
            let content = visual(false)?;
            let top = visual(true)?;
            Ok(Tree { device, _target: target, root, top, content, top_attached: false })
        }
    }

    /// Lay the visuals out for a `size` window whose top `split` rows are the top visual.
    /// Reconfigures only what changed and commits once; a change marks every visual stale.
    pub(crate) fn layout(&mut self, device: &wgpu::Device, size: (u32, u32), split: u32) -> Result<(), String> {
        let split = split.min(size.1);
        let top = (0, 0, size.0, split);
        let content = (0, split, size.0, size.1 - split);
        if self.top.rect == top && self.content.rect == content {
            return Ok(());
        }
        let latency = crate::render_gpu::frame_latency();
        let configure = |v: &mut Visual, r: Rect| {
            v.rect = r;
            v.stale = true;
            if r.2 == 0 || r.3 == 0 {
                return;
            }
            let c = v.config.get_or_insert_with(|| wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::COPY_DST,
                format: wgpu::TextureFormat::Rgba8Unorm,
                width: r.2,
                height: r.3,
                present_mode: wgpu::PresentMode::AutoVsync,
                color_space: wgpu::SurfaceColorSpace::Auto,
                desired_maximum_frame_latency: latency,
                alpha_mode: wgpu::CompositeAlphaMode::Opaque,
                view_formats: vec![],
            });
            (c.width, c.height) = (r.2, r.3);
            v.surface.configure(device, c);
        };
        configure(&mut self.top, top);
        configure(&mut self.content, content);
        // SAFETY: COM calls on the tree's own objects.
        unsafe {
            self.content.visual.SetOffsetY2(split as f32).map_err(hr("SetOffsetY"))?;
            let want_top = split > 0;
            if want_top != self.top_attached {
                if want_top {
                    self.root.AddVisual(&self.top.visual, true, &self.content.visual).map_err(hr("AddVisual"))?;
                } else {
                    self.root.RemoveVisual(&self.top.visual).map_err(hr("RemoveVisual"))?;
                }
                self.top_attached = want_top;
            }
            self.device.Commit().map_err(hr("Commit"))?;
        }
        Ok(())
    }

    /// The shown frame changed inside `rects`.
    pub(crate) fn damage(&mut self, rects: &[Rect]) {
        for v in [&mut self.top, &mut self.content] {
            v.stale |= rects.iter().any(|d| render_list::intersects(*d, v.rect));
        }
    }

    /// Copy the stale visuals' rows of `shown` into their swapchains and present those. A visual
    /// stays stale until presented. Returns (acquire ms, present ms, presented anything), or None
    /// if a swapchain was lost (the caller repaints; the next `layout` reconfigures it).
    pub(crate) fn present(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, shown: &wgpu::Texture) -> Option<(f64, f64, bool)> {
        let t = std::time::Instant::now();
        let mut frames = Vec::with_capacity(2);
        for v in [&mut self.top, &mut self.content] {
            if !v.stale || v.config.is_none() || v.rect.2 == 0 || v.rect.3 == 0 {
                continue;
            }
            match v.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                    v.stale = false;
                    frames.push((v.rect, t));
                }
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    v.rect = (0, 0, 0, 0); // reconfigured by the next layout
                    return None;
                }
                _ => {} // timeout / occluded: this visual keeps its last frame
            }
        }
        let acquire = t.elapsed().as_secs_f64() * 1e3;
        if frames.is_empty() {
            return Some((acquire, 0.0, false));
        }
        let t = std::time::Instant::now();
        let mut enc = device.create_command_encoder(&Default::default());
        for (r, tex) in &frames {
            enc.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo { texture: shown, mip_level: 0, origin: wgpu::Origin3d { x: r.0, y: r.1, z: 0 }, aspect: wgpu::TextureAspect::All },
                tex.texture.as_image_copy(),
                wgpu::Extent3d { width: r.2, height: r.3, depth_or_array_layers: 1 },
            );
        }
        queue.submit([enc.finish()]);
        for (_, tex) in frames {
            queue.present(tex);
        }
        Some((acquire, t.elapsed().as_secs_f64() * 1e3, true))
    }
}
