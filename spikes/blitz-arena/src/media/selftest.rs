//! `browser --selftest --media`: progressive playback, MSE, controls painting, and a
//! cross-process hibernate/revive that checks currentTime and paused survive. Fixtures in
//! tests/media (audio muted).

use crate::engine::{App, CHROME_H};
use std::time::{Duration, Instant};

fn page(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("media").join(name);
    format!("file:///{}", path.display().to_string().replace('\\', "/"))
}

/// Run JS in tab `i` and return `String(expr)` (through document.title).
pub fn eval(app: &mut App, i: usize, expr: &str) -> String {
    let tab = &app.tabs[i];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return "<no tab>".into() };
    if !r.js.has_ctx() {
        return "<no js>".into();
    }
    let ctx = r.js.ctx as *mut crate::js::Context;
    let code = format!("try {{ document.title = 'R:' + String({expr}); }} catch (e) {{ document.title = 'R:ERR ' + e; }}");
    a.enter(|| crate::js::eval(ctx, &code, "media-selftest"));
    app.refresh_title(i);
    app.tabs[i].title.strip_prefix("R:").unwrap_or(&app.tabs[i].title).to_string()
}

fn pump(app: &mut App, ms: u64) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(ms) {
        app.pump_network();
        app.tick_js();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait(app: &mut App, i: usize, cond: &str, secs: u64) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        pump(app, 20);
        if eval(app, i, cond) == "true" {
            return true;
        }
    }
    false
}

struct Checks(u32, u32);
impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: String) {
        println!("  {} {name} {detail}", if ok { "PASS" } else { "FAIL" });
        if ok { self.0 += 1 } else { self.1 += 1 }
    }
}

const STATE: &str = "[v.currentTime.toFixed(2), v.paused, v.readyState, v.duration.toFixed(2), v.videoWidth, window.__ev.join(',')].join(' ')";

fn cpu_ms() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let z = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut a, mut b, mut k, mut u) = (z(), z(), z(), z());
    // SAFETY: plain out-parameters for the current process.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) };
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e4;
    t(k) + t(u)
}

/// Decoder counters of every live player: (frames, dropped, mean publish us, hardware).
fn player_stats() -> Vec<(u64, u64, f64, bool)> {
    crate::arena::outside(|| {
        super::PLAYERS.lock().unwrap().iter().map(|e| {
            let s = e.player.shared.lock().unwrap();
            (s.frames, s.dropped, s.frame_us as f64 / s.frames.max(1) as f64, s.hw)
        }).collect()
    })
}

