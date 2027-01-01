//! Broker-side tab table: each tab is a content process (`broker::Content`) or a snapshot on
//! disk. Used by the browser shell in process mode (tasks/process-model.md "switch-over").
//!
//! - Every tab has its own folder `<data>/tabs/<id>/` holding its snapshot, so any process can
//!   revive any tab (no slot bookkeeping across processes).
//! - Hibernate = the content process writes its snapshot and exits; revive = a pre-spawned
//!   spare process maps it. The spare is replaced right after it is taken.
//! - Frames: a process sends `Dirty`; the shell asks for a frame of the visible tab
//!   (`request_frame`), the process paints into its section and sends `Frame`, `pump` copies
//!   the pixels out. At most one `Render` is in flight per process, so the section is never
//!   written while it is read.

use super::broker::{Content, Spawn};
use super::os::Sandbox;
use super::{page_op, Msg};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

pub struct RemoteTab {
    /// Folder id (stable across sessions).
    pub id: u64,
    /// The browser's id for the tab (`App::tabs`), which popups and DevTools know it by.
    pub win: u64,
    /// The icon the page names (`<link rel=icon>`), for the tab strip.
    pub icon: Option<String>,
    /// The last `page_op::EVAL` answer (selftests).
    pub evaled: Option<String>,
    pub url: String,
    pub title: String,
    pub history: Vec<String>,
    pub hist: usize,
    pub loading: bool,
    /// Link under the pointer, CSS cursor name (from the content process).
    pub hover: String,
    pub cursor: String,
    /// The live process, or None: asleep (`snapshot`) or not started / crashed.
    pub proc: Option<Content>,
    pub snapshot: Option<PathBuf>,
    /// Last frame received (w * h 0RGB).
    pub frame: Vec<u32>,
    pub frame_w: u32,
    pub frame_h: u32,
    /// The last frame as a scene for the broker's GPU (when `Tabs::gpu`; `frame` is then empty).
    pub scene: Option<vello::Scene>,
    /// The videos of that frame, and what is above them (`scene` is what is under).
    pub videos: Vec<super::scene::Over>,
    /// The filtered images it draws (`Renderer::use_filters`).
    pub filters: Vec<std::sync::Arc<crate::render_fx::FxJob>>,
    /// Or the page as layers (`scene` is then empty).
    pub page: Option<super::scene::layers::Page>,
    /// Names the last scene frame (render/remote.rs `paint_remote`).
    pub frame_id: u64,
    /// The process reported changes since the last frame; a `Render` is outstanding.
    pub dirty: bool,
    pub rendering: bool,
    pub last_active: Instant,
    /// Last message about the tab for the status bar (hibernate/revive timing, crash).
    pub note: String,
    /// `Hibernate` sent and not answered yet; true: revive right after (the round trip button).
    pub hibernating: Option<bool>,
    /// The last find answer (matches, current), until the shell takes it.
    pub found: Option<(usize, usize)>,
    /// The last context-menu answer (selection, editable), until the shell takes it.
    pub context: Option<(String, bool)>,
    /// The document as HTML, when view source or save page asked for it.
    pub source: Option<String>,
    /// What waits for `source`: Some(None) view it, Some(Some(folder)) save it there.
    pub want_source: Option<Option<PathBuf>>,
    /// DevTools commands that came while no process could take them (`pump` sends them).
    pub commands: Vec<Msg>,
}

fn tell_dpr(c: &mut Content, dpr: f32) {
    if c.dpr != dpr {
        c.dpr = dpr;
        let _ = c.send(&Msg::Page { op: page_op::SCALE, n: dpr, text: String::new() });
    }
}

/// What a content process (untrusted) may have opened: web pages; local files only from one.
fn may_open(from: &str, url: &str) -> bool {
    ["http://", "https://", "data:", "about:blank"].iter().any(|p| url.starts_with(p)) || (from.starts_with("file:") && url.starts_with("file:"))
}

/// Per content process (job object).
const MEMORY_LIMIT: usize = 4 << 30;

/// Wait for `c`'s Hello and Ready (before a revive, whose answer is waited for).
fn wait_ready(mut c: Content) -> Result<Content, String> {
    if c.proto != 0 {
        return Ok(c); // the first spare: its thread waited
    }
    let mut hello = (0, 0);
    let init_us = c.wait_for(30, |m| {
        if let Msg::Hello { proto, engine, .. } = m {
            hello = (*proto, *engine);
        }
        match m {
            Msg::Ready { init_us, .. } => Some(*init_us),
            _ => None,
        }
    })?;
    c.proto = hello.0;
    log::debug!(target: "process", "content process speaks dialect {}, engine {:016x}, init {} ms", hello.0, hello.1, init_us / 1000);
    Ok(c)
}

