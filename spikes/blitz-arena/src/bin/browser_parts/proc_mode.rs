//! Process mode of the browser shell (default; `SARKO_PROCESS=0` keeps every tab in this
//! process): each tab runs in its own sandboxed `sarko_content` process (ipc::tabs). This
//! process keeps the window, the chrome (still an `App` whose tab list mirrors `Tabs`) and the
//! network (the content processes fetch through it) and the profile store (their storage
//! requests run here). With a GPU, content processes send their frames as vello scenes this
//! process rasters with the chrome (ipc/scene.rs); without one, CPU pixels in shared memory
//! composed under the chrome (tasks/process2.md).

use super::{cursor_style, dom_key, letter, take_input, KeyInput, Seg};
use blitz_arena::engine::*;
use blitz_arena::input::{CursorIcon, Mods};
use blitz_arena::ipc::tabs::Tabs;
use blitz_arena::ipc::os::Sandbox;
use blitz_arena::ipc::{mods_to_bits, Msg};
use super::Window;
use minifb::{Key, MouseButton, MouseMode};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The content binary beside this exe, if process mode is on and it exists.
pub fn content_exe() -> Option<PathBuf> {
    // Opt-in until process mode has GPU raster and the in-process features (auth prompt,
    // media) are brokered: SARKO_PROCESS=1.
    if !std::env::var("SARKO_PROCESS").is_ok_and(|v| v == "1") {
        return None;
    }
    let exe = std::env::current_exe().ok()?.with_file_name(format!("sarko_content{}", std::env::consts::EXE_SUFFIX));
    if exe.exists() {
        Some(exe)
    } else {
        log::warn!(target: "process", "{} not found; tabs run in this process", exe.display());
        None
    }
}

/// Largest view any tab can get: the virtual screen (all monitors), at least 4K.
fn frame_cap() -> usize {
    #[cfg(windows)]
    // SAFETY: plain metric queries.
    let (w, h) = unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN};
        (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
    };
    // ponytail: no screen query off Windows yet; 4K covers most single-monitor setups.
    #[cfg(not(windows))]
    let (w, h) = (0, 0);
    (w.max(3840) as usize) * (h.max(2160) as usize)
}

/// `dir` = the profile folder (hash seed); `tabs_dir` = where tab snapshots and the session
/// go (None: the default below).
pub fn new_tabs(exe: PathBuf, dir: &Path, tabs_dir: Option<&Path>, w: usize, h: usize) -> Tabs {
    // tasks/sandbox.md: AppContainer (Windows) / namespaces + Landlock + seccomp (Linux).
    let sandbox = std::env::var("SARKO_SANDBOX").ok().and_then(|s| Sandbox::parse(&s)).unwrap_or(Sandbox::AppContainer);
    // This process opens the snapshot files for its content processes, so they live in the
    // profile like everything else.
    let tabs_dir = tabs_dir.unwrap_or(dir).to_path_buf();
    let _ = std::fs::create_dir_all(&tabs_dir);
    // One exe base for every content process of this broker: no rebase per revive.
    static PINNED: std::sync::Once = std::sync::Once::new();
    PINNED.call_once(|| blitz_arena::ipc::os::pin_image(&exe));
    if sandbox == Sandbox::AppContainer {
        if let Some(Err(e)) = exe.parent().map(blitz_arena::ipc::os::grant_app_container) {
            log::info!(target: "process", "{e} (fine on exFAT: no ACLs)");
        }
    }
    Tabs::new(exe, sandbox, profile_seed(dir), &tabs_dir, w as u32, h.saturating_sub(CHROME_H).max(1) as u32, frame_cap())
}

/// Rebuild the chrome's tab list from `Tabs` (the chrome document reads `App::tabs`).
fn mirror(app: &mut App, tabs: &Tabs) {
    app.tabs = tabs
        .tabs
        .iter()
        .map(|t| Tab {
            id: t.id,
            state: State::Blank,
            history: t.history.clone(),
            hist: t.hist.min(t.history.len().saturating_sub(1)),
            title: t.title.clone(),
            doc_req: t.loading.then_some(0),
            pending: 0,
            note: String::new(),
            last_active: t.last_active,
            load: Default::default(),
        })
        .collect();
    app.active = tabs.active;
    app.shell.asleep = tabs.tabs.iter().filter(|t| t.snapshot.is_some()).map(|t| t.id).collect();
    let t = &tabs.tabs[tabs.active];
    let asleep = tabs.tabs.iter().filter(|t| t.snapshot.is_some()).count();
    let pid = t.proc.as_ref().map_or("-".into(), |c| c.child.pid.to_string());
    app.status = format!("process {pid}   |   {} tabs, {asleep} hibernated   |   {}", tabs.tabs.len(), t.note);
}

