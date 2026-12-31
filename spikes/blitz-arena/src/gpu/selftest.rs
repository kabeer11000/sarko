//! `browser --selftest --gpu-apis`: WebGPU compute readback, error scopes, a triangle rendered
//! into a texture and into a <canvas> (pixel-checked through the CPU renderer), then a
//! cross-process hibernate/revive that reuses the page's buffers and pipelines; the same for a
//! WebGL 2 textured quad. Fixtures: tests/gpu/webgpu.html, tests/gpu/webgl.html.

use crate::chrome::CHROME_H;
use crate::engine::App;
use std::time::{Duration, Instant};

/// Run JS in tab `i` and return `String(expr)` (through document.title; as media/selftest.rs,
/// which the media stub of non-Windows builds does not have).
fn eval(app: &mut App, i: usize, expr: &str) -> String {
    let tab = &app.tabs[i];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return "<no tab>".into() };
    if !r.js.has_ctx() {
        return "<no js>".into();
    }
    let ctx = r.js.ctx as *mut crate::js::Context;
    let code = format!("try {{ document.title = 'R:' + String({expr}); }} catch (e) {{ document.title = 'R:ERR ' + e; }}");
    a.enter(|| crate::js::eval(ctx, &code, "gpu-selftest"));
    app.refresh_title(i);
    app.tabs[i].title.strip_prefix("R:").unwrap_or(&app.tabs[i].title).to_string()
}

fn page(name: &str) -> String {
    let path = crate::tests_dir().join("gpu").join(name);
    format!("file:///{}", path.display().to_string().replace('\\', "/"))
}

fn wait(app: &mut App, i: usize, cond: &str, secs: u64) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        let t1 = Instant::now();
        while t1.elapsed() < Duration::from_millis(20) {
            app.pump_network();
            app.tick_js();
            std::thread::sleep(Duration::from_millis(2));
        }
        if eval(app, i, cond) == "true" {
            return true;
        }
    }
    false
}

/// webgl.html's four quadrants: red, green (bottom row), blue, white.
const GL_PX: &str = "255,0,0,255 0,255,0,255 0,0,255,255 255,255,255,255";

struct Checks(u32, u32);
impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: String) {
        println!("  {} {name} {detail}", if ok { "PASS" } else { "FAIL" });
        if ok { self.0 += 1 } else { self.1 += 1 }
    }
}

/// The <canvas> (64x64 at the page origin) as painted by the CPU renderer: (centre, corner).
fn canvas_pixels(app: &mut App) -> (u32, u32) {
    app.content_dirty = true;
    let mut buf = vec![0u32; app.w * app.h];
    app.render_content(&mut buf);
    if let Some(px) = app.renderer.as_mut().and_then(|r| r.present()) {
        buf.copy_from_slice(&px[..app.w * app.h]);
    }
    let at = |x: usize, y: usize| buf[(y + CHROME_H) * app.w + x] & 0xff_ffff;
    (at(32, 40), at(2, 2))
}

