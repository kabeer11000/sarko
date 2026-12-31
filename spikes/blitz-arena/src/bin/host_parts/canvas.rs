//! sarko-host --selftest-canvas: the canvas-host API (src/api/canvas) headless, as a canvas
//! host drives it: a wgpu device the host made, two views rendered into their textures,
//! composited side by side into an offscreen target and read back; wheel input scrolls;
//! frame cost and idle cost measured; view b hibernated, revived (JS still runs), saved and
//! revived in a child process (`--selftest-canvas-child`) with identical pixels and its JS
//! state intact.

use blitz_arena::api::canvas::{instance_order, seed, wgpu, Config, Engine, Event, Frame, Geometry, Gpu, Input, Mods, ViewId, Wheel};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const A: Geometry = Geometry { width: 400, height: 300, scale: 1.0, zoom: 1.0, dark: false };
const B: Geometry = Geometry { width: 300, height: 200, scale: 1.0, zoom: 1.0, dark: false };
const RED: u32 = 0xff0000;
const GREEN: u32 = 0x00ff00;
const BLUE: u32 = 0x0000ff;
const YELLOW: u32 = 0xffff00;
const MAGENTA: u32 = 0xff00ff;
const CYAN: u32 = 0x00ffff;

/// Page b: JS paints the body; every key press counts and recolours the box (1: magenta, 2+:
/// cyan), so pixels after a revive show whether the JS heap survived.
const PAGE_B: &str = "<!doctype html><title>B</title><body style='margin:0'><div id=t style='width:100px;height:100px;background:#ffff00'></div>\
<script>document.body.style.background = '#0000ff'; let n = 0;\
addEventListener('keydown', () => { n++; document.getElementById('t').style.background = n == 1 ? '#ff00ff' : '#00ffff'; });</script>";
/// Page a: red 600 px, then green: scrolling 700 px puts green under the centre.
const PAGE_A: &str = "<!doctype html><title>A</title><body style='margin:0'><div style='height:600px;background:#ff0000'></div><div style='height:3000px;background:#00ff00'></div>";
/// Page d: a key press turns the red body magenta; a reload would be red again.
const PAGE_D: &str = "<!doctype html><title>D</title><body style='margin:0;height:600px'>\
<script>document.body.style.background = '#ff0000'; addEventListener('keydown', () => { document.body.style.background = '#ff00ff'; });</script>";

struct T {
    fails: u32,
}

impl T {
    fn check(&mut self, ok: bool, what: &str) {
        println!("  {} {what}", if ok { "PASS" } else { "FAIL" });
        self.fails += !ok as u32;
    }
}

fn file_url(p: &Path) -> String {
    format!("file:///{}", p.display().to_string().replace('\\', "/"))
}

/// The host's own device, made as the API docs ask (sarko's backend options: DXC on D3D12).
fn host_gpu() -> Option<Gpu> {
    for (backends, backend_options) in instance_order() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { display: None, backends, flags: wgpu::InstanceFlags::from_build_config().with_env(), memory_budget_thresholds: Default::default(), backend_options });
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else { continue };
        let desc = wgpu::DeviceDescriptor { required_features: adapter.features() & (wgpu::Features::FLOAT32_FILTERABLE | wgpu::Features::CLEAR_TEXTURE | wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS), required_limits: wgpu::Limits::default(), ..Default::default() };
        let Ok((device, queue)) = pollster::block_on(adapter.request_device(&desc)) else { continue };
        return Some(Gpu { instance, adapter, device, queue });
    }
    None
}

/// What the host keeps of a view's last frame: its texture (a cheap handle) or CPU pixels.
#[derive(Default)]
struct Shown {
    tex: Option<wgpu::Texture>,
    px: Vec<u32>,
    w: u32,
    renders: u32,
}

fn take(eng: &mut Engine, v: ViewId, s: &mut Shown) -> bool {
    match eng.frame(v) {
        Some(Frame::Gpu(t)) => s.tex = Some(t.clone()),
        Some(Frame::Cpu { pixels, width, .. }) => (s.px, s.w) = (pixels.to_vec(), width),
        None => return false,
    }
    s.renders += 1;
    true
}

