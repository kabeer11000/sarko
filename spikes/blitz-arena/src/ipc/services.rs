//! Broker services for sandboxed content processes (`Msg::Call`, tasks/process2.md): page
//! storage (localStorage, IndexedDB, document.cookie), the clipboard and file picks. The
//! content side installs hooks that turn engine calls into `Call`s (`install`); the broker side
//! answers them (`Served`).
//!
//! A content process never touches the profile, the clipboard or user files: the broker owns
//! one profile store and cookie jar for all of them, so storage is shared per origin across
//! processes and persists. Calls from one process are answered in order on its pipe reader
//! (picks on their own thread), so writes need no answer and a later read still sees them.
//!
//! localStorage is cached per origin in the content process (as Chromium does): the first
//! access loads the area (`op::LS_LOAD`), reads are local, writes update the cache and go to
//! the broker without waiting, and the broker forwards every write to the other processes that
//! cached the origin (`Msg::LsChanged`). A round trip costs 60-75 us; a cached read 1-4 us.

use super::{op, send, Msg};
use crate::web::store::{self, Area};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

type Answer = Result<Option<Vec<u8>>, String>;

/// Answer id of every WebGL present: nothing waits for it, `Calls::done` counts it.
const PRESENTED: u32 = u32::MAX;

/// Content process: localStorage areas by origin (system heap, outside arenas).
static LS: Mutex<Option<HashMap<String, Area>>> = Mutex::new(None);
/// Content process: document.cookie per document URL, dropped on `CookiesChanged` and after
/// `COOKIE_TTL` (expiry happens without a jar change the broker would report). System heap
/// (store calls run under `arena::outside`).
// ponytail: 1 s TTL for expiring cookies; carry each answer's earliest expiry if that matters.
static COOKIES: Mutex<std::collections::BTreeMap<String, (String, std::time::Instant)>> = Mutex::new(std::collections::BTreeMap::new());
const COOKIE_TTL: std::time::Duration = std::time::Duration::from_secs(1);

/// Content side: sends calls and routes `CallDone` answers to their waiters.
#[derive(Clone)]
pub struct Calls {
    tx: Arc<Mutex<File>>,
    /// Calls that need no answer, framed, sent together (`flush`): a localStorage write then
    /// costs about what it does in-process instead of a pipe write.
    queue: Arc<Mutex<Vec<u8>>>,
    /// Wakes the content loop (a file pick finished on another thread).
    waker: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
    /// id -> (waiter, origin for an LS_LOAD answer)
    waiting: Arc<Mutex<HashMap<u32, (Sender<Answer>, Option<String>)>>>,
    next: Arc<AtomicU32>,
}

impl Calls {
    pub fn new(tx: Arc<Mutex<File>>) -> Calls {
        Calls { tx, queue: Arc::default(), waker: Arc::default(), next: Arc::new(AtomicU32::new(1)) , waiting: Arc::default() }
    }

    pub fn set_waker(&self, w: Arc<dyn Fn() + Send + Sync>) {
        *self.waker.lock().unwrap() = Some(w);
    }

    fn wake(&self) {
        if let Some(w) = self.waker.lock().unwrap().as_ref() {
            w();
        }
    }

    /// Send the queued calls. The content process does this before anything else goes to the
    /// broker (replies, fetches) and once per loop turn, so the order of effects is kept.
    pub fn flush(&self) {
        let mut q = self.queue.lock().unwrap();
        if !q.is_empty() {
            let mut tx = self.tx.lock().unwrap();
            let _ = tx.write_all(&q).and_then(|()| tx.flush());
            q.clear();
        }
    }

    /// The pipe reader got `CallDone`. An LS_LOAD answer is cached here, on the reader thread,
    /// so it lands in order with the `LsChanged` messages around it.
    pub fn done(&self, id: u32, res: Answer) {
        if id == PRESENTED {
            crate::gpu::gl::remote::presented();
            return self.wake();
        }
        let Some((s, origin)) = self.waiting.lock().unwrap().remove(&id) else { return };
        if let (Some(origin), Ok(Some(json))) = (origin, &res) {
            let map = serde_json::from_slice(json).unwrap_or_default();
            LS.lock().unwrap().get_or_insert_default().entry(origin).or_insert_with(|| Area::new(map));
        }
        let _ = s.send(res);
    }

