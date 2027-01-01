//! Process per tab (tasks/process-model.md): a broker process and one content process per tab.
//! The content process owns one tab arena; hibernating the tab writes its snapshot and ends
//! the process, reviving it maps the snapshot in a fresh one.
//!
//! Wire format: anonymous pipes carrying frames `[u32 len][u8 tag][payload]`, little endian;
//! strings and byte blobs are `[u32 len][bytes]`, lists `[u32 count][items]`. Pixels travel
//! through a shared-memory section (`os::Section`) that the broker creates per process; the
//! content process writes a frame there and then sends `Frame`, so no lock is needed.
//!
//! Everything a content process sends is untrusted: decoding never panics, sizes are capped,
//! and a malformed message ends that process (the broker survives).

pub mod bell;
pub mod broker;
pub mod content;
pub mod engines;
pub mod scene;
pub mod services;
/// OS plumbing: pipes, frame section, child processes, sandbox (win.rs / unix.rs).
#[cfg(windows)]
#[path = "win.rs"]
pub mod os;
#[cfg(unix)]
#[path = "unix.rs"]
pub mod os;
pub mod tabs;
#[cfg(target_os = "linux")]
mod linux_sandbox;

use crate::net::Response;
use std::io::{self, Read, Write};

/// Largest frame accepted from a content process (untrusted). The broker's frames are not
/// capped (`recv_broker`): a response body goes whole, however large the page is.
pub const MAX_FRAME: usize = 40 << 20;

/// The dialect this build speaks, sent in `Hello` (tasks/engine-split.md 4.2). Tags and op
/// numbers are append-only: never reuse, renumber or change the fields of one; a new message
/// gets a new tag (and, if an older engine must be told apart, a `FEATURES` entry or a bump
/// here). A content process without `Hello` speaks dialect 0, the one before `Hello`.
pub const IPC_PROTO: u32 = 1;
/// Optional messages this build's content process understands, for a newer broker.
pub const FEATURES: &[&str] = &[COOKIES_CHANGED];
/// The process caches document.cookie and wants `Msg::CookiesChanged`.
pub const COOKIES_CHANGED: &str = "cookies-changed";

