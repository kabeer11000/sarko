//! A canvas host (tasks/embed.md "Canvas host"): two sarko views side by side on one wgpu
//! surface. The host draws everything itself: each view's texture is sampled in the host's
//! render pass, on the device sarko renders with. Wheel scrolls the view under the pointer,
//! clicks go to it, H hibernates the right view and H again revives it (the title shows
//! the times). Never run by tests (it opens a window).
//!
//!   cargo run -p blitz-arena --release --example canvas_host [left-url] [right-url]
//!
//! Windowing is minifb (already a sarko dependency, raw-window-handle for the surface); the
//! API does not depend on it, and a winit host does the same with its own window and an
//! EventLoopProxy as the waker. minifb cannot wait on OS events, so this loop polls input at
//! the display rate; sarko itself does no work while the views are idle.

use blitz_arena::api::canvas::{self, wgpu, Button, Config, Engine, Event, Frame, Geometry, Gpu, Input, Mods, ViewId, Wheel};
use blitz_arena::{arena, common};
use minifb::{Key, KeyRepeat, MouseButton, MouseMode, Window, WindowOptions};
use std::time::Duration;

// The host follows sarko's link rules: arena allocator, page thread (see the API docs).
#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

fn main() {
    std::process::exit(if common::on_page_thread(run) { 0 } else { 101 })
}

const SHADER: &str = "
@group(0) @binding(0) var t: texture_2d<f32>;
struct V { @builtin(position) p: vec4f, @location(0) uv: vec2f };
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
    let uv = vec2f(f32(i & 1u), f32(i >> 1u));
    return V(vec4f(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0), uv);
}
@fragment fn fs(v: V) -> @location(0) vec4f {
    let size = vec2f(textureDimensions(t));
    return vec4f(textureLoad(t, vec2i(min(v.uv * size, size - 1.0)), 0).rgb, 1.0);
}";

struct Pane {
    id: ViewId,
    x: u32,
    g: Geometry,
    tex: Option<wgpu::Texture>,
}