fn chrome_click(app: &mut App, tabs: &mut Tabs, mouse: (f32, f32)) {
    let Some(id) = app.chrome_hit(mouse.0, mouse.1) else { return };
    let i = tabs.active;
    match id.as_str() {
        "new" => {
            let n = tabs.open(HOME);
            tabs.activate(n);
        }
        "back" => tabs.send(i, &Msg::Go { delta: -1 }),
        "fwd" => tabs.send(i, &Msg::Go { delta: 1 }),
        "reload" => tabs.send(i, &Msg::Go { delta: 0 }),
        "url" => app.edit = Some(String::new()),
        "hib" => tabs.begin_hibernate(i, false, true),
        s => {
            if let Some(n) = s.strip_prefix("close-").and_then(|n| n.parse().ok()) {
                close(tabs, n);
            } else if let Some(n) = s.strip_prefix("tab-").and_then(|n| n.trim_end_matches("-t").parse().ok()) {
                tabs.activate(n);
            }
        }
    }
}

fn close(tabs: &mut Tabs, i: usize) {
    if i < tabs.tabs.len() {
        tabs.close(i);
    }
    if tabs.tabs.is_empty() {
        tabs.open(HOME);
    }
    let a = tabs.active.min(tabs.tabs.len() - 1);
    tabs.activate(a);
}

fn digit(k: Key) -> Option<usize> {
    [Key::Key1, Key::Key2, Key::Key3, Key::Key4, Key::Key5, Key::Key6, Key::Key7, Key::Key8, Key::Key9].iter().position(|d| *d == k).map(|p| p + 1)
}

/// Copy the active tab's last frame under the chrome.
fn blit(buf: &mut [u32], w: usize, h: usize, tabs: &Tabs) {
    let t = &tabs.tabs[tabs.active];
    let (fw, fh) = (t.frame_w as usize, t.frame_h as usize);
    for y in 0..h.saturating_sub(CHROME_H) {
        let row = &mut buf[(CHROME_H + y) * w..(CHROME_H + y + 1) * w];
        if y < fh && t.frame.len() >= fw * fh {
            let n = fw.min(w);
            row[..n].copy_from_slice(&t.frame[y * fw..y * fw + n]);
            row[n..].fill(0xffffff);
        } else {
            row.fill(if t.proc.is_some() { 0xffffff } else { 0xe8e8ec });
        }
    }
}

/// The window's GPU renderer, if there is a GPU (SARKO_RENDER=cpu: pixels as before). Content
/// processes then send scenes.
fn gpu_renderer(window: &Window, app: &mut App, tabs: &mut Tabs) {
    if std::env::var("SARKO_RENDER").is_ok_and(|v| v == "cpu") {
        return;
    }
    let (w, h) = window.get_size();
    let r = blitz_arena::render::Renderer::new(window, w as u32, h as u32);
    if r.retains_regions() {
        return; // no GPU: vello_cpu here would only repeat the content process's raster
    }
    tabs.gpu = true;
    tabs.pack = std::sync::Arc::new(app.files.iter().map(|f| f.1).collect());
    app.renderer = Some(r);
}

/// Paint chrome and the active tab's frame through the GPU renderer and present.
fn present_gpu(window: &mut Window, app: &mut App, tabs: &Tabs, chrome_changed: bool) -> bool {
    if chrome_changed {
        app.render_chrome(); // builds the chrome documents; paint_chrome draws them
    }
    let (w, h) = (app.w as u32, app.h as u32);
    let device = window.get_size();
    let region = (0, CHROME_H as u32, w, h - CHROME_H as u32);
    let t = &tabs.tabs[tabs.active];
    let r = app.renderer.as_mut().expect("gpu renderer");
    r.set_tab(t.id);
    match &t.scene {
        Some(s) => r.paint_scene(s, region),
        // A process that fell back to pixels (scene too big for its section).
        None if t.frame_w > 0 && t.frame.len() >= (t.frame_w * t.frame_h) as usize => {
            let rgba: Vec<u8> = t.frame.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]).collect();
            let img = vello::peniko::ImageData { data: rgba.into(), format: vello::peniko::ImageFormat::Rgba8, alpha_type: vello::peniko::ImageAlphaType::Alpha, width: t.frame_w, height: t.frame_h };
            r.fill(region, 0xffffff);
            r.draw_image(&img, 0.0, CHROME_H as f64);
        }
        None => r.fill(region, if t.proc.is_some() { 0xffffff } else { 0xe8e8ec }),
    }
    app.paint_chrome();
    let r = app.renderer.as_mut().expect("gpu renderer");
    match r.present() {
        Some(px) => window.update_with_buffer(px, device.0, device.1).is_ok(),
        None => {
            window.update();
            true
        }
    }
}

