//! Engine side of forms (outside arenas): applies page requests to tabs (`tick`, from
//! App::tick_js), same-document history traversal (`same_document`, from App::load), POST
//! and download navigations, new tabs, file dialogs, HTTP auth prompts, and a download
//! handler for the browser shell (sarko-host has its own in embed/netctl.rs).

use super::submit::{self, Entry, Value};
use super::{files_chosen, fragment_nav, jstr, peek, to_page, FileRec, NavRequest, Op};
use crate::arena;
use crate::embed::netctl;
use crate::engine::{outside_copy, App, Root};
use crate::net;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Form POSTs made by Blitz itself (pages without a JS context): (tab id, request).
static OUTSIDE: Mutex<Vec<(u64, NavRequest)>> = Mutex::new(Vec::new());
struct Pick {
    tab: u64,
    node: u64,
    rx: Receiver<Vec<PathBuf>>,
}
/// File dialogs in flight.
static PICKS: Mutex<Vec<Pick>> = Mutex::new(Vec::new());
/// Selftests: answer file dialogs with these paths instead of opening one.
static TEST_FILES: Mutex<Option<Vec<PathBuf>>> = Mutex::new(None);
type Responder = fn(&net::Challenge) -> Option<(String, String)>;
/// 401 challenges not yet matched to a tab, answers given by a responder (selftests,
/// embedders), and prompts waiting for the browser shell: (tab id, challenge).
static CHALLENGES: Mutex<Vec<(Instant, net::Challenge)>> = Mutex::new(Vec::new());
static RESPONDER: Mutex<Option<Responder>> = Mutex::new(None);
static ANSWERED: Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());
static PROMPTS: Mutex<Vec<(u64, net::Challenge)>> = Mutex::new(Vec::new());
/// Finished downloads of the shell's handler: (tab, request, saved path or error).
static DOWNLOADS: Mutex<Vec<(u64, u32, Result<PathBuf, String>)>> = Mutex::new(Vec::new());

/// Largest file an <input type=file> copies into the tab arena.
/// ponytail: whole files in the arena; stream from disk at submit time for big uploads.
const MAX_FILE: u64 = 64 * 1024 * 1024;

pub fn set_test_files(files: Option<Vec<PathBuf>>) {
    *TEST_FILES.lock().unwrap() = files;
}

/// The open-file dialog (or the selftest's files): the chosen paths, empty when cancelled.
pub(crate) fn pick_files(multiple: bool) -> Receiver<Vec<PathBuf>> {
    match TEST_FILES.lock().unwrap().clone() {
        Some(files) => {
            let (tx, rx) = channel();
            let _ = tx.send(files);
            rx
        }
        None => super::filedlg::open(multiple),
    }
}

/// Answer HTTP auth challenges without asking the user (None: queue prompts for the shell).
pub fn set_auth_responder(f: Option<Responder>) {
    *RESPONDER.lock().unwrap() = f;
}

/// The next sign-in prompt the shell should show: (tab id, challenge).
pub fn take_auth_prompt() -> Option<(u64, net::Challenge)> {
    let mut q = PROMPTS.lock().unwrap();
    (!q.is_empty()).then(|| q.remove(0))
}

/// The user answered a prompt: store the credentials and reload the tab.
pub fn answer_auth(app: &mut App, tab: u64, ch: &net::Challenge, user: &str, pass: &str) {
    net::set_credentials(&ch.url, &ch.realm, user, pass);
    if let Some(i) = index(app, tab) {
        let url = app.tabs[i].url().to_string();
        app.load(i, url, false);
    }
}

fn index(app: &App, tab: u64) -> Option<usize> {
    app.tabs.iter().position(|t| t.id == tab)
}