pub enum Msg {
    // broker -> content
    /// Load `url` as a new tab. `dir`: the tab's folder, where page storage (localStorage,
    /// cookies.txt) goes until storage is brokered (tasks/sandbox.md); snapshots never do.
    Open { url: String, dir: String },
    Navigate { url: String },
    /// Map the snapshot (written by an earlier content process) and make it live. `file` is a
    /// handle the broker opened and passed with `Child::send_file`: the sandboxed content
    /// process cannot open files itself.
    Revive { file: u64, history: Vec<String>, hist: u32 },
    /// Input in page coordinates (0,0 = the view's top-left), as in the
    /// browser window); `mods` = ctrl 1 | shift 2 | alt 4. These map 1:1 to App's input.rs API.
    PointerMove { x: f32, y: f32, mods: u8 },
    PointerDown { x: f32, y: f32, button: u8, mods: u8 },
    PointerUp { x: f32, y: f32, button: u8, mods: u8 },
    PointerLeave,
    Wheel { x: f32, y: f32, dy: f32 },
    /// The render thread already shows the page scrolled this much further (src/offthread.rs):
    /// `wheel` under (x, y), `view` of the viewport, CSS px. `forced`: the page was too busy to
    /// cancel it. Only for a page that sent `Moves`.
    Alone { x: f32, y: f32, wheel: f64, view: f64, forced: bool },
    /// A key with a DOM name (or a Ctrl+letter); unhandled scrolling keys scroll the page.
    KeyDown { key: String, code: String, mods: u8 },
    KeyUp { key: String, code: String, mods: u8 },
    /// Typed text; an unhandled " " scrolls a page (up with shift).
    Text { text: String, mods: u8 },
    /// New view size (the frame section was sized for the largest one at spawn).
    Resize { w: u32, h: u32 },
    /// History step (-1 back, 1 forward), 0 = reload.
    Go { delta: i32 },
    /// Paint into the shared section; answered by `Frame`. `scene`: record a vello scene for
    /// the broker's GPU (ipc/scene.rs) instead of rastering pixels.
    Render { scene: bool },
    /// Write the snapshot and exit; answered by `Hibernated` (or `Error` if busy).
    /// `durable` flushes it to disk (browser exit). `file`: an empty, writable file from the
    /// broker (`Child::send_file`).
    Hibernate { durable: bool, file: u64 },
    FetchDone { id: u32, res: Result<Response, String> },
    /// Body bytes of a `Fetch` announced with `Stream`, as they arrive; the first has the
    /// status and headers. `FetchDone` (without a body) ends it.
    FetchPart { id: u32, part: Response },
    /// Answer to a `Call` that asked for one.
    CallDone { id: u32, res: Result<Option<Vec<u8>>, String> },
    /// Another process changed localStorage of `origin` (op 301 set, 302 remove, 303 clear):
    /// update the cached area (ipc/services.rs).
    LsChanged { origin: String, op: u16, key: String, value: String },
    /// The tab went on or off screen (tab switch): hidden, it gets no animation frames and
    /// throttled timers (App::visible).
    Visible { visible: bool },
    /// Test hook: fault inside the content process (crash isolation selftest).
    Crash,
    /// A drag from another application over the window (src/dnd `OsEvent`): kind 0 enter
    /// (with files and text), 1 over, 2 leave, 3 drop; client device px. Answered by `DragOp`.
    OsDrag { kind: u8, x: f32, y: f32, mods: u8, files: Vec<String>, text: String },
    /// The broker's cookie jar changed: drop cached document.cookie values. Sent before the
    /// answer that caused it, and only to processes whose Hello lists `COOKIES_CHANGED`.
    CookiesChanged,
    /// A chrome command on the page (`page_op`).
    Page { op: u8, n: f32, text: String },
    /// A postMessage from another tab's page (src/popups).
    Popup { frame: u32, from: u32, origin: String, target: String, data: String, bytes: Vec<u8> },
    /// A DevTools command for the page, from connection `conn`, session `session`
    /// (devtools/remote.rs).
    Cdp { conn: u32, session: String, text: String },
    // content -> broker
    /// Answer to `Page` find: matches, and the current one.
    Found { count: u32, index: u32 },
    /// Answer to a `Page` op that asks: `CONTEXT` (`flag` = editable, `text` = the selection),
    /// `SOURCE` (`text` = the HTML).
    PageData { op: u8, flag: bool, text: String },
    /// A media op of the tab's page, which the broker runs (media/proxy.rs): `op` and its
    /// arguments. `id` != 0: answered with `CallDone`.
    Media { id: u32, op: u16, h: f64, sb: u32, a: f64, b: f64, data: Vec<u8> },
    /// WebGL of context `ctx`, run by the broker (gpu/gl/remote.rs). `id` != 0: answered with
    /// `CallDone`.
    Gl { id: u32, op: u16, ctx: u32, data: Vec<u8> },
    /// window.open / target=_blank: a new foreground tab (engines before `OpenWindow`).
    NewWindow { url: String },
    /// window.open / target=_blank: window `window` of the popup table (0: noopener).
    OpenWindow { window: u32, url: String, method: String, content_type: Option<String>, body: Option<Vec<u8>> },
    /// A DevTools reply or event for connection `conn` of the broker.
    CdpOut { conn: u32, text: String },
    /// First message of a content process: its dialect (`IPC_PROTO`), engine build id
    /// (`arena::build_id`) and `FEATURES`.
    Hello { proto: u32, engine: u64, features: Vec<String> },
    /// Process is initialised (statics prewarmed, fonts mapped). `probe` = sandbox findings.
    Ready { backend: String, fonts: u32, init_us: u64, probe: String },
    /// Sent whenever one of these changes. `hover` = link under the pointer ("" none),
    /// `cursor` = CSS cursor name.
    State { url: String, title: String, loading: bool, history: Vec<String>, hist: u32, hover: String, cursor: String },
    /// The page changed since the last `Render` (sent once until the next `Render`).
    Dirty,
    /// The page asked for a new tab (Ctrl+click, middle click on a link).
    OpenTab { url: String },
    /// The page's drag operation after an `OsDrag` (0 none, 1 copy, 2 move, 3 link).
    DragOp { op: u8 },
    /// `Fetch` `id`: about to come and wanted in parts (`on`), or no longer wanted.
    Stream { id: u32, on: bool },
    /// The Cache API (web/cache.rs `serve`) for storage key `key`; answered by `CallDone`. `id` 0:
    /// `data` goes before that of the next one (bodies larger than a message).
    Cache { id: u32, op: u16, key: String, args: Vec<String>, data: Vec<u8> },
    /// Network request on the content process's behalf; answered by `FetchDone`.
    Fetch { id: u32, url: String, method: String, kind: String, headers: Vec<(String, String)>, body: Option<Vec<u8>> },
    /// A broker service (`op`): page storage (300-309, 311-319, web/store.rs `serve`) for the page at
    /// `url`, clipboard, file picks (`op::*`). `reply`: answer with `CallDone`, else fire and
    /// forget (calls of one process are handled in order, so a later read sees the write).
    Call { id: u32, op: u16, url: String, a: String, b: String, reply: bool },
    /// Before a `Frame`: whether and how far that page may be scrolled without its process
    /// (offthread.rs `Page::tell`). `at`: position, end and view height, for its scrollbar.
    Moves { why: String, got: f64, at: [f64; 3], n: [f64; 6], flags: u8, blockers: Vec<[f32; 4]> },
    /// The page is done with `n` wheel turns and key presses in all.
    Took { n: u32 },
    /// The section holds the frame: w * h 0RGB pixels, or (`scene` > 0) that many bytes of an
    /// encoded scene.
    Frame { w: u32, h: u32, us: u64, scene: u32 },
    /// `in_place`: written into the snapshot the tab was revived from (the `Revive` file), not
    /// into the `Hibernate` file.
    Hibernated { history: Vec<String>, hist: u32, bytes: u64, us: u64, in_place: bool },
    Revived { us: u64 },
    Error { text: String },
    /// A tag this build does not know (from a newer peer): ignored, payload skipped.
    Unknown { tag: u8 },
}

