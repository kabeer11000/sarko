//! sarko-blitz: a tabbed browser on the Blitz engine (Stylo + Taffy + Parley + Vello CPU)
//! where every tab lives in its own hibernatable arena. No JavaScript yet.
//!
//!   cargo run -p blitz-arena --bin browser --release [-- url ...]
//!
//! Arena slots: 0 = statics (lazy globals of Stylo/Parley/Vello, initialised once by a
//! throwaway document, never freed or hibernated), 1 = browser chrome (an HTML document,
//! rebuilt on change), 2.. = tabs.


use blitz_arena::arena::{self, Arena};
use blitz_arena::common;
use blitz_arena::engine::*;
use blitz_arena::input::{CursorIcon, Mods};
use blitz_arena::net;
use minifb::{CursorStyle, Key, KeyRepeat, MouseButton, MouseMode, Window, WindowOptions};
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[path = "browser_parts/proc_mode.rs"]
mod proc_mode;

#[global_allocator]
static GLOBAL: arena::Router = arena::Router;

fn wait_loaded(app: &mut App, secs: u64) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        app.pump_network();
        app.tick_js();
        // Also wait for page scripts (fetched outside `pending`) so a tab can hibernate.
        if app.tabs.iter().all(|t| t.doc_req.is_none() && t.pending == 0 && !t.root().is_some_and(|r| r.js.busy())) && QUEUE.lock().unwrap().is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("  (timed out waiting for loads)");
}

fn render_hash(app: &mut App, i: usize) -> u64 {
    use std::hash::{Hash, Hasher};
    app.active = i;
    let mut buf = vec![0u32; app.w * app.h];
    let t0 = Instant::now();
    app.render_content(&mut buf);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    buf[CHROME_H * app.w..].hash(&mut h);
    let non_white = buf[CHROME_H * app.w..].iter().filter(|&&p| p != 0xffffff).count();
    let arena = app.tabs[i].arena().map_or(0, |a| a.used());
    println!("  tab {i} {:<45} arena {:>8}  render {ms:>5.0} ms  ink {non_white}", app.tabs[i].title.chars().take(45).collect::<String>(), mb(arena));
    h.finish()
}