pub(crate) fn mime_of(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e).to_ascii_lowercase();
    match ext.as_str() {
        "txt" | "text" | "log" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        _ => "",
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// input.rs `Nav::navigate_to` (inside `arena::outside`): a POST form submission made by
/// Blitz's own form code. Encodes the body and queues it for `tick`. False for everything
/// else (links, GET forms), which keeps going the old way.
pub fn blitz_navigation(tab: u64, o: &blitz_traits::navigation::NavigationOptions) -> bool {
    use blitz_traits::net::{Body, EntryValue};
    if o.method.as_str() != "POST" {
        return false;
    }
    let Body::Form(f) = &o.document_resource else { return false };
    let list: Vec<Entry> = f
        .0
        .iter()
        .map(|e| Entry {
            name: e.name.clone(),
            value: match &e.value {
                EntryValue::String(s) => Value::Text(s.clone()),
                EntryValue::File(p) => Value::File { name: file_name(p), mime: mime_of(&file_name(p)).into(), bytes: std::fs::read(p).unwrap_or_default() },
                EntryValue::EmptyFile => Value::File { name: String::new(), mime: "application/octet-stream".into(), bytes: Vec::new() },
            },
        })
        .collect();
    let (body, ct) = submit::encode(&list, o.content_type.as_deref().unwrap_or(""), encoding_rs::UTF_8);
    let req = NavRequest { url: o.url.to_string(), method: "POST".into(), body: Some(body), content_type: Some(ct), ..Default::default() };
    OUTSIDE.lock().unwrap().push((tab, req));
    true
}

/// Perform a page's navigation request in tab `i`.
pub(crate) fn navigate(app: &mut App, i: usize, req: NavRequest) {
    // Page-initiated (script or form): only a `sarko:` document may name a `sarko:` URL.
    if crate::engine::is_host_url(&req.url) && !app.tabs[i].root().is_some_and(|r| crate::engine::is_host_url(r.doc.url().as_str())) {
        app.status = format!("blocked navigation to {}", req.url);
        return;
    }
    if req.new_tab() {
        return open_tab(app, app.tabs[i].id, req, 0);
    }
    let referer = app.tabs[i].url().to_string();
    let mut headers: Vec<(String, String)> = Vec::new();
    if referer.starts_with("http") {
        headers.push(("referer".into(), referer.clone()));
    }
    if req.download {
        let id = app.next_req;
        app.next_req += 1;
        app.fetcher.start_kind_with(app.tabs[i].id, id, req.url, "GET".into(), None, headers, "download");
        return;
    }
    if req.method.eq_ignore_ascii_case("GET") {
        if req.form && !req.replace {
            return crate::input::queue_navigation(app.tabs[i].id, req.url);
        }
        return app.load(i, req.url, !req.replace);
    }
    if let Some(ct) = &req.content_type {
        headers.push(("content-type".into(), ct.clone()));
    }
    if let Some(u) = url::Url::parse(&referer).ok().filter(|_| referer.starts_with("http")) {
        headers.push(("origin".into(), u.origin().ascii_serialization()));
    }
    // Same bookkeeping as App::load, with a method and body.
    let id = app.next_req;
    app.next_req += 1;
    let tab = &mut app.tabs[i];
    if req.replace {
        tab.history[tab.hist] = req.url.clone();
    } else {
        tab.history.truncate(tab.hist + 1);
        tab.history.push(req.url.clone());
        tab.hist = tab.history.len() - 1;
    }
    tab.title = req.url.clone();
    tab.note.clear();
    tab.doc_req = Some(id);
    let tab_id = tab.id;
    app.doc_reqs.insert(id, tab_id);
    app.fetcher.start_kind_with(tab_id, id, req.url, req.method.to_ascii_uppercase(), req.body, headers, "document");
    app.chrome_dirty = true;
}

/// window.open / target=_blank: a new foreground tab, or the tab window `window` already has.
pub(crate) fn open_tab(app: &mut App, opener: u64, req: NavRequest, window: u32) {
    if crate::popups::forward_open(window, &req) {
        return; // a content process: the broker opens it (ipc/content.rs)
    }
    // Embedder policy (src/api): an embedder opens new windows itself. Pages never open
    // internal sarko:// pages (chrome/pages.rs).
    // A javascript: URL opens no tab (target=_blank href="javascript:void(0)" links).
    if !crate::api::policy::new_window(opener, &req.url) || crate::engine::is_host_url(&req.url) || crate::engine::javascript_url(&req.url).is_some() {
        crate::popups::refused(window);
        return;
    }
    if let Some(j) = index(app, crate::popups::tab_of(window)) {
        navigate(app, j, NavRequest { target: String::new(), ..req });
        app.activate(j);
        return;
    }
    // Before new_tab: the document may be made at once and asks for its opener.
    crate::popups::opened(window, app.next_tab);
    let plain = req.method.is_empty() || req.method.eq_ignore_ascii_case("GET");
    app.new_tab(if plain { &req.url } else { "about:blank" });
    if !plain {
        let j = app.tabs.len() - 1;
        navigate(app, j, NavRequest { target: String::new(), replace: true, ..req });
    }
}

/// App::load, first thing: same-document navigations. `push`: a fragment navigation within
/// the current document (scroll, new entry, hashchange). Not `push` (back/forward already
/// moved `hist`): an entry the document created with pushState or a fragment navigation
/// (popstate, hashchange). Returns true when handled (no document load).
pub fn same_document(app: &mut App, i: usize, url: &str, push: bool) -> bool {
    let tab = &app.tabs[i];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return false };
    let p = r as *mut Root;
    let hist = tab.hist;
    let handled = a.enter(|| {
        if push {
            let Ok(u) = url::Url::parse(url) else { return false };
            let Some((old, new, pushed)) = fragment_nav(p, &u, false) else { return false };
            to_page(p, 3, &format!("{{\"old\":{},\"new\":{},\"push\":{pushed}}}", jstr(&old), jstr(&new)));
            return true;
        }
        let Some(s) = peek(p) else { return false };
        if s.cur == hist {
            return false; // reload
        }
        let Some(target) = s.entries.iter().find(|e| e.0 == hist).map(|e| e.1.clone()) else { return false };
        s.cur = hist;
        let r = unsafe { &mut *p };
        let old = r.doc.url().clone();
        let Ok(new) = url::Url::parse(&target) else { return false };
        let (mut a0, mut b0) = (old.clone(), new.clone());
        a0.set_fragment(None);
        b0.set_fragment(None);
        let hash = a0 == b0 && old.fragment() != new.fragment();
        r.doc.set_base_url(&target);
        if hash {
            r.doc.resolve_at_time_origin();
            r.doc.scroll_to_fragment(&super::percent_encoding_decode(new.fragment().unwrap_or("")));
            r.scroll = r.doc.viewport_scroll().y;
        }
        to_page(p, 1, &format!("{{\"i\":{hist},\"old\":{},\"new\":{},\"hash\":{hash}}}", jstr(old.as_str()), jstr(&target)));
        true
    });
    if handled {
        apply_ops(app, i);
        app.content_dirty = true;
        app.chrome_dirty = true;
    }
    handled
}