/// `Msg::Page` ops.
pub mod page_op {
    pub const STOP: u8 = 1;
    pub const RELOAD_HARD: u8 = 2;
    /// `n` = the zoom factor.
    pub const ZOOM: u8 = 3;
    /// `text` = the query, `n` = the step (-1, 0, 1); answered by `Found`.
    pub const FIND: u8 = 4;
    pub const FIND_CLOSE: u8 = 5;
    /// `n` = device pixels per CSS px (the monitor's DPI scale): devicePixelRatio, image
    /// choice and raster detail. Scenes are still sent in CSS px.
    pub const SCALE: u8 = 6;
    /// The selection and whether the focus takes text (the context menu); answered by `PageData`.
    pub const CONTEXT: u8 = 7;
    /// The current document as HTML (view source, save page); answered by `PageData`.
    pub const SOURCE: u8 = 8;
    /// Selftests: `String(text)` of that expression in the page; answered by `PageData`.
    pub const EVAL: u8 = 9;
    /// From the content process: the icon the loaded document names (`text`), in `PageData`.
    pub const ICON: u8 = 10;
}

/// `Call` ops besides page storage (300-319): what a sandboxed content process needs the
/// broker for (tasks/process2.md).
pub mod op {
    /// Write `a` to the OS clipboard.
    pub const CLIP_SET: u16 = 1000;
    /// The OS clipboard's text (None: empty).
    pub const CLIP_GET: u16 = 1001;
    /// Show the open-file dialog (`a` = "1": several files); answer: chosen paths, one per line.
    pub const PICK: u16 = 1010;
    /// `a` = a path the user picked in this process: "length modified-ms".
    pub const FILE_STAT: u16 = 1011;
    /// `a` = a picked path, `b` = offset: up to `FILE_CHUNK` bytes from there.
    pub const FILE_READ: u16 = 1012;
    pub const FILE_CHUNK: usize = 16 << 20;
    /// The localStorage area of `url`'s origin as JSON; the broker then sends `LsChanged` for
    /// other processes' writes there.
    pub const LS_LOAD: u16 = 1020;
    /// A fresh snapshot file for the back/forward cache (bfcache.rs): the broker creates it in
    /// the tab folder already deleted (gone when the last handle closes) and sends it with
    /// `Child::send_file`; answer: the token for `os::take_file`. A sandboxed process cannot
    /// create files itself.
    pub const SNAP_FILE: u16 = 1030;
}

/// In `KeyDown`'s mods: the window scrolled for this key already (the page was busy).
pub const KEY_SHOWN: u8 = 8;