pub fn run(app: &mut App, child: bool) -> bool {
    let mut c = Checks(0, 0);
    // Parent: CPU renderer (own device, readback present). Child: GPU renderer when there is
    // one (its device shared: no device open after revive, compositor present).
    let want = if child { crate::render::Want::Gpu } else { crate::render::Want::Cpu };
    app.renderer = Some(crate::render::Renderer::offscreen(want, app.w as u32, app.h as u32));
    if child {
        let gpu = app.renderer.as_ref().is_some_and(|r| r.backend().starts_with("gpu"));
        println!("child: restoring session in a new process ({})", app.renderer.as_ref().map_or("-", |r| r.backend()));
        assert!(app.restore_session(), "no session");
        app.active = 0;
        app.ensure_live();
        let (centre, _) = canvas_pixels(app);
        c.check("canvas pixels survive revive (no GPU work)", centre == 0xff0000, format!("centre {centre:06x}"));
        let t0 = Instant::now();
        eval(app, 0, "(window.__afterRevive(), 1)");
        let done = wait(app, 0, "window.__rev !== 'pending'", 15);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let r = eval(app, 0, "window.__rev");
        c.check("buffer contents + pipelines rebuilt after cross-process revive", done && r == "14,16,18,20", format!("{r} (first GPU use after revive {ms:.0} ms)"));
        wait(app, 0, "true", 1);
        let (centre, corner) = canvas_pixels(app);
        c.check("canvas redrawn with revived pipeline", centre == 0xff0000 && corner == 0x00ff00, format!("centre {centre:06x} corner {corner:06x}"));
        if gpu {
            let s = eval(app, 0, "__sarko_gpu_stats()[3]");
            c.check("GPU renderer: canvas presented through the compositor (no readback)", s == "1", format!("compositor canvases {s}"));
            c.check("GPU renderer: first GPU use after revive opens no device", ms < 200.0, format!("{ms:.0} ms"));
        }
        c.check("no uncaptured errors after revive", eval(app, 0, "window.__r.uncaptured || 0") == "0", eval(app, 0, "window.__r.lastError"));
        // WebGL tab: default framebuffer read back at freeze, objects rebuilt on use.
        app.active = 1;
        app.ensure_live();
        let t0 = Instant::now();
        eval(app, 1, "(window.__glAfterRevive(), 1)");
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let before = eval(app, 1, "window.__glRev.before");
        c.check("WebGL framebuffer survives cross-process revive", before == GL_PX, before);
        let after = eval(app, 1, "window.__glRev.after + ' err ' + window.__glRev.err");
        c.check("WebGL redraw with revived texture, buffer, program, uniform", after == "0,0,0,255 0,255,0,255 0,0,255,255 0,255,255,255 err 0", format!("{after} (first GL use after revive {ms:.0} ms)"));
        println!("GPU CHILD {} passed, {} failed", c.0, c.1);
        return c.1 == 0;
    }
    // gc() for the FinalizationRegistry check (SpiderMonkey testing functions, read per context).
    // SAFETY: set before the page's context exists; nothing reads the variable concurrently.
    unsafe { std::env::set_var("SARKO_SM_TESTING", "1") };
    app.new_tab(&page("webgpu.html"));
    let done = wait(app, 0, "window.__done === true", 20);
    let r = |app: &mut App, k: &str| eval(app, 0, &format!("window.__r.{k}"));
    println!("  results: {}", eval(app, 0, "JSON.stringify(window.__r)"));
    c.check("page finished", done, String::new());
    if r(app, "adapter") == "none" {
        println!("  SKIP no GPU adapter on this machine");
        println!("GPU {} passed, {} failed", c.0, c.1);
        return c.1 == 0;
    }
    c.check("navigator.gpu + constants", r(app, "api") == "object object", r(app, "api"));
    c.check("WGSL compiles without errors", r(app, "compileErrors") == "0", r(app, "compileErrors"));
    c.check("compute shader readback", r(app, "compute") == "2,4,6,8", r(app, "compute"));
    c.check("validation error scope", r(app, "scope") == "GPUValidationError", r(app, "scope"));
    c.check("empty error scope pops null", r(app, "scopeClean") == "true", String::new());
    c.check("bad WGSL reports compilation messages", r(app, "badShader") == "true", String::new());
    c.check("triangle into a texture (readback)", r(app, "texCentre") == "0,0,255,255" && r(app, "texCorner") == "255,0,0,255", format!("centre {} corner {}", r(app, "texCentre"), r(app, "texCorner")));
    c.check("createImageBitmap(PNG) -> copyExternalImageToTexture", r(app, "image") == "2x1 255,0,0,255,0,255,0,255", r(app, "image"));
    let (centre, corner) = canvas_pixels(app);
    c.check("triangle presented into the <canvas>", centre == 0xff0000 && corner == 0x0000ff, format!("centre {centre:06x} corner {corner:06x}"));
    eval(app, 0, "(window.__churn(), 1)");
    wait(app, 0, "false", 1);
    let churn = eval(app, 0, "JSON.stringify([...window.__churned, __sarko_gpu_stats()])");
    let v: Vec<Vec<f64>> = serde_json::from_str(&churn).unwrap_or_default();
    let freed = v.len() == 3 && v[1][0] >= v[0][0] + 600.0 && v[2][0] <= v[0][0] + 100.0 && v[2][2] <= v[0][2] + 100.0;
    c.check("FinalizationRegistry releases dropped GPU objects", freed, format!("[log, released, objects, compositor] before/after create/after gc: {churn}"));
    // WebGL 2: a textured, tinted quad (tests/gpu/webgl.html).
    app.new_tab(&page("webgl.html"));
    let gl_done = wait(app, 1, "window.__features !== undefined", 20);
    let px = eval(app, 1, "window.__gl.px + ' err ' + window.__gl.err");
    c.check("WebGL 2 textured quad (readPixels)", gl_done && px == format!("{GL_PX} err 0"), px);
    let sh = eval(app, 1, "window.__shaders");
    c.check("GLSL features + drawImage of a WebGL canvas", sh == "255,255,255,255 255,255,255,255 err 0", sh.chars().take(300).collect());
    let fe = eval(app, 1, "window.__features");
    c.check("WebGL antialiasing, attribute formats, mipmaps, resolve, feedback loop", fe == "ok", fe);
    app.new_tab(&page("checks.html"));
    app.active = 2;
    wait(app, 2, "window.__checks !== undefined", 20);
    let t = eval(app, 2, "window.__checks");
    c.check("WebGL buffers, large images, uniforms; OffscreenCanvas, ImageBitmap", t == "checks|ok", t);
    app.close_tab(2);
    app.active = 1;
    // Hibernate (reads GPU contents into the arena) and revive in a new process.
    app.renderer = None;
    app.save_session();
    let out = std::process::Command::new(crate::common::child_exe()).args(["--selftest-child", "--gpu-apis"]).output().unwrap();
    print!("{}", String::from_utf8_lossy(&out.stdout));
    if !out.status.success() {
        println!("--- child stderr ---\n{}", String::from_utf8_lossy(&out.stderr).lines().take(20).collect::<Vec<_>>().join("\n"));
    }
    c.check("cross-process revive", out.status.success(), format!("exit {:?}", out.status.code()));
    println!("GPU {} passed, {} failed", c.0, c.1);
    c.1 == 0
}