/// Move the requests a tab's page queued (history changes, navigations, new tabs, file
/// dialogs) out of its arena and perform them.
fn apply_ops(app: &mut App, i: usize) {
    let tab = &app.tabs[i];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return };
    let p = r as *mut Root;
    if peek(p).is_none_or(|s| s.ops.is_empty()) {
        return;
    }
    let ops: Vec<Op> = a.enter(|| {
        let s = peek(p).expect("checked above");
        let ops = std::mem::take(&mut s.ops);
        arena::outside(|| ops.iter().map(Op::outside).collect())
    });
    for op in ops {
        if i >= app.tabs.len() {
            return;
        }
        match op {
            Op::Push(url) => {
                let t = &mut app.tabs[i];
                t.history.truncate(t.hist + 1);
                t.history.push(url);
                t.hist = t.history.len() - 1;
                app.chrome_dirty = true;
            }
            Op::Replace(url) => {
                let t = &mut app.tabs[i];
                t.history[t.hist] = url;
                app.chrome_dirty = true;
            }
            // go(0) / location.reload() reload; back/forward may come from the bfcache.
            Op::Go(d) => app.go(i, d as isize),
            Op::Nav(req) => navigate(app, i, req),
            Op::Close => {
                if !crate::popups::close_self() {
                    app.request_close(i);
                }
                return;
            }
            Op::Open(req, window) => open_tab(app, app.tabs[i].id, req, window),
            Op::Pick(node, multiple) => {
                let rx = match TEST_FILES.lock().unwrap().clone() {
                    Some(files) => {
                        let (tx, rx) = channel();
                        let _ = tx.send(files);
                        rx
                    }
                    // Embedder policy (src/api): the host may pick the files itself.
                    None => crate::api::policy::file_chooser(app.tabs[i].id, multiple).unwrap_or_else(|| pick_files(multiple)),
                };
                PICKS.lock().unwrap().push(Pick { tab: app.tabs[i].id, node, rx });
            }
        }
    }
}

impl Op {
    /// A copy on the current heap (called under `arena::outside`).
    fn outside(&self) -> Op {
        match self {
            Op::Push(u) => Op::Push(u.clone()),
            Op::Replace(u) => Op::Replace(u.clone()),
            Op::Go(d) => Op::Go(*d),
            Op::Nav(r) => Op::Nav(r.clone()),
            Op::Open(r, w) => Op::Open(r.clone(), *w),
            Op::Close => Op::Close,
            Op::Pick(n, m) => Op::Pick(*n, *m),
        }
    }
}

