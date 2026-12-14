//! The content process: one tab, driven by its broker over `ipc` (tasks/process-model.md).
//!
//! It composes the engine's `App` with exactly one tab (statics slot 0, the tab in slot 1,
//! no chrome arena) and has no network of its own: a `net::Interceptor` answers every request
//! with a round trip to the broker. Input arrives as messages that map 1:1 onto App's input
//! API (input.rs); frames are painted on the CPU into the broker's shared section.

use super::win::{self, Owned, Section};
use super::{mods_from_bits, Msg};
use crate::arena::Hibernated;
use crate::common;
use crate::engine::*;
use crate::input::Mods;
use crate::net::{self, Interceptor, RequestInfo, Response, Verdict};
use crate::render::{Renderer, Want};
use std::collections::HashMap;
use std::fs::File;
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The content process's tab id. Arena data stores it (TabNet), so a revived tab must keep it.
const TAB: u64 = 1;

type Waiting = Arc<Mutex<HashMap<u32, Sender<Result<Response, String>>>>>;

/// Routes the Fetcher's requests to the broker (runs on Fetcher worker threads, outside arenas).
struct BrokerNet {
    tx: Arc<Mutex<File>>,
    waiting: Waiting,
    next: AtomicU32,
}

impl Interceptor for BrokerNet {
    fn before(&self, req: &mut RequestInfo) -> Verdict {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (s, r) = channel();
        self.waiting.lock().unwrap().insert(id, s);
        let m = Msg::Fetch { id, url: req.url.clone(), method: req.method.clone(), kind: req.kind.into(), headers: req.headers.clone(), body: req.body.take() };
        if super::send(&mut *self.tx.lock().unwrap(), &m).is_err() {
            return Verdict::Block("broker gone".into());
        }
        r.recv().map_or_else(|_| Verdict::Block("broker gone".into()), Verdict::Respond)
    }
    fn is_download(&self, _: &RequestInfo, _: &net::Head) -> bool {
        false
    }
    fn download(&self, _: &RequestInfo, _: net::Head, _: &mut dyn std::io::Read) {}
    fn after(&self, _: &RequestInfo, _: &Result<Response, String>) {}
}

/// What a sandboxed process can still do (SARKO_PROBE=1): user files, temp, network.
fn probe() -> String {
    if std::env::var_os("SARKO_PROBE").is_none() {
        return String::new();
    }
    let ok = |b: bool| if b { "ALLOWED" } else { "denied" };
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let w_home = std::fs::write(Path::new(&home).join("sarko-probe.tmp"), b"x").is_ok();
    let _ = std::fs::remove_file(Path::new(&home).join("sarko-probe.tmp"));
    let r_docs = std::fs::read_dir(Path::new(&home).join("Documents")).is_ok();
    let w_temp = std::fs::write(std::env::temp_dir().join("sarko-probe.tmp"), b"x").is_ok();
    let net = "1.1.1.1:443".parse().ok().is_some_and(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_secs(2)).is_ok());
    // Snapshots need the exe at its linked base and its metadata readable (arena build_id).
    let base = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) } as usize;
    let meta = std::env::current_exe().ok().and_then(|p| std::fs::metadata(p).ok()).is_some();
    if let Ok(dir) = std::env::var("SARKO_PROBE_DIR") {
        let p = Path::new(&dir).join("probe.tmp");
        let w = std::fs::write(&p, b"x").map_err(|e| e.to_string());
        let mv = std::fs::rename(&p, p.with_extension("snap")).map_err(|e| e.to_string());
        let m = std::env::current_exe().map_err(|e| e.to_string()).and_then(|p| std::fs::metadata(&p).map_err(|e| format!("{}: {e}", p.display())));
        eprintln!("probe dir {dir}: write {w:?}, rename {mv:?}, exe metadata {:?}", m.map(|_| ()));
    }
    format!("write profile {}, list Documents {}, write temp {}, tcp connect {}, exe base {base:#x}, exe metadata {}", ok(w_home), ok(r_docs), ok(w_temp), ok(net), ok(meta))
}

/// What the broker last heard about the tab; a `State` goes out when it changes.
#[derive(PartialEq, Default)]
struct Seen {
    url: String,
    title: String,
    loading: bool,
    history: Vec<String>,
    hist: usize,
    hover: String,
    cursor: String,
}