pub struct Tabs {
    pub tabs: Vec<RemoteTab>,
    pub active: usize,
    /// URLs the pages asked to open in new tabs; true: in front (window.open, target=_blank),
    /// else behind (Ctrl+click, middle click).
    pub opened: Vec<(String, bool)>,
    /// window.open calls of the pages: (opener's `win`, window id, request).
    pub windows: Vec<(u64, u32, crate::forms::NavRequest)>,
    /// DevTools messages of the pages: (tab `win`, connection, text).
    pub cdp: Vec<(u64, u32, String)>,
    spare: Option<Content>,
    /// The first spare while a thread starts it, and the tabs (ids) that wait for it.
    starting: Option<std::sync::mpsc::Receiver<std::io::Result<Content>>>,
    waiting: Vec<u64>,
    /// A window loop drives `pump`: tabs wait for that spare there instead of blocking the
    /// caller (the shell; off for callers that need the process when `open` returns). It also
    /// paints the active tab's frames (`painted`).
    pub defer: bool,
    exe: PathBuf,
    sandbox: Sandbox,
    seed: u64,
    data: PathBuf,
    next_id: u64,
    w: u32,
    h: u32,
    cap: usize,
    /// Ask processes for scenes this process rasters on its GPU (ipc/scene.rs) instead of pixels.
    pub gpu: bool,
    /// The window's device scale; new processes start with it.
    pub dpr: f32,
    /// This process's font-pack mapping: scenes refer to pack fonts by address.
    pub pack: std::sync::Arc<Vec<&'static [u8]>>,
    /// HTTP auth challenges of this process's fetches not matched to a tab yet.
    challenges: Vec<(Instant, crate::net::Challenge)>,
    /// Kept content binaries (ipc/engines.rs) and the id of `exe` (0: unknown).
    store: PathBuf,
    engine: u64,
    session: crate::session::Writer,
}

impl Tabs {
    /// `exe` = the content binary; `w, h` = the view (content area); `cap` = the largest view
    /// in pixels any tab will get (each process's frame section holds that much).
    pub fn new(exe: PathBuf, sandbox: Sandbox, seed: u64, data: &Path, w: u32, h: u32, cap: usize) -> Tabs {
        let store = data.join("engines");
        let engine = super::engines::file_engine_id(&exe).unwrap_or(0);
        // Off the start-up path: a copy (no hard link across volumes) takes a moment.
        let (e, st) = (exe.clone(), store.clone());
        let _ = std::thread::Builder::new().name("engine-store".into()).spawn(move || super::engines::keep(&e, &st));
        let mut t = Tabs { tabs: Vec::new(), active: 0, opened: Vec::new(), windows: Vec::new(), cdp: Vec::new(), spare: None, starting: None, waiting: Vec::new(), defer: false, exe, sandbox, seed, data: data.join("tabs"), next_id: 1, w, h, cap, gpu: false, dpr: 1.0, pack: Default::default(), challenges: Vec::new(), store, engine, session: Default::default() };
        t.start_spare();
        t
    }

    /// The first spare, off this thread: the browser calls this with its window already up,
    /// and starting a process (the sandbox grant, the first run's decoder probe, a virus
    /// scan of a new exe) takes up to seconds.
    fn start_spare(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel();
        let (exe, data) = (self.exe.clone(), self.data.clone());
        let (sandbox, w, h, cap, seed) = (self.sandbox, self.w, self.h, self.cap, self.seed);
        let started = std::thread::Builder::new().name("content-spawn".into()).spawn(move || {
            let o = Spawn { exe: &exe, sandbox, w, h, cap, seed, memory_limit: MEMORY_LIMIT, allow_file: true, snap_dir: &data };
            // Ready too: the window thread must not sit through the process's init.
            let _ = tx.send(Content::spawn(&o).and_then(|c| wait_ready(c).map_err(std::io::Error::other)));
            crate::wake::wake(); // the loop pumps and serves the waiting tabs
        });
        match started {
            Ok(_) => self.starting = Some(rx),
            Err(_) => self.refill_spare(),
        }
    }

