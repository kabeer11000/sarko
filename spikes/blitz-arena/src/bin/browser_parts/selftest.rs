//! `browser --selftest` and `--probe`: the headless checks `run` (browser.rs) dispatches to.

use super::*;

fn wait_loaded(app: &mut Browser, secs: u64) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        app.app.pump_network();
        app.app.tick_js();
        // Also wait for page scripts (fetched outside `pending`) so a tab can hibernate.
        if app.app.tabs.iter().all(|t| t.doc_req.is_none() && t.pending == 0 && !t.root().is_some_and(|r| r.js.busy())) && QUEUE.lock().unwrap().is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("  (timed out waiting for loads)");
}

fn render_hash(app: &mut Browser, i: usize) -> u64 {
    use std::hash::{Hash, Hasher};
    app.app.set_active(i);
    let mut buf = vec![0u32; app.app.w * app.app.h];
    let t0 = Instant::now();
    app.app.render_content(&mut buf);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    buf[chrome_h() * app.app.w..].hash(&mut h);
    let non_white = buf[chrome_h() * app.app.w..].iter().filter(|&&p| p != 0xffffff).count();
    let arena = app.app.tabs[i].arena().map_or(0, |a| a.used());
    println!("  tab {i} {:<45} arena {:>8}  render {ms:>5.0} ms  ink {non_white}", app.app.tabs[i].title.chars().take(45).collect::<String>(), mb(arena));
    h.finish()
}

