//! `browser --selftest --anim`: CSS animations, transitions, events, element.animate(),
//! prefers-reduced-motion, frames only while animating, and a cross-process revive in the
//! middle of an animation. Deterministic: a manual clock moves only when the test says so.
//! `ANIM_BENCH=1` adds frame-time and CPU numbers (tests/anim-bench.html, CPU renderer).

use crate::chrome::CHROME_H;
use crate::engine::App;
use std::time::{Duration, Instant};

fn page(name: &str) -> String {
    let path = crate::tests_dir().join(name);
    format!("file:///{}", path.display().to_string().replace('\\', "/"))
}

/// Run JS in the active tab and return `String(expr)` (through document.title).
fn eval(app: &mut App, expr: &str) -> String {
    let i = app.active;
    let tab = &app.tabs[i];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return "<no tab>".into() };
    if !r.js.has_ctx() {
        return "<no js>".into();
    }
    let ctx = r.js.ctx as *mut crate::js::Context;
    let code = format!("try {{ document.title = 'R:' + String({expr}); }} catch (e) {{ document.title = 'R:ERR ' + e; }}");
    a.enter(|| crate::js::eval(ctx, &code, "anim-selftest"));
    app.refresh_title(i);
    app.tabs[i].title.strip_prefix("R:").unwrap_or(&app.tabs[i].title).to_string()
}

/// One browser-loop iteration that paints: JS timers, then a frame. Returns whether the
/// engine asked for another frame.
fn frame(app: &mut App, buf: &mut [u32]) -> bool {
    app.pump_network();
    app.tick_js();
    app.content_dirty = false;
    app.render_content(buf);
    app.tick_js(); // promise jobs and handlers queued by animation events
    app.content_dirty
}