struct Proc {
    app: App,
    section: Section,
    /// render_content wants a buffer with the chrome rows; the renderer ignores it.
    scratch: Vec<u32>,
    /// Modifiers of the last pointer press: Ctrl+click opens links in a new tab.
    mods: Mods,
    /// Last pointer position (window coordinates), for hover after scrolling.
    pointer: Option<(f32, f32)>,
    scroll: f64,
    dirty_sent: bool,
}

/// `sarko_content --content <pipe-in> <pipe-out> <section> <w> <h> <seed> <section bytes>`
pub fn main(a: &[String]) {
    let t0 = Instant::now();
    win::quiet_crashes();
    let num = |i: usize| {
        a.get(i).and_then(|s| s.parse::<u64>().ok()).unwrap_or_else(|| {
            eprintln!("sarko_content: bad --content arguments");
            std::process::exit(2)
        })
    };
    let (w, h) = (num(3) as u32, num(4) as u32);
    // Safety: the broker passed these inherited handles for us alone.
    let tx = Arc::new(Mutex::new(unsafe { File::from_raw_handle(num(1) as usize as _) }));
    let mut from = unsafe { File::from_raw_handle(num(0) as usize as _) };
    let section = Section::map(Owned(num(2) as usize as _), num(6) as usize).unwrap_or_else(|e| {
        eprintln!("sarko_content: frame section: {e}");
        std::process::exit(2)
    });

    string_cache::set_dynamic_set_locator(atom_locator);
    assert!(foldhash::set_global_seed(num(5)), "hash seed already set");
    let files = common::pack::map();
    let fonts = files.len() as u32;
    let statics = prewarm(&files);
    // vello_cpu's glyph atlas costs about 65 MB private per process (process-model.md); with
    // one process per tab that is the largest per-tab cost, so it is off unless asked for.
    if std::env::var_os("SARKO_GLYPH_CACHE").is_none() {
        // Safety: no other thread exists yet (the pipe reader and Fetcher threads start later).
        unsafe { std::env::set_var("SARKO_GLYPH_CACHE", "0") };
    }
    let want = if std::env::var("SARKO_RENDER").is_ok_and(|v| v == "gpu") { Want::Gpu } else { Want::Cpu };
    let renderer = Renderer::offscreen(want, w, h + CHROME_H as u32);
    let backend = renderer.backend().to_string();
    let mut app = App {
        tabs: Vec::new(),
        active: 0,
        next_tab: TAB,
        next_req: 1,
        fetcher: net::Fetcher::new(),
        handlers: HashMap::new(),
        doc_reqs: HashMap::new(),
        script_reqs: HashMap::new(),
        js_fetch_reqs: HashMap::new(),
        js_enabled: true,
        renderer: Some(renderer),
        files,
        statics_fp: statics.used(),
        chrome: None,
        chrome_buf: Vec::new(),
        chrome_dirty: false,
        content_dirty: true,
        edit: None,
        w: w as usize,
        h: h as usize + CHROME_H,
        hover: None,
        status: String::new(),
        dir: PathBuf::new(),
        idle_after: Duration::from_secs(u64::MAX / 4),
        exiting: false,
        shell: Default::default(),
    };
    let waiting: Waiting = Arc::default();
    app.fetcher.set_interceptor(Some(Arc::new(BrokerNet { tx: tx.clone(), waiting: waiting.clone(), next: AtomicU32::new(1) })));

    let (mtx, mrx) = channel();
    std::thread::spawn(move || loop {
        match super::recv(&mut from) {
            Ok(Some(Msg::FetchDone { id, res })) => {
                if let Some(s) = waiting.lock().unwrap().remove(&id) {
                    let _ = s.send(res);
                }
            }
            Ok(Some(m)) => {
                let _ = mtx.send(m);
            }
            // Broker gone: nothing left to serve.
            _ => std::process::exit(0),
        }
    });
    let reply = |m: Msg| {
        if super::send(&mut *tx.lock().unwrap(), &m).is_err() {
            std::process::exit(0);
        }
    };
    let init_us = t0.elapsed().as_micros() as u64;
    reply(Msg::Ready { backend, fonts, init_us, probe: probe() });

    let scratch = vec![0u32; app.w * CHROME_H];
    let mut p = Proc { app, section, scratch, mods: Mods::default(), pointer: None, scroll: 0.0, dirty_sent: false };
    let mut seen = Seen::default();
    loop {
        let app = &p.app;
        let busy = p.busy();
        // Sleep until the next timer / animation frame (or a message); idle pages cost nothing.
        let due = app.next_js_due().map(|d| Duration::from_secs_f64((d - crate::jsdom::now_ms()).max(0.0) / 1000.0));
        let m = match (busy, due) {
            (true, d) => mrx.recv_timeout(d.map_or(Duration::from_millis(5), |d| d.min(Duration::from_millis(5)))),
            (false, Some(d)) => mrx.recv_timeout(d),
            (false, None) => mrx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match m {
            Ok(m) => p.handle(m, &reply),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if p.app.tabs.is_empty() {
            continue;
        }
        p.app.pump_network();
        p.app.tick_js();
        p.app.tick_input();
        p.after_input(&reply);
        // Fresh, not the `busy` from before the pump: when the last load just finished, this
        // State is the only `loading: false` the broker gets before the loop sleeps.
        let s = p.seen();
        if s != seen {
            seen = s;
            reply(Msg::State { url: seen.url.clone(), title: seen.title.clone(), loading: seen.loading, history: seen.history.clone(), hist: seen.hist as u32, hover: seen.hover.clone(), cursor: seen.cursor.clone() });
        }
        if p.app.content_dirty && !p.dirty_sent {
            p.dirty_sent = true;
            reply(Msg::Dirty);
        }
    }
}

impl Proc {
    /// Network work in flight (documents, sub-resources, scripts, page fetches).
    fn busy(&self) -> bool {
        let app = &self.app;
        app.tabs.iter().any(|t| t.doc_req.is_some() || t.pending > 0)
            || !app.script_reqs.is_empty()
            || !app.js_fetch_reqs.is_empty()
            || !QUEUE.lock().unwrap().is_empty()
    }

    fn seen(&self) -> Seen {
        let t = &self.app.tabs[0];
        Seen {
            url: t.url().to_string(),
            title: t.title.clone(),
            loading: self.busy(),
            history: t.history.clone(),
            hist: t.hist,
            hover: self.app.hover_link().unwrap_or_default(),
            cursor: self.app.cursor().name().to_string(),
        }
    }

    /// Navigations the page asked for (links, forms) and hover after scrolling.
    fn after_input(&mut self, reply: &impl Fn(Msg)) {
        if let Some((_, url)) = self.app.take_navigation() {
            if self.mods.ctrl {
                reply(Msg::OpenTab { url });
            } else {
                self.app.load(0, url, true);
            }
        }
        let scroll = self.app.tabs[0].root().map_or(0.0, |r| r.scroll);
        if scroll != self.scroll {
            self.scroll = scroll;
            if let Some((x, y)) = self.pointer {
                self.app.pointer_move(x, y, Mods::default());
            }
        }
    }

    fn scroll_page(&mut self, k: f64) {
        let vh = self.app.view().1 as f64;
        self.app.scroll_by(vh * k);
    }

    fn handle(&mut self, m: Msg, reply: &impl Fn(Msg)) {
        let err = |text: String| reply(Msg::Error { text });
        let app = &mut self.app;
        let live = !app.tabs.is_empty();
        match m {
            Msg::Open { url, dir } if !live => {
                app.dir = PathBuf::from(dir);
                app.new_tab(&url);
            }
            Msg::Navigate { url } if live => app.load(0, normalize_url(&url), true),
            Msg::Revive { path, history, hist } if !live && (hist as usize) < history.len() => {
                let t0 = Instant::now();
                let path = PathBuf::from(path);
                let h = match Hibernated::open(&path) {
                    Ok(h) => h,
                    Err(e) => return err(format!("revive: {e}")),
                };
                app.dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
                if app.snap_path(h.slot()) != path {
                    return err("revive: snapshot is not named slot-<n>.snap".into());
                }
                let title = history[hist as usize].clone();
                app.tabs.push(Tab { id: TAB, state: State::Asleep(h), history, hist: hist as usize, title, doc_req: None, pending: 0, note: String::new(), last_active: Instant::now(), load: Default::default() });
                match app.wake(0) {
                    Ok(_) => reply(Msg::Revived { us: t0.elapsed().as_micros() as u64 }),
                    Err(e) => {
                        app.tabs.clear();
                        err(format!("revive: {e}"))
                    }
                }
            }
            Msg::PointerMove { x, y, mods } if live => {
                self.pointer = Some((x, y));
                app.pointer_move(x, y, mods_from_bits(mods));
            }
            Msg::PointerDown { x, y, button, mods } if live => {
                self.mods = mods_from_bits(mods);
                app.pointer_down(x, y, button, self.mods);
                // Middle click on a link: a background tab.
                if button == 1 {
                    if let Some(url) = app.link_at(x, y) {
                        reply(Msg::OpenTab { url });
                    }
                }
            }
            Msg::PointerUp { x, y, button, mods } if live => app.pointer_up(x, y, button, mods_from_bits(mods)),
            Msg::PointerLeave if live => {
                self.pointer = None;
                app.pointer_leave();
            }
            Msg::Wheel { x, y, dy } if live => app.wheel(x, y, 0.0, dy as f64),
            Msg::OsDrag { kind, x, y, mods, files, text } if live => {
                crate::dnd::os_push(crate::dnd::os_event(kind, x, y, mods_from_bits(mods), files, text));
                crate::dnd::os_tick(app);
                reply(Msg::DragOp { op: crate::dnd::OS_OP.load(std::sync::atomic::Ordering::Relaxed) });
            }
            Msg::KeyDown { key, code, mods } if live => {
                if !app.key_down(&key, &code, mods_from_bits(mods)) {
                    // The shell's scrolling keys, when the page did not take the key.
                    match key.as_str() {
                        "ArrowDown" => app.scroll_by(40.0),
                        "ArrowUp" => app.scroll_by(-40.0),
                        "PageDown" => self.scroll_page(0.9),
                        "PageUp" => self.scroll_page(-0.9),
                        "Home" => app.scroll_by(-1e9),
                        "End" => app.scroll_by(1e9),
                        _ => {}
                    }
                }
            }
            Msg::KeyUp { key, code, mods } if live => app.key_up(&key, &code, mods_from_bits(mods)),
            Msg::Text { text, mods } if live => {
                if !app.text_input(&text) && text == " " {
                    self.scroll_page(if mods_from_bits(mods).shift { -0.9 } else { 0.9 });
                }
            }
            Msg::Resize { w, h } => {
                if w as usize * h as usize > self.section.len / 4 || w == 0 || h == 0 {
                    return err(format!("resize {w}x{h}: larger than the frame section"));
                }
                app.w = w as usize;
                app.h = h as usize + CHROME_H;
                self.scratch = vec![0; app.w * CHROME_H];
                if let Some(r) = app.renderer.as_mut() {
                    r.resize(w, app.h as u32);
                }
                app.content_dirty = true;
            }
            Msg::Go { delta } if live => {
                let t = &mut app.tabs[0];
                let to = t.hist as i64 + delta as i64;
                if to < 0 || to >= t.history.len() as i64 {
                    return;
                }
                t.hist = to as usize;
                let url = t.url().to_string();
                app.load(0, url, false);
            }
            Msg::Render if live => {
                let t0 = Instant::now();
                app.render_content(&mut self.scratch);
                app.content_dirty = false;
                self.dirty_sent = false;
                let (w, h) = (app.w, app.h - CHROME_H);
                let Some(frame) = app.renderer.as_mut().and_then(|r| r.present()) else { return err("no frame".into()) };
                // Safety: Resize keeps w * h within the section, which holds section.len bytes.
                let out = unsafe { std::slice::from_raw_parts_mut(self.section.ptr as *mut u32, w * h) };
                out.copy_from_slice(&frame[CHROME_H * w..CHROME_H * w + w * h]);
                reply(Msg::Frame { w: w as u32, h: h as u32, us: t0.elapsed().as_micros() as u64 });
            }
            Msg::Hibernate { durable } if live => {
                let t0 = Instant::now();
                app.exiting = durable;
                match app.sleep(0) {
                    Ok((_, bytes)) => {
                        let State::Asleep(h) = &app.tabs[0].state else { return err("not asleep".into()) };
                        let t = &app.tabs[0];
                        let path = app.snap_path(h.slot()).display().to_string();
                        reply(Msg::Hibernated { path, history: t.history.clone(), hist: t.hist as u32, bytes: bytes as u64, us: t0.elapsed().as_micros() as u64 });
                        // The snapshot is the tab now: the process ends and its memory goes back to the OS.
                        std::process::exit(0);
                    }
                    Err(e) => err(e),
                }
            }
            // Safety: deliberate fault for the crash isolation test.
            Msg::Crash => unsafe { std::ptr::null_mut::<u8>().write_volatile(1) },
            // Input for a tab that is not there yet (or no longer): nothing to do.
            Msg::PointerMove { .. } | Msg::PointerDown { .. } | Msg::PointerUp { .. } | Msg::PointerLeave | Msg::Wheel { .. } | Msg::KeyDown { .. } | Msg::KeyUp { .. } | Msg::Text { .. } | Msg::Go { .. } => {}
            _ => err("unexpected message".into()),
        }
    }
}