/// Host loop until no view is loading or dirty (or `secs` passed): pump, render dirty views,
/// sleep until next_wake or the waker.
fn settle(eng: &mut Engine, wake: &mpsc::Receiver<()>, shown: &mut [(ViewId, &mut Shown)], secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        let p = eng.pump();
        let (dirty, next) = (p.dirty.to_vec(), p.next_wake);
        for (v, s) in shown.iter_mut() {
            if dirty.contains(v) {
                take(eng, *v, s);
            }
        }
        if dirty.is_empty() && shown.iter().all(|(v, _)| !eng.loading(*v)) {
            return true;
        }
        let wait = next.map_or(Duration::from_millis(100), |t| t.saturating_duration_since(Instant::now())).min(Duration::from_millis(100));
        let _ = wake.recv_timeout(wait);
    }
    false
}

/// 0RGB pixels of a view's last frame (GPU: copied to a buffer on the host's device).
fn pixels(gpu: Option<&Gpu>, s: &Shown) -> (Vec<u32>, u32) {
    match (&s.tex, gpu) {
        (Some(t), Some(g)) => (readback(g, t), t.width()),
        _ => (s.px.clone(), s.w),
    }
}

fn readback(g: &Gpu, t: &wgpu::Texture) -> Vec<u32> {
    let (w, h) = (t.width(), t.height());
    let stride = (w * 4).next_multiple_of(256);
    let buf = g.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (stride * h) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
    let mut enc = g.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(t.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None } }, t.size());
    g.queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    let _ = g.device.poll(wgpu::PollType::wait_indefinitely());
    let Ok(data) = slice.get_mapped_range() else { return Vec::new() };
    let mut out = Vec::with_capacity((w * h) as usize);
    for row in 0..h as usize {
        out.extend(data[row * stride as usize..][..w as usize * 4].chunks_exact(4).map(|c| (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32));
    }
    out
}

