//! Broker side of one content process: spawn (sandboxed), message pipe, frame section, and
//! the network service. `Fetch` requests are answered on worker threads with `net.rs`, so
//! the broker's cookie jar, proxy and user agent apply to every tab.

use super::os::{self, Child, Sandbox, Section};
use super::{recv, send, services, Msg};
use crate::net::Response;
use std::fs::File;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering::{Relaxed, SeqCst}};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Spawn<'a> {
    pub exe: &'a std::path::Path,
    pub sandbox: Sandbox,
    /// Initial view size in pixels (content area, without the browser chrome).
    pub w: u32,
    pub h: u32,
    /// Largest frame in pixels the section must hold (later `Resize`s stay within it).
    pub cap: usize,
    /// Per-profile hash seed: every arena of a profile must hash identically.
    pub seed: u64,
    /// Job memory cap per content process (0 = none).
    pub memory_limit: usize,
    /// Serve file: URLs to this process (off: a content process could read any file).
    pub allow_file: bool,
    /// Where `op::SNAP_FILE` creates the process's back/forward cache snapshots.
    pub snap_dir: &'a std::path::Path,
}

pub struct Content {
    pub child: Arc<Child>,
    tx: Arc<Mutex<File>>,
    pub rx: Receiver<Msg>,
    section: Section,
    pub spawned: Instant,
    /// Blobs this process's scenes refer to (GPU presentation, ipc/scene.rs).
    pub scene_rx: Option<super::scene::Rx>,
    /// Visibility last told to the process (a new process starts visible): Tabs::sync_visible.
    pub shown: bool,
    /// Zoom last told to the process: Tabs::set_zoom.
    pub zoom: f32,
    /// Device scale last told to the process: Tabs::set_dpr.
    pub dpr: f32,
    /// Generation of the DevTools registrations last told to the process: devtools::inject::sync.
    pub injected: std::sync::atomic::AtomicU64,
    /// Dialect from the process's `Hello` (0: none, a build from before `Hello`).
    pub proto: u32,
    pub flight: Arc<Flight>,
    /// Its last frame is taken but not painted yet (`Tabs::painted`): the next one waits.
    pub unpainted: bool,
    /// What its last frame says about scrolling it without the process (src/offthread.rs), and how
    /// much of `sent` that frame holds.
    pub moves: (Result<crate::offthread::Page, &'static str>, f64),
    /// The same of a frame still to come.
    pub next_moves: Option<(Result<crate::offthread::Page, &'static str>, f64)>,
    /// Wheel turns and key presses sent, and since when one waits to be handled (`Msg::Took`).
    pub turns: u32,
    pub waiting: Option<std::time::Instant>,
    /// Something in its page has the keyboard, as of the last frame.
    pub focus: bool,
    /// Its page's scroll in the last frame (the scrollbar).
    pub at: Option<crate::api::tabs::Scroll>,
    /// CSS px of scroll shown before the process knew, told to it with `Msg::Alone`.
    pub sent: f64,
    /// The browser's id of the tab this process shows (0: none yet): popups::serve.
    pub tab: Arc<std::sync::atomic::AtomicU64>,
}

/// The frame between a process and the window loop.
#[derive(Default)]
pub struct Flight {
    /// `Render` was sent and its frame is not taken from the section yet.
    pub busy: AtomicBool,
    /// How the pipe reader answers `Dirty` while nothing is in flight: 0 it leaves that to the
    /// window loop, 1 `Render` pixels, 2 a scene. The loop waits for the display most of the
    /// time; asking from there showed a new frame on every second refresh only.
    pub auto: std::sync::atomic::AtomicU8,
}

struct MediaOwner(u32);

impl Drop for MediaOwner {
    fn drop(&mut self) {
        crate::media::gone(self.0);
    }
}

impl Content {
    pub fn spawn(o: &Spawn) -> io::Result<Content> {
        let spawned = Instant::now();
        // What the sandboxed process reads beside the exe (only when not granted yet).
        if o.sandbox == os::Sandbox::AppContainer {
            if let Err(e) = os::grant_app_container(o.exe) {
                log::warn!(target: "process", "sandbox grant: {e}");
            }
        }
        let (to_r, to_w) = os::pipe(true)?;
        let (from_r, from_w) = os::pipe(false)?;
        let bytes = o.cap.max((o.w * o.h) as usize) * 4;
        let section = Section::create(bytes)?;
        let args: Vec<String> = ["--content".to_string()]
            .into_iter()
            .chain([to_r.0 as usize, from_w.0 as usize, section.handle.0 as usize].map(|h| h.to_string()))
            .chain([o.w as u64, o.h as u64, o.seed, bytes as u64, crate::media::installed_mask()].map(|v| v.to_string()))
            .collect();
        let child = Arc::new(os::spawn(o.exe, &args, &[to_r.0, from_w.0, section.handle.0], o.sandbox, o.memory_limit)?);
        drop((to_r, from_w)); // the child's ends; our copies would keep EOF from arriving
        let tx = Arc::new(Mutex::new(os::into_file(to_w)));
        let mut from = os::into_file(from_r);
        let (mtx, rx) = channel();
        let (net_tx, allow_file, pid) = (tx.clone(), o.allow_file, child.pid);
        // Weak: the reader thread must not keep the process (and its job) alive after the tab
        // drops it.
        let tab: Arc<std::sync::atomic::AtomicU64> = Arc::default();
        let served = services::Served::new(child.pid, tx.clone(), Arc::downgrade(&child), o.snap_dir.to_path_buf(), tab.clone());
        let sharer = Arc::downgrade(&child);
        let flight: Arc<Flight> = Arc::default();
        let frames = flight.clone();
        std::thread::spawn(move || {
            // The process's media players and audio go with it, however this thread ends.
            let _media = MediaOwner(pid);
            let mut gl: Option<crate::gpu::gl::remote::Worker> = None;
            // Requests wanted in parts; true once the page gave up on one.
            let streams: Arc<Mutex<std::collections::HashMap<u32, Arc<AtomicBool>>>> = Arc::default();
            // Cache API bodies whose message is still to come, no more than one origin may store.
            let mut bodies = Vec::new();
            loop {
            match recv(&mut from) {
                // In arrival order, as `Call`s are (media/proxy.rs).
                Ok(Some(Msg::Media { id, op, h, sb, a, b, data })) => {
                    let tx = net_tx.clone();
                    let serve = move || {
                        let res = crate::media::serve(pid, crate::media::Req { op, h, sb, a, b, data: &data });
                        if id != 0 {
                            let _ = send(&mut *tx.lock().unwrap(), &Msg::CallDone { id, res: Ok(res) });
                        }
                    };
                    // A poster fetch waits for the network and an image decode takes up to
                    // 300 ms; nothing else here blocks.
                    if matches!(op, crate::media::OP_FETCH | crate::media::OP_IMAGE) {
                        std::thread::spawn(serve);
                    } else {
                        serve();
                    }
                }
                Ok(Some(Msg::Gl { id, op, ctx, data })) => {
                    let tx = net_tx.clone();
                    let reply = move |res| drop(send(&mut *tx.lock().unwrap(), &Msg::CallDone { id, res: Ok(res) }));
                    let share = |s: &Section| sharer.upgrade().and_then(|c| c.share(s).ok());
                    gl.get_or_insert_with(|| crate::gpu::gl::remote::Worker::new(pid)).send(share, op, ctx, data, (id != 0).then(|| Box::new(reply) as _));
                }
                Ok(Some(Msg::Cache { id, op, key, args, data })) => {
                    if bodies.len() + data.len() <= 128 << 20 {
                        bodies.extend(data);
                    }
                    if id != 0 {
                        // Cut short above: `serve` refuses it.
                        let res = crate::web::serve_cache(op as i32, &key, &args, &std::mem::take(&mut bodies));
                        let _ = send(&mut *net_tx.lock().unwrap(), &Msg::CallDone { id, res });
                    }
                }
                Ok(Some(Msg::Stream { id, on: true })) => drop(streams.lock().unwrap().insert(id, Arc::default())),
                Ok(Some(Msg::Stream { id, on: false })) => {
                    if let Some(gone) = streams.lock().unwrap().get(&id) {
                        gone.store(true, Relaxed);
                    }
                }
                Ok(Some(Msg::Fetch { id, url, method, kind, headers, body })) => {
                    let (tx, mtx, streams) = (net_tx.clone(), mtx.clone(), streams.clone());
                    std::thread::spawn(move || {
                        let gone = streams.lock().unwrap().get(&id).cloned();
                        let mut headed = false;
                        let mut part = |url: &str, status: u16, content_type: &str, headers: &[(String, String)], data: &[u8]| {
                            let mut part = Response { body: data.to_vec(), ..Default::default() };
                            if !headed {
                                headed = true;
                                services::cookies_changed(); // as below
                                part = Response { url: url.into(), status, content_type: content_type.into(), headers: headers.to_vec(), ..part };
                            } else if data.is_empty() {
                                return true;
                            }
                            !gone.as_ref().is_some_and(|g| g.load(Relaxed)) && send(&mut *tx.lock().unwrap(), &Msg::FetchPart { id, part }).is_ok()
                        };
                        let sink = gone.is_some().then_some(&mut part as crate::net::PartSink);
                        let res = if url.starts_with("file:") && !allow_file {
                            Err("file: URLs are not served to content processes".into())
                        } else if kind == "document" || kind == "download" {
                            // Downloads are saved here; the process only hears where they went.
                            let ic = services::Downloads { dir: crate::forms::downloads_dir(), saved: Default::default() };
                            let mut info = crate::net::RequestInfo { tab: 0, req: id, url, method, kind: services::kind(&kind), initiator: None, headers, body };
                            let res = crate::net::fetch_or_download(&mut info, &ic, sink);
                            match ic.saved.lock().unwrap().take() {
                                Some(saved) => {
                                    let note = saved.as_ref().map_or_else(|e| format!("download failed: {e}"), |p| format!("downloaded {}", p.display()));
                                    let _ = mtx.send(Msg::Error { text: note }); // the tab's status line
                                    Err(format!("{}{}", crate::net::DOWNLOADED, saved.map_or_else(|e| format!("!{e}"), |p| p.display().to_string())))
                                }
                                None => res,
                            }
                        } else {
                            crate::net::fetch_parts(&url, &method, body, &headers, &kind, sink)
                        };
                        services::cookies_changed(); // before the answer whose Set-Cookie it may be
                        streams.lock().unwrap().remove(&id);
                        // The process has it all by now.
                        let res = if headed { res.map(|_| Response::default()) } else { res };
                        let _ = send(&mut *tx.lock().unwrap(), &Msg::FetchDone { id, res });
                    });
                }
                // Broker services in arrival order: a write the page did not wait for is applied
                // before any later read from the same process.
                Ok(Some(Msg::Call { id, op, url, a, b, reply })) => {
                    let tx = net_tx.clone();
                    served.serve(id, op, &url, &a, &b, move |m| {
                        if reply {
                            let _ = send(&mut *tx.lock().unwrap(), &m);
                        }
                    });
                }
                Ok(Some(Msg::Dirty)) if frames.auto.load(SeqCst) != 0 && !frames.busy.swap(true, SeqCst) => {
                    let _ = send(&mut *net_tx.lock().unwrap(), &Msg::Render { scene: frames.auto.load(SeqCst) == 2 });
                }
                Ok(Some(m)) => {
                    if let Msg::Hello { features, .. } = &m {
                        if features.iter().any(|f| f == super::COOKIES_CHANGED) {
                            services::watch_cookies(&net_tx);
                        }
                    }
                    if mtx.send(m).is_err() {
                        return;
                    }
                    crate::wake::wake(); // the broker loop sleeps until input or this
                }
                Ok(None) => return,
                Err(e) => {
                    log::warn!(target: "process", "content process {pid}: {e}; dropping it");
                    return;
                }
            }
            }
        });
        Ok(Content { child, tx, rx, section, spawned, scene_rx: None, shown: true, zoom: 1.0, dpr: 1.0, injected: Default::default(), proto: 0, flight, unpainted: false, tab, moves: (Err("no-frame"), 0.0), next_moves: None, turns: 0, waiting: None, focus: true, at: None, sent: 0.0 })
    }

    /// DevTools registrations that changed go first, so they are there before the page `m` loads.
    pub fn send(&self, m: &Msg) -> io::Result<()> {
        crate::devtools::inject::sync(self);
        self.write_msg(m)
    }

    pub(crate) fn write_msg(&self, m: &Msg) -> io::Result<()> {
        send(&mut *self.tx.lock().unwrap(), m)
    }

    /// Next message, None on timeout; Err when the process is gone (pipe closed).
    pub fn recv(&self, timeout: Duration) -> Result<Option<Msg>, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(m) => Ok(Some(m)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(match self.child.wait(1000) {
                Some(c) => format!("content process exited ({c:#x})"),
                None => "content process closed its pipe".into(),
            }),
        }
    }

    /// Wait for the first message `pick` accepts, skipping others (`Error` is returned as Err).
    pub fn wait_for<T>(&self, secs: u64, mut pick: impl FnMut(&Msg) -> Option<T>) -> Result<T, String> {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(secs) {
            if let Some(m) = self.recv(Duration::from_millis(100))? {
                if let Msg::Error { text } = &m {
                    return Err(text.clone());
                }
                if let Some(v) = pick(&m) {
                    return Ok(v);
                }
            }
        }
        Err("timed out".into())
    }

    /// Write the tab's snapshot to `path` and let the process end. The broker opens the file
    /// (a temp file, renamed once the process is gone) and hands the process a handle: the
    /// sandboxed process has no file system access. A tab revived from `path` (`revive`) may
    /// instead rewrite only what changed in place. Returns (history, hist, bytes, us).
    pub fn hibernate(&self, path: &std::path::Path, durable: bool) -> Result<(Vec<String>, u32, u64, u64), String> {
        let res = self.ask_hibernate(path, durable).and_then(|()| {
            self.wait_for(30, |m| match m {
                Msg::Hibernated { history, hist, bytes, us, in_place } => Some((history.clone(), *hist, *bytes, *us, *in_place)),
                _ => None,
            })
        });
        let (history, hist, bytes, us, in_place) = match res {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_file(path.with_extension("tmp"));
                return Err(e);
            }
        };
        self.commit_snapshot(path, in_place)?;
        Ok((history, hist, bytes, us))
    }

