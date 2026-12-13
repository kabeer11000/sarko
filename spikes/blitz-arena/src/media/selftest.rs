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

pub fn run(app: &mut App, child: bool) -> bool {
    let mut c = Checks(0, 0);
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
    app.renderer = Some(crate::render::Renderer::offscreen(crate::render::Want::Cpu, app.w as u32, (app.h - CHROME_H) as u32));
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
    println!("  playback quality: {stats}; frame stats {}", eval(app, 0, "__sarko_dom.N(209, v.__m.h).join(' ')"));
    // A frame is composited at the element's box: sample the centre of the video.
    let mut buf = vec![0u32; app.w * app.h];
    app.content_dirty = true;
    app.render_content(&mut buf);
    let rect = eval(app, 0, "(() => { const r = v.getBoundingClientRect(); return [r.left, r.top, r.width, r.height].join(' '); })()");
    let r: Vec<f64> = rect.split(' ').filter_map(|s| s.parse().ok()).collect();
    if r.len() == 4 {
        let (cx, cy) = ((r[0] + r[2] / 2.0) as usize, (r[1] + r[3] / 3.0) as usize + CHROME_H);
        let colored = (0..20).filter(|k| { let p = buf[(cy + k) * app.w + cx - 10 + k]; p != 0xffffff && p != 0 }).count();
        let bar = buf[((r[1] + r[3]) as usize - 16 + CHROME_H) * app.w + (r[0] as usize + 60)];
        c.check("frame composited at the element box", colored > 10, format!("rect {rect}, {colored}/20 coloured px"));
        c.check("native controls painted", bar != 0xffffff, format!("bar px {bar:06x}"));
    }
    eval(app, 0, "(v.pause(), v.currentTime = 2.5, 1)");
    let seeked = wait(app, 0, "!v.seeking && __ev.includes('seeked')", 5);
    c.check("pause + seek", seeked && eval(app, 0, "v.paused && Math.abs(v.currentTime - 2.5) < 0.1") == "true", eval(app, 0, STATE));
    c.check("canPlayType", eval(app, 0, "[v.canPlayType('video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\"'), v.canPlayType('video/ogg'), MediaSource.isTypeSupported('video/webm; codecs=\"vp9\"')].join()") == "probably,,false", String::new());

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

    // 3. Hibernate with tab 0 paused at 2.5 and tab 1 (MP4 again) playing; revive elsewhere.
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
    println!("MEDIA {} passed, {} failed", c.0, c.1);
    c.1 == 0
}