fn at((px, w): &(Vec<u32>, u32), x: u32, y: u32) -> u32 {
    px.get((y * w + x) as usize).copied().unwrap_or(0xdeadbeef)
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

fn engine(dir: &Path, gpu: Option<Gpu>) -> Result<(Engine, mpsc::Receiver<()>, Arc<AtomicUsize>), String> {
    let mut eng = Engine::new(Config { profile: dir.join("profile"), gpu, idle_after: Duration::from_secs(3600) })?;
    let (tx, rx) = mpsc::channel();
    let wakes = Arc::new(AtomicUsize::new(0));
    let n = wakes.clone();
    eng.set_waker(move || {
        n.fetch_add(1, Ordering::Relaxed);
        let _ = tx.send(());
    });
    Ok((eng, rx, wakes))
}

pub fn selftest(dir: PathBuf) -> bool {
    println!("sarko-host --selftest-canvas (data dir {})", dir.display());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let mut t = T { fails: 0 };
    let (a_path, b_path) = (dir.join("a.html"), dir.join("b.html"));
    if std::fs::write(&a_path, PAGE_A).and_then(|_| std::fs::write(&b_path, PAGE_B)).is_err() {
        println!("  FAIL cannot write test pages");
        return false;
    }
    if let Err(e) = seed(&dir.join("profile")) {
        println!("  FAIL {e}");
        return false;
    }
    let gpu = host_gpu();
    t.check(true, &format!("host device: {}", gpu.as_ref().map_or("none (CPU path)".into(), |g| format!("{:?}", g.adapter.get_info().name))));
    let (mut eng, wake, wakes) = match engine(&dir, gpu.clone()) {
        Ok(e) => e,
        Err(e) => {
            println!("  FAIL Engine::new: {e}");
            return false;
        }
    };
    let cpu = std::env::var("SARKO_RENDER").is_ok_and(|v| v == "cpu");
    let same = eng.gpu().map(|g| &g.device) == gpu.as_ref().map(|g| &g.device);
    t.check(if cpu { eng.gpu().is_none() } else { same }, if cpu { "SARKO_RENDER=cpu: views render on the CPU" } else { "the engine renders on the host's device" });
    let a = eng.create_view(&file_url(&a_path), A, None);
    let b = eng.create_view(&file_url(&b_path), B, Some("b"));
    let (Ok(a), Ok(b)) = (a, b) else {
        println!("  FAIL create_view");
        return false;
    };
    let (mut sa, mut sb) = (Shown::default(), Shown::default());
    let ok = settle(&mut eng, &wake, &mut [(a, &mut sa), (b, &mut sb)], 20);
    t.check(ok && sa.renders > 0 && sb.renders > 0, &format!("both views load and render (a {} frames, b {} frames, {} waker calls)", sa.renders, sb.renders, wakes.load(Ordering::Relaxed)));
    let mut events = Vec::new();
    while let Some(e) = eng.poll_event() {
        events.push(e);
    }
    t.check(events.contains(&Event::Title { view: b, title: "B".into() }) && events.iter().any(|e| matches!(e, Event::Url { view, url } if *view == a && url.ends_with("a.html"))), "url and title events");
    let g = gpu.as_ref().filter(|_| eng.gpu().is_some());
    t.check(g.is_none() || (sa.tex.is_some() && sb.tex.is_some()), "GPU frames are textures (no readback)");
    let (pa, pb) = (pixels(g, &sa), pixels(g, &sb));
    t.check(at(&pa, 200, 150) == RED && at(&pb, 10, 10) == YELLOW && at(&pb, 200, 150) == BLUE, &format!("view pixels: a {:06x}, b {:06x} / {:06x}", at(&pa, 200, 150), at(&pb, 10, 10), at(&pb, 200, 150)));

    // The host's composite: both textures side by side on one offscreen target.
    if let (Some(g), Some(ta), Some(tb)) = (g, &sa.tex, &sb.tex) {
        let target = g.device.create_texture(&wgpu::TextureDescriptor { label: None, size: wgpu::Extent3d { width: 700, height: 300, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC, view_formats: &[] });
        let mut enc = g.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_texture(ta.as_image_copy(), target.as_image_copy(), ta.size());
        enc.copy_texture_to_texture(tb.as_image_copy(), wgpu::TexelCopyTextureInfo { origin: wgpu::Origin3d { x: 400, y: 0, z: 0 }, ..target.as_image_copy() }, tb.size());
        g.queue.submit([enc.finish()]);
        let c = (readback(g, &target), 700);
        t.check(at(&c, 200, 150) == RED && at(&c, 410, 10) == YELLOW && at(&c, 600, 150) == BLUE, "host composite of both views on one target");
    }

    // window.open reaches the host as an event; the engine opens no tab of its own.
    let c_path = dir.join("c.html");
    let _ = std::fs::write(&c_path, "<!doctype html><script>window.open('https://sarko-selftest.invalid/popup')</script>");
    let tabs = eng.view_count();
    if let Ok(c) = eng.create_view(&file_url(&c_path), B, None) {
        let mut sc = Shown::default();
        settle(&mut eng, &wake, &mut [(c, &mut sc)], 10);
        let mut opened = None;
        while let Some(e) = eng.poll_event() {
            if let Event::OpenWindow { opener, url } = e {
                opened = Some((opener == c, url));
            }
        }
        eng.close_view(c);
        t.check(opened == Some((true, "https://sarko-selftest.invalid/popup".into())) && eng.view_count() == tabs, &format!("window.open -> Event::OpenWindow, no tab of the engine's own; close_view ({opened:?})"));
    }

    // Idle: two loaded views render nothing and ask for no wakeup.
    let p = eng.pump();
    let (dirty, next) = (p.dirty.len(), p.next_wake);
    let (cpu0, w0, t0) = (blitz_arena::common::process_cpu_ms(), wakes.load(Ordering::Relaxed), Instant::now());
    let mut pumps = 0;
    while t0.elapsed() < Duration::from_secs(3) {
        // A host sleeps until next_wake or the waker; with neither it would sleep for good.
        let p = eng.pump();
        pumps += 1;
        let wait = p.next_wake.map_or(Duration::from_secs(3), |t| t.saturating_duration_since(Instant::now()));
        let _ = wake.recv_timeout(wait.min(Duration::from_secs(3).saturating_sub(t0.elapsed())));
    }
    let idle_cpu = blitz_arena::common::process_cpu_ms() - cpu0;
    let idle_wakes = wakes.load(Ordering::Relaxed) - w0;
    t.check(dirty == 0 && next.is_none() && pumps <= 2 && idle_wakes == 0, &format!("idle: no dirty views, next_wake {next:?}, {pumps} pump(s) and {idle_wakes} waker calls in 3 s, process CPU {idle_cpu:.0} ms in 3 s"));
    t.check(eng.frame(a).is_none() && eng.frame(b).is_none(), "frame() of an unchanged view is None (no GPU work)");
    let t0 = Instant::now();
    for _ in 0..1000 {
        let _ = eng.pump();
    }
    println!("  pump() with two idle views: {:.1} us", t0.elapsed().as_secs_f64() * 1e3);

    // Frame cost: re-render view a (shown again = dirty); CPU time of frame() and until the GPU is done.
    let (mut cpu_ms, mut total_ms) = (Vec::new(), Vec::new());
    for _ in 0..20 {
        let _ = eng.set_visible(a, false);
        let _ = eng.set_visible(a, true);
        let t0 = Instant::now();
        take(&mut eng, a, &mut sa);
        cpu_ms.push(t0.elapsed().as_secs_f64() * 1e3);
        if let Some(g) = g {
            let _ = g.device.poll(wgpu::PollType::wait_indefinitely());
        }
        total_ms.push(t0.elapsed().as_secs_f64() * 1e3);
    }
    let t0 = Instant::now();
    for _ in 0..1000 {
        let _ = eng.frame(a);
    }
    let none_us = t0.elapsed().as_secs_f64() * 1e3;
    println!("  frame a 400x300: {:.2} ms CPU, {:.2} ms until the GPU is done (median of 20); frame() of an unchanged view {:.3} us", median(cpu_ms), median(total_ms), none_us);

    // Wheel input scrolls view a.
    let out = eng.input(a, &Input::Wheel { x: 200.0, y: 150.0, delta: Wheel::Pixels { dx: 0.0, dy: 700.0 } });
    settle(&mut eng, &wake, &mut [(a, &mut sa)], 5);
    let pa = pixels(g, &sa);
    t.check(out.is_ok_and(|o| o.repaint) && at(&pa, 200, 150) == GREEN, &format!("wheel scrolled view a (centre {:06x})", at(&pa, 200, 150)));
    let lines = eng.input(a, &Input::Wheel { x: 200.0, y: 150.0, delta: Wheel::Lines { dx: 0.0, dy: -20.0 } });
    settle(&mut eng, &wake, &mut [(a, &mut sa)], 5);
    let pa = pixels(g, &sa);
    t.check(lines.is_ok() && at(&pa, 200, 150) == RED, "line wheel deltas scroll back up");

    // Hibernate b; a press revives it and its JS still runs.
    let h = eng.hibernate(b);
    t.check(h.is_ok() && eng.is_hibernated(b), &format!("hibernate view b: {h:?}"));
    let p = eng.pump();
    t.check(!p.dirty.contains(&b) && eng.frame(b).is_none(), "a hibernated view does not render; its texture keeps the last frame");
    let _ = eng.input(b, &Input::PointerMove { x: 5.0, y: 5.0, mods: Mods::default() });
    t.check(eng.is_hibernated(b), "a pointer move does not revive it");
    let key = Input::KeyDown { key: "a", code: "KeyA", mods: Mods::default() };
    let _ = eng.input(b, &key);
    let _ = eng.input(b, &Input::KeyUp { key: "a", code: "KeyA", mods: Mods::default() });
    settle(&mut eng, &wake, &mut [(b, &mut sb)], 5);
    let mut revived = None;
    while let Some(e) = eng.poll_event() {
        if let Event::Revived { view, ms } = e
            && view == b
        {
            revived = Some(ms);
        }
    }
    let pb = pixels(g, &sb);
    t.check(!eng.is_hibernated(b) && revived.is_some() && at(&pb, 10, 10) == MAGENTA, &format!("a key revives it ({revived:?} ms) and its keydown listener runs (box {:06x})", at(&pb, 10, 10)));

    // Back restores the page as it was left (back/forward cache): what its JS changed stays.
    let d_path = dir.join("d.html");
    let _ = std::fs::write(&d_path, PAGE_D);
    let _ = eng.navigate(a, &file_url(&d_path));
    settle(&mut eng, &wake, &mut [(a, &mut sa)], 10);
    let _ = eng.input(a, &Input::KeyDown { key: "a", code: "KeyA", mods: Mods::default() });
    settle(&mut eng, &wake, &mut [(a, &mut sa)], 5);
    let changed = at(&pixels(g, &sa), 200, 150);
    let _ = eng.navigate(a, &file_url(&a_path));
    settle(&mut eng, &wake, &mut [(a, &mut sa)], 10);
    let left = at(&pixels(g, &sa), 200, 150);
    let back = eng.back(a);
    settle(&mut eng, &wake, &mut [(a, &mut sa)], 10);
    let now = at(&pixels(g, &sa), 200, 150);
    t.check(changed == MAGENTA && left == RED && back.is_ok() && now == MAGENTA, &format!("back keeps the page's JS changes ({changed:06x} -> {left:06x} -> {now:06x})"));

    // Save b (restore key) and revive it in another process.
    let expected: Vec<u8> = pb.0.iter().flat_map(|p| p.to_le_bytes()).collect();
    let _ = std::fs::write(dir.join("expected.bin"), expected);
    eng.shutdown();
    let child = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg("--selftest-canvas-child").arg(&dir).status());
    t.check(child.is_ok_and(|s| s.success()), "child process revives view b: identical pixels, JS state kept");
    println!("selftest-canvas: {} failure(s)", t.fails);
    t.fails == 0
}

/// The second process: same profile, view b by its restore key.
pub fn child(dir: PathBuf) -> bool {
    let mut t = T { fails: 0 };
    if let Err(e) = seed(&dir.join("profile")) {
        println!("  FAIL child: {e}");
        return false;
    }
    let gpu = host_gpu();
    let (mut eng, wake, _) = match engine(&dir, gpu.clone()) {
        Ok(e) => e,
        Err(e) => {
            println!("  FAIL child Engine::new: {e}");
            return false;
        }
    };
    let g = gpu.as_ref().filter(|_| eng.gpu().is_some());
    let Ok(b) = eng.create_view("about:blank", B, Some("b")) else {
        println!("  FAIL child create_view");
        return false;
    };
    t.check(eng.is_hibernated(b), "  child: the saved view comes back hibernated (snapshot claimed)");
    let mut sb = Shown::default();
    settle(&mut eng, &wake, &mut [(b, &mut sb)], 10);
    let mut revived = None;
    while let Some(e) = eng.poll_event() {
        if let Event::Revived { ms, .. } = e {
            revived = Some(ms);
        }
    }
    let pb = pixels(g, &sb);
    let expected: Vec<u32> = std::fs::read(dir.join("expected.bin")).unwrap_or_default().chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let diff = pb.0.iter().zip(&expected).filter(|(a, b)| a != b).count() + pb.0.len().abs_diff(expected.len());
    t.check(revived.is_some() && diff == 0 && !expected.is_empty(), &format!("  child: revived in {revived:?} ms at the first frame, pixels identical ({diff} differ)"));
    let _ = eng.input(b, &Input::KeyDown { key: "a", code: "KeyA", mods: Mods::default() });
    settle(&mut eng, &wake, &mut [(b, &mut sb)], 5);
    let pb = pixels(g, &sb);
    t.check(at(&pb, 10, 10) == CYAN, &format!("  child: the page's JS state survived (second key press -> box {:06x})", at(&pb, 10, 10)));
    eng.shutdown();
    t.fails == 0
}