fn run() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let urls = [args.first().map_or("https://example.com", |s| s.as_str()), args.get(1).map_or("https://en.wikipedia.org/wiki/Web_browser", |s| s.as_str())];
    let profile = blitz_arena::engine::data_dir().join("canvas-example");
    if let Err(e) = canvas::seed(&profile) {
        return eprintln!("canvas_host: {e}");
    }
    let (mut w, mut h) = (1280usize, 720usize);
    let Ok(mut window) = Window::new("sarko canvas host", w, h, WindowOptions { resize: true, ..Default::default() }) else { return eprintln!("canvas_host: no window") };
    // One device for sarko and the host: sarko picks it here; a host may pass its own instead.
    let gpu = match Gpu::open() {
        Ok(g) => g,
        Err(e) => return eprintln!("canvas_host: no GPU ({e})"),
    };
    // SAFETY: the window outlives the surface (both live until the end of this function, the
    // surface is declared later so it drops first).
    let surface = match unsafe { wgpu::SurfaceTargetUnsafe::from_display_and_window(&window, &window) }.map_err(|e| e.to_string()).and_then(|t| unsafe { gpu.instance.create_surface_unsafe(t) }.map_err(|e| e.to_string())) {
        Ok(s) => s,
        Err(e) => return eprintln!("canvas_host: no surface ({e})"),
    };
    let caps = surface.get_capabilities(&gpu.adapter);
    // A non-sRGB format: view textures hold sRGB-encoded values, passed through unchanged.
    let Some(format) = caps.formats.iter().copied().find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm)) else { return eprintln!("canvas_host: no 8-bit unorm surface format") };
    let mut config = wgpu::SurfaceConfiguration { usage: wgpu::TextureUsages::RENDER_ATTACHMENT, format, width: w as u32, height: h as u32, present_mode: wgpu::PresentMode::AutoVsync, color_space: wgpu::SurfaceColorSpace::Auto, desired_maximum_frame_latency: 2, alpha_mode: wgpu::CompositeAlphaMode::Auto, view_formats: vec![] };
    surface.configure(&gpu.device, &config);
    let module = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("canvas host"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
    let pipeline = gpu.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("canvas host"),
        layout: None,
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(format.into())] }),
        multiview_mask: None,
        cache: None,
    });
    let mut eng = match Engine::new(Config { profile, gpu: Some(gpu.clone()), idle_after: Duration::from_secs(300) }) {
        Ok(e) => e,
        Err(e) => return eprintln!("canvas_host: {e}"),
    };
    // minifb polls; a winit host would send an EventLoopProxy event here.
    eng.set_waker(|| {});
    let geo = |w: usize, h: usize| Geometry { width: (w as u32 / 2).max(1), height: (h as u32).max(1), scale: 1.0, zoom: 1.0, dark: false };
    let mut panes: Vec<Pane> = Vec::new();
    for (k, url) in urls.iter().enumerate() {
        match eng.create_view(url, geo(w, h), Some(["left", "right"][k])) {
            Ok(id) => panes.push(Pane { id, x: k as u32 * (w as u32 / 2), g: geo(w, h), tex: None }),
            Err(e) => return eprintln!("canvas_host: {e}"),
        }
    }
    let (mut down, mut status, mut last) = (false, String::new(), (-1.0, -1.0));
    while window.is_open() && !window.is_key_down(Key::Escape) {
        window.update();
        let (nw, nh) = window.get_size();
        if (nw, nh) != (w, h) && nw > 0 && nh > 0 {
            (w, h) = (nw, nh);
            (config.width, config.height) = (w as u32, h as u32);
            surface.configure(&gpu.device, &config);
            for (k, p) in panes.iter_mut().enumerate() {
                (p.g, p.x) = (geo(w, h), k as u32 * (w as u32 / 2));
                let _ = eng.set_geometry(p.id, p.g);
            }
        }
        // Input to the pane under the pointer, in its own device pixels.
        if let Some((mx, my)) = window.get_mouse_pos(MouseMode::Discard)
            && let Some(p) = panes.iter().find(|p| (mx as u32) >= p.x && (mx as u32) < p.x + p.g.width)
        {
            let (x, y, mods) = (mx - p.x as f32, my, Mods::default());
            if (mx, my) != last {
                last = (mx, my);
                let _ = eng.input(p.id, &Input::PointerMove { x, y, mods });
            }
            let now = window.get_mouse_down(MouseButton::Left);
            if now != down {
                down = now;
                let ev = if now { Input::PointerDown { x, y, button: Button::Main, mods } } else { Input::PointerUp { x, y, button: Button::Main, mods } };
                let _ = eng.input(p.id, &ev);
            }
            if let Some((_, dy)) = window.get_scroll_wheel() {
                let _ = eng.input(p.id, &Input::Wheel { x, y, delta: Wheel::Pixels { dx: 0.0, dy: -dy as f64 * 6.0 } });
            }
        }
        if window.is_key_pressed(Key::H, KeyRepeat::No) {
            let right = panes[1].id;
            status = if eng.is_hibernated(right) {
                eng.revive(right).map_or_else(|e| e, |ms| format!("revived in {ms:.2} ms"))
            } else {
                eng.hibernate(right).map_or_else(|e| e, |(ms, b)| format!("hibernated {:.1} MB in {ms:.1} ms", b as f64 / 1048576.0))
            };
        }
        // The engine's turn, then the frames of the views that changed.
        let dirty = eng.pump().dirty.to_vec();
        let mut changed = false;
        for p in panes.iter_mut().filter(|p| dirty.contains(&p.id)) {
            if let Some(Frame::Gpu(t)) = eng.frame(p.id) {
                p.tex = Some(t.clone()); // a handle: no pixels are copied
                changed = true;
            }
        }
        while let Some(e) = eng.poll_event() {
            if let Event::Title { view, title } = e {
                status = format!("{} {title}", if view == panes[0].id { "left:" } else { "right:" });
            }
            changed = true;
        }
        if changed {
            window.set_title(&format!("sarko canvas host  |  {status}  |  H: hibernate/revive right"));
            composite(&gpu, &surface, &pipeline, &panes);
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    eng.shutdown(); // both views come back from their snapshots at the next start
}

/// Draw each pane's texture into its rectangle of the surface and present.
fn composite(gpu: &Gpu, surface: &wgpu::Surface, pipeline: &wgpu::RenderPipeline, panes: &[Pane]) {
    let frame = match surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
        _ => return, // outdated / lost: reconfigured at the next resize, drawn next change
    };
    let target = frame.texture.create_view(&Default::default());
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &target, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.2, g: 0.2, b: 0.22, a: 1.0 }), store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        let (fw, fh) = (frame.texture.width() as f32, frame.texture.height() as f32);
        for p in panes {
            let Some(t) = &p.tex else { continue };
            let view = t.create_view(&Default::default());
            let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &pipeline.get_bind_group_layout(0), entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }] });
            let (x, w, h) = (p.x as f32, (t.width() as f32).min(fw - p.x as f32), (t.height() as f32).min(fh));
            if w <= 0.0 || h <= 0.0 {
                continue;
            }
            pass.set_viewport(x, 0.0, w, h, 0.0, 1.0);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..4, 0..1);
        }
    }
    gpu.queue.submit([enc.finish()]);
    gpu.queue.present(frame);
}