/// Headless check of the multi-tab hazards (shared statics, per-arena atoms, in-process
/// and cross-process revive). Run with SARKO_DATA pointing at a scratch folder.
pub fn selftest_run(app: &mut Browser, child: bool) {
    if std::env::args().any(|a| a == "--interaction") {
        let ok = blitz_arena::input::selftest(&mut app.app);
        std::process::exit(if ok { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--popups") {
        if let Some(exe) = blitz_arena::remote::content_exe() {
            blitz_arena::remote::install(&mut app.app, exe, None); // SARKO_PROCESS=1
        }
        std::process::exit(if blitz_arena::popups::selftest::run(&mut app.app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--forms") {
        std::process::exit(if blitz_arena::forms::selftest::run(&mut app.app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--cache") {
        // reload-cache stream: HTTP cache modes and the back/forward cache (src/cache_selftest.rs).
        std::process::exit(if blitz_arena::cache_selftest::run(&mut app.app) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--sleep") {
        // A tab with requests still open hibernates when idle (src/sleep_selftest.rs).
        std::process::exit(if blitz_arena::sleep_selftest::run(&mut app.app) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--stencil") {
        // caches stream: the on-disk script cache across processes (src/stencil_selftest.rs).
        std::process::exit(if blitz_arena::stencil_selftest::run(&mut app.app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--iframes") {
        std::process::exit(if blitz_arena::frames::selftest::run(&mut app.app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--wpt-child") {
        blitz_arena::webstd::wpt::child_main(&mut app.app);
        std::process::exit(0);
    }
    if let Some(i) = std::env::args().position(|a| a == "--wpt") {
        // web-platform-tests (tests/wpt/MANIFEST.txt), run in worker processes (webstd/wpt).
        let filter = std::env::args().nth(i + 1).filter(|f| !f.starts_with("--"));
        let (pass, total) = blitz_arena::webstd::wpt::run(filter.as_deref());
        std::process::exit(if total > 0 && pass > 0 { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--dnd") {
        std::process::exit(if blitz_arena::dnd::selftest::run(&mut app.app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--chrome") {
        std::process::exit(if blitz_arena::chrome::selftest::run(app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--anim") {
        std::process::exit(if blitz_arena::anim::selftest::run(&mut app.app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--gpu-apis") {
        std::process::exit(if blitz_arena::gpu::selftest::run(&mut app.app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--media") {
        std::process::exit(if blitz_arena::media::selftest::run(&mut app.app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--cdp") {
        // devtools stream: CDP over WebSocket against headless children (src/devtools).
        std::process::exit(if blitz_arena::devtools::selftest::run() { 0 } else { 1 });
    }
    let sites = ["https://example.com/", "https://news.ycombinator.com/", "https://en.wikipedia.org/wiki/Hibernation_(computing)"];
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--probe") {
        let url = args.get(i + 1).cloned().unwrap_or_else(|| "https://www.youtube.com/".into());
        // PROBE_GPU=1: paint with the offscreen GPU renderer (read back for PROBE_PNG), to check
        // what the GPU path draws (filters on the GPU, render_fx.rs).
        let gpu = std::env::var_os("PROBE_GPU").is_some();
        if gpu {
            app.app.set_renderer(Some(blitz_arena::render::Renderer::offscreen(blitz_arena::render::Want::Gpu, app.app.w as u32, app.app.h as u32)));
        }
        let t0 = Instant::now();
        let secs = std::env::var("PROBE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(25);
        // PROBE_PROF=<file>: sample this thread (src/prof.rs) for PROBE_PROF_SECS (default
        // PROBE_SECS) and write the stacks from a helper thread, so a hung loop is caught too.
        if let Some((path, p)) = std::env::var("PROBE_PROF").ok().and_then(|path| Some((path, blitz_arena::prof::Prof::start()?))) {
            let n = std::env::var("PROBE_PROF_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(secs);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(n));
                log::info!(target: "probe", "probe prof: {:?} samples -> {path}", p.finish(std::path::Path::new(&path)));
            });
        }
        app.app.new_tab(&url);
        let mut buf = vec![0u32; app.app.w * app.app.h];
        while t0.elapsed() < Duration::from_secs(secs) {
            app.app.pump_network();
            app.app.tick_js();
            // Form submissions and link activations go to the shell, as in the browser loop
            // (bot checks such as Reddit's submit a form on load).
            if let Some((i, url)) = app.app.take_navigation() {
                app.app.load(i, url, true);
            }
            // Paint like the browser loop does (first-paint gate, animations advance per frame).
            if app.app.content_dirty {
                app.app.content_painted();
                app.app.render_content(&mut buf);
                // Like the browser: every painted frame is presented (on the GPU a paint adds to
                // the frame's scene until present() submits it).
                let _ = app.app.renderer.as_mut().map(|r| r.present());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // PROBE_RESIZE=WxH: resize the window after loading (resize events, canvas sizes).
        if let Some((w, h)) = std::env::var("PROBE_RESIZE").ok().and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))) {
            app.app.set_window_size(w, h);
            buf = vec![0; app.app.w * app.app.h];
            if let Some(r) = app.app.renderer.as_mut() {
                r.resize(app.app.w as u32, app.app.h as u32);
            }
            for _ in 0..100 {
                app.app.invalidate_content();
                app.app.render_content(&mut buf);
                app.app.pump_network();
                app.app.tick_js();
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        // PROBE_DRAG=<frames>: pan the page with the mouse at 60 Hz (map panning).
        if let Some(n) = std::env::var("PROBE_DRAG").ok().and_then(|v| v.parse().ok()) {
            probe_drag(app, &mut buf, n);
        }
        if let Ok(code) = std::env::var("PROBE_EVAL") {
            // Debug hook: run JS in the page after loading (console output goes to stderr).
            let tab = &app.app.tabs[0];
            if let (Some(a), Some(r)) = (tab.arena(), tab.root()) {
                if r.js.has_ctx() {
                    let ctx = r.js.ctx as *mut blitz_arena::js::Context;
                    a.enter(|| blitz_arena::js::eval(ctx, &code, "probe-eval"));
                }
            }
            // Let what the code started settle (timers, GC-freed canvases, raster).
            app.app.pump_network();
            app.app.tick_js();
        }
        // PROBE_CLICK=<css selector> PROBE_TYPE=<text> PROBE_EVAL2=<js>: click the element's
        // centre, type the text through the real key path (keydown/keypress/beforeinput/input/
        // keyup per character), then run JS again (tasks/typing.md: site key handling).
        if let Ok(sel) = std::env::var("PROBE_CLICK") {
            let rect = app.app.tabs[0].root().and_then(|r| r.doc.query_selector(&sel).ok().flatten().and_then(|id| r.doc.get_client_bounding_rect(id)));
            match rect {
                Some(r) => {
                    let (x, y) = ((r.x + r.width / 2.0) as f32, (r.y + r.height / 2.0) as f32);
                    let m = blitz_arena::input::Mods::default();
                    app.app.pointer_move(x, y, m);
                    app.app.pointer_down(x, y, 0, m);
                    app.app.pointer_up(x, y, 0, m);
                    app.app.tick_js();
                }
                None => log::warn!(target: "probe", "probe: PROBE_CLICK {sel:?} matched nothing"),
            }
        }
        if let Ok(text) = std::env::var("PROBE_TYPE") {
            app.app.text_input(&text);
            app.app.tick_js();
        }
        if let Ok(code) = std::env::var("PROBE_EVAL2") {
            let tab = &app.app.tabs[0];
            if let (Some(a), Some(r)) = (tab.arena(), tab.root()) {
                if r.js.has_ctx() {
                    let ctx = r.js.ctx as *mut blitz_arena::js::Context;
                    a.enter(|| blitz_arena::js::eval(ctx, &code, "probe-eval2"));
                }
            }
        }
        // PROBE_WAIT=<secs>: keep running the page after PROBE_EVAL2 (a reply to what was sent).
        let t1 = Instant::now();
        let wait = std::env::var("PROBE_WAIT").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        while t1.elapsed() < Duration::from_secs(wait) {
            app.app.pump_network();
            app.app.tick_js();
            app.app.invalidate_content();
            app.app.render_content(&mut buf);
            std::thread::sleep(Duration::from_millis(5));
        }
        app.app.invalidate_content();
        app.app.render_content(&mut buf);
        let tab = &app.app.tabs[0];
        let root = tab.root().expect("tab live");
        // Visible-ish text: skip script/style/noscript/template contents.
        fn vis(doc: &blitz_dom::BaseDocument, n: blitz_dom::NodeId, out: &mut String) {
            let Some(node) = doc.get_node(n) else { return };
            if let Some(t) = node.text_data() {
                out.push_str(&t.content);
                out.push(' ');
            }
            if node.element_data().is_some_and(|e| matches!(e.name.local.as_ref(), "script" | "style" | "noscript" | "template")) {
                return;
            }
            for &c in &node.children {
                vis(doc, c, out);
            }
        }
        let mut text = String::new();
        vis(&root.doc, root.doc.root_node().id, &mut text);
        // Decoded <img> pixels held in the arena (tasks/tab-economy.md, image memory): count,
        // bytes (each decoded image once), and the bytes at the size they are laid out at.
        fn imgs(doc: &blitz_dom::BaseDocument, n: blitz_dom::NodeId, seen: &mut std::collections::HashSet<u64>, out: &mut (usize, usize, f64, usize)) {
            let Some(node) = doc.get_node(n) else { return };
            if let Some(img) = node.element_data().and_then(|e| e.raster_image_data()) {
                if seen.insert(img.encoded.as_ref().map_or(img.data.id(), |e| e.0.id())) {
                    out.0 += 1;
                    match &img.encoded {
                        Some((bytes, _)) => out.3 += bytes.data().len(),
                        None => out.1 += img.width as usize * img.height as usize * 4,
                    }
                }
                let s = node.final_layout().size;
                out.2 += (s.width.min(img.width as f32) * s.height.min(img.height as f32) * 4.0) as f64;
            }
            for &c in &node.children {
                imgs(doc, c, seen, out);
            }
        }
        let mut img = (0, 0, 0.0, 0);
        imgs(&root.doc, root.doc.root_node().id, &mut Default::default(), &mut img);
        let (decodes, decode_ms, live, live_bytes) = blitz_arena::imagecodec::pixel_stats();
        println!(
            "probe images: {} <img>, {} of pixels and {} encoded in the arena, {} at laid-out size; outside cache {live} entries {} ({decodes} decodes, {decode_ms:.1} ms)",
            img.0, mb(img.1), mb(img.3), mb(img.2 as usize), mb(live_bytes)
        );
        let words = text.split_whitespace().count();
        let scripts = root.js.scripts.len();
        let ink = buf[chrome_h() * app.app.w..].iter().filter(|&&p| p != 0xffffff).count();
        let (canvases, canvas_bytes) = tab.arena().unwrap().enter(|| blitz_arena::web::canvas_stats(&mut *root as *mut _));
        println!(
            "probe {url}: title {:?}, {scripts} scripts {:?}, js errors {}, text words {words}, ink {ink}, arena {}, js heap {}, canvases {canvases} ({})",
            tab.title,
            root.js.progress(),
            root.js.errors,
            mb(tab.arena().unwrap().used()),
            if root.js.has_ctx() { mb(blitz_arena::js::heap_size(root.js.ctx as *mut _)) } else { "-".into() },
            mb(canvas_bytes)
        );
        if gpu {
            // PROBE_SCROLL_BY="40,40,..." (P3 layers): scroll by each step, presenting a frame
            // after each, so the read-back frame is one that reused retained layers.
            let steps: Vec<f64> = std::env::var("PROBE_SCROLL_BY").ok().map(|s| s.split(',').filter_map(|v| v.trim().parse().ok()).collect()).unwrap_or_default();
            // PROBE_CHROME=1: paint the chrome and scrollbar too, as the browser loop does, and
            // write the whole window to PROBE_PNG (layer list pixel checks, render_list.rs).
            let chrome = std::env::var_os("PROBE_CHROME").is_some();
            if chrome {
                app.render_chrome();
            }
            for (i, dy) in std::iter::once(0.0).chain(steps.iter().copied()).enumerate() {
                if dy != 0.0 {
                    app.app.scroll_by(dy);
                }
                // A frame that overflowed vello's (small, growing) buffers is not shown: paint again.
                for attempt in 0..6 {
                    app.app.invalidate_content();
                    app.app.render_content(&mut buf);
                    if chrome {
                        app.paint_scrollbar();
                        app.paint_chrome();
                    }
                    if let Some(px) = app.app.renderer.as_mut().and_then(|r| r.present()) {
                        buf[..app.app.w * app.app.h].copy_from_slice(&px[..app.app.w * app.app.h]);
                        if i == steps.len() {
                            println!("probe gpu frame after {} held-back frame(s)", attempt);
                        }
                        break;
                    }
                }
            }
        }
        if let Ok(path) = std::env::var("PROBE_PNG") {
            let top = if std::env::var_os("PROBE_CHROME").is_some() { 0 } else { chrome_h() };
            let (w, h) = (app.app.w, app.app.h - top);
            let px: Vec<u8> = buf[top * app.app.w..].iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
            let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(&path).unwrap()), w as u32, h as u32);
            enc.set_color(png::ColorType::Rgb);
            enc.write_header().unwrap().write_image_data(&px).unwrap();
        }
        if std::env::var("PROBE_TEXT").is_ok() {
            println!("text: {}", text.split_whitespace().take(400).collect::<Vec<_>>().join(" "));
        }
        // Exit like the other modes: dropping `app` with page fetches in flight can segfault.
        std::process::exit(0);
    }
    if std::env::args().any(|a| a == "--revive-probe") {
        // revive-quality: real sites before/after hibernation (src/revive_probe.rs).
        let ok = blitz_arena::revive_probe::run(app, child);
        println!("REVIVE PROBE {}", if ok { "PASS" } else { "DIFFERS" });
        std::process::exit(if ok { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--jsrevive") {
        let path = blitz_arena::tests_dir().join("js.html");
        let url = format!("file:///{}", path.display().to_string().replace('\\', "/"));
        let ok = blitz_arena::jsrevive::run(&mut app.app, child, &url);
        std::process::exit(if ok { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--faults") {
        std::process::exit(if blitz_arena::fault_selftest::run(&mut app.app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--pagestate") {
        let path = blitz_arena::tests_dir().join("pagestate.html");
        let url = format!("file:///{}", path.display().to_string().replace('\\', "/"));
        let ok = blitz_arena::pagestate_selftest::run(&mut app.app, child, &url);
        std::process::exit(if ok { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--jstest") {
        let path = blitz_arena::tests_dir().join("js.html");
        let url = format!("file:///{}", path.display().to_string().replace('\\', "/"));
        app.app.new_tab(&url);
        let text = |app: &Browser, id: &str| app.app.tabs[0].root().and_then(|r| r.doc.get_node(r.doc.get_element_by_id(id)?).map(|n| n.text_content())).unwrap_or_default();
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(20) {
            app.app.pump_network();
            app.app.tick_js();
            if text(app, "title").starts_with("JS DONE") {
                break;
            }
            app.app.invalidate_content();
            let mut buf = vec![0u32; app.app.w * app.app.h];
            app.app.render_content(&mut buf);
            std::thread::sleep(Duration::from_millis(10));
        }
        let (done, results) = (text(app, "title"), text(app, "results"));
        let root = app.app.tabs[0].root().expect("tab live");
        println!("title: {}, {done}", app.app.tabs[0].title);
        println!("results: {}", results.replace("PASS", "\n  PASS").replace("FAIL", "\n  FAIL"));
        println!("js errors: {}", root.js.errors);
        if !done.starts_with("JS DONE") {
            println!("  FAIL js.html ended early: an error in its script, or a check that never settled");
        }
        let (ms, bytes) = app.app.sleep(0).expect("hibernate with JS state");
        println!("hibernated {} in {ms:.1} ms", mb(bytes));
        let ms = app.app.wake(0).expect("revive");
        println!("revived in {ms:.2} ms; title still: {}", app.app.tabs[0].title);
        // CSSOM View: the viewport's size in whole CSS px at a fractional scale (1008 x 637
        // device px at 125% are 806.4 x 509.6).
        if let (Some(a), Some(root)) = (app.app.tabs[0].arena(), app.app.tabs[0].root()) {
            a.enter(|| root.doc.set_viewport(blitz_traits::shell::Viewport::new(1008, 637, 1.25, blitz_traits::shell::ColorScheme::Light)));
        }
        let _ = app.app.eval_page(0, "{ const d = document.documentElement; document.title = [innerWidth, outerWidth, d.clientWidth, screen.width, innerHeight, outerHeight, d.clientHeight, screen.height].join() }");
        app.app.refresh_title(0);
        let sizes = &app.app.tabs[0].title;
        println!("  {} whole viewport sizes at 125%: {sizes}", if sizes == "806,806,806,806,510,510,510,510" { "PASS" } else { "FAIL" });
        // Hidden-tab throttling (tasks/tab-economy.md): a 10 ms interval in a background tab
        // runs at most once a second; the same tab shown again runs at full rate.
        // The page also logs its visibility: the state it booted with, then each visibilitychange.
        app.app.new_tab("data:text/html,<script>let n=0,v=[document.visibilityState];document.onvisibilitychange=()=>v.push(document.visibilityState+document.hidden);setInterval(()=>{document.title='n'+(++n)+' '+v},10)</script>");
        let k = app.app.tabs.len() - 1;
        app.app.set_active(0);
        let ticks = |app: &mut Browser, secs: f64| {
            let count = |app: &mut Browser| {
                app.app.refresh_title(k);
                app.app.tabs[k].title.trim_start_matches('n').split(' ').next().and_then(|n| n.parse::<i64>().ok()).unwrap_or(0)
            };
            let (n0, t0) = (count(app), Instant::now());
            while t0.elapsed().as_secs_f64() < secs {
                app.app.pump_network();
                app.app.tick_js();
                std::thread::sleep(Duration::from_millis(5));
            }
            count(app) - n0
        };
        ticks(app, 1.5); // load, then HIDDEN_AFTER
        let hidden = ticks(app, 2.0);
        app.app.set_active(k);
        let shown = ticks(app, 1.0);
        let ok = hidden <= 3 && shown >= 30;
        println!("  {} hidden tab timers throttled to 1/s: {hidden} ticks in 2 s hidden, {shown} in 1 s shown", if ok { "PASS" } else { "FAIL" });
        // Page Visibility: booted hidden (no event), then one visibilitychange when shown.
        let vis = app.app.tabs[k].title.split(' ').nth(1).unwrap_or("").to_string();
        println!("  {} visibilityState hidden in a background tab, visibilitychange on show: {vis}", if vis == "hidden,visiblefalse" { "PASS" } else { "FAIL" });
        // As in the windowed browser: decodes in paint calls within a frame budget, the rest on
        // workers (imagecodec); this small PNG must still be there in the frame that shows it.
        blitz_arena::imagecodec::set_sync(false);
        // Image memory (tasks/tab-economy.md): an image far below the fold is not decoded; it is
        // decoded in the very frame that first shows it (no pop-in), its pixels are dropped
        // once it has been off screen for a while, and it is decoded again on the next scroll.
        let url = format!("file:///{}", blitz_arena::tests_dir().join("lazy-image.html").display().to_string().replace('\\', "/"));
        app.app.new_tab(&url);
        wait_loaded(app, 10);
        let mut buf = vec![0u32; app.app.w * app.app.h];
        // Non-white pixels where the image lands after scrolling it to y = 100 (CSS px).
        let ink = |app: &mut Browser, buf: &mut Vec<u32>| {
            app.app.invalidate_content();
            app.app.render_content(buf);
            let w = app.app.w;
            (100..220).flat_map(|y| (0..160).map(move |x| (chrome_h() + y) * w + x)).filter(|&i| buf[i] & 0xffffff != 0xffffff).count()
        };
        let stats = blitz_arena::imagecodec::pixel_stats;
        ink(app, &mut buf);
        let d0 = stats().0;
        app.app.scroll_by(2900.0);
        let shown1 = ink(app, &mut buf);
        let d1 = stats().0;
        app.app.scroll_by(-2900.0);
        ink(app, &mut buf);
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(5600) {
            app.app.tick_js(); // sweeps pixels not drawn lately
            std::thread::sleep(Duration::from_millis(50));
        }
        let live = stats().2;
        app.app.scroll_by(2900.0);
        let shown2 = ink(app, &mut buf);
        let d2 = stats().0;
        let ok = shown1 > 10_000 && d1 == d0 + 1 && live == 0 && shown2 > 10_000 && d2 == d1 + 1;
        println!("  {} offscreen image decoded on first show, dropped when off screen, decoded again on scroll (no pop-in): ink {shown1}/{shown2}, decodes {d0}->{d1}->{d2}, live after idle {live}", if ok { "PASS" } else { "FAIL" });
        // Formats the budget never decodes in a paint call (AVIF: native decoder) go to the
        // workers: the miss paints nothing, the decode lands and marks the page dirty, and the
        // next frame shows the image.
        let url = format!("file:///{}", blitz_arena::tests_dir().join("async-image.html").display().to_string().replace('\\', "/"));
        app.app.new_tab(&url);
        wait_loaded(app, 10);
        let t0 = Instant::now(); // the page draws the image to a canvas once it has arrived
        while !["drawn", "blank"].contains(&app.app.tabs[app.app.active].title.as_str()) && t0.elapsed() < Duration::from_secs(5) {
            app.app.pump_network();
            app.app.tick_js();
            app.app.render_content(&mut buf); // images settle with a frame
            std::thread::sleep(Duration::from_millis(5));
        }
        let drawn = app.app.tabs[app.app.active].title.clone();
        println!("  {} drawImage of an undecoded image draws it: {drawn}", if drawn == "drawn" { "PASS" } else { "FAIL" });
        blitz_arena::imagecodec::clear_pixels();
        let img_ink = |app: &mut Browser, buf: &mut Vec<u32>| {
            app.app.invalidate_content();
            app.app.render_content(buf);
            let w = app.app.w;
            (0..240).flat_map(|y| (0..320).map(move |x| (chrome_h() + y) * w + x)).filter(|&i| buf[i] & 0xffffff != 0xffffff).count()
        };
        let placeholder = img_ink(app, &mut buf);
        let queued = blitz_arena::imagecodec::pending();
        let t0 = Instant::now();
        app.app.content_painted();
        while !app.app.content_dirty && t0.elapsed() < Duration::from_secs(5) {
            app.app.tick_js();
            std::thread::sleep(Duration::from_millis(2));
        }
        let landed_ms = t0.elapsed().as_secs_f64() * 1e3;
        let landed = app.app.content_dirty;
        let shown3 = img_ink(app, &mut buf);
        blitz_arena::imagecodec::set_sync(true);
        let ok = placeholder == 0 && landed && shown3 > 10_000;
        println!("  {} async decode: miss paints nothing ({placeholder} ink, {queued} pending), lands (repaint asked: {landed}) in {landed_ms:.1} ms and repaints the image (ink {shown3})", if ok { "PASS" } else { "FAIL" });
        // Last frame on wake (render/last.rs, GPU only): a hibernated tab clicked shows the frame
        // it had, in the next frame and before its revive; the tick after wakes it.
        let gpu = blitz_arena::render::Renderer::offscreen(blitz_arena::render::Want::Gpu, app.app.w as u32, app.app.h as u32);
        if !gpu.backend().starts_with("cpu") {
            let old = app.app.renderer.replace(gpu);
            app.app.new_tab("data:text/html,<body style='background:linear-gradient(90deg,red,blue)'><h1>last frame</h1>");
            let k = app.app.tabs.len() - 1;
            app.app.set_active(k);
            wait_loaded(app, 10);
            let px = |app: &mut Browser| {
                let mut buf = vec![0u32; app.app.w * app.app.h];
                app.app.invalidate_content();
                app.app.render_content(&mut buf);
                app.app.renderer.as_mut().and_then(|r| r.present().map(|p| p[chrome_h() * app.app.w..app.app.w * app.app.h].to_vec())).unwrap_or_default()
            };
            let before = px(app);
            app.app.set_active(0);
            app.app.sleep(k).expect("sleep");
            app.app.activate(k);
            app.app.tick_js();
            let shown = px(app);
            let asleep = app.app.tabs[k].arena().is_none();
            app.app.tick_js();
            let live = app.app.tabs[k].arena().is_some() && px(app) == before;
            let ok = !before.is_empty() && shown == before && asleep && live;
            println!("  {} last frame on wake: shown before the revive {}, tab asleep then {asleep}, live and identical after the next tick {live}", if ok { "PASS" } else { "FAIL" }, shown == before);
            // The kept frame gone before it was drawn (four other tabs hibernated in that turn).
            app.app.set_active(0);
            app.app.sleep(k).expect("sleep");
            app.app.activate(k);
            let waits = app.app.tabs[k].arena().is_none();
            let id = app.app.tabs[k].id;
            app.app.renderer.as_mut().unwrap().drop_last(id);
            app.app.tick_js();
            let live = app.app.tabs[k].arena().is_some();
            println!("  {} a tab whose last frame was dropped before it was shown wakes too (asleep at first {waits}, live after a tick {live})", if waits && live { "PASS" } else { "FAIL" });
            app.app.set_renderer(old);
        } else {
            println!("  (last frame on wake: no GPU adapter, skipped)");
        }
        return;
    }
    if child && std::env::var_os("SWAPPED").is_some() {
        // Session identity (src/session.rs): tabs 0 and 1 have each other's snapshot files.
        assert!(app.restore_browser_session(0, |_| {}), "no session");
        // Restore opens no file: the wake finds the wrong stamp and loads from the URL.
        let revived: Vec<bool> = [0, 1]
            .map(|i| {
                app.app.set_active(i);
                app.app.ensure_live();
                app.app.tabs[i].note.contains("revived")
            })
            .to_vec();
        let h2 = std::env::var("EXPECT").unwrap().parse::<u64>().unwrap();
        app.app.set_active(2);
        app.app.ensure_live();
        let tab2 = app.app.tabs[2].note.contains("revived") && render_hash(app, 2) == h2;
        let ok = revived == [false, false] && tab2;
        println!("  {} swapped snapshots load from their URLs (revived {revived:?}), untouched tab 2 revives identical {tab2}", if ok { "PASS" } else { "FAIL" });
        wait_loaded(app, 40);
        // Crash checkpoint (session.rs): without hibernating anything, a hibernated tab is
        // listed by its snapshot, live tabs by URL.
        let _ = app.app.sleep(2);
        if let State::Asleep(h) = &app.app.tabs[2].state {
            let _ = h.wait_written();
        }
        app.app.checkpoint_session();
        app.app.finish_checkpoint();
        let text = std::fs::read_to_string(app.app.dir.join("session.txt")).unwrap_or_default();
        let snaps: Vec<bool> = text.lines().skip(1).map(|l| !l.starts_with('-')).collect();
        let ok = snaps == [false, false, true] && matches!(app.app.tabs[0].state, State::Live(_) | State::Blank);
        println!("  {} session checkpoint lists the hibernated tab by snapshot and live tabs by URL: {snaps:?}", if ok { "PASS" } else { "FAIL" });
        return;
    }
    if child {
        println!("child: restoring session in a new process");
        assert!(app.restore_browser_session(0, |_| {}), "no session");
        let expect: Vec<u64> = std::env::var("EXPECT").unwrap().split(',').map(|v| v.parse().unwrap()).collect();
        for i in 0..app.app.tabs.len() {
            app.app.set_active(i);
            app.app.ensure_live();
            println!("  tab {i}: {}", app.app.tabs[i].note);
            let h = render_hash(app, i);
            println!("  tab {i} pixels identical to parent: {}", h == expect[i]);
        }
        println!("SELFTEST CHILD DONE");
        return;
    }
    let _ = std::fs::remove_file(app.app.dir.join("session.txt"));
    println!("loading {} and {}", sites[0], sites[1]);
    app.app.new_tab(sites[0]);
    app.app.new_tab(sites[1]);
    wait_loaded(app, 40);
    let h0 = render_hash(app, 0);
    let h1 = render_hash(app, 1);
    println!("hibernating tab 0, then loading a third site (new atoms, new styles)");
    let (ms, bytes) = app.app.sleep(0).expect("sleep");
    println!("  tab 0 hibernated {} in {ms:.1} ms", mb(bytes));
    app.app.new_tab(sites[2]);
    wait_loaded(app, 40);
    let h2 = render_hash(app, 2);
    println!("reviving tab 0 in this process");
    let ms = app.app.wake(0).expect("wake");
    println!("  revived in {ms:.2} ms");
    println!("  tab 0 pixels identical after revive: {}", render_hash(app, 0) == h0);
    println!("  tab 1 still identical: {}", render_hash(app, 1) == h1);
    println!("saving session (hibernates every tab) and restoring it in a new process");
    app.app.save_session();
    let out = std::process::Command::new(blitz_arena::common::child_exe())
        .arg("--selftest-child")
        .env("EXPECT", format!("{h0},{h1},{h2}"))
        .output()
        .unwrap();
    print!("{}", String::from_utf8_lossy(&out.stdout));
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        println!("--- child stderr ---\n{}", err.lines().take(20).collect::<Vec<_>>().join("\n"));
    }
    println!("child exit: {:?}", out.status.code());
    // A session must never revive another tab's snapshot (slots are reused; after a crash
    // session.txt is older than the snapshot files): swap tabs 0 and 1's files and restore.
    let text = std::fs::read_to_string(app.app.dir.join("session.txt")).unwrap_or_default();
    let slots: Vec<String> = text.lines().skip(1).filter_map(|l| l.split(':').next().filter(|s| s.parse::<usize>().is_ok()).map(String::from)).collect();
    if slots.len() >= 3 {
        let p = |s: &str| app.app.dir.join(format!("slot-{s}.snap"));
        let tmp = app.app.dir.join("swap.tmp");
        // The child deletes these files; exFAT keeps a deleted file listed while we hold it open.
        for t in &mut app.app.tabs {
            if let State::Asleep(h) = &mut t.state {
                h.close_file();
            }
        }
        let swapped = std::fs::rename(p(&slots[0]), &tmp).and_then(|_| std::fs::rename(p(&slots[1]), p(&slots[0]))).and_then(|_| std::fs::rename(&tmp, p(&slots[1])));
        println!("swapping the snapshot files of tabs 0 and 1 ({swapped:?}) and restoring in a new process");
        let out = std::process::Command::new(blitz_arena::common::child_exe())
            .arg("--selftest-child")
            .env("SWAPPED", format!("{},{}", slots[0], slots[1]))
            .env("EXPECT", h2.to_string())
            .output()
            .unwrap();
        print!("{}", String::from_utf8_lossy(&out.stdout));
        if std::env::var_os("SARKO_CHILD_STDERR").is_some() {
            eprint!("{}", String::from_utf8_lossy(&out.stderr));
        }
    } else {
        println!("  FAIL swapped snapshots: session has {} hibernated tabs", slots.len());
    }
}

/// Drag from the middle of the page for `frames` frames, a circle so the map keeps loading new
/// tiles, and print what each frame cost. PROBE_DRAG_PROF=<file> samples the drag only.
fn probe_drag(app: &mut Browser, buf: &mut [u32], frames: u32) {
    let m = blitz_arena::input::Mods::default();
    let (cx, cy) = (app.app.w as f32 * 0.6, app.app.h as f32 * 0.5 - chrome_h() as f32);
    let prof = std::env::var("PROBE_DRAG_PROF").ok().and_then(|path| Some((path, blitz_arena::prof::Prof::start()?)));
    app.app.pointer_move(cx, cy, m);
    app.app.pointer_down(cx, cy, 0, m);
    let mut costs = Vec::with_capacity(frames as usize);
    let (mut script, mut paint) = (0.0, 0.0);
    for i in 0..frames {
        let t0 = Instant::now();
        let a = i as f32 / 60.0;
        app.app.pointer_move(cx + 250.0 * (a.cos() - 1.0), cy + 250.0 * a.sin(), m);
        app.app.pump_network();
        app.app.tick_js();
        let t1 = Instant::now();
        if app.app.content_dirty {
            app.app.content_painted();
            app.app.render_content(buf);
            let _ = app.app.renderer.as_mut().map(|r| r.present());
        }
        script += (t1 - t0).as_secs_f64() * 1e3;
        paint += t1.elapsed().as_secs_f64() * 1e3;
        costs.push(t0.elapsed().as_secs_f64() * 1e3);
        std::thread::sleep(Duration::from_micros(16_667).saturating_sub(t0.elapsed()));
    }
    app.app.pointer_up(cx, cy, 0, m);
    if let Some((path, p)) = prof {
        println!("probe drag prof: {:?} samples -> {path}", p.finish(std::path::Path::new(&path)));
    }
    costs.sort_by(f64::total_cmp);
    let at = |q: f64| costs[((costs.len() - 1) as f64 * q) as usize];
    let over = costs.iter().filter(|c| **c > 16.7).count();
    let n = f64::from(frames);
    println!("probe drag: {frames} frames, p50 {:.1} p95 {:.1} p99 {:.1} max {:.1} ms, {over} over 16.7 ms; mean input+script {:.1} ms, style+paint {:.1} ms", at(0.5), at(0.95), at(0.99), at(1.0), script / n, paint / n);
}