/// App::tick_js, after timers: everything pages and Blitz asked for since the last frame.
pub fn tick(app: &mut App) {
    let outside: Vec<(u64, NavRequest)> = std::mem::take(&mut *OUTSIDE.lock().unwrap());
    for (tab, req) in outside {
        if let Some(i) = index(app, tab) {
            navigate(app, i, req);
        }
    }
    let now = crate::jsdom::now_ms();
    let mut i = 0;
    while i < app.tabs.len() {
        let id = app.tabs[i].id;
        apply_ops(app, i);
        if app.tabs.get(i).is_none_or(|t| t.id != id) {
            continue; // it closed itself
        }
        let tab = &app.tabs[i];
        if let (Some(a), Some(r)) = (tab.arena(), tab.root()) {
            let p = r as *mut Root;
            if let Some(s) = peek(p) {
                s.tab = tab.id; // a plain word: no allocation, no need to enter the arena
            }
            if peek(p).is_some_and(|s| s.refresh.as_ref().is_some_and(|(due, _)| *due <= now)) && tab.doc_req.is_none() {
                let url = a.enter(|| peek(p).and_then(|s| s.refresh.take()).map(|(_, u)| outside_copy(&u)));
                if let Some(url) = url {
                    navigate(app, i, NavRequest { replace: true, ..NavRequest::get(&url) });
                }
            }
        }
        i += 1;
    }
    deliver_picks(app);
    auth(app);
    downloads(app);
}

/// File dialogs that finished: read the files here (outside arenas), copy them into the tab.
fn deliver_picks(app: &mut App) {
    let done: Vec<(u64, u64, Vec<PathBuf>)> = {
        let mut q = PICKS.lock().unwrap();
        let mut done = Vec::new();
        q.retain(|p| match p.rx.try_recv() {
            Ok(paths) => {
                done.push((p.tab, p.node, paths));
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(_) => false,
        });
        done
    };
    for (tab, node, paths) in done {
        let Some(i) = index(app, tab) else { continue };
        let read: Vec<(PathBuf, String, String, f64, Vec<u8>)> = paths
            .iter()
            .filter_map(|p| {
                let (modified, bytes) = read_picked(p)?;
                let name = file_name(p);
                let mime = mime_of(&name).to_string();
                Some((p.clone(), name, mime, modified, bytes))
            })
            .collect();
        let t = &app.tabs[i];
        let (Some(a), Some(r)) = (t.arena(), t.root()) else { continue };
        let p = r as *mut Root;
        a.enter(|| {
            if paths.is_empty() {
                to_page(p, 4, &node.to_string());
                return;
            }
            // Copies made here live in the tab arena.
            let recs: Vec<FileRec> = read.iter().map(|(_, n, m, t, b)| FileRec { name: n.clone(), mime: m.clone(), modified: *t, bytes: b.clone() }).collect();
            let inside: Vec<PathBuf> = read.iter().map(|(p, ..)| PathBuf::from(p.as_os_str())).collect();
            files_chosen(p, node, recs, inside);
        });
        app.content_dirty = true;
    }
}

/// HTTP auth: match 401 challenges to the tab showing that URL, then answer them through the
/// responder or queue a prompt for the shell.
fn auth(app: &mut App) {
    let mut q = CHALLENGES.lock().unwrap();
    q.extend(net::take_challenges().into_iter().map(|c| (Instant::now(), c)));
    if q.is_empty() {
        return;
    }
    let pending = std::mem::take(&mut *q);
    drop(q);
    let responder = *RESPONDER.lock().unwrap();
    for (t, ch) in pending {
        let Some(i) = app.tabs.iter().position(|tab| tab.url() == ch.url) else {
            if t.elapsed() < Duration::from_secs(10) {
                CHALLENGES.lock().unwrap().push((t, ch));
            }
            continue;
        };
        match responder {
            Some(f) => {
                // At most three automatic answers per URL (wrong credentials loop otherwise).
                let mut answered = ANSWERED.lock().unwrap();
                let n = match answered.iter_mut().find(|(u, _)| *u == ch.url) {
                    Some(e) => {
                        e.1 += 1;
                        e.1
                    }
                    None => {
                        answered.push((ch.url.clone(), 1));
                        1
                    }
                };
                drop(answered);
                if let Some((user, pass)) = f(&ch).filter(|_| n <= 3) {
                    let tab = app.tabs[i].id;
                    answer_auth(app, tab, &ch, &user, &pass);
                }
            }
            None => {
                let tab = app.tabs[i].id;
                let mut prompts = PROMPTS.lock().unwrap();
                if !prompts.iter().any(|(t, c)| *t == tab && *c == ch) {
                    prompts.push((tab, ch));
                }
            }
        }
    }
}

/// Navigations that turned into downloads keep the current page; report where files went.
fn downloads(app: &mut App) {
    let done: Vec<(u64, u32, Result<PathBuf, String>)> = std::mem::take(&mut *DOWNLOADS.lock().unwrap());
    for (tab, req, res) in done {
        let Some(i) = index(app, tab) else { continue };
        if app.tabs[i].doc_req == Some(req) {
            app.doc_reqs.remove(&req);
            let t = &mut app.tabs[i];
            t.doc_req = None;
            t.load.prepared = None;
            // navigate()/load() pushed the download URL as an entry; drop it again.
            if t.arena().is_some() && t.hist > 0 {
                t.history.remove(t.hist);
                t.hist -= 1;
            }
            app.refresh_title(i);
        }
        app.status = match res {
            Ok(p) => format!("downloaded {}", p.display()),
            Err(e) => format!("download failed: {e}"),
        };
        app.chrome_dirty = true;
    }
}

/// The browser shell's download handler: saves to `dir` (default: SARKO_DOWNLOADS, else the
/// user's Downloads folder). Install with `app.fetcher.set_interceptor`.
pub fn download_interceptor(dir: Option<PathBuf>) -> Arc<dyn net::Interceptor> {
    Arc::new(Downloads { dir: dir.unwrap_or_else(downloads_dir) })
}

struct Downloads {
    dir: PathBuf,
}

/// Save a download's body in `dir` under its own name ("name (n).ext" when taken).
pub(crate) fn save_download(dir: &Path, head: &net::Head, body: &mut dyn std::io::Read) -> Result<PathBuf, String> {
    let _ = std::fs::create_dir_all(dir);
    let name = netctl::filename(head.disposition.as_deref(), &head.url);
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.clone(), String::new()),
    };
    let mut path = dir.join(&name);
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    // Progress for the toolbar button and sarko://downloads (downloads.rs).
    let id = crate::downloads::begin(&head.url, &path, head.length);
    let cancel = crate::downloads::get(id).map(|d| d.cancel).unwrap_or_default();
    let res = netctl::save(body, &path.to_string_lossy(), &cancel, |n| crate::downloads::progress(id, n)).map(|()| path.clone());
    if res.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    crate::downloads::end(id, &res);
    res
}