/// Headless check of the multi-tab hazards (shared statics, per-arena atoms, in-process
/// and cross-process revive). Run with SARKO_DATA pointing at a scratch folder.
fn selftest_run(app: &mut App, child: bool) {
    if std::env::args().any(|a| a == "--interaction") {
        let ok = blitz_arena::input::selftest(app);
        std::process::exit(if ok { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--forms") {
        std::process::exit(if blitz_arena::forms::selftest::run(app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--anim") {
        std::process::exit(if blitz_arena::anim::selftest::run(app, child) { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--media") {
        std::process::exit(if blitz_arena::media::selftest::run(app, child) { 0 } else { 1 });
    }
    let sites = ["https://example.com/", "https://news.ycombinator.com/", "https://en.wikipedia.org/wiki/Hibernation_(computing)"];
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--probe") {
        let url = args.get(i + 1).cloned().unwrap_or_else(|| "https://www.youtube.com/".into());
        let t0 = Instant::now();
        app.new_tab(&url);
        let mut buf = vec![0u32; app.w * app.h];
        while t0.elapsed() < Duration::from_secs(25) {
            app.pump_network();
            app.tick_js();
            // Paint like the browser loop does (first-paint gate, animations advance per frame).
            if app.content_dirty {
                app.content_dirty = false;
                app.render_content(&mut buf);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if let Ok(code) = std::env::var("PROBE_EVAL") {
            // Debug hook: run JS in the page after loading (console output goes to stderr).
            let tab = &app.tabs[0];
            if let (Some(a), Some(r)) = (tab.arena(), tab.root()) {
                if r.js.has_ctx() {
                    let ctx = r.js.ctx as *mut blitz_arena::js::Context;
                    a.enter(|| blitz_arena::js::eval(ctx, &code, "probe-eval"));
                }
            }
        }
        app.content_dirty = true;
        app.render_content(&mut buf);
        let tab = &app.tabs[0];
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
        let words = text.split_whitespace().count();
        let scripts = root.js.scripts.len();
        let ink = buf[CHROME_H * app.w..].iter().filter(|&&p| p != 0xffffff).count();
        println!(
            "probe {url}: title {:?}, {scripts} scripts {:?}, js errors {}, text words {words}, ink {ink}, arena {}, js heap {}",
            tab.title,
            root.js.progress(),
            root.js.errors,
            mb(tab.arena().unwrap().used()),
            if root.js.has_ctx() { mb(blitz_arena::js::heap_size(root.js.ctx as *mut _)) } else { "-".into() }
        );
        if let Ok(path) = std::env::var("PROBE_PNG") {
            let (w, h) = (app.w, app.h - CHROME_H);
            let px: Vec<u8> = buf[CHROME_H * app.w..].iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
            let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(&path).unwrap()), w as u32, h as u32);
            enc.set_color(png::ColorType::Rgb);
            enc.write_header().unwrap().write_image_data(&px).unwrap();
        }
        if std::env::var("PROBE_TEXT").is_ok() {
            println!("text: {}", text.split_whitespace().take(400).collect::<Vec<_>>().join(" "));
        }
        return;
    }
    if std::env::args().any(|a| a == "--jsrevive") {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("js.html");
        let url = format!("file:///{}", path.display().to_string().replace('\\', "/"));
        let ok = blitz_arena::jsrevive::run(app, child, &url);
        std::process::exit(if ok { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--jstest") {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("js.html");
        let url = format!("file:///{}", path.display().to_string().replace('\\', "/"));
        app.new_tab(&url);
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(10) {
            app.pump_network();
            app.tick_js();
            if app.tabs[0].title.starts_with("JS DONE") {
                break;
            }
            app.content_dirty = true;
            let mut buf = vec![0u32; app.w * app.h];
            app.render_content(&mut buf);
            std::thread::sleep(Duration::from_millis(10));
        }
        let root = app.tabs[0].root().expect("tab live");
        let doc = &root.doc;
        let results = doc.get_element_by_id("results").and_then(|n| doc.get_node(n)).map(|n| n.text_content()).unwrap_or_default();
        println!("title: {}", app.tabs[0].title);
        for line in results.split("PASS").flat_map(|s| s.split("FAIL ")) {
            let _ = line;
        }
        println!("results: {}", results.replace("PASS", "\n  PASS").replace("FAIL", "\n  FAIL"));
        println!("js errors: {}", root.js.errors);
        let (ms, bytes) = app.sleep(0).expect("hibernate with JS state");
        println!("hibernated {} in {ms:.1} ms", mb(bytes));
        let ms = app.wake(0).expect("revive");
        println!("revived in {ms:.2} ms; title still: {}", app.tabs[0].title);
        return;
    }
    if child {
        println!("child: restoring session in a new process");
        assert!(app.restore_session(), "no session");
        let expect: Vec<u64> = std::env::var("EXPECT").unwrap().split(',').map(|v| v.parse().unwrap()).collect();
        for i in 0..app.tabs.len() {
            app.active = i;
            app.ensure_live();
            println!("  tab {i}: {}", app.tabs[i].note);
            let h = render_hash(app, i);
            println!("  tab {i} pixels identical to parent: {}", h == expect[i]);
        }
        println!("SELFTEST CHILD DONE");
        return;
    }
    let _ = std::fs::remove_file(app.dir.join("session.txt"));
    println!("loading {} and {}", sites[0], sites[1]);
    app.new_tab(sites[0]);
    app.new_tab(sites[1]);
    wait_loaded(app, 40);
    let h0 = render_hash(app, 0);
    let h1 = render_hash(app, 1);
    println!("hibernating tab 0, then loading a third site (new atoms, new styles)");
    let (ms, bytes) = app.sleep(0).expect("sleep");
    println!("  tab 0 hibernated {} in {ms:.1} ms", mb(bytes));
    app.new_tab(sites[2]);
    wait_loaded(app, 40);
    let h2 = render_hash(app, 2);
    println!("reviving tab 0 in this process");
    let ms = app.wake(0).expect("wake");
    println!("  revived in {ms:.2} ms");
    println!("  tab 0 pixels identical after revive: {}", render_hash(app, 0) == h0);
    println!("  tab 1 still identical: {}", render_hash(app, 1) == h1);
    println!("saving session (hibernates every tab) and restoring it in a new process");
    app.save_session();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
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
}

/// DOM KeyboardEvent (key, code) of a non-character key.
fn dom_key(k: Key) -> Option<(&'static str, &'static str)> {
    Some(match k {
        Key::Enter => ("Enter", "Enter"),
        Key::NumPadEnter => ("Enter", "NumpadEnter"),
        Key::Backspace => ("Backspace", "Backspace"),
        Key::Delete => ("Delete", "Delete"),
        Key::Tab => ("Tab", "Tab"),
        Key::Escape => ("Escape", "Escape"),
        Key::Left => ("ArrowLeft", "ArrowLeft"),
        Key::Right => ("ArrowRight", "ArrowRight"),
        Key::Up => ("ArrowUp", "ArrowUp"),
        Key::Down => ("ArrowDown", "ArrowDown"),
        Key::Home => ("Home", "Home"),
        Key::End => ("End", "End"),
        Key::PageUp => ("PageUp", "PageUp"),
        Key::PageDown => ("PageDown", "PageDown"),
        _ => return None,
    })
}

/// (key, code) of a letter key, for Ctrl shortcuts handled by the page (Ctrl+A/C/V/X/Z).
fn letter(k: Key) -> Option<(String, String)> {
    let name = format!("{k:?}");
    (name.len() == 1 && name.as_bytes()[0].is_ascii_uppercase()).then(|| (name.to_ascii_lowercase(), format!("Key{name}")))
}

fn cursor_style(c: CursorIcon) -> CursorStyle {
    match c {
        CursorIcon::Text | CursorIcon::VerticalText => CursorStyle::Ibeam,
        // minifb's ClosedHand is IDC_HAND (the link hand) on Windows.
        CursorIcon::Pointer | CursorIcon::Grab | CursorIcon::Grabbing => CursorStyle::ClosedHand,
        CursorIcon::Crosshair | CursorIcon::Cell => CursorStyle::Crosshair,
        CursorIcon::EwResize | CursorIcon::ColResize | CursorIcon::EResize | CursorIcon::WResize => CursorStyle::ResizeLeftRight,
        CursorIcon::NsResize | CursorIcon::RowResize | CursorIcon::NResize | CursorIcon::SResize => CursorStyle::ResizeUpDown,
        CursorIcon::Move | CursorIcon::AllScroll => CursorStyle::ResizeAll,
        _ => CursorStyle::Arrow,
    }
}

/// Left click in the browser chrome (tabs, toolbar).
fn chrome_click(app: &mut App, mouse: (f32, f32)) {
    let Some(id) = app.chrome_hit(mouse.0, mouse.1) else { return };
    let i = app.active;
    match id.as_str() {
        "new" => app.new_tab(HOME),
        "back" if app.tabs[i].hist > 0 => {
            app.tabs[i].hist -= 1;
            let url = app.tabs[i].url().to_string();
            app.load(i, url, false);
        }
        "fwd" if app.tabs[i].hist + 1 < app.tabs[i].history.len() => {
            app.tabs[i].hist += 1;
            let url = app.tabs[i].url().to_string();
            app.load(i, url, false);
        }
        "reload" => {
            let url = app.tabs[i].url().to_string();
            app.load(i, url, false);
        }
        "url" => app.edit = Some(String::new()),
        "hib" => app.round_trip(),
        s => {
            if let Some(n) = s.strip_prefix("close-").and_then(|n| n.parse().ok()) {
                app.close_tab(n);
            } else if let Some(n) = s.strip_prefix("tab-").and_then(|n| n.trim_end_matches("-t").parse().ok()) {
                app.activate(n);
            }
        }
    }
}

fn main() {
    string_cache::set_dynamic_set_locator(atom_locator);
    let dir = data_dir();
    assert!(foldhash::set_global_seed(profile_seed(&dir)), "hash seed already set");
    let files = common::pack::map();
    let statics = prewarm(&files);
    let statics_fp = statics.used();
    let chrome = Arena::create().expect("chrome arena");

    blitz_arena::anim::init_reduced_motion();
    let selftest = std::env::args().find(|a| a.starts_with("--selftest"));
    if selftest.as_deref() == Some("--selftest") && std::env::args().any(|a| a == "--process") {
        let Some(exe) = proc_mode::content_exe() else {
            println!("process selftest: sarko_content.exe must be built beside this exe");
            std::process::exit(1)
        };
        std::process::exit(if proc_mode::selftest(exe, &dir) { 0 } else { 1 });
    }
    if let Some(mode) = selftest {
        let mut app = App {
            tabs: Vec::new(),
            active: 0,
            next_tab: 1,
            next_req: 1,
            fetcher: net::Fetcher::new(),
            handlers: HashMap::new(),
            doc_reqs: HashMap::new(),
            script_reqs: HashMap::new(),
            js_fetch_reqs: HashMap::new(),
            js_enabled: true,
            renderer: None,
            files,
            statics_fp,
            chrome: Some(chrome),
            chrome_buf: Vec::new(),
            chrome_dirty: true,
            content_dirty: true,
            edit: None,
            w: 1100,
            h: 800,
            hover: None,
            status: String::new(),
            exiting: false,
        idle_after: Duration::from_secs(3600),
            dir,
        };
        selftest_run(&mut app, mode == "--selftest-child");
        drop(statics);
        return;
    }

    // Per-monitor DPI aware: the frame is rendered at device resolution instead of being
    // bitmap-stretched (blurry text) by Windows on 125%/150% displays. Sizes stay CSS pixels.
    blitz_arena::embed::win::dpi_aware();
    let mut scale = blitz_arena::embed::win::dpi_scale(0);
    let mut window = Window::new("sarko (Blitz)", (1200.0 * scale) as usize, (820.0 * scale) as usize, WindowOptions { resize: true, ..Default::default() }).expect("window");
    let hwnd = window.get_window_handle() as isize;
    window.set_target_fps(60);
    let input = std::rc::Rc::new(std::cell::RefCell::new(Vec::<u32>::new()));
    struct Sink(std::rc::Rc<std::cell::RefCell<Vec<u32>>>);
    impl minifb::InputCallback for Sink {
        fn add_char(&mut self, c: u32) {
            self.0.borrow_mut().push(c);
        }
    }
    window.set_input_callback(Box::new(Sink(input.clone())));
    blitz_arena::input::set_clipboard_owner(window.get_window_handle() as usize);

    let mut app = App {
        tabs: Vec::new(),
        active: 0,
        next_tab: 1,
        next_req: 1,
        fetcher: net::Fetcher::new(),
        handlers: HashMap::new(),
        doc_reqs: HashMap::new(),
        script_reqs: HashMap::new(),
        js_fetch_reqs: HashMap::new(),
        js_enabled: true,
        renderer: None,
        files,
        statics_fp,
        chrome: Some(chrome),
        chrome_buf: Vec::new(),
        chrome_dirty: true,
        content_dirty: true,
        edit: None,
        w: 1200,
        h: 820,
        hover: None,
        status: String::new(),
        exiting: false,
        idle_after: Duration::from_secs(std::env::var("SARKO_IDLE_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(90)),
        dir,
    };
    // Downloads (Content-Disposition, <a download>) go to the Downloads folder (forms stream).
    app.fetcher.set_interceptor(Some(blitz_arena::forms::download_interceptor(None)));
    // HTTP auth prompt in the address bar: (tab, challenge, typed "user:password").
    let mut auth: Option<(u64, net::Challenge, String)> = None;
    // Process per tab (SARKO_PROCESS=1): this process keeps the window, chrome and network.
    if let Some(exe) = proc_mode::content_exe() {
        let tabs = proc_mode::new_tabs(exe, &app.dir.clone(), None, app.w, app.h);
        return proc_mode::run(window, app, input, tabs);
    }
    // Renderer outside every arena; GPU when available (SARKO_RENDER=cpu forces CPU,
    // SARKO_RENDER=legacy keeps the old in-arena raster).
    if std::env::var("SARKO_RENDER").as_deref() != Ok("legacy") {
        let (pw, ph) = window.get_size();
        let mut r = blitz_arena::render::Renderer::new(&window, pw as u32, ph as u32);
        scale = blitz_arena::embed::win::dpi_scale(hwnd);
        r.set_scale(scale);
        app.renderer = Some(r);
    }
    if std::env::args().any(|a| a == "--fresh") || !app.restore_session() {
        app.new_tab(HOME);
    }
    for arg in std::env::args().skip(1).filter(|a| !a.starts_with("--")) {
        app.new_tab(&normalize_url(&arg));
    }

    let mut buf: Vec<u32> = Vec::new();
    // Mouse buttons (left, middle, right): down last frame, and whether the press began on
    // the page (its release then goes to the page too, wherever the pointer is).
    let mut was_down = [false; 3];
    let mut page_press = [false; 3];
    let mut last_mouse = (-1.0f32, -1.0f32);
    let mut last_scroll = 0.0f64;
    let mut cursor = CursorIcon::Default;
    // Wheel distance still to scroll (pixels, DOM sign); spread over a few frames.
    let mut wheel_left = 0.0f64;
    // Window client size in device pixels; app.w / app.h are CSS pixels (device / scale).
    let mut device = (0usize, 0usize);
    while window.is_open() {
        // WM_DPICHANGED (moved to a monitor with another scale): GetDpiForWindow follows it.
        // ponytail: the window keeps its device size (Windows' suggested rect is not applied),
        // so the CSS size changes instead; apply the suggested rect if that bothers anyone.
        let s = if app.renderer.is_some() { blitz_arena::embed::win::dpi_scale(hwnd) } else { 1.0 };
        let (pw, ph) = window.get_size();
        if (pw, ph) != device || s != scale || buf.is_empty() {
            (device, scale) = ((pw.max(1), ph.max(1)), s);
            app.w = (device.0 as f64 / scale).ceil() as usize;
            app.h = ((device.1 as f64 / scale).ceil() as usize).max(CHROME_H + 1);
            buf = vec![0; app.w * app.h];
            if let Some(r) = app.renderer.as_mut() {
                r.set_scale(scale);
                r.resize(device.0 as u32, device.1 as u32);
            }
            app.chrome_dirty = true;
            app.content_dirty = true;
        }
        let ctrl = window.is_key_down(Key::LeftCtrl) || window.is_key_down(Key::RightCtrl);
        let shift = window.is_key_down(Key::LeftShift) || window.is_key_down(Key::RightShift);
        let alt = window.is_key_down(Key::LeftAlt) || window.is_key_down(Key::RightAlt);
        let mods = Mods { ctrl, shift, alt };
        let chars: Vec<u32> = std::mem::take(&mut *input.borrow_mut());
        let typed: String = chars.into_iter().filter_map(char::from_u32).filter(|c| !c.is_control()).collect();
        // Typed text goes to the address bar while editing it, else to the page (before the
        // key loop, so Space only scrolls when the page did not take it).
        let mut page_took_text = false;
        if auth.is_none() {
            if let Some((tab, ch)) = blitz_arena::forms::take_auth_prompt() {
                app.status = format!("{} sign-in for \"{}\": type user:password and press Enter (Esc cancels)", ch.scheme, ch.realm);
                app.edit = Some(String::new());
                auth = Some((tab, ch, String::new()));
            }
        }
        if let Some((_, _, typed_secret)) = &mut auth {
            if !ctrl {
                typed_secret.push_str(&typed);
            }
            // Show the user name, mask the password.
            let shown = match typed_secret.split_once(':') {
                Some((u, p)) => format!("{u}:{}", "*".repeat(p.chars().count())),
                None => typed_secret.clone(),
            };
            app.edit = Some(shown);
            app.chrome_dirty = true;
        } else if let Some(e) = &mut app.edit {
            if !ctrl && !typed.is_empty() {
                e.push_str(&typed);
                app.chrome_dirty = true;
            }
        } else if !ctrl && !alt && !typed.is_empty() {
            page_took_text = app.text_input(&typed);
        }
        for key in window.get_keys_pressed(KeyRepeat::Yes) {
            app.chrome_dirty = true;
            if let Some((tab, ch, secret)) = &mut auth {
                match key {
                    Key::Enter | Key::NumPadEnter => {
                        let (user, pass) = secret.split_once(':').unwrap_or((secret.as_str(), ""));
                        let (user, pass) = (user.to_string(), pass.to_string());
                        let (tab, ch) = (*tab, ch.clone());
                        blitz_arena::forms::answer_auth(&mut app, tab, &ch, &user, &pass);
                    }
                    Key::Escape => {}
                    Key::Backspace => {
                        secret.pop();
                        continue;
                    }
                    _ => continue,
                }
                auth = None;
                app.edit = None;
                app.status.clear();
                continue;
            }
            app.status.clear();
            if let Some(e) = &mut app.edit {
                match key {
                    Key::Enter | Key::NumPadEnter => {
                        let url = normalize_url(e);
                        app.edit = None;
                        let i = app.active;
                        app.load(i, url, true);
                        continue;
                    }
                    Key::Escape => {
                        app.edit = None;
                        continue;
                    }
                    Key::Backspace => {
                        e.pop();
                        continue;
                    }
                    _ => {}
                }
            }
            let i = app.active;
            match key {
                Key::L if ctrl => app.edit = Some(String::new()),
                Key::T if ctrl => app.new_tab(HOME),
                Key::W if ctrl => app.close_tab(i),
                Key::Tab if ctrl => {
                    let n = app.tabs.len();
                    app.activate(if shift { (i + n - 1) % n } else { (i + 1) % n });
                }
                Key::H if ctrl && shift => {
                    for j in 0..app.tabs.len() {
                        if j != app.active {
                            let _ = app.sleep(j);
                        }
                    }
                }
                Key::H if ctrl => app.round_trip(),
                Key::F5 => {
                    let url = app.tabs[i].url().to_string();
                    app.load(i, url, false);
                }
                Key::Left if alt && app.tabs[i].hist > 0 => {
                    app.tabs[i].hist -= 1;
                    let url = app.tabs[i].url().to_string();
                    app.load(i, url, false);
                }
                Key::Right if alt && app.tabs[i].hist + 1 < app.tabs[i].history.len() => {
                    app.tabs[i].hist += 1;
                    let url = app.tabs[i].url().to_string();
                    app.load(i, url, false);
                }
                _ if app.edit.is_some() => {}
                _ => {
                    // The page first (focused input, JS listeners, Tab focus), then the
                    // shell's scrolling keys if the page did not take the key.
                    let took = match dom_key(key) {
                        Some((k, code)) => app.key_down(k, code, mods),
                        None => match letter(key) {
                            Some((k, code)) if ctrl => app.key_down(&k, &code, mods),
                            _ => false,
                        },
                    };
                    if !took {
                        match key {
                            Key::Down => app.scroll_by(40.0),
                            Key::Up => app.scroll_by(-40.0),
                            Key::PageDown => app.scroll_by(app.view().1 as f64 * 0.9),
                            Key::Space if !page_took_text => app.scroll_by(app.view().1 as f64 * if shift { -0.9 } else { 0.9 }),
                            Key::PageUp => app.scroll_by(-(app.view().1 as f64) * 0.9),
                            Key::Home => app.scroll_by(-1e9),
                            Key::End => app.scroll_by(1e9),
                            _ => {}
                        }
                    }
                }
            }
        }
        if app.edit.is_none() {
            for key in window.get_keys_released() {
                if let Some((k, code)) = dom_key(key) {
                    app.key_up(k, code, mods);
                }
            }
        }

        let mouse = window.get_mouse_pos(MouseMode::Discard).map_or((-1.0, -1.0), |(x, y)| ((x as f64 / scale) as f32, (y as f64 / scale) as f32));
        let in_page = mouse.0 >= 0.0 && mouse.1 >= CHROME_H as f32;
        if mouse != last_mouse {
            if in_page {
                app.pointer_move(mouse.0, mouse.1, mods);
            } else if last_mouse.1 >= CHROME_H as f32 {
                app.pointer_leave();
            }
            last_mouse = mouse;
        }
        for (b, button) in [MouseButton::Left, MouseButton::Middle, MouseButton::Right].into_iter().enumerate() {
            let down = window.get_mouse_down(button);
            if down == was_down[b] {
                continue;
            }
            was_down[b] = down;
            if !down {
                if std::mem::take(&mut page_press[b]) {
                    app.pointer_up(mouse.0, mouse.1, b as u8, mods);
                }
                continue;
            }
            app.status.clear();
            app.chrome_dirty = true;
            if !in_page {
                if b == 0 {
                    chrome_click(&mut app, mouse);
                }
                continue;
            }
            app.edit = None;
            page_press[b] = true;
            app.pointer_down(mouse.0, mouse.1, b as u8, mods);
            if b == 1 {
                // Middle click on a link: open it in a background tab.
                if let Some(url) = app.link_at(mouse.0, mouse.1) {
                    let i = app.active;
                    app.new_tab(&url);
                    app.activate(i);
                }
            }
        }
        // Links and form submissions; Ctrl+click opens a background tab.
        if let Some((i, url)) = app.take_navigation() {
            if ctrl {
                let cur = app.active;
                app.new_tab(&url);
                app.activate(cur);
            } else {
                app.load(i, url, true);
            }
        }
        if let Some((_, dy)) = window.get_scroll_wheel() {
            wheel_left -= dy as f64 * 6.0;
        }
        if wheel_left != 0.0 && in_page {
            // Smooth-ish scrolling: a third of the remaining distance per frame.
            let step = if wheel_left.abs() < 4.0 { wheel_left } else { (wheel_left / 3.0).round() };
            wheel_left -= step;
            app.wheel(mouse.0, mouse.1, 0.0, step);
        } else if !in_page {
            wheel_left = 0.0;
        }
        app.tick_input();
        // Keep hover and the status-bar link current when the page scrolled under the pointer.
        let scroll = app.tabs[app.active].root().map_or(0.0, |r| r.scroll);
        if scroll != last_scroll {
            last_scroll = scroll;
            if in_page {
                app.pointer_move(mouse.0, mouse.1, mods);
            }
        }
        let link = if in_page { app.hover_link() } else { None };
        if link != app.hover {
            app.hover = link;
            app.chrome_dirty = true;
        }
        let c = if in_page { app.cursor() } else { CursorIcon::Default };
        if c != cursor {
            cursor = c;
            window.set_cursor_style(cursor_style(c));
        }

        app.pump_network();
        app.tick_js();
        app.auto_sleep();

        let painted = app.content_dirty || app.chrome_dirty;
        if app.renderer.is_some() {
            // GPU (or retained CPU) renderer: every region is repainted on each presented frame.
            if painted {
                if app.chrome_dirty {
                    app.render_chrome(); // rebuilds the chrome document only
                }
                app.content_dirty = false;
                app.render_content(&mut buf);
                app.paint_chrome();
                let title = format!("{} - sarko (Blitz) [{}]", app.tabs[app.active].title, app.renderer.as_ref().unwrap().backend());
                window.set_title(&title);
                let frame = app.renderer.as_mut().unwrap().present().map(|px| px.to_vec());
                let ok = match frame {
                    Some(px) => window.update_with_buffer(&px, device.0, device.1).is_ok(),
                    None => {
                        window.update();
                        true
                    }
                };
                if !ok {
                    break;
                }
            } else {
                window.update();
            }
            continue;
        }
        if app.content_dirty {
            app.content_dirty = false;
            app.render_content(&mut buf);
        }
        if app.chrome_dirty {
            app.render_chrome();
            let n = app.w * CHROME_H;
            buf[..n].copy_from_slice(&app.chrome_buf[..n]);
        }
        if painted {
            let title = format!("{} - sarko (Blitz)", app.tabs[app.active].title);
            window.set_title(&title);
            if window.update_with_buffer(&buf, app.w, app.h).is_err() {
                break;
            }
        } else {
            window.update();
        }
    }
    app.save_session();
    drop(statics);
}