pub fn mods_to_bits(m: crate::input::Mods) -> u8 {
    m.ctrl as u8 | (m.shift as u8) << 1 | (m.alt as u8) << 2
}

pub fn mods_from_bits(b: u8) -> crate::input::Mods {
    crate::input::Mods { ctrl: b & 1 != 0, shift: b & 2 != 0, alt: b & 4 != 0 }
}

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn f32(&mut self, v: f32) -> &mut Self {
        self.u32(v.to_bits())
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
        self
    }
    fn str(&mut self, s: &str) -> &mut Self {
        self.bytes(s.as_bytes())
    }
    fn strs(&mut self, v: &[String]) -> &mut Self {
        self.u32(v.len() as u32);
        v.iter().for_each(|s| {
            self.str(s);
        });
        self
    }
}

struct R<'a>(&'a [u8]);

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed ipc message")
}

impl R<'_> {
    fn take(&mut self, n: usize) -> io::Result<&[u8]> {
        if n > self.0.len() {
            return Err(bad());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> io::Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn bytes(&mut self) -> io::Result<Vec<u8>> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn str(&mut self) -> io::Result<String> {
        String::from_utf8(self.bytes()?).map_err(|_| bad())
    }
    fn strs(&mut self) -> io::Result<Vec<String>> {
        let n = self.u32()? as usize;
        // Each string costs at least 4 bytes, so a bogus count fails here, not in an allocation.
        if n > self.0.len() / 4 {
            return Err(bad());
        }
        (0..n).map(|_| self.str()).collect()
    }
}

impl Msg {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        match self {
            Msg::Open { url, dir } => w.u8(1).str(url).str(dir),
            Msg::Navigate { url } => w.u8(2).str(url),
            Msg::Revive { file, history, hist } => w.u8(3).u64(*file).strs(history).u32(*hist),
            Msg::PointerMove { x, y, mods } => w.u8(10).f32(*x).f32(*y).u8(*mods),
            Msg::PointerDown { x, y, button, mods } => w.u8(11).f32(*x).f32(*y).u8(*button).u8(*mods),
            Msg::PointerUp { x, y, button, mods } => w.u8(12).f32(*x).f32(*y).u8(*button).u8(*mods),
            Msg::PointerLeave => w.u8(13),
            Msg::Wheel { x, y, dy } => w.u8(14).f32(*x).f32(*y).f32(*dy),
            Msg::Alone { x, y, wheel, view, forced } => w.u8(29).f32(*x).f32(*y).u64(wheel.to_bits()).u64(view.to_bits()).u8(*forced as u8),
            Msg::Moves { why, got, at, n, flags, blockers } => {
                w.u8(84).str(why).u64(got.to_bits());
                at.iter().chain(n).for_each(|v| drop(w.u64(v.to_bits())));
                w.u8(*flags).u32(blockers.len() as u32);
                blockers.iter().flatten().for_each(|v| drop(w.f32(*v)));
                &mut w
            }
            Msg::Took { n } => w.u8(85).u32(*n),
            Msg::KeyDown { key, code, mods } => w.u8(15).str(key).str(code).u8(*mods),
            Msg::KeyUp { key, code, mods } => w.u8(16).str(key).str(code).u8(*mods),
            Msg::Text { text, mods } => w.u8(17).str(text).u8(*mods),
            Msg::Resize { w: rw, h } => w.u8(18).u32(*rw).u32(*h),
            Msg::Go { delta } => w.u8(19).u32(*delta as u32),
            Msg::OsDrag { kind, x, y, mods, files, text } => w.u8(20).u8(*kind).f32(*x).f32(*y).u8(*mods).strs(files).str(text),
            Msg::Render { scene } => w.u8(6).u8(*scene as u8),
            Msg::Hibernate { durable, file } => w.u8(7).u8(*durable as u8).u64(*file),
            Msg::FetchDone { id, res } => {
                w.u8(8).u32(*id);
                match res {
                    Ok(r) => w.u8(1).str(&r.url).u32(r.status as u32).str(&r.content_type).str(&crate::net::headers_to_lines(&r.headers)).bytes(&r.body),
                    Err(e) => w.u8(0).str(e),
                }
            }
            Msg::FetchPart { id, part: r } => w.u8(28).u32(*id).str(&r.url).u32(r.status as u32).str(&r.content_type).str(&crate::net::headers_to_lines(&r.headers)).bytes(&r.body),
            Msg::Stream { id, on } => w.u8(82).u32(*id).u8(*on as u8),
            Msg::Cache { id, op, key, args, data } => w.u8(83).u32(*id).u32(*op as u32).str(key).strs(args).bytes(data),
            Msg::CallDone { id, res } => {
                w.u8(21).u32(*id);
                match res {
                    Ok(None) => w.u8(0),
                    Ok(Some(v)) => w.u8(1).bytes(v),
                    Err(e) => w.u8(2).str(e),
                }
            }
            Msg::CookiesChanged => w.u8(24),
            Msg::Page { op, n, text } => w.u8(25).u8(*op).f32(*n).str(text),
            Msg::Found { count, index } => w.u8(75).u32(*count).u32(*index),
            Msg::PageData { op, flag, text } => w.u8(78).u8(*op).u8(*flag as u8).str(text),
            Msg::NewWindow { url } => w.u8(76).str(url),
            Msg::Popup { frame, from, origin, target, data, bytes } => w.u8(26).u32(*frame).u32(*from).str(origin).str(target).str(data).bytes(bytes),
            Msg::Cdp { conn, session, text } => w.u8(27).u32(*conn).str(session).str(text),
            Msg::OpenWindow { window, url, method, content_type, body } => {
                w.u8(79).u32(*window).str(url).str(method).u8(content_type.is_some() as u8).str(content_type.as_deref().unwrap_or(""));
                w.u8(body.is_some() as u8).bytes(body.as_deref().unwrap_or_default())
            }
            Msg::CdpOut { conn, text } => w.u8(80).u32(*conn).str(text),
            Msg::Media { id, op, h, sb, a, b, data } => w.u8(77).u32(*id).u32(*op as u32).u64(h.to_bits()).u32(*sb).u64(a.to_bits()).u64(b.to_bits()).bytes(data),
            Msg::Gl { id, op, ctx, data } => w.u8(81).u32(*id).u32(*op as u32).u32(*ctx).bytes(data),
            Msg::LsChanged { origin, op, key, value } => w.u8(22).str(origin).u32(*op as u32).str(key).str(value),
            Msg::Call { id, op, url, a, b, reply } => w.u8(74).u32(*id).u32(*op as u32).str(url).str(a).str(b).u8(*reply as u8),
            Msg::Visible { visible } => w.u8(23).u8(*visible as u8),
            Msg::Crash => w.u8(9),
            Msg::Hello { proto, engine, features } => w.u8(63).u32(*proto).u64(*engine).strs(features),
            Msg::Ready { backend, fonts, init_us, probe } => w.u8(64).str(backend).u32(*fonts).u64(*init_us).str(probe),
            Msg::State { url, title, loading, history, hist, hover, cursor } => w.u8(65).str(url).str(title).u8(*loading as u8).strs(history).u32(*hist).str(hover).str(cursor),
            Msg::Dirty => w.u8(71),
            Msg::OpenTab { url } => w.u8(72).str(url),
            Msg::DragOp { op } => w.u8(73).u8(*op),
            Msg::Fetch { id, url, method, kind, headers, body } => {
                w.u8(66).u32(*id).str(url).str(method).str(kind).u32(headers.len() as u32);
                for (k, v) in headers {
                    w.str(k).str(v);
                }
                match body {
                    Some(b) => w.u8(1).bytes(b),
                    None => w.u8(0),
                }
            }
            Msg::Frame { w: fw, h, us, scene } => w.u8(67).u32(*fw).u32(*h).u64(*us).u32(*scene),
            Msg::Hibernated { history, hist, bytes, us, in_place } => w.u8(68).strs(history).u32(*hist).u64(*bytes).u64(*us).u8(*in_place as u8),
            Msg::Revived { us } => w.u8(69).u64(*us),
            Msg::Error { text } => w.u8(70).str(text),
            Msg::Unknown { tag } => w.u8(*tag),
        };
        w.0
    }

    pub fn decode(b: &[u8]) -> io::Result<Msg> {
        let mut r = R(b);
        let m = match r.u8()? {
            1 => Msg::Open { url: r.str()?, dir: r.str()? },
            2 => Msg::Navigate { url: r.str()? },
            3 => Msg::Revive { file: r.u64()?, history: r.strs()?, hist: r.u32()? },
            10 => Msg::PointerMove { x: r.f32()?, y: r.f32()?, mods: r.u8()? },
            11 => Msg::PointerDown { x: r.f32()?, y: r.f32()?, button: r.u8()?, mods: r.u8()? },
            12 => Msg::PointerUp { x: r.f32()?, y: r.f32()?, button: r.u8()?, mods: r.u8()? },
            13 => Msg::PointerLeave,
            14 => Msg::Wheel { x: r.f32()?, y: r.f32()?, dy: r.f32()? },
            29 => Msg::Alone { x: r.f32()?, y: r.f32()?, wheel: f64::from_bits(r.u64()?), view: f64::from_bits(r.u64()?), forced: r.u8()? != 0 },
            84 => {
                let (why, got) = (r.str()?, f64::from_bits(r.u64()?));
                let (mut at, mut n) = ([0.0; 3], [0.0; 6]);
                for v in at.iter_mut().chain(&mut n) {
                    *v = f64::from_bits(r.u64()?);
                }
                let flags = r.u8()?;
                let count = r.u32()?;
                if count as usize > crate::offthread::MAX_BLOCKERS {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "too many scrollers"));
                }
                let blockers = (0..count).map(|_| Ok([r.f32()?, r.f32()?, r.f32()?, r.f32()?])).collect::<io::Result<_>>()?;
                Msg::Moves { why, got, at, n, flags, blockers }
            }
            85 => Msg::Took { n: r.u32()? },
            15 => Msg::KeyDown { key: r.str()?, code: r.str()?, mods: r.u8()? },
            16 => Msg::KeyUp { key: r.str()?, code: r.str()?, mods: r.u8()? },
            17 => Msg::Text { text: r.str()?, mods: r.u8()? },
            18 => Msg::Resize { w: r.u32()?, h: r.u32()? },
            19 => Msg::Go { delta: r.u32()? as i32 },
            20 => Msg::OsDrag { kind: r.u8()?, x: r.f32()?, y: r.f32()?, mods: r.u8()?, files: r.strs()?, text: r.str()? },
            6 => Msg::Render { scene: r.u8()? != 0 },
            7 => Msg::Hibernate { durable: r.u8()? != 0, file: r.u64()? },
            8 => {
                let id = r.u32()?;
                let res = if r.u8()? == 1 {
                    Ok(Response { url: r.str()?, status: r.u32()? as u16, content_type: r.str()?, headers: crate::net::headers_from_lines(&r.str()?), body: r.bytes()? })
                } else {
                    Err(r.str()?)
                };
                Msg::FetchDone { id, res }
            }
            28 => Msg::FetchPart { id: r.u32()?, part: Response { url: r.str()?, status: r.u32()? as u16, content_type: r.str()?, headers: crate::net::headers_from_lines(&r.str()?), body: r.bytes()? } },
            82 => Msg::Stream { id: r.u32()?, on: r.u8()? != 0 },
            83 => Msg::Cache { id: r.u32()?, op: r.u32()? as u16, key: r.str()?, args: r.strs()?, data: r.bytes()? },
            21 => {
                let id = r.u32()?;
                let res = match r.u8()? {
                    0 => Ok(None),
                    1 => Ok(Some(r.bytes()?)),
                    2 => Err(r.str()?),
                    _ => return Err(bad()),
                };
                Msg::CallDone { id, res }
            }
            24 => Msg::CookiesChanged,
            25 => Msg::Page { op: r.u8()?, n: r.f32()?, text: r.str()? },
            75 => Msg::Found { count: r.u32()?, index: r.u32()? },
            78 => Msg::PageData { op: r.u8()?, flag: r.u8()? != 0, text: r.str()? },
            76 => Msg::NewWindow { url: r.str()? },
            26 => Msg::Popup { frame: r.u32()?, from: r.u32()?, origin: r.str()?, target: r.str()?, data: r.str()?, bytes: r.bytes()? },
            27 => Msg::Cdp { conn: r.u32()?, session: r.str()?, text: r.str()? },
            79 => {
                let (window, url, method) = (r.u32()?, r.str()?, r.str()?);
                let (has_type, content_type) = (r.u8()? != 0, r.str()?);
                let (has_body, body) = (r.u8()? != 0, r.bytes()?);
                Msg::OpenWindow { window, url, method, content_type: has_type.then_some(content_type), body: has_body.then_some(body) }
            }
            80 => Msg::CdpOut { conn: r.u32()?, text: r.str()? },
            77 => Msg::Media { id: r.u32()?, op: r.u32()? as u16, h: f64::from_bits(r.u64()?), sb: r.u32()?, a: f64::from_bits(r.u64()?), b: f64::from_bits(r.u64()?), data: r.bytes()? },
            81 => Msg::Gl { id: r.u32()?, op: r.u32()? as u16, ctx: r.u32()?, data: r.bytes()? },
            22 => Msg::LsChanged { origin: r.str()?, op: r.u32()? as u16, key: r.str()?, value: r.str()? },
            74 => Msg::Call { id: r.u32()?, op: r.u32()? as u16, url: r.str()?, a: r.str()?, b: r.str()?, reply: r.u8()? != 0 },
            23 => Msg::Visible { visible: r.u8()? != 0 },
            9 => Msg::Crash,
            63 => Msg::Hello { proto: r.u32()?, engine: r.u64()?, features: r.strs()? },
            64 => Msg::Ready { backend: r.str()?, fonts: r.u32()?, init_us: r.u64()?, probe: r.str()? },
            65 => Msg::State { url: r.str()?, title: r.str()?, loading: r.u8()? != 0, history: r.strs()?, hist: r.u32()?, hover: r.str()?, cursor: r.str()? },
            71 => Msg::Dirty,
            72 => Msg::OpenTab { url: r.str()? },
            73 => Msg::DragOp { op: r.u8()? },
            66 => {
                let (id, url, method, kind) = (r.u32()?, r.str()?, r.str()?, r.str()?);
                let n = r.u32()? as usize;
                if n > r.0.len() / 8 {
                    return Err(bad());
                }
                let headers = (0..n).map(|_| Ok((r.str()?, r.str()?))).collect::<io::Result<_>>()?;
                let body = if r.u8()? == 1 { Some(r.bytes()?) } else { None };
                Msg::Fetch { id, url, method, kind, headers, body }
            }
            67 => Msg::Frame { w: r.u32()?, h: r.u32()?, us: r.u64()?, scene: r.u32()? },
            68 => Msg::Hibernated { history: r.strs()?, hist: r.u32()?, bytes: r.u64()?, us: r.u64()?, in_place: r.u8()? != 0 },
            69 => Msg::Revived { us: r.u64()? },
            70 => Msg::Error { text: r.str()? },
            tag => return Ok(Msg::Unknown { tag }),
        };
        if !r.0.is_empty() {
            return Err(bad());
        }
        Ok(m)
    }
}