/// `MEDIA_BENCH=<page>`: play it muted for 5 s, report decode, frame and CPU numbers.
fn bench(app: &mut App, url: &str) {
    app.renderer = Some(crate::render::Renderer::offscreen(crate::render::Want::Cpu, app.w as u32, app.h as u32));
    app.new_tab(url);
    if !wait(app, 0, "v.readyState === 4", 15) {
        println!("bench: not ready: {}", eval(app, 0, STATE));
        return;
    }
    eval(app, 0, "(v.muted = true, v.play(), 1)");
    pump(app, 300);
    let (c0, t0) = (cpu_ms(), Instant::now());
    let mut buf = vec![0u32; app.w * app.h];
    let (mut frames, mut paint_ms) = (0, 0.0);
    while t0.elapsed() < Duration::from_secs(5) {
        app.pump_network();
        app.tick_js();
        if app.content_dirty {
            app.content_dirty = false;
            let t = Instant::now();
            app.render_content(&mut buf);
            let _ = app.renderer.as_mut().map(|r| r.present());
            paint_ms += t.elapsed().as_secs_f64() * 1000.0;
            frames += 1;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let wall = t0.elapsed().as_secs_f64() * 1000.0;
    let cpu = cpu_ms() - c0;
    println!("bench {url}: {}", eval(app, 0, STATE));
    println!("  page repaints {frames} in {wall:.0} ms, mean render+present {:.2} ms (cpu renderer)", paint_ms / frames.max(1) as f64);
    for (f, d, us, hw) in player_stats() {
        println!("  decoder: {f} frames shown, {d} dropped, mean readback+convert {:.2} ms, hw decode {hw}", us / 1000.0);
    }
    println!("  process CPU {cpu:.0} ms over {wall:.0} ms = {:.1}% of one core", cpu / wall * 100.0);
    // Paused: no decoder wakeups, no page polling; only the app loop's own pumping remains.
    eval(app, 0, "(v.pause(), 1)");
    pump(app, 300);
    let (c1, t1) = (cpu_ms(), Instant::now());
    let mut repaints = 0;
    while t1.elapsed() < Duration::from_secs(3) {
        app.pump_network();
        app.tick_js();
        if app.content_dirty {
            app.content_dirty = false;
            repaints += 1;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("  paused 3 s: {repaints} repaints requested, process CPU {:.0} ms", cpu_ms() - c1);
}

pub fn run(app: &mut App, child: bool) -> bool {
    let mut c = Checks(0, 0);
    if let (Ok(url), Ok(png)) = (std::env::var("MEDIA_SHOT"), std::env::var("MEDIA_PNG")) {
        // Load any page on the GPU renderer, run it MEDIA_SECS (8) s with painting, save a PNG.
        app.renderer = Some(crate::render::Renderer::offscreen(crate::render::Want::Gpu, app.w as u32, app.h as u32));
        app.new_tab(&url);
        if let Ok(code) = std::env::var("MEDIA_PRE") {
            // Debug hook: JS run once the page has a JS context (e.g. remove all <video>s).
            let t = Instant::now();
            while eval(app, 0, "1") != "1" && t.elapsed() < Duration::from_secs(10) {
                pump(app, 50);
            }
            pump(app, 1500);
            eval(app, 0, &code);
        }
        let t0 = Instant::now();
        let mut buf = Vec::new();
        let secs = std::env::var("MEDIA_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
        while t0.elapsed() < Duration::from_secs(secs) {
            buf = frame(app);
            pump(app, 30);
        }
        let px: Vec<u8> = buf.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
        if let Ok(f) = std::fs::File::create(&png) {
            let mut enc = png::Encoder::new(std::io::BufWriter::new(f), app.w as u32, app.h as u32);
            enc.set_color(png::ColorType::Rgb);
            let _ = enc.write_header().and_then(|mut w| w.write_image_data(&px));
        }
        if let Ok(code) = std::env::var("MEDIA_EVAL") {
            println!("eval: {}", eval(app, 0, &code));
        }
        println!("shot {url}: {}", eval(app, 0, "[...document.querySelectorAll('video')].map((v) => (v.paused ? 'p' : 'P') + v.readyState + (v.error ? 'E' + v.error.code : '') + (v.__m ? 'h' + !!v.__m.h : '')).join(' ') + ' in=' + document.querySelectorAll('.in').length + '/' + document.querySelectorAll('.reveal').length + ' vh=' + innerHeight"));
        return true;
    }
    if let Ok(url) = std::env::var("MEDIA_BENCH") {
        bench(app, &url);
        return true;
    }
    if child {
        println!("child: restoring session in a new process");
        assert!(app.restore_session(), "no session");
        for i in 0..app.tabs.len() {
            app.active = i;
            app.ensure_live();
            pump(app, 300);
        }
        let s0 = eval(app, 0, STATE);
        let s1 = eval(app, 1, STATE);
        println!("  tab 0 after revive: {s0}\n  tab 1 after revive: {s1}");
        let paused0 = eval(app, 0, "v.paused && Math.abs(v.currentTime - 2.5) < 0.15 && v.readyState === 4");
        c.check("paused tab: currentTime 2.5 and paused survive", paused0 == "true", s0);
        let saved = eval(app, 1, "window.__saved");
        let playing1 = wait(app, 1, "!v.paused && v.currentTime > window.__saved + 0.3", 5);
        c.check("playing tab: resumes from saved position", playing1, format!("saved {saved}, now {}", eval(app, 1, STATE)));
        let pause_fired = eval(app, 1, "window.__ev.includes('pause')");
        c.check("hibernate fired pause", pause_fired == "true", String::new());
        println!("MEDIA CHILD {} passed, {} failed", c.0, c.1);
        return c.1 == 0;
    }

    // 1. Progressive MP4 (H.264/AAC) with controls, painted by the CPU renderer.
    app.renderer = Some(crate::render::Renderer::offscreen(crate::render::Want::Cpu, app.w as u32, app.h as u32));
    app.new_tab(&page("play.html"));
    let meta = wait(app, 0, "v.readyState === 4", 10);
    c.check("loadedmetadata + canplay", meta, eval(app, 0, STATE));
    let t0 = Instant::now();
    eval(app, 0, "(v.muted = true, v.play().then(() => __ev.push('resolved')), 1)");
    let playing = wait(app, 0, "v.currentTime > 1.0", 6);
    let dt = t0.elapsed().as_secs_f64();
    c.check("plays (currentTime advances)", playing, format!("{} after {dt:.2}s", eval(app, 0, STATE)));
    c.check("play() resolves, events", eval(app, 0, "['play','playing','resolved','timeupdate'].every((e) => __ev.includes(e))") == "true", eval(app, 0, "__ev.join(',')"));
    let stats = eval(app, 0, "JSON.stringify(v.getVideoPlaybackQuality())");
    println!("  playback quality: {stats}");
    // A frame is composited at the element's box: sample the centre of the video.
    let mut buf = vec![0u32; app.w * app.h];
    app.content_dirty = true;
    app.render_content(&mut buf);
    let t1 = Instant::now();
    if let Some(px) = app.renderer.as_mut().and_then(|r| r.present()) {
        buf.copy_from_slice(&px[..app.h * app.w]);
    }
    println!("  frame render+present {:.1} ms (cpu renderer)", t1.elapsed().as_secs_f64() * 1000.0);
    if let Ok(path) = std::env::var("MEDIA_PNG") {
        let px: Vec<u8> = buf.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
        if let Ok(f) = std::fs::File::create(&path) {
            let mut enc = png::Encoder::new(std::io::BufWriter::new(f), app.w as u32, app.h as u32);
            enc.set_color(png::ColorType::Rgb);
            let _ = enc.write_header().and_then(|mut w| w.write_image_data(&px));
        }
    }
    let rect = eval(app, 0, "(() => { const r = v.getBoundingClientRect(); return [r.left, r.top, r.width, r.height].join(' '); })()");
    let r: Vec<f64> = rect.split(' ').filter_map(|s| s.parse().ok()).collect();
    if r.len() == 4 {
        let (cx, cy) = ((r[0] + r[2] / 2.0) as usize, (r[1] + r[3] / 3.0) as usize + CHROME_H);
        let colored = (0..20).filter(|k| { let p = buf[(cy + k) * app.w + cx - 10 + k]; p != 0xffffff && p != 0 }).count();
        let bar = buf[((r[1] + r[3]) as usize - 4 + CHROME_H) * app.w + (r[0] as usize + 60)];
        c.check("frame composited at the element box", colored > 10, format!("rect {rect}, {colored}/20 coloured px"));
        let (r8, g8, b8) = ((bar >> 16) & 255, (bar >> 8) & 255, bar & 255);
        // Translucent black over any frame colour stays below ~105 per channel.
        c.check("native controls painted", r8 < 110 && g8 < 110 && b8 < 110, format!("bar px {bar:06x}"));
    }
    eval(app, 0, "(v.pause(), v.currentTime = 2.5, 1)");
    let seeked = wait(app, 0, "!v.seeking && __ev.includes('seeked')", 5);
    c.check("pause + seek", seeked && eval(app, 0, "v.paused && Math.abs(v.currentTime - 2.5) < 0.1") == "true", eval(app, 0, STATE));
    c.check("canPlayType", eval(app, 0, "[v.canPlayType('video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\"'), v.canPlayType('video/ogg'), MediaSource.isTypeSupported('video/webm; codecs=\"vp9\"')].join()") == "probably,,false", String::new());

    // 2. WebM (VP9/Opus) progressive, then MSE (fragmented MP4 appended from JS).
    app.new_tab(&page("webm.html"));
    let webm = wait(app, 1, "v.readyState === 4 && v.videoWidth === 320", 10);
    if !webm && eval(app, 1, "v.error && v.error.code") == "4" {
        // Windows Server images ship without the VP9 / WebM store extensions.
        println!("  SKIP WebM VP9/Opus decodes: no VP9/WebM decoder on this machine (MEDIA_ERR_SRC_NOT_SUPPORTED)");
    } else {
        c.check("WebM VP9/Opus decodes", webm, eval(app, 1, STATE));
    }
    app.new_tab(&page("mse.html"));
    let mse = wait(app, 2, "window.__mse === 'ended' && v.readyState === 4", 10);
    c.check("MSE: sourceopen, appendBuffer, updateend, endOfStream", mse, { let e = format!("[window.__mse, v.buffered.length && v.buffered.end(0).toFixed(2), {}", &STATE[1..]); eval(app, 2, &e) });
    eval(app, 2, "(v.muted = true, v.play(), 1)");
    let mse_play = wait(app, 2, "v.currentTime > 1.0", 6);
    c.check("MSE plays", mse_play, eval(app, 2, STATE));
    c.check("MSE ranges", eval(app, 2, "[v.buffered.length, v.buffered.start(0) < 0.1, Math.abs(v.buffered.end(0) - 4) < 0.15].join()") == "1,true,true", eval(app, 2, "v.buffered.end(0)"));

    // 3. Hibernate with tab 0 paused at 2.5 and tab 1 (MP4 again) playing; revive elsewhere.
    // preload="none" + poster: no player, poster painted at the box.
    app.new_tab(&page("poster.html"));
    pump(app, 1500);
    app.active = 3;
    app.content_dirty = true;
    let mut pbuf = vec![0u32; app.w * app.h];
    app.render_content(&mut pbuf);
    if let Some(px) = app.renderer.as_mut().and_then(|r| r.present()) {
        pbuf.copy_from_slice(&px[..app.h * app.w]);
    }
    let centre = pbuf[(120 + CHROME_H) * app.w + 160];
    c.check("poster shown, no player for preload=none", [16, 8, 0].iter().all(|&k| ((centre >> k) & 255).abs_diff((0x3366cc >> k) & 255) < 8) && eval(app, 3, "v.readyState") == "0", format!("centre px {centre:06x}, readyState {}", eval(app, 3, "v.readyState")));
    app.close_tab(3);
    app.close_tab(2);
    app.close_tab(1);
    app.new_tab(&page("play.html"));
    wait(app, 1, "v.readyState === 4", 10);
    eval(app, 1, "(v.muted = true, v.play(), 1)");
    wait(app, 1, "v.currentTime > 0.8", 6);
    eval(app, 1, "(window.__saved = v.currentTime, 1)");
    pump(app, 100);
    println!("  before hibernate: tab 0 {} | tab 1 {}", eval(app, 0, STATE), eval(app, 1, STATE));
    app.renderer = None;
    app.save_session();
    let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["--selftest-child", "--media"]).output().unwrap();
    print!("{}", String::from_utf8_lossy(&out.stdout));
    let child_ok = out.status.success();
    if !child_ok {
        println!("--- child stderr ---\n{}", String::from_utf8_lossy(&out.stderr).lines().take(20).collect::<Vec<_>>().join("\n"));
    }
    c.check("cross-process revive", child_ok, format!("exit {:?}", out.status.code()));
    panes(app, &mut c);
    println!("MEDIA {} passed, {} failed", c.0, c.1);
    c.1 == 0
}

/// Present the active tab with the app's renderer; returns the 0RGB window frame.
fn frame(app: &mut App) -> Vec<u32> {
    let mut buf = vec![0u32; app.w * app.h];
    app.content_dirty = true;
    app.render_content(&mut buf);
    if let Some(px) = app.renderer.as_mut().and_then(|r| r.present()) {
        buf.copy_from_slice(&px[..app.h * app.w]);
    }
    buf
}

fn near(p: u32, rgb: u32, tol: u32) -> bool {
    [16, 8, 0].iter().all(|&k| ((p >> k) & 255).abs_diff((rgb >> k) & 255) <= tol)
}

/// tests/media/panes.html (modelled on panes.kabeers.network), on the GPU renderer when there
/// is one: paint order, clipping, steady frames, IntersectionObserver-driven playback, poster.
fn panes(app: &mut App, c: &mut Checks) {
    app.renderer = Some(crate::render::Renderer::offscreen(crate::render::Want::Gpu, app.w as u32, app.h as u32));
    println!("  panes fixture on {}", app.renderer.as_ref().map_or("-", |r| r.backend()));
    let i = app.tabs.len();
    app.new_tab(&page("panes.html"));
    // Layout (and so IntersectionObserver) needs paints, as in the browser loop.
    let t0 = Instant::now();
    let mut started = false;
    while !started && t0.elapsed() < Duration::from_secs(10) {
        frame(app);
        pump(app, 50);
        started = eval(app, i, "!v.paused && v.currentTime > 0.3") == "true";
    }
    println!("  panes v1 started: {started} ({})", eval(app, i, STATE));
    let w = app.w;
    let px = move |b: &[u32], x: usize, y: usize| b[(y + CHROME_H) * w + x] & 0xffffff;
    let mut samples = Vec::new();
    let mut last = Vec::new();
    for _ in 0..6 {
        pump(app, 40);
        last = frame(app);
        samples.push(px(&last, 380, 200));
    }
    c.check("video frames steady on every repaint", samples.iter().all(|&p| near(p, 0xe0c040, 24)), format!("{samples:06x?}"));
    c.check("later content paints over the video", near(px(&last, 230, 130), 0xc00000, 8), format!("{:06x}", px(&last, 230, 130)));
    c.check("rounded overflow clip applies to the video", near(px(&last, 42, 42), 0xf4f1ec, 8), format!("{:06x}", px(&last, 42, 42)));
    let st = |app: &mut App| eval(app, i, "['v1','v2','v3'].map((id) => { const e = document.getElementById(id); return e.paused + '/' + e.readyState; }).join(' ')");
    let s0 = st(app);
    c.check("IntersectionObserver: only the visible clip plays", s0 == "false/4 true/0 true/4", s0);
    c.check("preload=none shows its poster", near(px(&last, 80, 445 + 60), 0x3366cc, 8), format!("{:06x}", px(&last, 80, 505)));
    app.scroll_by(1500.0);
    frame(app); // the viewport scroll reaches the document when it is painted
    let moved = wait(app, i, "!document.getElementById('v3').paused && document.getElementById('v1').paused", 5);
    c.check("IntersectionObserver follows scrolling", moved, st(app));
    app.renderer = None;
}