    /// Send `Hibernate` without waiting: a page busy in a script answers only later, and the
    /// shell must not wait for it (`Tabs::begin_hibernate`).
    pub fn ask_hibernate(&self, path: &std::path::Path, durable: bool) -> Result<(), String> {
        let tmp = path.with_extension("tmp");
        let f = os::open_snapshot(&tmp, true).map_err(|e| format!("{}: {e}", tmp.display()))?;
        let file = self.child.send_file(&f).map_err(|e| e.to_string())?;
        self.send(&Msg::Hibernate { durable, file }).map_err(|e| e.to_string())
    }

    /// After `Hibernated`: move the new snapshot into place.
    pub fn commit_snapshot(&self, path: &std::path::Path, in_place: bool) -> Result<(), String> {
        let tmp = path.with_extension("tmp");
        // The process exits after replying; until then it may still map the old snapshot.
        self.child.wait(5000).ok_or("process did not exit after hibernating")?;
        if in_place {
            let _ = std::fs::remove_file(&tmp);
        } else {
            std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(())
    }

    /// Revive the snapshot at `path` in this (fresh) process; returns the map + wake time in us.
    /// The file goes over read-write: hibernating again rewrites only what changed.
    pub fn revive(&self, path: &std::path::Path, history: Vec<String>, hist: u32) -> Result<u64, String> {
        let f = os::open_snapshot(path, false).map_err(|e| format!("{}: {e}", path.display()))?;
        let file = self.child.send_file(&f).map_err(|e| e.to_string())?;
        self.send(&Msg::Revive { file, history, hist }).map_err(|e| e.to_string())?;
        self.wait_for(30, |m| if let Msg::Revived { us } = m { Some(*us) } else { None })
    }

    /// Decode the scene of `bytes` bytes the process wrote into the section (`Frame`) into
    /// `scene` (what is under the first video) and `overs` (the videos), with
    /// the `filters` they draw, or into `page`; returns its size.
    pub fn scene(&mut self, bytes: u32, scene: &mut vello::Scene, overs: &mut Vec<super::scene::Over>, filters: &mut Vec<Arc<crate::render_fx::FxJob>>, page: &mut Option<super::scene::layers::Page>) -> io::Result<(u32, u32)> {
        let n = (bytes as usize).min(self.section.len);
        // Safety: n bytes fit in the section, which lives as long as self; the process does not
        // write it until the next Render.
        let b = unsafe { std::slice::from_raw_parts(self.section.ptr as *const u8, n) };
        self.scene_rx.as_mut().ok_or_else(|| io::Error::other("no scene receiver"))?.decode_frame(b, scene, overs, filters, page)
    }

    /// The frame of size (w, h) the process reported with `Frame` (valid until the next
    /// `Render`). Sizes come from the content process, so they are clamped to the section.
    pub fn frame(&self, w: u32, h: u32) -> &[u32] {
        let n = (w as usize * h as usize).min(self.section.len / 4);
        // Safety: n u32s fit in the section, which lives as long as self.
        unsafe { std::slice::from_raw_parts(self.section.ptr as *const u32, n) }
    }
}

impl Drop for Content {
    fn drop(&mut self) {
        if self.child.job.is_none() {
            self.child.kill(); // with a job, closing it kills the process
        }
    }
}