/// Write one framed message (single write call, so concurrent writers holding a lock on
/// the pipe never interleave).
pub fn send(w: &mut impl Write, m: &Msg) -> io::Result<()> {
    w.write_all(&framed(m))?;
    w.flush()
}

/// `m` as it goes on the wire (length prefix + body).
pub fn framed(m: &Msg) -> Vec<u8> {
    let body = m.encode();
    let mut f = Vec::with_capacity(body.len() + 4);
    f.extend((body.len() as u32).to_le_bytes());
    f.extend(body);
    f
}

/// Read one framed message of a content process; Ok(None) at a clean end of stream.
pub fn recv(r: &mut impl Read) -> io::Result<Option<Msg>> {
    recv_max(r, MAX_FRAME)
}

/// `recv` in a content process: the broker is trusted.
pub fn recv_broker(r: &mut impl Read) -> io::Result<Option<Msg>> {
    recv_max(r, u32::MAX as usize)
}

fn recv_max(r: &mut impl Read, max: usize) -> io::Result<Option<Msg>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe) => return Ok(None),
        Err(e) => return Err(e),
    }
    let n = u32::from_le_bytes(len) as usize;
    if n == 0 || n > max {
        return Err(bad());
    }
    let mut b = vec![0u8; n];
    r.read_exact(&mut b)?;
    Msg::decode(&b).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_garbage() {
        let msgs = [
            Msg::Revive { file: 7, history: vec!["a".into(), "b".into()], hist: 1 },
            Msg::Fetch { id: 7, url: "https://x/".into(), method: "GET".into(), kind: "image".into(), headers: vec![("a".into(), "b".into())], body: Some(vec![1, 2]) },
            Msg::FetchDone { id: 7, res: Ok(Response { url: "u".into(), status: 404, content_type: "t".into(), body: vec![9; 3], headers: vec![("x-a".into(), "1".into())] }) },
            Msg::FetchDone { id: 8, res: Err("no".into()) },
            Msg::FetchPart { id: 8, part: Response { url: "u".into(), status: 200, content_type: "t".into(), body: vec![9; 3], headers: vec![("x-a".into(), "1".into())] } },
            Msg::Stream { id: 8, on: true },
            Msg::Cache { id: 4, op: 377, key: "https://a".into(), args: vec!["1".into(), "[]".into()], data: vec![7] },
            Msg::Took { n: 70000 },
            Msg::Alone { x: 1.0, y: 2.0, wheel: 30.0, view: -4.5, forced: true },
            Msg::Moves { why: String::new(), got: 30.0, at: [7.0, 8.0, 9.0], n: [1.0, 2.0, 3.0, 4.0, 5.0, 6.0], flags: 1, blockers: vec![[0.0, 1.0, 2.0, 3.0]] },
            Msg::PointerDown { x: 1.5, y: -2.0, button: 1, mods: 5 },
            Msg::Go { delta: -1 },
            Msg::Call { id: 3, op: 301, url: "https://a/".into(), a: "k".into(), b: "v".into(), reply: true },
            Msg::CallDone { id: 3, res: Ok(Some(b"v".to_vec())) },
            Msg::CallDone { id: 4, res: Err("QuotaExceededError".into()) },
            Msg::CallDone { id: 5, res: Ok(None) },
            Msg::Render { scene: true },
            Msg::Page { op: page_op::FIND, n: -1.0, text: "q".into() },
            Msg::Found { count: 3, index: 2 },
            Msg::Popup { frame: 1, from: 2, origin: "o".into(), target: "*".into(), data: "d".into(), bytes: vec![255] },
            Msg::Cdp { conn: 1, session: "s".into(), text: "{}".into() },
            Msg::CdpOut { conn: 1, text: "{}".into() },
            Msg::OpenWindow { window: 5, url: "u".into(), method: "POST".into(), content_type: None, body: Some(vec![1]) },
            Msg::PageData { op: page_op::SOURCE, flag: true, text: "<p>".into() },
            Msg::Media { id: 9, op: 222, h: 5.0, sb: 1, a: -1.5, b: 0.0, data: vec![1, 2, 3] },
            Msg::Gl { id: 3, op: 2, ctx: 1, data: vec![4, 5] },
            Msg::LsChanged { origin: "https://a".into(), op: 301, key: "k".into(), value: "v".into() },
            Msg::Frame { w: 3, h: 4, us: 5, scene: 6 },
            Msg::State { url: "u".into(), title: "t".into(), loading: true, history: vec!["u".into()], hist: 0, hover: String::new(), cursor: "pointer".into() },
            Msg::Hello { proto: IPC_PROTO, engine: 0x1234_5678_9abc_def0, features: vec!["x".into()] },
        ];
        let mut wire = Vec::new();
        for m in &msgs {
            send(&mut wire, m).unwrap();
        }
        let mut r = wire.as_slice();
        for m in &msgs {
            let got = recv(&mut r).unwrap().unwrap();
            assert_eq!(got.encode(), m.encode());
        }
        assert!(recv(&mut r).unwrap().is_none());
        // Truncations and a bogus list count are errors, never panics; an unknown tag (a newer
        // peer) decodes to Unknown with its payload skipped.
        let full = msgs[1].encode();
        for n in 0..full.len() {
            assert!(Msg::decode(&full[..n]).is_err());
        }
        assert!(Msg::decode(&[3, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0x7f]).is_err());
        assert!(matches!(Msg::decode(&[200, 1, 2, 3]), Ok(Msg::Unknown { tag: 200 })));
        assert!(recv(&mut &[0xff, 0xff, 0xff, 0xff][..]).is_err());
        // A page over the cap reaches its content process; the other way it is refused.
        let big = framed(&Msg::FetchDone { id: 1, res: Ok(Response { url: "u".into(), status: 200, content_type: "t".into(), body: vec![0; MAX_FRAME + 1], headers: Vec::new() }) });
        assert!(recv(&mut big.as_slice()).is_err());
        assert!(recv_broker(&mut big.as_slice()).unwrap().is_some());
    }
}