    /// The first spare is still starting (takes it over once it is there).
    fn pending(&mut self) -> bool {
        let Some(rx) = self.starting.as_ref().filter(|_| self.defer) else { return false };
        let res = match rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return true,
            res => res.ok(),
        };
        self.starting = None;
        self.take_started(res);
        false
    }

    fn take_started(&mut self, res: Option<std::io::Result<Content>>) {
        match res {
            Some(Ok(mut c)) => {
                tell_dpr(&mut c, self.dpr);
                self.spare = Some(c);
            }
            Some(Err(e)) => log::error!(target: "process", "cannot start a content process: {e}"),
            None => {}
        }
    }

    fn spawn(&self) -> std::io::Result<Content> {
        self.spawn_exe(&self.exe)
    }

    fn spawn_exe(&self, exe: &Path) -> std::io::Result<Content> {
        let o = Spawn { exe, sandbox: self.sandbox, w: self.w, h: self.h, cap: self.cap, seed: self.seed, memory_limit: MEMORY_LIMIT, allow_file: true, snap_dir: &self.data };
        Content::spawn(&o)
    }

    fn refill_spare(&mut self) {
        if self.spare.is_none() {
            match self.spawn() {
                Ok(mut c) => {
                    tell_dpr(&mut c, self.dpr);
                    self.spare = Some(c);
                }
                Err(e) => log::error!(target: "process", "cannot start a content process: {e}"),
            }
        }
    }

    /// A content process of the current view size: the spare (replaced at once) or a new
    /// one. It may still be starting: messages queue in its pipe, so a new tab never waits
    /// for it (`pump` takes its `Hello`).
    fn take_process(&mut self) -> Result<Content, String> {
        // A caller that does not wait in `pump` (tests, bench, DevTools) waits here.
        if let Some(rx) = self.starting.take() {
            let res = rx.recv().ok();
            self.take_started(res);
        }
        let c = match self.spare.take() {
            Some(c) => c,
            None => self.spawn().map_err(|e| e.to_string())?,
        };
        let c = self.prepare(c)?;
        self.refill_spare();
        Ok(c)
    }

    /// Size `c` to the view and give it the scene receiver.
    fn prepare(&self, mut c: Content) -> Result<Content, String> {
        c.scene_rx = Some(super::scene::Rx::new(self.pack.clone(), crate::gpu::gl::remote::owner(c.child.pid)));
        c.send(&Msg::Resize { w: self.w, h: self.h }).map_err(|e| e.to_string())?;
        // Before the page loads: it picks its images by the scale.
        tell_dpr(&mut c, self.dpr);
        Ok(c)
    }

    /// The process a snapshot must revive in: the kept engine that wrote it when that is not
    /// the current one (after an update), else the spare.
    fn process_for(&mut self, snapshot: &Path) -> Result<(Content, Option<u64>), String> {
        if let Some(old) = self.old_engine(snapshot) {
            let c = self.spawn_old(old).map_err(|e| e.to_string())?;
            let c = self.prepare(c)?;
            return Ok((wait_ready(c)?, Some(old)));
        }
        let c = self.take_process()?;
        Ok((wait_ready(c)?, None))
    }

    /// The kept engine that wrote `snapshot`, when that is not the current one.
    fn old_engine(&self, snapshot: &Path) -> Option<u64> {
        let writer = crate::arena::peek_writer(snapshot).ok().flatten()?.engine;
        (self.engine != 0 && writer != self.engine && super::engines::find(&self.store, writer).is_some()).then_some(writer)
    }

    fn spawn_old(&self, id: u64) -> std::io::Result<Content> {
        let exe = super::engines::find(&self.store, id).ok_or(std::io::ErrorKind::NotFound)?;
        self.spawn_exe(&exe)
    }

    fn dir(&self, id: u64) -> PathBuf {
        self.data.join(id.to_string())
    }

    /// New tab loading `url`; returns its index.
    pub fn open(&mut self, url: &str) -> usize {
        self.open_for(url, 0)
    }

    /// `open` for the browser's tab `win`.
    pub fn open_for(&mut self, url: &str, win: u64) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.push(RemoteTab {
            id,
            win,
            evaled: None,
            icon: None,
            url: url.to_string(),
            title: url.to_string(),
            history: vec![url.to_string()],
            hist: 0,
            loading: true,
            hover: String::new(),
            cursor: "default".into(),
            proc: None,
            snapshot: None,
            frame: Vec::new(),
            frame_w: 0,
            frame_h: 0,
            scene: None,
            videos: Vec::new(), filters: Vec::new(), page: None,
            frame_id: 0,
            dirty: true,
            rendering: false,
            last_active: Instant::now(),
            note: String::new(),
            hibernating: None,
            found: None,
            context: None,
            source: None,
            want_source: None,
            commands: Vec::new(),
        });
        let i = self.tabs.len() - 1;
        self.start(i);
        i
    }

    /// While DevTools runs, a process about to take a page starts collecting first.
    fn watch(c: &Content) {
        if crate::devtools::enabled() {
            let _ = c.send(&Msg::Cdp { conn: crate::devtools::remote::EVENTS, session: String::new(), text: String::new() });
        }
    }

    /// Load the tab's current URL in a fresh process (new tab, crashed tab, failed revive).
    fn start(&mut self, i: usize) {
        if self.pending() {
            self.waiting.push(self.tabs[i].id);
            return;
        }
        let dir = self.dir(self.tabs[i].id);
        let _ = std::fs::remove_dir_all(&dir);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.tabs[i].note = format!("cannot create {}: {e}", dir.display());
            return;
        }
        let res = self.take_process().and_then(|c| {
            c.tab.store(self.tabs[i].win, std::sync::atomic::Ordering::Relaxed);
            Self::watch(&c);
            let url = self.tabs[i].url.clone();
            c.send(&Msg::Open { url, dir: dir.display().to_string() }).map_err(|e| e.to_string())?;
            Ok(c)
        });
        let t = &mut self.tabs[i];
        match res {
            Ok(c) => {
                t.proc = Some(c);
                t.snapshot = None;
                t.loading = true;
                t.dirty = true;
            }
            Err(e) => t.note = format!("content process failed: {e}"),
        }
    }

    pub fn send(&self, i: usize, m: &Msg) {
        if let Some(c) = self.tabs.get(i).and_then(|t| t.proc.as_ref()) {
            let _ = c.send(m);
        }
    }

    /// Keep tab i's process at zoom `z` (a new process starts at 1).
    pub fn set_zoom(&mut self, i: usize, z: f32) {
        if let Some(c) = self.tabs[i].proc.as_mut().filter(|c| c.zoom != z) {
            c.zoom = z;
            let _ = c.send(&Msg::Page { op: page_op::ZOOM, n: z, text: String::new() });
        }
    }

    pub fn set_dpr(&mut self, dpr: f32) {
        self.dpr = dpr;
        // The spare too: it prepares for a page of this scale.
        self.tabs.iter_mut().filter_map(|t| t.proc.as_mut()).chain(self.spare.as_mut()).for_each(|c| tell_dpr(c, dpr));
    }

    pub fn navigate(&mut self, i: usize, url: &str) {
        // Recorded at once (the address bar follows); the process's State replaces it.
        let t = &mut self.tabs[i];
        t.history.truncate(t.hist + 1);
        t.history.push(url.to_string());
        t.hist = t.history.len() - 1;
        t.url = url.to_string();
        t.loading = true;
        if self.tabs[i].proc.is_some() {
            self.send(i, &Msg::Navigate { url: url.to_string() });
        } else {
            self.start(i);
        }
    }

    fn snap(&self, id: u64) -> PathBuf {
        self.dir(id).join("slot-1.snap")
    }

    /// Hibernate tab i without waiting for its process: `pump` finishes it. A page stuck in a
    /// script answers when the script ends (or the watchdog ends it); the shell stays free.
    pub fn begin_hibernate(&mut self, i: usize, durable: bool, revive: bool) {
        let path = self.snap(self.tabs[i].id);
        let t = &mut self.tabs[i];
        let Some(c) = t.proc.as_ref().filter(|_| t.hibernating.is_none()) else { return };
        let mut step = Instant::now();
        match c.ask_hibernate(&path, durable) {
            Ok(()) => t.hibernating = Some(revive),
            Err(e) => t.note = e,
        }
        crate::framelog::lap(crate::framelog::Cause::SleepFile, &mut step);
    }

    /// Write tab i's snapshot and end its process, waiting for it (tests, bench). Err while the
    /// tab is loading.
    pub fn hibernate(&mut self, i: usize, durable: bool) -> Result<(f64, u64), String> {
        let path = self.snap(self.tabs[i].id);
        let t = &mut self.tabs[i];
        let Some(c) = t.proc.as_ref() else { return Err("tab is not live".into()) };
        let (history, hist, bytes, us) = c.hibernate(&path, durable)?;
        Ok(self.asleep(i, path, history, hist, bytes, us))
    }

    fn asleep(&mut self, i: usize, path: PathBuf, history: Vec<String>, hist: u32, bytes: u64, us: u64) -> (f64, u64) {
        let t = &mut self.tabs[i];
        t.proc = None;
        t.hibernating = None;
        t.snapshot = Some(path);
        t.history = history;
        t.hist = hist as usize;
        t.rendering = false;
        let ms = us as f64 / 1000.0;
        t.note = format!("hibernated {:.1} MB in {ms:.1} ms; process ended", bytes as f64 / 1048576.0);
        (ms, bytes)
    }

    /// Revive a hibernated tab into the spare process. Returns the map + wake time in ms.
    pub fn revive(&mut self, i: usize) -> Result<f64, String> {
        let Some(path) = self.tabs[i].snapshot.clone() else { return Err("tab is not hibernated".into()) };
        let t0 = Instant::now();
        let (c, old) = self.process_for(&path)?;
        let t = &self.tabs[i];
        c.tab.store(t.win, std::sync::atomic::Ordering::Relaxed);
        Self::watch(&c);
        let us = c.revive(&path, t.history.clone(), t.hist as u32)?;
        let total = t0.elapsed().as_secs_f64() * 1000.0;
        let t = &mut self.tabs[i];
        t.proc = Some(c);
        t.snapshot = None;
        t.dirty = true;
        let kept = old.map_or(String::new(), |e| format!(" in kept engine {e:016x}"));
        t.note = format!("revived{kept} in {:.2} ms (map + wake), {total:.1} ms with the process hand-over", us as f64 / 1000.0);
        log::debug!(target: "process", "tab {}: {}", t.id, t.note);
        Ok(us as f64 / 1000.0)
    }

    /// Make tab i live: revive it, or (re)load it if it has no process and no snapshot.
    pub fn ensure_live(&mut self, i: usize) {
        self.tabs[i].last_active = Instant::now();
        if self.tabs[i].proc.is_some() {
            return;
        }
        if self.pending() {
            self.waiting.push(self.tabs[i].id);
            return;
        }
        if self.tabs[i].snapshot.is_some() {
            if let Err(e) = self.revive(i) {
                self.tabs[i].note = format!("revive failed ({e}); reloading");
                self.start(i);
            }
        } else {
            self.start(i);
        }
    }

    pub fn activate(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.active = i;
            self.ensure_live(i);
        }
    }

    pub fn close(&mut self, i: usize) {
        let t = self.tabs.remove(i);
        drop(t.proc); // ends the process (job closed or killed)
        // Off this thread: a cold or busy disk takes seconds. No later tab gets this id, and what
        // an exit cuts short goes at the next start (`restore_session`).
        let dir = self.dir(t.id);
        std::thread::spawn(move || std::fs::remove_dir_all(dir));
        if i < self.active || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
    }

    /// New view size for every live process and the spare.
    pub fn resize(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(1), h.max(1));
        if (w, h) == (self.w, self.h) || w as usize * h as usize > self.cap {
            return;
        }
        (self.w, self.h) = (w, h);
        for i in 0..self.tabs.len() {
            self.send(i, &Msg::Resize { w, h });
        }
        if let Some(s) = &self.spare {
            let _ = s.send(&Msg::Resize { w, h });
        }
    }

    /// Ask tab i's process for a frame if it changed and none is in flight.
    pub fn request_frame(&mut self, i: usize) {
        let t = &mut self.tabs[i];
        let Some(c) = &t.proc else { return };
        c.flight.auto.store(if c.shown { 1 + self.gpu as u8 } else { 0 }, SeqCst);
        if t.dirty && !c.flight.busy.swap(true, SeqCst) {
            if c.send(&Msg::Render { scene: self.gpu }).is_ok() {
                t.rendering = true;
                t.dirty = false;
            } else {
                c.flight.busy.store(false, SeqCst);
            }
        }
    }

    /// Tab i's last frame is being painted: its process may make the next one. Asking for it as
    /// soon as the last had arrived made a scrolled page record 1500 frames a second, of which the
    /// display showed 60.
    pub(crate) fn painted(&mut self, i: usize) {
        if let Some(c) = self.tabs[i].proc.as_mut().filter(|c| c.unpainted) {
            c.unpainted = false;
            c.flight.busy.store(false, SeqCst);
            self.request_frame(i);
        }
    }

    /// Send tab i's process a DevTools command, once there is one that can answer.
    pub fn command(&mut self, i: usize, m: Msg) {
        self.tabs[i].commands.push(m);
        self.send_commands(i);
    }

    fn send_commands(&mut self, i: usize) {
        let t = &mut self.tabs[i];
        if let Some(c) = t.proc.as_ref().filter(|_| t.hibernating.is_none()) {
            t.commands.drain(..).for_each(|m| drop(c.send(&m)));
        }
    }

    /// Handle every message that arrived. Returns (chrome changed, frame of the active tab
    /// arrived).
    pub fn pump(&mut self) -> (bool, bool) {
        let (mut chrome, mut frame) = (false, false);
        let mut slept = Vec::new();
        for (i, t) in self.tabs.iter_mut().enumerate() {
            loop {
                let Some(c) = &mut t.proc else { break };
                let m = match c.rx.try_recv() {
                    Ok(m) => m,
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let code = c.child.wait(1000);
                        t.note = format!("content process ended ({}); activate the tab to reload", code.map_or("?".into(), |c| format!("{c:#x}")));
                        t.title = format!("crashed: {}", t.title);
                        t.proc = None;
                        t.hibernating = None;
                        t.loading = false;
                        t.rendering = false;
                        chrome = true;
                        break;
                    }
                };
                match m {
                    Msg::State { url, title, loading, history, hist, hover, cursor } => {
                        chrome |= url != t.url || title != t.title || loading != t.loading || hist as usize != t.hist || history.len() != t.history.len() || hover != t.hover;
                        (t.url, t.title, t.loading, t.history, t.hist, t.hover, t.cursor) = (url, title, loading, history, hist as usize, hover, cursor);
                    }
                    Msg::Dirty => t.dirty = true,
                    Msg::Hello { proto, .. } => c.proto = proto,
                    Msg::PageData { op: page_op::CONTEXT, flag, text } => t.context = Some((text, flag)),
                    Msg::PageData { op: page_op::SOURCE, text, .. } => t.source = Some(text),
                    Msg::Found { count, index } => {
                        t.found = Some((count as usize, index as usize));
                        chrome = true;
                    }
                    Msg::Moves { why, got, at, n, flags, blockers } => {
                        let got = if got.is_finite() { got } else { 0.0 };
                        c.focus = flags & 2 != 0;
                        let [pos, max, view] = at;
                        c.at = at.iter().all(|v| v.is_finite() && *v >= 0.0).then_some(crate::api::tabs::Scroll { pos, max, view });
                        c.next_moves = Some((crate::offthread::Page::told(&why, n, flags, blockers), got));
                    }
                    Msg::Took { n } => c.waiting = (n != c.turns).then(Instant::now),
                    Msg::Frame { w, h, scene: 0, .. } => {
                        c.moves = c.next_moves.take().unwrap_or((Err("no-layers"), c.sent));
                        let px = c.frame(w, h);
                        t.frame.clear();
                        t.frame.extend_from_slice(px);
                        t.scene = None;
                        t.videos.clear();
                        t.filters.clear();
                        t.page = None;
                        (t.frame_w, t.frame_h) = (w, h);
                        c.unpainted = self.defer && i == self.active;
                        c.flight.busy.store(c.unpainted, SeqCst);
                        frame |= i == self.active;
                    }
                    Msg::Frame { scene: bytes, .. } => {
                        let moves = c.next_moves.take();
                        let mut s = t.scene.take().unwrap_or_default();
                        static FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                        t.frame_id = FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        match c.scene(bytes, &mut s, &mut t.videos, &mut t.filters, &mut t.page) {
                            Ok((w, h)) => {
                                t.scene = Some(s);
                                t.frame.clear();
                                (t.frame_w, t.frame_h) = (w, h);
                            }
                            Err(e) => t.note = format!("bad frame from the content process: {e}"),
                        }
                        // An animation frame leaves the page where it is, and says nothing.
                        if moves.is_some() || t.page.as_ref().is_none_or(|p| !p.animated()) {
                            c.moves = moves.unwrap_or((Err("no-page-state"), c.sent));
                        }
                        c.unpainted = self.defer && i == self.active;
                        c.flight.busy.store(c.unpainted, SeqCst);
                        frame |= i == self.active;
                    }
                    Msg::OpenTab { url } if may_open(&t.url, &url) => self.opened.push((url, false)),
                    Msg::NewWindow { url } if may_open(&t.url, &url) => self.opened.push((url, true)),
                    Msg::OpenWindow { window, url, method, content_type, body } => {
                        if may_open(&t.url, &url) {
                            let req = crate::forms::NavRequest { url, method, body, content_type, target: "_blank".into(), ..Default::default() };
                            self.windows.push((t.win, window, req));
                        } else {
                            crate::popups::refused(window);
                        }
                    }
                    Msg::PageData { op: page_op::EVAL, text, .. } => t.evaled = Some(text),
                    Msg::PageData { op: page_op::ICON, text, .. } => t.icon = Some(text),
                    Msg::CdpOut { conn, text } => self.cdp.push((t.win, conn, text)),
                    Msg::DragOp { op } => crate::dnd::OS_OP.store(op, std::sync::atomic::Ordering::Relaxed), // the OLE target reports it
                    Msg::Error { text } => {
                        // Anything but the broker's own download note refuses a pending
                        // hibernate ("still loading"): try again after another idle period.
                        if !text.starts_with("download") && t.hibernating.take().is_some() {
                            t.last_active = Instant::now();
                        }
                        t.note = text;
                    }
                    Msg::Hibernated { history, hist, bytes, us, in_place } => {
                        slept.push((i, history, hist, bytes, us, in_place));
                        break;
                    }
                    _ => {}
                }
            }
            t.rendering = t.proc.as_ref().is_some_and(|c| !c.unpainted && c.flight.busy.load(SeqCst));
        }
        for (i, history, hist, bytes, us, in_place) in slept {
            let path = self.snap(self.tabs[i].id);
            let revive = self.tabs[i].hibernating == Some(true) || i == self.active;
            let Some(c) = self.tabs[i].proc.as_ref() else { continue };
            let mut step = Instant::now();
            let committed = c.commit_snapshot(&path, in_place);
            crate::framelog::lap(crate::framelog::Cause::SleepCommit, &mut step);
            match committed {
                Ok(()) => {
                    self.asleep(i, path, history, hist, bytes, us);
                    // Also a tab the user came back to while it was being written.
                    if revive {
                        self.ensure_live(i);
                    }
                }
                Err(e) => {
                    let t = &mut self.tabs[i];
                    (t.proc, t.hibernating, t.note) = (None, None, e);
                }
            }
            chrome = true;
        }
        if !self.pending() {
            for id in std::mem::take(&mut self.waiting) {
                if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                    self.ensure_live(i);
                    chrome = true;
                }
            }
        }
        (0..self.tabs.len()).for_each(|i| self.send_commands(i));
        (chrome, frame)
    }

    /// HTTP 401 challenges (this process fetches for every tab) matched to the tab showing that
    /// URL; unmatched ones wait up to 10 s. The shell asks the user, then `answer_auth`.
    pub fn auth_challenges(&mut self) -> Vec<(usize, crate::net::Challenge)> {
        self.challenges.extend(crate::net::take_challenges().into_iter().map(|c| (Instant::now(), c)));
        let (tabs, mut out) = (&self.tabs, Vec::new());
        self.challenges.retain(|(t, ch)| match tabs.iter().position(|tab| tab.url == ch.url) {
            Some(i) => {
                out.push((i, ch.clone()));
                false
            }
            None => t.elapsed() < Duration::from_secs(10),
        });
        out
    }

    /// The user signed in: keep the credentials (this process sends them) and reload the tab.
    pub fn answer_auth(&mut self, i: usize, ch: &crate::net::Challenge, user: &str, pass: &str) {
        crate::net::set_credentials(&ch.url, &ch.realm, user, pass);
        self.send(i, &Msg::Go { delta: 0 });
    }

    /// Tell processes whose tab went on or off screen (once per change), and keep the active
    /// tab's `last_active` current so auto_sleep counts from the moment a tab was hidden.
    pub fn sync_visible(&mut self, window_shown: bool) {
        let active = if window_shown { self.active } else { usize::MAX };
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.last_active = Instant::now();
        }
        for (i, t) in self.tabs.iter_mut().enumerate() {
            if let Some(c) = t.proc.as_mut().filter(|c| c.shown != (i == active)) {
                c.shown = i == active;
                if !c.shown {
                    c.flight.auto.store(0, SeqCst);
                }
                let _ = c.send(&Msg::Visible { visible: c.shown });
            }
        }
    }

    /// Hibernate live background tabs idle for longer than `after`.
    pub fn auto_sleep(&mut self, after: Duration) {
        for i in 0..self.tabs.len() {
            let t = &self.tabs[i];
            // A tab playing media stays live (its players are here, keyed by process).
            let playing = t.proc.as_ref().is_some_and(|c| crate::media::audible(crate::media::owner(c.child.pid)));
            if i != self.active && t.proc.is_some() && !t.loading && t.last_active.elapsed() > after && !playing {
                self.begin_hibernate(i, false, false);
            }
        }
    }

    fn session_path(&self) -> PathBuf {
        self.data.with_file_name("session-proc.txt")
    }

    /// Hibernate every tab (durably, all at once) and write the session. A tab that does not
    /// answer (still loading, stuck in a script) is reloaded next time.
    pub fn save_session(&mut self) {
        self.waiting.clear(); // nothing to wake on the way out
        let t0 = Instant::now();
        let active = std::mem::replace(&mut self.active, usize::MAX);
        for i in 0..self.tabs.len() {
            self.begin_hibernate(i, true, false);
            if let Some(revive) = &mut self.tabs[i].hibernating {
                *revive = false;
            }
        }
        let pending = |t: &Tabs| t.tabs.iter().filter(|t| t.hibernating.is_some()).count();
        // The deadline restarts with every finished tab, so only stuck ones run into it.
        let (mut left, mut since) = (pending(self), Instant::now());
        while left > 0 && since.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(5));
            self.pump();
            if pending(self) < left {
                (left, since) = (pending(self), Instant::now());
            }
        }
        self.active = active;
        let written = t0.elapsed();
        for t in &mut self.tabs {
            (t.proc, t.hibernating) = (None, None);
        }
        log::debug!(target: "startup", "process tabs: snapshots {written:?}, processes ended {:?}", t0.elapsed() - written);
        self.session.finish();
        self.write_session();
        self.session.finish(); // on disk before the process ends
        let needed: Vec<u64> = self.tabs.iter().filter_map(|t| crate::arena::peek_writer(t.snapshot.as_deref()?).ok().flatten()).map(|w| w.engine).collect();
        super::engines::gc(&self.store, &needed);
    }

    /// Write the session file (per tab its folder id, snapshot and history) if it changed. The
    /// shell calls this every few seconds, so a crash of this process keeps the tabs.
    pub fn write_session(&mut self) {
        let mut out = format!("active\t{}\n", self.active);
        for t in &self.tabs {
            let snap = t.snapshot.as_ref().map_or("-".into(), |p| p.display().to_string());
            out += &format!("{}\t{snap}\t{}\t{}\n", t.id, t.hist, t.history.join("\u{1f}"));
        }
        self.session.write(self.session_path(), out);
    }

    /// Restore the tabs of the last session (all asleep or unloaded); the caller activates one.
    pub fn restore_session(&mut self) -> bool {
        let Ok(text) = std::fs::read_to_string(self.session_path()) else { return false };
        let mut lines = text.lines();
        let active: usize = lines.next().and_then(|l| l.strip_prefix("active\t")).and_then(|v| v.parse().ok()).unwrap_or(0);
        for line in lines {
            let mut p = line.splitn(4, '\t');
            let (Some(id), Some(snap), Some(hist), Some(urls)) = (p.next(), p.next(), p.next(), p.next()) else { continue };
            let Ok(id) = id.parse::<u64>() else { continue };
            let history: Vec<String> = urls.split('\u{1f}').map(String::from).collect();
            let hist = hist.parse::<usize>().unwrap_or(0).min(history.len().saturating_sub(1));
            let snapshot = Some(PathBuf::from(snap)).filter(|p| snap != "-" && p.exists());
            self.next_id = self.next_id.max(id + 1);
            self.tabs.push(RemoteTab {
                id,
                win: 0,
                evaled: None,
                icon: None,
                url: history[hist].clone(),
                title: history[hist].clone(),
                history,
                hist,
                loading: false,
                hover: String::new(),
                cursor: "default".into(),
                proc: None,
                snapshot,
                frame: Vec::new(),
                frame_w: 0,
                frame_h: 0,
                scene: None,
                videos: Vec::new(), filters: Vec::new(), page: None,
                frame_id: 0,
                dirty: true,
                rendering: false,
                last_active: Instant::now(),
                note: String::new(),
                hibernating: None,
                found: None,
                context: None,
                source: None,
                commands: Vec::new(), want_source: None,
            });
        }
        if self.tabs.is_empty() {
            return false;
        }
        self.active = active.min(self.tabs.len() - 1);
        // Folders no tab holds (a crash, an unfinished `close`). Ids from `next_id` on are left
        // to `start`: new tabs take them while this runs.
        let (data, next, used) = (self.data.clone(), self.next_id, self.tabs.iter().map(|t| t.id).collect::<Vec<_>>());
        std::thread::spawn(move || {
            for e in std::fs::read_dir(data).into_iter().flatten().flatten() {
                if e.file_name().to_str().and_then(|n| n.parse::<u64>().ok()).is_some_and(|id| id < next && !used.contains(&id)) {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        });
        // Kept engines start when a tab of theirs wakes (`process_for`): this runs before the
        // window shows, and starting one (a virus scan of its exe) takes seconds.
        true
    }
}