pub fn run(mut window: Window, mut app: App, input: KeyInput, mut tabs: Tabs) {
    gpu_renderer(&window, &mut app, &mut tabs);
    let restarted = std::env::args().any(|a| a == blitz_arena::update::RESTARTED);
    if std::env::args().any(|a| a == "--fresh") || !(app.shell.settings.restore || restarted) || !tabs.restore_session() {
        tabs.open(HOME);
    }
    for arg in std::env::args().skip(1).filter(|a| !a.starts_with("--")) {
        tabs.open(&normalize_url(&arg));
    }
    let a = tabs.active.min(tabs.tabs.len() - 1);
    tabs.activate(a);
    let idle = app.idle_after;
    let mut buf: Vec<u32> = Vec::new();
    let mut was_down = [false; 5];
    let mut page_press = [false; 3];
    let mut last_mouse = (-1.0f32, -1.0f32);
    let mut cursor = CursorIcon::Default;
    let mut wheel_left = 0.0f64;
    let (mut scale, mut device) = (1.0f64, (0usize, 0usize));
    let mut checkpoint = Instant::now();
    let mut shown = (usize::MAX, 0u64); // (active tab, frame generation) on screen
    let mut generation = 0u64;
    // HTTP auth prompt in the address bar, as in-process: (tab index, challenge, "user:password").
    let mut auth: Option<(usize, blitz_arena::net::Challenge, String)> = None;
    while window.is_open() {
        let t_frame = Instant::now();
        // Profile store and cookie jar: the content processes' storage runs here (ipc broker).
        blitz_arena::web::frame(&app);
        let (pw, ph) = window.get_size();
        // Monitor scale (GPU only): chrome and pages lay out in CSS px and the renderer scales
        // the recorded scenes. ponytail: pages see devicePixelRatio 1; send the scale to the
        // content processes when images or media queries need it.
        let s = if app.renderer.is_some() { super::os_win::dpi_scale(window.get_window_handle() as isize) } else { 1.0 };
        let (w, h) = ((pw.max(1) as f64 / s).ceil() as usize, ((ph.max(1) as f64 / s).ceil() as usize).max(CHROME_H + 1));
        if (w, h) != (app.w, app.h) || s != scale || device != (pw, ph) || buf.len() != w * h {
            (scale, device) = (s, (pw, ph));
            (app.w, app.h) = (w, h);
            buf = vec![0xffffff; w * h];
            tabs.resize(w as u32, (h - CHROME_H) as u32);
            if let Some(r) = app.renderer.as_mut() {
                r.set_scale(s);
                r.resize(pw.max(1) as u32, ph.max(1) as u32);
            }
            app.chrome_dirty = true;
            shown.0 = usize::MAX;
        }
        let ctrl = window.is_key_down(Key::LeftCtrl) || window.is_key_down(Key::RightCtrl);
        let shift = window.is_key_down(Key::LeftShift) || window.is_key_down(Key::RightShift);
        let alt = window.is_key_down(Key::LeftAlt) || window.is_key_down(Key::RightAlt);
        let mods = mods_to_bits(Mods { ctrl, shift, alt });
        let i = tabs.active;
        // ponytail: process mode keeps text before keys within a turn (the in-process loop keeps
        // their order); per-segment dispatch here if mixed batches ever misorder.
        let (mut typed, mut downs, mut ups) = (String::new(), Vec::new(), Vec::new());
        for (m, seg) in take_input(&input, |k| window.is_key_down(k)) {
            match seg {
                Seg::Text(t) if !m.ctrl => typed.push_str(&t),
                Seg::Text(_) => {}
                Seg::Down(k) => downs.push((m, k)),
                Seg::Up(k) => ups.push((m, k)),
            }
        }
        if auth.is_none() {
            if let Some((i, ch)) = tabs.auth_challenges().into_iter().next() {
                // The status line shows the active tab's note (mirror).
                tabs.activate(i);
                tabs.tabs[i].note = format!("{} sign-in for \"{}\": type user:password and press Enter (Esc cancels)", ch.scheme, ch.realm);
                auth = Some((i, ch, String::new()));
            }
        }
        if let Some((_, _, secret)) = &mut auth {
            secret.push_str(&typed);
            // The user name shows, the password is masked.
            app.edit = Some(match secret.split_once(':') {
                Some((u, p)) => format!("{u}:{}", "*".repeat(p.chars().count())),
                None => secret.clone(),
            });
            app.chrome_dirty = true;
        } else if let Some(e) = &mut app.edit {
            if !typed.is_empty() {
                e.push_str(&typed);
                app.chrome_dirty = true;
            }
        } else if !alt && !typed.is_empty() {
            tabs.send(i, &Msg::Text { text: typed, mods });
        }
        for (m, key) in downs {
            // The modifiers held when this key was typed (take_input).
            let (Mods { ctrl, shift, alt }, mods) = (m, mods_to_bits(m));
            app.chrome_dirty = true;
            if let Some((ti, ch, secret)) = &mut auth {
                match key {
                    Key::Enter | Key::NumPadEnter => {
                        let (user, pass) = secret.split_once(':').unwrap_or((secret.as_str(), ""));
                        let (user, pass, ti, ch) = (user.to_string(), pass.to_string(), *ti, ch.clone());
                        tabs.answer_auth(ti, &ch, &user, &pass);
                    }
                    Key::Escape => {}
                    Key::Backspace => {
                        secret.pop();
                        continue;
                    }
                    _ => continue,
                }
                if let Some(t) = tabs.tabs.get_mut(*ti) {
                    t.note.clear();
                }
                (auth, app.edit) = (None, None);
                continue;
            }
            if let Some(e) = &mut app.edit {
                match key {
                    Key::V if ctrl => {
                        e.push_str(blitz_arena::input::clip_get().unwrap_or_default().trim());
                        continue;
                    }
                    Key::Enter | Key::NumPadEnter => {
                        let url = normalize_url(e);
                        app.edit = None;
                        tabs.navigate(i, &url);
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
            match key {
                Key::L if ctrl => app.edit = Some(String::new()),
                Key::F6 => app.edit = Some(String::new()),
                Key::D if alt => app.edit = Some(String::new()),
                Key::R if ctrl => tabs.send(i, &Msg::Go { delta: 0 }),
                Key::PageDown | Key::PageUp if ctrl => {
                    let n = tabs.tabs.len();
                    tabs.activate((i + if key == Key::PageDown { 1 } else { n - 1 }) % n);
                }
                _ if ctrl && digit(key).is_some() => {
                    let n = tabs.tabs.len();
                    let d = digit(key).unwrap_or(1);
                    tabs.activate(if d == 9 { n - 1 } else { (d - 1).min(n - 1) });
                }
                Key::T if ctrl => {
                    let n = tabs.open(HOME);
                    tabs.activate(n);
                }
                Key::W if ctrl => close(&mut tabs, i),
                Key::Tab if ctrl => {
                    let n = tabs.tabs.len();
                    tabs.activate(if shift { (i + n - 1) % n } else { (i + 1) % n });
                }
                Key::H if ctrl && shift => {
                    for j in 0..tabs.tabs.len() {
                        if j != i {
                            tabs.begin_hibernate(j, false, false);
                        }
                    }
                }
                Key::H if ctrl => tabs.begin_hibernate(i, false, true),
                Key::F5 => tabs.send(i, &Msg::Go { delta: 0 }),
                Key::Left if alt => tabs.send(i, &Msg::Go { delta: -1 }),
                Key::Right if alt => tabs.send(i, &Msg::Go { delta: 1 }),
                _ if app.edit.is_some() => {}
                _ => {
                    let k = dom_key(key).map(|(k, c)| (k.to_string(), c.to_string())).or_else(|| letter(key).filter(|_| ctrl));
                    if let Some((key, code)) = k {
                        tabs.send(i, &Msg::KeyDown { key, code, mods });
                    }
                }
            }
        }
        if app.edit.is_none() {
            for (m, key) in ups {
                if let Some((k, c)) = dom_key(key) {
                    let mods = mods_to_bits(m);
                    tabs.send(i, &Msg::KeyUp { key: k.into(), code: c.into(), mods });
                }
            }
        }
        let i = tabs.active;
        for m in blitz_arena::dnd::os_take_msgs() {
            tabs.send(i, &m); // drags from other applications go to the page (src/dnd)
        }
        let mouse = window.get_mouse_pos(MouseMode::Discard).map_or((-1.0, -1.0), |(x, y)| ((x as f64 / scale) as f32, (y as f64 / scale) as f32));
        let in_page = mouse.0 >= 0.0 && mouse.1 >= CHROME_H as f32;
        if mouse != last_mouse {
            if in_page {
                tabs.send(i, &Msg::PointerMove { x: mouse.0, y: mouse.1, mods });
            } else if last_mouse.1 >= CHROME_H as f32 {
                tabs.send(i, &Msg::PointerLeave);
            }
            last_mouse = mouse;
        }
        for (b, button) in [MouseButton::Left, MouseButton::Middle, MouseButton::Right, MouseButton::Back, MouseButton::Forward].into_iter().enumerate() {
            let down = window.get_mouse_down(button);
            if down == was_down[b] {
                continue;
            }
            was_down[b] = down;
            if b >= 3 {
                // The mouse's thumb buttons: history, wherever the pointer is.
                if down {
                    tabs.send(tabs.active, &Msg::Go { delta: if b == 3 { -1 } else { 1 } });
                }
                continue;
            }
            if !down {
                if std::mem::take(&mut page_press[b]) {
                    tabs.send(i, &Msg::PointerUp { x: mouse.0, y: mouse.1, button: b as u8, mods });
                }
                continue;
            }
            app.chrome_dirty = true;
            if !in_page {
                if b == 0 {
                    chrome_click(&mut app, &mut tabs, mouse);
                } else if b == 1 {
                    // Middle click on a tab closes it.
                    let tab = app.chrome_hit(mouse.0, mouse.1).and_then(|id| id.strip_prefix("tab-")?.trim_end_matches("-t").parse().ok());
                    if let Some(n) = tab {
                        close(&mut tabs, n);
                    }
                }
                continue;
            }
            app.edit = None;
            page_press[b] = true;
            tabs.send(i, &Msg::PointerDown { x: mouse.0, y: mouse.1, button: b as u8, mods });
        }
        if let Some((_, dy)) = window.get_scroll_wheel() {
            wheel_left -= dy as f64 * 6.0;
        }
        if wheel_left != 0.0 && in_page {
            let step = if wheel_left.abs() < 4.0 { wheel_left } else { (wheel_left / 3.0).round() };
            wheel_left -= step;
            tabs.send(tabs.active, &Msg::Wheel { x: mouse.0, y: mouse.1, dy: step as f32 });
        } else if !in_page {
            wheel_left = 0.0;
        }
        // New tabs the pages asked for open in the background.
        for url in std::mem::take(&mut tabs.opened) {
            tabs.open(&url);
            app.chrome_dirty = true;
        }

        let (chrome, frame) = tabs.pump();
        app.chrome_dirty |= chrome;
        if frame {
            generation += 1;
        }
        let a = tabs.active;
        tabs.request_frame(a);
        tabs.sync_visible(!blitz_arena::chrome::win::minimized(window.get_window_handle() as usize));
        tabs.auto_sleep(idle);
        if checkpoint.elapsed().as_secs() >= 5 {
            checkpoint = Instant::now();
            tabs.write_session(); // crash safety
        }
        let t = &tabs.tabs[a];
        let hover = (in_page && !t.hover.is_empty()).then(|| t.hover.clone());
        if hover != app.hover {
            app.hover = hover;
            app.chrome_dirty = true;
        }
        let c = if in_page { t.cursor.parse().unwrap_or(CursorIcon::Default) } else { CursorIcon::Default };
        if c != cursor {
            cursor = c;
            window.set_cursor_style(cursor_style(c));
        }

        let content = shown != (a, generation);
        if app.renderer.is_some() {
            if content || app.chrome_dirty || app.renderer.as_mut().is_some_and(|r| r.take_repaint()) {
                if app.chrome_dirty {
                    mirror(&mut app, &tabs);
                    window.set_title(&format!("{} - sarko (Blitz) [process per tab]", tabs.tabs[a].title));
                }
                shown = (a, generation);
                let chrome = std::mem::take(&mut app.chrome_dirty);
                if !present_gpu(&mut window, &mut app, &tabs, chrome) {
                    break;
                }
            } else {
                super::idle_update(&mut window, t_frame, None, tabs.tabs.iter().any(|t| t.loading || t.rendering) || app.polling());
            }
            continue;
        }
        if app.chrome_dirty {
            mirror(&mut app, &tabs);
            app.render_chrome();
            let n = app.w * CHROME_H;
            buf[..n].copy_from_slice(&app.chrome_buf[..n]);
            window.set_title(&format!("{} - sarko (Blitz) [process per tab]", tabs.tabs[a].title));
        }
        if content {
            shown = (a, generation);
            blit(&mut buf, app.w, app.h, &tabs);
        }
        if content || app.chrome_dirty {
            app.chrome_dirty = false;
            if window.update_with_buffer(&buf, app.w, app.h).is_err() {
                break;
            }
        } else {
            super::idle_update(&mut window, t_frame, None, tabs.tabs.iter().any(|t| t.loading || t.rendering) || app.polling());
        }
    }
    tabs.save_session();
    blitz_arena::web::flush_profile();
}