    /// The pipe reader got `CookiesChanged`.
    pub fn cookies_changed() {
        COOKIES.lock().unwrap().clear();
    }

    /// The pipe reader got `LsChanged`: another process wrote; apply it if cached.
    pub fn ls_changed(origin: &str, op: u16, key: &str, value: &str) {
        if let Some(a) = LS.lock().unwrap().get_or_insert_default().get_mut(origin) {
            match op {
                301 => store::set(a, key, Some(value), usize::MAX),
                302 => store::set(a, key, None, usize::MAX),
                _ => {
                    a.map.clear();
                    a.bytes = 0;
                    true
                }
            };
        }
    }

    /// Call the broker; with `reply`, wait for the answer (else Ok(None) at once).
    pub fn call(&self, op: u16, url: &str, a: &str, b: &str, reply: bool) -> Answer {
        let id = if reply { self.next.fetch_add(1, Ordering::Relaxed) } else { 0 };
        let answer = reply.then(|| {
            let (s, r) = channel();
            let origin = (op == op::LS_LOAD).then(|| store::origin_of(url));
            self.waiting.lock().unwrap().insert(id, (s, origin));
            r
        });
        let m = Msg::Call { id, op, url: url.into(), a: a.into(), b: b.into(), reply };
        let mut q = self.queue.lock().unwrap();
        q.extend(super::framed(&m));
        if reply || q.len() > 256 << 10 {
            let mut tx = self.tx.lock().unwrap();
            let sent = tx.write_all(&q).and_then(|()| tx.flush());
            q.clear();
            if sent.is_err() {
                return Err("broker gone".into());
            }
        }
        drop(q);
        answer.map_or(Ok(None), |r| r.recv().unwrap_or_else(|_| Err("broker gone".into())))
    }

    /// A media op for the broker (media/proxy.rs), in order with the queued calls.
    fn media(&self, req: crate::media::Req, reply: bool) -> Option<Vec<u8>> {
        let id = if reply { self.next.fetch_add(1, Ordering::Relaxed) } else { 0 };
        let answer = reply.then(|| {
            let (s, r) = channel();
            self.waiting.lock().unwrap().insert(id, (s, None));
            r
        });
        let m = Msg::Media { id, op: req.op, h: req.h, sb: req.sb, a: req.a, b: req.b, data: req.data.to_vec() };
        self.queue.lock().unwrap().extend(super::framed(&m));
        self.flush();
        answer?.recv().ok()?.ok()?
    }

    /// A WebGL message for the broker (gpu/gl/remote.rs), in order with the queued calls.
    fn gl(&self, op: u16, ctx: u32, data: Vec<u8>, reply: bool) -> Option<Vec<u8>> {
        let id = match reply {
            true => self.next.fetch_add(1, Ordering::Relaxed),
            false if op == crate::gpu::gl::remote::PRESENT => PRESENTED,
            false => 0,
        };
        let answer = reply.then(|| {
            let (s, r) = channel();
            self.waiting.lock().unwrap().insert(id, (s, None));
            r
        });
        self.flush();
        if send(&mut *self.tx.lock().unwrap(), &Msg::Gl { id, op, ctx, data }).is_err() {
            return None;
        }
        answer?.recv().ok()?.ok()?
    }

