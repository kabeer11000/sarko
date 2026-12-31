//! `browser --selftest --media`: progressive playback, MSE, controls painting, and a
//! cross-process hibernate/revive that checks currentTime and paused survive. Fixtures in
//! tests/media (audio muted).

use super::Req;
use crate::chrome::CHROME_H;
use crate::engine::App;
use std::time::{Duration, Instant};

fn page(name: &str) -> String {
    let path = crate::tests_dir().join("media").join(name);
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

use crate::common::process_cpu_ms as cpu_ms;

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
    // Paused seeks spread over the clip (scroll scrubbing): command to the new frame.
    eval(app, 0, "(v.pause(), 1)");
    pump(app, 100);
    let dur: f64 = eval(app, 0, "v.duration").parse().unwrap_or(0.0);
    let players: Vec<_> = crate::arena::outside(|| super::PLAYERS.lock().unwrap().iter().map(|e| (e.handle, e.player.shared.clone())).collect());
    for (h, shared) in players {
        let mut ms: Vec<f64> = (0..40)
            .map(|k| {
                let t = dur * ((k * 17) % 40) as f64 / 40.0;
                let t0 = Instant::now();
                super::execute(Req { op: 204, h, sb: 0, a: t, b: 0.0, data: &[] });
                while shared.lock().unwrap().seeking && t0.elapsed() < Duration::from_secs(2) {
                    std::thread::sleep(Duration::from_micros(200));
                }
                t0.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        println!("  paused seek: median {:.1} ms, max {:.1} ms (40 seeks)", ms[20], ms[39]);
    }
}

pub fn run(app: &mut App, child: bool) -> bool {
    let mut c = Checks(0, 0);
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
        // MSE tab (tab 2, bytes appended by the page, no endOfStream): the appended data must
        // survive hibernation (kept in the tab, re-appended) and play on from 1.0 s.
        let mse_back = wait(app, 2, "v.readyState >= 3 && v.videoWidth > 0 && Math.abs(v.currentTime - 1.0) < 0.2", 8);
        c.check("MSE tab: appended media survives revive", mse_back, eval(app, 2, STATE));
        eval(app, 2, "(v.muted = true, v.play(), 1)");
        let mse_plays = wait(app, 2, "v.currentTime > 1.5", 6);
        c.check("MSE tab: plays after revive", mse_plays, eval(app, 2, STATE));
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
    // Out of view and muted: no video decoding while currentTime runs on exactly; decoding
    // resumes back in view (player.rs update_idle, media::set_visibility).
    eval(app, 0, "(v.style.marginTop = '5000px', v.getBoundingClientRect(), 1)");
    pump(app, 150);
    eval(app, 0, "(window.__q0 = v.getVideoPlaybackQuality().totalVideoFrames, window.__t0 = v.currentTime, 1)");
    let t1 = Instant::now();
    pump(app, 600);
    let dt = t1.elapsed().as_secs_f64();
    let idle = eval(app, 0, "[v.getVideoPlaybackQuality().totalVideoFrames - __q0, v.currentTime - __t0, v.paused].join()");
    let f: Vec<f64> = idle.split(',').map(|x| x.parse().unwrap_or(f64::NAN)).collect();
    c.check("out of view, muted: no video decoding, currentTime exact", f.len() == 3 && f[0] == 0.0 && (f[1] - dt).abs() < 0.12, format!("frames, time advanced: {idle} in {dt:.2}s"));
    eval(app, 0, "(v.style.marginTop = '0px', v.getBoundingClientRect(), window.__q1 = v.getVideoPlaybackQuality().totalVideoFrames, 1)");
    let back = wait(app, 0, "v.getVideoPlaybackQuality().totalVideoFrames > __q1 + 3 && !v.paused && !v.seeking", 3);
    c.check("back in view: decoding resumes", back, eval(app, 0, STATE));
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
        // The GPU page composites the frame as its own layer (render/video.rs): the same pixels
        // as the CPU raster, with the controls over them.
        let cpu = std::mem::replace(&mut app.renderer, Some(crate::render::Renderer::offscreen(crate::render::Want::Gpu, app.w as u32, app.h as u32)));
        if app.renderer.as_ref().is_some_and(|r| r.backend().starts_with("gpu")) {
            let mut gpu = vec![0u32; app.w * app.h];
            app.content_dirty = true;
            app.render_content(&mut gpu);
            if let Some(px) = app.renderer.as_mut().and_then(|r| r.present()) {
                gpu.copy_from_slice(&px[..app.h * app.w]);
            }
            let near = |a: u32, b: u32| [16, 8, 0].iter().all(|&k| ((a >> k) & 255).abs_diff((b >> k) & 255) < 40);
            let at = |fx: f64, fy: f64| (r[1] + r[3] * fy) as usize * app.w + CHROME_H * app.w + (r[0] + r[2] * fx) as usize;
            let points = [(0.1, 0.1), (0.5, 0.3), (0.9, 0.5), (0.3, 0.7), (0.2, 0.97)];
            let same = points.iter().filter(|p| near(gpu[at(p.0, p.1)], buf[at(p.0, p.1)])).count();
            c.check("GPU video layer matches the CPU frame", same >= 4, format!("{same}/5 points; centre {:06x} vs {:06x}", gpu[at(0.5, 0.3)], buf[at(0.5, 0.3)]));
        } else {
            println!("  (GPU video layer skipped: no GPU)");
        }
        app.renderer = cpu;
    }
    eval(app, 0, "(v.pause(), v.currentTime = 2.5, 1)");
    let seeked = wait(app, 0, "!v.seeking && __ev.includes('seeked')", 5);
    c.check("pause + seek", seeked && eval(app, 0, "v.paused && Math.abs(v.currentTime - 2.5) < 0.1") == "true", eval(app, 0, STATE));
    c.check("canPlayType", eval(app, 0, "[v.canPlayType('video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\"'), v.canPlayType('video/ogg'), MediaSource.isTypeSupported('video/webm; codecs=\"vp9\"') === (v.canPlayType('video/webm; codecs=\"vp9\"') === 'probably')].join()") == "probably,,true", String::new());

    c.check("<source media>: a source whose condition does not match is skipped", eval(app, 0, "(() => { const x = document.createElement('video'); x.innerHTML = '<source src=\\'a.mp4\\' media=\\'(max-width: 1px)\\'><source src=\\'b.mp4\\' media=\\'(min-width: 1px)\\'>'; x.load(); return x.currentSrc.endsWith('/b.mp4'); })()") == "true", String::new());

    // A clip of one frame from bytes the page holds; one of 20x20, which Windows cannot decode.
    let clip = std::fs::read(crate::tests_dir().join("media/one-frame.mp4")).unwrap_or_default();
    eval(app, 0, &format!("(window.__b = new Uint8Array({clip:?}), window.__held = [URL.createObjectURL(new Blob([__b], {{ type: 'video/mp4' }})), 'data:video/mp4;base64,' + btoa(String.fromCharCode(...__b)), 'tiny.mp4'].map((u) => {{ const x = document.createElement('video'); x.muted = true; x.src = u; return x; }}), 1)"));
    let held = wait(app, 0, "__held[0].readyState === 4 && __held[1].readyState === 4 && !!__held[2].error", 10);
    c.check("blob: and data: URLs play, one without a picture is an error", held, eval(app, 0, "__held.map((x) => [x.readyState, x.videoWidth, x.error && x.error.code]).join(' ')"));
    eval(app, 0, "(__held.forEach((x) => { x.removeAttribute('src'); x.load(); }), 1)");

    match super::player::share_selfcheck() {
        Some(r) => c.check("zero-copy: a shared frame reaches the D3D12 device", r.is_ok(), r.err().unwrap_or_default()),
        None => println!("  (zero-copy skipped: no D3D12 adapter)"),
    }

    // 2. WebM (VP9/Opus) progressive, then MSE (fragmented MP4 appended from JS).
    app.new_tab(&page("webm.html"));
    let webm = wait(app, 1, "v.readyState === 4 && v.videoWidth === 320", 10);
    c.check("WebM VP9/Opus decodes", webm, eval(app, 1, STATE));
    app.new_tab(&page("mse.html"));
    let mse = wait(app, 2, "window.__mse === 'ended' && v.readyState === 4", 10);
    c.check("MSE: sourceopen, appendBuffer, updateend, endOfStream", mse, { let e = format!("[window.__mse, v.buffered.length && v.buffered.end(0).toFixed(2), {}", &STATE[1..]); eval(app, 2, &e) });
    eval(app, 2, "(v.muted = true, v.play(), 1)");
    let mse_play = wait(app, 2, "v.currentTime > 1.0", 6);
    c.check("MSE plays", mse_play, eval(app, 2, STATE));
    c.check("MSE ranges", eval(app, 2, "[v.buffered.length, v.buffered.start(0) < 0.1, Math.abs(v.buffered.end(0) - 4) < 0.15].join()") == "1,true,true", eval(app, 2, "v.buffered.end(0)"));
    // MSE with the WebM byte stream format (VP9 video + Opus audio), where the decoders exist.
    app.new_tab(&page("mse-webm.html"));
    wait(app, 3, "typeof window.__mse === 'string'", 5);
    if eval(app, 3, "MediaSource.isTypeSupported('video/webm; codecs=\"vp9\"') && MediaSource.isTypeSupported('audio/webm; codecs=\"opus\"')") == "true" {
        let ok = wait(app, 3, "window.__mse === 'ended' && v.readyState >= 3 && v.videoWidth === 320", 10);
        c.check("MSE WebM: VP9 + Opus append and decode", ok, { let e = format!("[window.__mse, v.buffered.length && v.buffered.end(0).toFixed(2), {}", &STATE[1..]); eval(app, 3, &e) });
        eval(app, 3, "(v.play(), 1)");
        c.check("MSE WebM plays", wait(app, 3, "v.currentTime > 1.0", 6), eval(app, 3, STATE));
    } else {
        println!("  (MSE WebM skipped: no VP9/Opus decoder installed)");
    }
    app.close_tab(3);
    // Fragmented MP4 with AV1 video and Opus audio (dOps), where the decoders exist.
    app.new_tab(&page("mse-av1.html"));
    wait(app, 3, "typeof window.__mse === 'string'", 5);
    if eval(app, 3, "MediaSource.isTypeSupported('video/mp4; codecs=\"av01.0.00M.08\"') && MediaSource.isTypeSupported('audio/mp4; codecs=\"opus\"')") == "true" {
        let ok = wait(app, 3, "window.__mse === 'ended' && v.readyState >= 3 && v.videoWidth === 320", 10);
        c.check("MSE MP4: AV1 + Opus append and decode", ok, { let e = format!("[window.__mse, v.buffered.length && v.buffered.end(0).toFixed(2), {}", &STATE[1..]); eval(app, 3, &e) });
        eval(app, 3, "(v.play(), 1)");
        c.check("MSE AV1 plays", wait(app, 3, "v.currentTime > 1.0", 6), eval(app, 3, STATE));
    } else {
        println!("  (MSE AV1 skipped: no GPU AV1 decoder or no Opus decoder; SARKO_MEDIA_AV1=1 tests the software path)");
    }
    app.close_tab(3);

    // WebM with alpha (alpha.rs): the page shows through the transparent half, before and after
    // a paused seek, on both renderers. Closed again below.
    app.new_tab(&page("alpha.html"));
    wait(app, 3, "typeof window.__ev === 'object'", 5);
    if eval(app, 3, "v.canPlayType('video/webm; codecs=\"vp9\"')") == "probably" {
        let ready = wait(app, 3, "v.readyState === 4 && v.videoWidth === 128", 10);
        c.check("WebM alpha loads", ready, eval(app, 3, STATE));
        app.active = 3;
        for (when, red_right) in [("first frame", true), ("after seek to 1.5 s", false)] {
            if !red_right {
                eval(app, 3, "(v.currentTime = 1.5, 1)");
                wait(app, 3, "!v.seeking && __ev.includes('seeked')", 5);
            }
            for want in [crate::render::Want::Cpu, crate::render::Want::Gpu] {
                let other = app.renderer.replace(crate::render::Renderer::offscreen(want, app.w as u32, app.h as u32));
                let gpu = app.renderer.as_ref().is_some_and(|r| r.backend().starts_with("gpu"));
                if want == crate::render::Want::Cpu || gpu {
                    let mut buf = vec![0u32; app.w * app.h];
                    app.content_dirty = true;
                    app.render_content(&mut buf);
                    if let Some(px) = app.renderer.as_mut().and_then(|r| r.present()) {
                        buf.copy_from_slice(&px[..app.h * app.w]);
                    }
                    let at = |x: usize| buf[(64 + CHROME_H) * app.w + x];
                    let (clear, solid) = if red_right { (at(32), at(96)) } else { (at(96), at(32)) };
                    let near = |a: u32, b: u32| [16, 8, 0].iter().all(|&k| ((a >> k) & 255).abs_diff((b >> k) & 255) < 40);
                    c.check(&format!("WebM alpha {when}, {}", if gpu { "GPU" } else { "CPU" }), near(clear, 0x00aa00) && near(solid, 0xff0000), format!("transparent half {clear:06x}, opaque half {solid:06x}"));
                }
                app.renderer = other;
            }
        }
    } else {
        println!("  (WebM alpha skipped: no VP9 decoder installed)");
    }
    app.close_tab(3);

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
    // MSE without endOfStream (YouTube appends as it plays): reads return what has been
    // appended instead of waiting for whole Media Foundation read blocks.
    app.new_tab(&page("mse-open.html"));
    let open = wait(app, 4, "v.readyState >= 3 && v.currentTime > 0.5 && v.videoWidth > 0", 10);
    c.check("MSE plays before endOfStream", open, eval(app, 4, STATE));
    // Seek past what was appended: waits (no clock running over missing media), then plays on
    // from the target once the rest is appended.
    app.new_tab(&page("mse-seek.html"));
    wait(app, 5, "window.__mse === 'half' && v.readyState >= 3", 10);
    let buffered = eval(app, 5, "v.buffered.end(0).toFixed(2)");
    eval(app, 5, "(v.play(), v.currentTime = 3.2, 1)");
    let waits = wait(app, 5, "__ev.includes('waiting') && v.readyState === 1", 5);
    pump(app, 500);
    c.check("MSE seek past buffered: waiting, clock holds", waits && eval(app, 5, "Math.abs(v.currentTime - 3.2) < 0.05") == "true", format!("buffered to {buffered}, {}", eval(app, 5, STATE)));
    eval(app, 5, "(__more(), 1)");
    let resumed = wait(app, 5, "v.readyState >= 3 && v.currentTime > 3.4 && !v.paused", 8);
    c.check("MSE seek: resumes from the target once appended", resumed, eval(app, 5, STATE));
    app.close_tab(5);
    // play() before any data (YouTube): no `playing`, no running clock until there is a frame.
    app.new_tab(&page("mse-late.html"));
    wait(app, 5, "window.__mse === 'open'", 10);
    eval(app, 5, "(v.play(), 1)");
    pump(app, 500);
    let early = eval(app, 5, STATE);
    c.check("MSE play() before data: not playing, clock holds", eval(app, 5, "v.readyState === 0 && v.currentTime < 0.05 && !__ev.includes('playing')") == "true", early);
    eval(app, 5, "(__go(), 1)");
    let started = wait(app, 5, "window.__atPlaying >= 3 && v.currentTime > 0.3", 8);
    c.check("MSE play() before data: playing once a frame is there", started, eval(app, 5, STATE));
    app.close_tab(5);
    app.close_tab(4);
    app.close_tab(3);
    app.close_tab(2);
    app.close_tab(1);
    app.new_tab(&page("play.html"));
    wait(app, 1, "v.readyState === 4", 10);
    eval(app, 1, "(v.muted = true, v.play(), 1)");
    wait(app, 1, "v.currentTime > 0.8", 6);
    eval(app, 1, "(window.__saved = v.currentTime, 1)");
    pump(app, 100);
    // Tab 2: MSE (bytes appended by the page, no endOfStream), paused at 1.0 s.
    app.new_tab(&page("mse-open.html"));
    wait(app, 2, "v.readyState >= 3 && v.videoWidth > 0", 10);
    eval(app, 2, "(v.pause(), v.currentTime = 1.0, 1)");
    wait(app, 2, "!v.seeking && Math.abs(v.currentTime - 1.0) < 0.15", 5);
    println!("  before hibernate: tab 0 {} | tab 1 {}", eval(app, 0, STATE), eval(app, 1, STATE));
    app.renderer = None;
    app.save_session();
    let out = std::process::Command::new(crate::common::child_exe()).args(["--selftest-child", "--media"]).output().unwrap();
    print!("{}", String::from_utf8_lossy(&out.stdout));
    let child_ok = out.status.success();
    if !child_ok {
        println!("--- child stderr ---\n{}", String::from_utf8_lossy(&out.stderr).lines().take(20).collect::<Vec<_>>().join("\n"));
    }
    c.check("cross-process revive", child_ok, format!("exit {:?}", out.status.code()));
    println!("MEDIA {} passed, {} failed", c.0, c.1);
    c.1 == 0
}