fn load(app: &mut App, url: &str) -> bool {
    app.new_tab(url);
    let t0 = Instant::now();
    let mut buf = vec![0u32; app.w * app.h];
    while t0.elapsed() < Duration::from_secs(10) {
        app.pump_network();
        app.tick_js();
        let t = &app.tabs[app.active];
        if t.doc_req.is_none() && t.pending == 0 && t.root().is_some_and(|r| r.js.has_ctx() && !r.js.busy()) {
            app.content_dirty = true;
            app.render_content(&mut buf); // opens the first-paint gate
            if app.tabs[app.active].load.gate.is_none() {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

fn with_node<T>(app: &App, id: &str, f: impl Fn(&blitz_dom::Node) -> T) -> Option<T> {
    let r = app.tabs[app.active].root()?;
    let n = r.doc.get_element_by_id(id)?;
    r.doc.get_node(n).map(f)
}

fn opacity(app: &App, id: &str) -> f32 {
    with_node(app, id, |n| n.primary_styles().map_or(-1.0, |s| s.get_effects().opacity)).unwrap_or(-1.0)
}

fn width(app: &App, id: &str) -> f32 {
    with_node(app, id, |n| n.final_layout().size.width).unwrap_or(-1.0)
}

fn px(app: &App, buf: &[u32], x: usize, y: usize) -> u32 {
    buf[(CHROME_H + y) * app.w + x]
}

fn near_px(a: u32, b: u32) -> bool {
    (0..3).all(|k| ((a >> (k * 8)) & 255).abs_diff((b >> (k * 8)) & 255) <= 3)
}

fn hash(app: &App, buf: &[u32]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    buf[CHROME_H * app.w..].hash(&mut h);
    h.finish()
}

struct Checks(u32, u32);
impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: impl std::fmt::Display) {
        println!("  {} {name} {detail}", if ok { "PASS" } else { "FAIL" });
        if ok { self.0 += 1 } else { self.1 += 1 }
    }
    fn near(&mut self, name: &str, got: f32, want: f32) {
        self.check(name, (got - want).abs() < 0.01, format!("(got {got:.3}, want {want:.3})"));
    }
}

pub fn run(app: &mut App, child: bool) -> bool {
    super::use_manual_clock();
    blitz_dom::SARKO_REDUCED_MOTION.store(false, std::sync::atomic::Ordering::Relaxed);
    let mut c = Checks(0, 0);
    let mut buf = vec![0u32; app.w * app.h];
    if child {
        println!("child: restoring session in a new process");
        assert!(app.restore_session(), "no session");
        app.active = 0;
        app.ensure_live();
        frame(app, &mut buf);
        let want: u64 = std::env::var("EXPECT").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        c.near("revived mid-animation at the hibernated frame (#h opacity)", opacity(app, "h"), 0.3);
        c.check("revived frame pixel-identical to the parent's last frame", hash(app, &buf) == want, "");
        super::advance(400);
        frame(app, &mut buf);
        c.near("animation continues after revive (+400 ms)", opacity(app, "h"), 0.5);
        let starts = eval(app, "__ev.filter((e) => e.startsWith('animationstart:h')).length");
        c.check("no animationstart re-fired after revive", starts == "1", starts);
        println!("child: {} passed, {} failed", c.0, c.1);
        return c.1 == 0;
    }

    let _ = std::fs::remove_file(app.dir.join("session.txt"));
    c.check("fixture loads", load(app, &page("anim.html")), "");
    let animating = frame(app, &mut buf); // t = 0
    c.near("t=0: #a starts at opacity 0", opacity(app, "a"), 0.0);
    c.check("frames requested while animating", animating, "");

    super::advance(500);
    frame(app, &mut buf);
    c.near("t=500: #a opacity 0.25 (linear)", opacity(app, "a"), 0.25);
    c.check("t=500: transform painted (box moved 50 px right)", px(app, &buf, 25, 20) == 0xffffff && near_px(px(app, &buf, 120, 20), 0xffbfbf), format!("{:06x} {:06x}", px(app, &buf, 25, 20), px(app, &buf, 120, 20)));
    let ev = eval(app, "__ev.join(' ')");
    c.check("animationstart events", ev.contains("animationstart:a:slide:0") && ev.contains("animationstart:i:blink:0"), &ev);
    c.check("animationiteration event", ev.contains("animationiteration:i:blink:0.3"), &ev);

    eval(app, "document.getElementById('t').className = 'off'");
    frame(app, &mut buf);
    super::advance(250);
    frame(app, &mut buf);
    c.near("transition: #t opacity 0.75 after 250 of 1000 ms", opacity(app, "t"), 0.75);
    super::advance(800);
    frame(app, &mut buf);
    c.near("transition: #t done", opacity(app, "t"), 0.0);
    let ev = eval(app, "__ev.join(' ')");
    c.check("transitionrun/start/end events", ev.contains("transitionrun:t:opacity") && ev.contains("transitionstart:t:opacity") && ev.contains("transitionend:t:opacity:1"), &ev);
    c.check("animationend event (3 x 300 ms)", ev.contains("animationend:i:blink:0.9"), &ev);
    eval(app, "document.getElementById('t').className = ''");
    frame(app, &mut buf);
    super::advance(100);
    frame(app, &mut buf);
    eval(app, "document.getElementById('t').style.display = 'none'");
    frame(app, &mut buf);
    let ev = eval(app, "__ev.join(' ')");
    c.check("transitioncancel event", ev.contains("transitioncancel:t:opacity"), &ev);

    // Web Animations (anim/waapi.js). Their timeline is the rAF frame clock, not the manual
    // one, so the checks seek with currentTime / finish() instead of waiting.
    let r = eval(app, "(window.__wa = document.getElementById('w').animate([{ opacity: 1 }, { opacity: 0 }], { duration: 400, fill: 'forwards' }), __wa.finished.then(() => __ev.push('wa:finished')), __wa.playState)");
    c.check("element.animate() returns a running Animation", r == "running", &r);
    // Seek while paused: a running animation moves on by one display refresh whenever a
    // refresh passes between the seek and the next frame (as in every browser), which made
    // exact checks here depend on machine load.
    eval(app, "__wa.pause(), __wa.currentTime = 200");
    frame(app, &mut buf);
    c.near("WAAPI: opacity 0.5 at 200 of 400 ms", opacity(app, "w"), 0.5);
    let ct = eval(app, "__wa.currentTime");
    c.check("WAAPI: currentTime 200", ct == "200", &ct);
    super::advance(200);
    frame(app, &mut buf);
    c.near("WAAPI: paused holds opacity", opacity(app, "w"), 0.5);
    let st = eval(app, "__wa.playState + ' ' + __wa.currentTime");
    c.check("WAAPI: paused state", st == "paused 200", &st);
    eval(app, "__wa.play(), __wa.finish()");
    frame(app, &mut buf);
    frame(app, &mut buf);
    c.near("WAAPI: finished, fill forwards", opacity(app, "w"), 0.0);
    let st = eval(app, "__wa.playState + ' ' + __ev.includes('wa:finished')");
    c.check("WAAPI: finished promise resolves", st == "finished true", &st);
    let n = eval(app, "document.getElementById('a').getAnimations().map((a) => a.animationName).join()");
    c.check("getAnimations() lists the filling CSS animation", n == "slide", &n);
    let early = eval(app, "(() => { const d = document.createElement('div'); d.style.cssText = 'animation: show 9s; transition: left 9s'; document.body.append(d); getComputedStyle(d).left; d.style.left = '9px'; window.__d = d; window.__da = d.getAnimations(); return __da.map((a) => a.animationName || a.transitionProperty).join(); })()");
    frame(app, &mut buf);
    let same = eval(app, "(() => { const l = __d.getAnimations(); const same = l.length === 2 && l.every((a, i) => a === __da[i]); const out = same || l.map((a) => (a.animationName || a.transitionProperty) + ':' + __da.indexOf(a)).join(); __d.remove(); return out; })()");
    c.check("getAnimations() before a frame flushes style and keeps the objects", early == "left,show" && same == "true", format!("{early} {same}"));
    eval(app, "(window.__wc = document.getElementById('w').animate({ transform: ['translateX(0)', 'translateX(100px)'] }, 1000), __wc.finished.catch((e) => __ev.push('wa:' + e.name)), 1)");
    frame(app, &mut buf);
    eval(app, "__wc.cancel()");
    frame(app, &mut buf);
    let st = eval(app, "__wc.playState + ' ' + __ev.includes('wa:AbortError')");
    c.check("WAAPI: cancel() rejects finished with AbortError", st == "idle true", &st);
    let ev = eval(app, "__ev.filter((e) => e.includes('__sarko')).length");
    c.check("internal WAAPI animations fire no page events", ev == "0", &ev);
    // Samples of a display:none element do not repaint (document.rs sarko_set_anim_decls) but
    // read exactly, even when seek and read share a script turn. (Its descendants read their
    // unanimated style: blitz's on-demand style for display:none subtrees skips the samplers.)
    eval(app, "(window.__wh = document.createElement('div'), __wh.style.display = 'none', document.body.append(__wh), window.__wh1 = __wh.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 400, fill: 'forwards' }), 1)");
    frame(app, &mut buf);
    let o = eval(app, "(__wh1.currentTime = 100, getComputedStyle(__wh).opacity) + ' ' + (__wh1.currentTime = 300, getComputedStyle(__wh).opacity)");
    c.check("WAAPI on a display:none element reads exactly", o == "0.75 0.25", &o);
    eval(app, "(__wh.remove(), 1)");

    // Layout-affecting animation.
    eval(app, "document.getElementById('l').className = 'go'");
    frame(app, &mut buf);
    super::advance(500);
    frame(app, &mut buf);
    c.near("width animation relayouts (#l 10 -> 210 px, half way)", width(app, "l") / 100.0, 1.1);

    // Hover transition through the real input path.
    app.pointer_move(50.0, 370.0, Default::default());
    frame(app, &mut buf);
    super::advance(200);
    frame(app, &mut buf);
    c.near("hover transition: #hv opacity 0.5 after 200 of 400 ms", opacity(app, "hv"), 0.5);
    app.pointer_leave();
    frame(app, &mut buf);

    // prefers-reduced-motion
    super::set_reduced_motion(app, true);
    frame(app, &mut buf);
    let on = px(app, &buf, 50, 320);
    super::set_reduced_motion(app, false);
    frame(app, &mut buf);
    let off = px(app, &buf, 50, 320);
    c.check("prefers-reduced-motion media query follows the setting", on == 0x00ff00 && off == 0xff0000, format!("{on:06x} {off:06x}"));

    // Idle: everything finite has finished, no more frames.
    super::advance(3000);
    frame(app, &mut buf);
    let again = frame(app, &mut buf);
    c.check("no frames requested once animations finished", !again, "");
    c.near("#a filled forwards at opacity 1", opacity(app, "a"), 1.0);

    // Hibernate in the middle of an animation, revive in a new process.
    eval(app, "document.getElementById('h').className = 'go'");
    frame(app, &mut buf);
    super::advance(600);
    frame(app, &mut buf);
    c.near("#h at 600 of 2000 ms before hibernating", opacity(app, "h"), 0.3);
    let h = hash(app, &buf);
    app.save_session();
    let out = std::process::Command::new(crate::common::child_exe()).args(["--selftest-child", "--anim"]).env("EXPECT", h.to_string()).output().unwrap();
    print!("{}", String::from_utf8_lossy(&out.stdout));
    if !out.status.success() {
        println!("--- child stderr ---\n{}", String::from_utf8_lossy(&out.stderr).lines().take(20).collect::<Vec<_>>().join("\n"));
    }
    c.check("cross-process revive mid-animation", out.status.success(), format!("exit {:?}", out.status.code()));
    let (ok, detail) = super::partial_check::run(app, load, &page("anim-partial.html"), 1);
    c.check("partial repaints of CSS animations match whole-frame paints", ok, detail);
    let (ok, detail) = super::partial_check::run(app, load, &page("anim-steps.html"), 3);
    c.check("skipped repeats of a stepped animation match whole-frame paints", ok, detail);
    let (ok, detail) = super::partial_check::run(app, load, &page("anim-pulse.html"), 1);
    let composited = !detail.contains(" 0 composited") || std::env::var("SARKO_ANIM_LAYER").as_deref() == Ok("0");
    c.check("composited pulse animation matches whole-frame paints", ok && composited, detail);
    if std::env::var_os("ANIM_BENCH").is_some() {
        bench(app);
    }
    println!("anim selftest: {} passed, {} failed", c.0, c.1);
    c.1 == 0
}

use crate::common::process_cpu_ms as cpu_ms;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// Frame time per mode (tests/anim-bench.html: 300 boxes) and the CPU of a 60 fps browser loop
/// for 2 s, through the CPU renderer. Real clock.
fn bench(app: &mut App) {
    let mut buf = vec![0u32; app.w * app.h];
    for mode in ["idle", "paint", "layout", "paint-legacy"] {
        let legacy = mode.ends_with("-legacy");
        let mode = mode.trim_end_matches("-legacy");
        app.renderer = (!legacy).then(|| crate::render::Renderer::offscreen(crate::render::Want::Cpu, app.w as u32, app.h as u32));
        {
            let mut c = super::clock();
            c.manual = None;
            c.last = None;
        }
        if !load(app, &page("anim-bench.html")) {
            println!("bench: load failed");
            return;
        }
        eval(app, &format!("document.getElementById('c').className = '{mode}'"));
        let mut times = Vec::new();
        for _ in 0..60 {
            app.content_dirty = true;
            let t = Instant::now();
            app.render_content(&mut buf);
            let _ = app.renderer.as_mut().map(|r| r.present());
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            std::thread::sleep(Duration::from_millis(16));
        }
        let used0 = app.tabs[app.active].arena().map_or(0, |a| a.used());
        let (c0, t0) = (cpu_ms(), Instant::now());
        let mut frames = 0;
        while t0.elapsed() < Duration::from_secs(2) {
            app.pump_network();
            app.tick_js();
            if app.content_dirty {
                app.content_dirty = false;
                app.render_content(&mut buf);
                let _ = app.renderer.as_mut().map(|r| r.present());
                frames += 1;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        let (cpu, wall) = (cpu_ms() - c0, t0.elapsed().as_secs_f64() * 1000.0);
        let used1 = app.tabs[app.active].arena().map_or(0, |a| a.used());
        let t = &app.tabs[app.active].load.t;
        println!(
            "bench {mode:<6}{}: frame (style+layout+paint+present) median {:.2} ms; mean resolve {:.2} ms; browser loop 2 s: {frames} frames, CPU {cpu:.0} ms = {:.1}% of a core; arena {:.1} -> {:.1} MB",
            if legacy { " legacy" } else { "" },
            median(times),
            t.resolve_ms / t.resolves.max(1) as f64,
            cpu / wall * 100.0,
            used0 as f64 / 1048576.0,
            used1 as f64 / 1048576.0
        );
        let i = app.active;
        app.close_tab(i);
    }
}