    /// A Cache API op (web/cache.rs), after the queued calls. Bodies go in several messages.
    fn cache(&self, op: i32, key: &str, args: Vec<String>, data: &[u8]) -> Answer {
        const PART: usize = 16 << 20;
        if args.iter().map(|a| a.len()).sum::<usize>() > PART {
            return Err("QuotaExceededError: too much for one cache write".into()); // over MAX_FRAME the broker drops us
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (s, r) = channel();
        self.waiting.lock().unwrap().insert(id, (s, None));
        self.flush();
        let (parts, last) = data.split_at(data.len().saturating_sub(1) / PART * PART);
        let msg = |id, args, data: &[u8]| Msg::Cache { id, op: op as u16, key: key.into(), args, data: data.to_vec() };
        // One lock: another thread's op must not come between the parts.
        let mut tx = self.tx.lock().unwrap();
        let sent = parts.chunks(PART).try_for_each(|p| send(&mut *tx, &msg(0, Vec::new(), p))).and_then(|()| send(&mut *tx, &msg(id, args, last)));
        drop(tx);
        sent.map_err(|_| "broker gone".to_string())?;
        r.recv().unwrap_or_else(|_| Err("broker gone".into()))
    }

    /// Route storage, clipboard, file picks, media and WebGL of this process through the broker.
    pub fn install(&self) {
        let c = self.clone();
        crate::media::set_remote(Box::new(move |req, reply| c.media(req, reply)));
        let c = self.clone();
        crate::gpu::gl::remote::set_remote(Box::new(move |op, ctx, data, reply| c.gl(op, ctx, data, reply)));
        let c = self.clone();
        crate::web::set_cache_remote(Box::new(move |op, key, args, data| c.cache(op, key, args, data)));
        let c = self.clone();
        crate::web::store::set_remote(Box::new(move |op, url, a, b, reply| {
            if (300..=304).contains(&op) {
                return c.local_storage(op, url, a, b);
            }
            if op == 305 {
                if let Some(v) = COOKIES.lock().unwrap().get(url).filter(|v| v.1.elapsed() < COOKIE_TTL) {
                    return Ok(Some(v.0.clone()));
                }
                let v = c.call(305, url, a, b, true)?.map(String::from_utf8).transpose().map_err(|_| "storage: bad answer".to_string())?;
                COOKIES.lock().unwrap().insert(url.to_string(), (v.clone().unwrap_or_default(), std::time::Instant::now()));
                return Ok(v);
            }
            if op == 306 {
                COOKIES.lock().unwrap().clear(); // this write; the broker's CookiesChanged covers other ones
            }
            c.call(op as u16, url, a, b, reply).and_then(|v| v.map(|v| String::from_utf8(v).map_err(|_| "storage: bad answer".to_string())).transpose())
        }));
        let c = self.clone();
        crate::input::set_clipboard_remote(Box::new(move |set| match set {
            Some(text) => c.call(op::CLIP_SET, "", text, "", false).ok().and(None),
            None => c.call(op::CLIP_GET, "", "", "", true).ok().flatten().and_then(|v| String::from_utf8(v).ok()),
        }));
        crate::api::policy::install(Some(Box::new(Picker(self.clone()))));
        let c = self.clone();
        crate::popups::set_remote(Box::new(move |op, url, a, b, reply| c.call(op, url, a, b, reply).ok().flatten()));
        let c = self.clone();
        crate::forms::set_picked_file_reader(Box::new(move |p| read_picked(&c, p)));
        let c = self.clone();
        crate::bfcache::set_file_source(Box::new(move || {
            let token = String::from_utf8(c.call(op::SNAP_FILE, "", "", "", true).ok()??).ok()?.parse().ok()?;
            super::os::take_file(token).ok()
        }));
    }
}

impl Calls {
    /// localStorage ops 300-304 against the cached area (loaded on first use).
    fn local_storage(&self, op: i32, url: &str, a: &str, b: &str) -> Result<Option<String>, String> {
        let origin = store::origin_of(url);
        let cached = LS.lock().unwrap().get_or_insert_default().contains_key(&origin);
        if !cached {
            self.call(op::LS_LOAD, url, "", "", true)?; // `done` caches the answer
        }
        let mut ls = LS.lock().unwrap();
        let area = ls.get_or_insert_default().entry(origin).or_insert_with(|| Area::new(Default::default()));
        let res = match op {
            300 => return Ok(area.map.get(a).cloned()),
            304 => return Ok(Some(area.map.keys().cloned().collect::<Vec<_>>().join("\u{1}"))),
            301 if !store::set(area, a, Some(b), store::LS_QUOTA) => return Err("QuotaExceededError: localStorage is full".into()),
            301 | 302 => {
                store::set(area, a, (op == 301).then_some(b), usize::MAX);
                Ok(None)
            }
            _ => {
                area.map.clear();
                area.bytes = 0;
                Ok(None)
            }
        };
        drop(ls);
        // The broker applies the write (and its own quota) and tells the other processes.
        self.call(op as u16, url, a, b, false)?;
        res
    }
}

/// `<input type=file>` in a content process: the broker shows the dialog.
struct Picker(Calls);

impl crate::api::policy::Policy for Picker {
    fn file_chooser(&mut self, _tab: u64, multiple: bool) -> Option<std::sync::mpsc::Receiver<Vec<PathBuf>>> {
        let (tx, rx) = channel();
        let c = self.0.clone();
        // The dialog stays open as long as the user likes: wait on a thread, as filedlg does.
        std::thread::spawn(move || {
            let paths = c.call(op::PICK, "", if multiple { "1" } else { "0" }, "", true).ok().flatten().unwrap_or_default();
            let paths = String::from_utf8_lossy(&paths).lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect();
            let _ = tx.send(paths);
            c.wake(); // forms::tick delivers the files on the next loop turn
        });
        Some(rx)
    }
}

/// A picked file through the broker, in `FILE_CHUNK` pieces (a frame holds at most 40 MiB).
fn read_picked(c: &Calls, p: &Path) -> Option<(f64, Vec<u8>)> {
    let path = p.to_str()?;
    let stat = String::from_utf8(c.call(op::FILE_STAT, "", path, "", true).ok()??).ok()?;
    let (len, modified) = stat.split_once(' ')?;
    let (len, modified): (usize, f64) = (len.parse().ok()?, modified.parse().ok()?);
    let mut bytes = Vec::with_capacity(len.min(64 << 20));
    while bytes.len() < len {
        let chunk = c.call(op::FILE_READ, "", path, &bytes.len().to_string(), true).ok()??;
        if chunk.is_empty() {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some((modified, bytes))
}

/// Broker side, one per content process: what the user picked there (the only files the
/// process may read).
pub struct Served {
    picked: Arc<Mutex<Vec<PathBuf>>>,
    pid: u32,
    tx: Arc<Mutex<File>>,
    child: std::sync::Weak<super::os::Child>,
    snap_dir: PathBuf,
    /// The id of the tab the process shows (popup calls act for it).
    tab: Arc<std::sync::atomic::AtomicU64>,
}

/// Broker: pipes of processes caching document.cookie, and the jar generation they last heard.
static COOKIE_WATCHERS: Mutex<(u64, Vec<std::sync::Weak<Mutex<File>>>)> = Mutex::new((0, Vec::new()));

/// Broker: the process on `tx` caches document.cookie (its Hello said so).
pub fn watch_cookies(tx: &Arc<Mutex<File>>) {
    let mut w = COOKIE_WATCHERS.lock().unwrap();
    w.0 = w.0.max(crate::net::cookie_generation());
    w.1.push(Arc::downgrade(tx));
}

/// Broker: if the jar changed since the last call, tell every caching process. Called before
/// sending an answer that may have changed it, so that process hears it first.
pub fn cookies_changed() {
    let mut w = COOKIE_WATCHERS.lock().unwrap();
    let g = crate::net::cookie_generation();
    if g == w.0 {
        return;
    }
    w.0 = g;
    w.1.retain(|tx| tx.strong_count() > 0);
    for tx in w.1.iter().filter_map(|t| t.upgrade()) {
        let _ = send(&mut *tx.lock().unwrap(), &Msg::CookiesChanged);
    }
}

/// Broker: content processes that cached an origin's localStorage, (origin, pid, pipe).
static WATCHERS: Mutex<Vec<(String, u32, std::sync::Weak<Mutex<File>>)>> = Mutex::new(Vec::new());

impl Served {
    /// `tx`: the pipe to process `pid`.
    pub fn new(pid: u32, tx: Arc<Mutex<File>>, child: std::sync::Weak<super::os::Child>, snap_dir: PathBuf, tab: Arc<std::sync::atomic::AtomicU64>) -> Served {
        Served { picked: Arc::default(), pid, tx, child, snap_dir, tab }
    }

    /// Answer `Call`s; `reply` sends a `CallDone` (from another thread for picks).
    pub fn serve(&self, id: u32, op: u16, url: &str, a: &str, b: &str, reply: impl FnOnce(Msg) + Send + 'static) {
        let res: Answer = match op {
            op::LS_LOAD => {
                let origin = store::origin_of(url);
                {
                    let mut w = WATCHERS.lock().unwrap();
                    w.retain(|(_, _, tx)| tx.strong_count() > 0);
                    if !w.iter().any(|(o, p, _)| *o == origin && *p == self.pid) {
                        w.push((origin, self.pid, Arc::downgrade(&self.tx)));
                    }
                }
                // Registered first, answered under the pipe lock: a write by another process
                // is in this snapshot, or its LsChanged reaches this pipe after the answer.
                let mut tx = self.tx.lock().unwrap();
                let _ = send(&mut *tx, &Msg::CallDone { id, res: Ok(Some(store::ls_snapshot(url).into_bytes())) });
                return;
            }
            300..=309 | 311..=319 => {
                let res = store::serve(op as i32, url, a, b).map(|v| v.map(String::into_bytes));
                cookies_changed();
                if matches!(op, 301..=303) && res.is_ok() {
                    self.forward(url, op, a, b);
                }
                res
            }
            op::CLIP_SET => {
                crate::input::clip_set(a);
                Ok(None)
            }
            op::CLIP_GET => Ok(crate::input::clip_get().map(String::into_bytes)),
            op::PICK => {
                let (multiple, picked) = (a == "1", self.picked.clone());
                std::thread::spawn(move || {
                    let paths = crate::forms::pick_files(multiple).recv().unwrap_or_default();
                    picked.lock().unwrap().extend(paths.iter().cloned());
                    let list: String = paths.iter().filter_map(|p| p.to_str()).map(|p| format!("{p}\n")).collect();
                    reply(Msg::CallDone { id, res: Ok(Some(list.into_bytes())) });
                });
                return;
            }
            op::FILE_STAT | op::FILE_READ => self.file(op, a, b),
            op::SNAP_FILE => (|| {
                let child = self.child.upgrade().ok_or("process gone")?;
                let f = super::os::open_scratch_snapshot(&self.snap_dir).map_err(|e| e.to_string())?;
                Ok(Some(child.send_file(&f).map_err(|e| e.to_string())?.to_string().into_bytes()))
            })(),
            1040..=1059 => Ok(crate::popups::serve(self.tab.load(Ordering::Relaxed), op, url, a, b).map(String::into_bytes)),
            _ => Err(format!("unknown broker call {op}")),
        };
        reply(Msg::CallDone { id, res });
    }

    /// A localStorage write: the other processes that cached the origin update their copy.
    fn forward(&self, url: &str, op: u16, key: &str, value: &str) {
        let origin = store::origin_of(url);
        let to: Vec<Arc<Mutex<File>>> = WATCHERS.lock().unwrap().iter().filter(|(o, p, _)| *o == origin && *p != self.pid).filter_map(|(_, _, tx)| tx.upgrade()).collect();
        let m = Msg::LsChanged { origin, op, key: key.into(), value: value.into() };
        for tx in to {
            let _ = send(&mut *tx.lock().unwrap(), &m);
        }
    }

    fn file(&self, op: u16, path: &str, offset: &str) -> Answer {
        let p = PathBuf::from(path);
        if !self.picked.lock().unwrap().contains(&p) {
            return Err("not a picked file".into());
        }
        let meta = std::fs::metadata(&p).map_err(|e| e.to_string())?;
        if op == op::FILE_STAT {
            let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis());
            return Ok(Some(format!("{} {modified}", meta.len()).into_bytes()));
        }
        use std::io::{Read, Seek};
        let mut f = File::open(&p).map_err(|e| e.to_string())?;
        f.seek(std::io::SeekFrom::Start(offset.parse().map_err(|_| "bad offset")?)).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        f.take(op::FILE_CHUNK as u64).read_to_end(&mut out).map_err(|e| e.to_string())?;
        Ok(Some(out))
    }
}

/// Saves the downloads of content processes' navigations (net::fetch_or_download).
pub struct Downloads {
    pub dir: PathBuf,
    /// Where the last download of this request went.
    pub saved: Mutex<Option<Result<PathBuf, String>>>,
}

impl crate::net::Interceptor for Downloads {
    fn before(&self, _: &mut crate::net::RequestInfo) -> crate::net::Verdict {
        crate::net::Verdict::Allow
    }
    fn is_download(&self, req: &crate::net::RequestInfo, head: &crate::net::Head) -> bool {
        crate::embed::netctl::wants_download(req, head)
    }
    fn download(&self, _: &crate::net::RequestInfo, head: crate::net::Head, body: &mut dyn std::io::Read) {
        *self.saved.lock().unwrap() = Some(crate::forms::save_download(&self.dir, &head, body));
    }
    fn after(&self, _: &crate::net::RequestInfo, _: &Result<crate::net::Response, String>) {}
}

/// The engine's request kinds as the `&'static str` RequestInfo wants.
pub fn kind(k: &str) -> &'static str {
    match k {
        "document" => "document",
        "download" => "download",
        "script" => "script",
        "stylesheet" => "stylesheet",
        "image" => "image",
        "font" => "font",
        "xhr" => "xhr",
        _ => "other",
    }
}