/// A document request became a download (here, or in the broker for a content process):
/// the tab keeps its page and reports where the file went.
pub fn note_download(tab: u64, req: u32, res: Result<PathBuf, String>) {
    DOWNLOADS.lock().unwrap().push((tab, req, res));
}

/// Downloads folder: SARKO_DOWNLOADS, else the user's Downloads folder.
pub fn downloads_dir() -> PathBuf {
    std::env::var_os("SARKO_DOWNLOADS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Process mode: a content process cannot open files; picked files are read through its
/// broker: (length, modified ms, bytes). Set once at start, outside arenas.
type Reader = Box<dyn Fn(&Path) -> Option<(f64, Vec<u8>)> + Send + Sync>;
static READER: std::sync::OnceLock<Reader> = std::sync::OnceLock::new();

pub fn set_picked_file_reader(f: Reader) {
    let _ = READER.set(f);
}

/// A picked file's modified time (Unix ms) and bytes, at most MAX_FILE.
fn read_picked(p: &Path) -> Option<(f64, Vec<u8>)> {
    if let Some(r) = READER.get() {
        return r(p).filter(|(_, b)| b.len() as u64 <= MAX_FILE);
    }
    let meta = std::fs::metadata(p).ok().filter(|m| m.is_file() && m.len() <= MAX_FILE)?;
    let bytes = std::fs::read(p).ok()?;
    let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_millis() as f64);
    Some((modified, bytes))
}

impl net::Interceptor for Downloads {
    fn before(&self, _: &mut net::RequestInfo) -> net::Verdict {
        net::Verdict::Allow
    }
    fn is_download(&self, req: &net::RequestInfo, head: &net::Head) -> bool {
        if req.kind == "document" {
            crate::loading::headers_arrived(req.req);
        }
        netctl::wants_download(req, head)
    }
    fn download(&self, req: &net::RequestInfo, head: net::Head, body: &mut dyn std::io::Read) {
        let res = save_download(&self.dir, &head, body);
        note_download(req.tab, req.req, res);
    }
    fn after(&self, _: &net::RequestInfo, _: &Result<net::Response, String>) {}
}
