//! Network control for embedders: the `net::Interceptor` the host installs in the engine's
//! Fetcher. Runs on request worker threads; talks to the host thread through `Net` (an
//! outbox of events and per-question answer channels).
//!
//! Order per request: custom protocol (embedder serves it) -> extra headers / user agent ->
//! block/allow rules (decided here, no round trip) -> interception (ask the embedder).
//! Document responses that cannot be displayed become downloads.

use crate::net::{Head, Interceptor, RequestInfo, Response, Verdict};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// How long a request waits for `request_decision` before it is allowed.
const DECISION_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a custom-protocol request waits for `protocol_response`.
const PROTOCOL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a download waits for `download_decision` before it is cancelled.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// Events produced on worker threads; the host maps tab ids to views.
pub enum NetEvent {
    Request { id: u64, tab: u64, url: String, method: String, kind: String, initiator: Option<String> },
    Protocol { id: u64, tab: u64, url: String, method: String },
    LoadFailed { tab: u64, url: String, error: String },
    DownloadStarted { id: u64, tab: u64, req: u32, url: String, filename: String, mime: String, total: Option<u64> },
    DownloadProgress { id: u64, received: u64, total: Option<u64> },
    DownloadDone { id: u64, state: &'static str, path: Option<String>, error: Option<String> },
}

pub enum Answer {
    /// allow / block / redirect (+url), extra request headers.
    Decision { action: String, url: Option<String>, headers: BTreeMap<String, String> },
    Protocol(Result<Response, String>),
    /// Save path, or None to cancel.
    Download(Option<String>),
}

#[derive(Default, Clone)]
pub struct Headers {
    pub user_agent: Option<String>,
    pub extra: BTreeMap<String, String>,
    /// Content setting: Some(false) blocks images (None inherits the profile's).
    pub images: Option<bool>,
}

pub struct Net {
    pub rules: RwLock<Rules>,
    /// Some(types): ask the embedder about requests of these types (empty = every type).
    pub intercept: RwLock<Option<Vec<String>>>,
    pub schemes: RwLock<Vec<String>>,
    /// Per-tab headers (user agent, extra); tab 0 = the whole profile.
    pub headers: RwLock<HashMap<u64, Headers>>,
    /// Protocol v2 embedders handle downloads; v1 ones get the old "cannot display" page.
    pub downloads: AtomicBool,
    waiting: Mutex<HashMap<u64, Sender<Answer>>>,
    outbox: Mutex<Vec<NetEvent>>,
    cancels: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    next: AtomicU64,
    main_thread: u32,
}

impl Net {
    pub fn new(main_thread: u32) -> Net {
        Net {
            rules: RwLock::default(),
            intercept: RwLock::new(None),
            schemes: RwLock::default(),
            headers: RwLock::default(),
            downloads: AtomicBool::new(false),
            waiting: Mutex::default(),
            outbox: Mutex::default(),
            cancels: Mutex::default(),
            next: AtomicU64::new(1),
            main_thread,
        }
    }

    pub fn take(&self) -> Vec<NetEvent> {
        std::mem::take(&mut *self.outbox.lock().unwrap())
    }

    fn push(&self, e: NetEvent) {
        self.outbox.lock().unwrap().push(e);
        super::win::wake(self.main_thread);
    }

    /// Post an event that carries a question id and wait for the embedder's answer.
    fn ask(&self, ev: impl FnOnce(u64) -> NetEvent, timeout: Duration) -> Option<Answer> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        self.waiting.lock().unwrap().insert(id, tx);
        self.push(ev(id));
        let a = rx.recv_timeout(timeout).ok();
        self.waiting.lock().unwrap().remove(&id);
        a
    }

    /// Deliver an answer; false if nobody waits for `id` (unknown or timed out).
    pub fn answer(&self, id: u64, a: Answer) -> bool {
        self.waiting.lock().unwrap().remove(&id).is_some_and(|tx| tx.send(a).is_ok())
    }

    pub fn cancel_download(&self, id: u64) -> bool {
        // Waiting for a decision: answering None cancels it.
        self.answer(id, Answer::Download(None)) || self.cancels.lock().unwrap().get(&id).is_some_and(|c| !c.swap(true, Ordering::Relaxed))
    }
}

fn scheme(url: &str) -> String {
    url.split(':').next().unwrap_or("").to_ascii_lowercase()
}

fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or("", |(_, r)| r);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..end];
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    host.split(':').next().unwrap_or("")
}

impl Interceptor for Net {
    fn before(&self, req: &mut RequestInfo) -> Verdict {
        let sch = scheme(&req.url);
        if self.schemes.read().unwrap().contains(&sch) {
            let (tab, url, method) = (req.tab, req.url.clone(), req.method.clone());
            return match self.ask(|id| NetEvent::Protocol { id, tab, url, method }, PROTOCOL_TIMEOUT) {
                Some(Answer::Protocol(r)) => Verdict::Respond(r),
                _ => Verdict::Respond(Err(format!("no answer from the {sch}: protocol handler"))),
            };
        }
        let web = matches!(sch.as_str(), "http" | "https" | "ws" | "wss");
        if !web {
            return Verdict::Allow;
        }
        {
            let h = self.headers.read().unwrap();
            let images = [h.get(&req.tab), h.get(&0)].into_iter().flatten().find_map(|c| c.images);
            if req.kind == "image" && images == Some(false) {
                return Verdict::Block("images are off for this view (ERR_BLOCKED_BY_CLIENT)".into());
            }
            // Profile first, then the view's own values replace them.
            for cfg in [h.get(&0), h.get(&req.tab)].into_iter().flatten() {
                let ua = cfg.user_agent.iter().map(|u| ("user-agent".to_string(), u.clone()));
                for (k, v) in cfg.extra.iter().map(|(k, v)| (k.clone(), v.clone())).chain(ua) {
                    req.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(&k));
                    req.headers.push((k, v));
                }
            }
        }
        let first_party = req.initiator.as_deref().map(host_of);
        match self.rules.read().unwrap().check(&req.url, req.kind, first_party) {
            Some(true) => return Verdict::Block("blocked by the embedder (ERR_BLOCKED_BY_CLIENT)".into()),
            Some(false) => return Verdict::Allow,
            None => {}
        }
        let ask = self.intercept.read().unwrap().as_ref().is_some_and(|types| types.is_empty() || types.iter().any(|t| t == req.kind));
        if !ask {
            return Verdict::Allow;
        }
        let (tab, url, method, kind, initiator) = (req.tab, req.url.clone(), req.method.clone(), req.kind.to_string(), req.initiator.clone());
        match self.ask(|id| NetEvent::Request { id, tab, url, method, kind, initiator }, DECISION_TIMEOUT) {
            Some(Answer::Decision { action, url, headers }) => {
                for (k, v) in headers {
                    req.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(&k));
                    req.headers.push((k, v));
                }
                match (action.as_str(), url) {
                    ("block" | "cancel", _) => Verdict::Block("blocked by the embedder (ERR_BLOCKED_BY_CLIENT)".into()),
                    ("redirect", Some(u)) => {
                        req.url = u;
                        Verdict::Allow
                    }
                    _ => Verdict::Allow,
                }
            }
            _ => Verdict::Allow,
        }
    }

    fn is_download(&self, req: &RequestInfo, head: &Head) -> bool {
        self.downloads.load(Ordering::Relaxed) && wants_download(req, head)
    }

    fn download(&self, req: &RequestInfo, head: Head, body: &mut dyn Read) {
        let filename = filename(head.disposition.as_deref(), &head.url);
        let mime = head.content_type.split(';').next().unwrap_or("").trim().to_string();
        let (tab, rq, url, total) = (req.tab, req.req, head.url.clone(), head.length);
        let mut id = 0;
        let answer = self.ask(
            |i| {
                id = i;
                NetEvent::DownloadStarted { id: i, tab, req: rq, url, filename, mime, total }
            },
            DOWNLOAD_TIMEOUT,
        );
        let Some(Answer::Download(Some(path))) = answer else {
            self.push(NetEvent::DownloadDone { id, state: "cancelled", path: None, error: None });
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancels.lock().unwrap().insert(id, cancel.clone());
        let res = save(body, &path, &cancel, |received| self.push(NetEvent::DownloadProgress { id, received, total }));
        self.cancels.lock().unwrap().remove(&id);
        let done = match res {
            Ok(()) => NetEvent::DownloadDone { id, state: "completed", path: Some(path), error: None },
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                let state = if cancel.load(Ordering::Relaxed) { "cancelled" } else { "interrupted" };
                NetEvent::DownloadDone { id, state, path: None, error: Some(e) }
            }
        };
        self.push(done);
    }

    fn after(&self, req: &RequestInfo, res: &Result<Response, String>) {
        if let (Err(e), "document") = (res, req.kind) {
            self.push(NetEvent::LoadFailed { tab: req.tab, url: req.url.clone(), error: e.clone() });
        }
    }
}

/// A document/download response that should be saved rather than shown: Content-Disposition
/// attachment, an explicit download request, or a type document_arrived cannot display.
/// Shared with the browser shell's download handler (forms/nav.rs).
pub(crate) fn wants_download(req: &RequestInfo, head: &Head) -> bool {
    if head.status >= 400 {
        return false;
    }
    if req.kind == "download" || head.disposition.as_deref().is_some_and(|d| d.trim_start().to_ascii_lowercase().starts_with("attachment")) {
        return true;
    }
    // What document_arrived can show: markup, text, JSON, scripts, images.
    let ct = head.content_type.to_ascii_lowercase();
    !(ct.is_empty() || ct.contains("html") || ct.contains("xml") || ct.starts_with("text/") || ct.contains("json") || ct.contains("javascript") || ct.starts_with("image/"))
}

/// Copy `body` to `path`, reporting progress at most every 100 ms.
pub(crate) fn save(body: &mut dyn Read, path: &str, cancel: &AtomicBool, progress: impl Fn(u64)) -> Result<(), String> {
    let mut f = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
    let mut buf = vec![0u8; 64 * 1024];
    let (mut received, mut last) = (0u64, Instant::now());
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let n = body.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n]).map_err(|e| format!("{path}: {e}"))?;
        received += n as u64;
        if last.elapsed() >= Duration::from_millis(100) {
            last = Instant::now();
            progress(received);
        }
    }
    progress(received);
    f.flush().map_err(|e| e.to_string())
}

/// Suggested file name: Content-Disposition filename, else the URL's last path segment.
pub(crate) fn filename(disposition: Option<&str>, url: &str) -> String {
    let from_header = disposition.and_then(|d| {
        d.split(';').map(str::trim).find_map(|p| p.strip_prefix("filename=")).map(|f| f.trim_matches('"').to_string())
    });
    let from_url = || {
        let path = url.split(['?', '#']).next().unwrap_or("");
        let last = path.rsplit('/').next().unwrap_or("");
        last.replace("%20", " ")
    };
    let name = from_header.unwrap_or_else(from_url);
    let clean: String = name.chars().filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') && !c.is_control()).collect();
    if clean.trim().is_empty() || clean.trim_matches('.').is_empty() { "download".into() } else { clean }
}

// ---------------------------------------------------------------------------------------
// Block/allow rules: an Adblock Plus syntax subset, matched on the request thread without a
// round trip. `||host^` rules (the bulk of real lists) are indexed by host.
// ponytail: options supported are resource types, ~type and third-party; rules with other
// options (domain=, csp=, redirect=...) are skipped; cosmetic rules are ignored.

#[derive(Clone, Debug)]
enum Tok {
    Lit(u8),
    Star,
    Sep,
}

#[derive(Clone, Debug)]
struct Rule {
    host_anchor: bool,
    start_anchor: bool,
    end_anchor: bool,
    toks: Vec<Tok>,
    types: Vec<String>,
    not_types: Vec<String>,
    third_party: Option<bool>,
}

#[derive(Default)]
pub struct Rules {
    /// `||host^` with no options: block that host and its subdomains.
    block_hosts: HashSet<String>,
    allow_hosts: HashSet<String>,
    /// Host-anchored rules with options or a path, by their literal host prefix.
    block_by_host: HashMap<String, Vec<Rule>>,
    allow_by_host: HashMap<String, Vec<Rule>>,
    block: Vec<Rule>,
    allow: Vec<Rule>,
    pub count: usize,
}

const TYPES: [&str; 9] = ["script", "image", "stylesheet", "font", "xmlhttprequest", "document", "subdocument", "media", "other"];

fn type_name(t: &str) -> String {
    if t == "xmlhttprequest" { "xhr".into() } else { t.into() }
}

impl Rules {
    pub fn parse(lines: &[String]) -> Rules {
        let mut r = Rules::default();
        for line in lines {
            let line = line.trim();
            if line.is_empty() || line.starts_with('!') || line.starts_with('[') || line.contains("##") || line.contains("#@#") || line.contains("#?#") {
                continue;
            }
            let (allow, line) = match line.strip_prefix("@@") {
                Some(l) => (true, l),
                None => (false, line),
            };
            let (pat, opts) = match line.rsplit_once('$') {
                Some((p, o)) if !o.contains('/') => (p, Some(o)),
                _ => (line, None),
            };
            let mut rule = Rule { host_anchor: false, start_anchor: false, end_anchor: false, toks: Vec::new(), types: Vec::new(), not_types: Vec::new(), third_party: None };
            let mut supported = true;
            for o in opts.into_iter().flat_map(|o| o.split(',')) {
                let o = o.trim().to_ascii_lowercase();
                match o.as_str() {
                    "third-party" | "3p" => rule.third_party = Some(true),
                    "~third-party" | "1p" | "first-party" => rule.third_party = Some(false),
                    t if TYPES.contains(&t) => rule.types.push(type_name(t)),
                    t if t.starts_with('~') && TYPES.contains(&&t[1..]) => rule.not_types.push(type_name(&t[1..])),
                    _ => supported = false,
                }
            }
            if !supported {
                continue;
            }
            let mut p = pat.to_ascii_lowercase();
            if let Some(rest) = p.strip_prefix("||") {
                rule.host_anchor = true;
                p = rest.to_string();
            } else if let Some(rest) = p.strip_prefix('|') {
                rule.start_anchor = true;
                p = rest.to_string();
            }
            if let Some(rest) = p.strip_suffix('|') {
                rule.end_anchor = true;
                p = rest.to_string();
            }
            if p.is_empty() {
                continue;
            }
            r.count += 1;
            let host: String = p.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-').collect();
            let plain_host = rule.host_anchor && !rule.end_anchor && rule.types.is_empty() && rule.not_types.is_empty() && rule.third_party.is_none() && (p == host || p == format!("{host}^"));
            if plain_host && !host.is_empty() {
                (if allow { &mut r.allow_hosts } else { &mut r.block_hosts }).insert(host);
                continue;
            }
            rule.toks = p.bytes().map(|b| match b {
                b'*' => Tok::Star,
                b'^' => Tok::Sep,
                c => Tok::Lit(c),
            }).collect();
            // Index by the literal host only when it is a whole host (followed by ^, / or end).
            let whole = p.len() == host.len() || matches!(p.as_bytes().get(host.len()), Some(b'^' | b'/' | b':'));
            if rule.host_anchor && host.contains('.') && whole {
                (if allow { &mut r.allow_by_host } else { &mut r.block_by_host }).entry(host).or_default().push(rule);
            } else {
                (if allow { &mut r.allow } else { &mut r.block }).push(rule);
            }
        }
        r
    }

    /// Some(true) block, Some(false) explicitly allowed (exception rule), None no rule.
    pub fn check(&self, url: &str, kind: &str, first_party: Option<&str>) -> Option<bool> {
        if self.count == 0 {
            return None;
        }
        let u = url.to_ascii_lowercase();
        let host = host_of(&u).to_string();
        let third = first_party.map(|f| base_domain(&f.to_ascii_lowercase()) != base_domain(&host));
        let suffixes: Vec<&str> = std::iter::successors(Some(host.as_str()), |h| h.split_once('.').map(|(_, r)| r)).collect();
        let hit = |hosts: &HashSet<String>, by_host: &HashMap<String, Vec<Rule>>, generic: &[Rule]| {
            suffixes.iter().any(|s| hosts.contains(*s))
                || suffixes.iter().filter_map(|s| by_host.get(*s)).flatten().any(|r| r.applies(&u, &host, kind, third))
                || generic.iter().any(|r| r.applies(&u, &host, kind, third))
        };
        if hit(&self.allow_hosts, &self.allow_by_host, &self.allow) {
            return Some(false);
        }
        hit(&self.block_hosts, &self.block_by_host, &self.block).then_some(true)
    }
}

/// Last two labels: a cheap stand-in for the registrable domain.
// ponytail: no public suffix list (co.uk sites all count as one party).
fn base_domain(host: &str) -> &str {
    let mut dots = host.rmatch_indices('.');
    dots.nth(1).map_or(host, |(i, _)| &host[i + 1..])
}

impl Rule {
    fn applies(&self, url: &str, host: &str, kind: &str, third: Option<bool>) -> bool {
        if !self.types.is_empty() && !self.types.iter().any(|t| t == kind) {
            return false;
        }
        if self.not_types.iter().any(|t| t == kind) {
            return false;
        }
        if let (Some(want), Some(is)) = (self.third_party, third) {
            if want != is {
                return false;
            }
        }
        let b = url.as_bytes();
        if self.host_anchor {
            // Match starts at the host or at a label boundary inside it.
            let Some(h0) = url.find("://").map(|i| i + 3) else { return false };
            let h0 = url[h0..].find(host).map_or(h0, |i| h0 + i);
            let starts = std::iter::once(h0).chain(host.match_indices('.').map(|(i, _)| h0 + i + 1));
            return starts.into_iter().any(|s| glob(&self.toks, &b[s..], self.end_anchor));
        }
        if self.start_anchor {
            return glob(&self.toks, b, self.end_anchor);
        }
        (0..b.len()).any(|s| glob(&self.toks, &b[s..], self.end_anchor))
    }
}

fn is_sep(c: u8) -> bool {
    !(c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'%'))
}

/// Match `toks` at the start of `s` (all of `s` if `end`).
fn glob(toks: &[Tok], s: &[u8], end: bool) -> bool {
    match toks.split_first() {
        None => !end || s.is_empty(),
        Some((Tok::Lit(c), rest)) => s.first() == Some(c) && glob(rest, &s[1..], end),
        Some((Tok::Sep, rest)) => (s.is_empty() && rest.iter().all(|t| matches!(t, Tok::Star | Tok::Sep))) || (s.first().is_some_and(|&c| is_sep(c)) && glob(rest, &s[1..], end)),
        Some((Tok::Star, rest)) => (0..=s.len()).any(|i| glob(rest, &s[i..], end)),
    }
}

#[test]
fn rules() {
    let r = Rules::parse(&[
        "||ads.example.com^".into(),
        "||tracker.net^$third-party".into(),
        "/banner/*.gif".into(),
        "||cdn.site.org/ads/".into(),
        "@@||ads.example.com/ok^".into(),
        "||x.com^$script".into(),
        "example.org##.ad".into(),
        "||weird.com^$domain=a.com".into(),
    ]);
    assert_eq!(r.count, 6);
    assert_eq!(r.check("https://ads.example.com/x.js", "script", None), Some(true));
    assert_eq!(r.check("https://sub.ads.example.com/x", "image", None), Some(true));
    assert_eq!(r.check("https://ads.example.com/ok/1", "image", None), Some(false));
    assert_eq!(r.check("https://notads.example.com/", "image", None), None);
    assert_eq!(r.check("https://tracker.net/p", "image", Some("news.com")), Some(true));
    assert_eq!(r.check("https://tracker.net/p", "image", Some("www.tracker.net")), None);
    assert_eq!(r.check("http://a.com/img/banner/top.gif", "image", None), Some(true));
    assert_eq!(r.check("https://cdn.site.org/ads/1.png", "image", None), Some(true));
    assert_eq!(r.check("https://cdn.site.org/img/1.png", "image", None), None);
    assert_eq!(r.check("https://x.com/a.js", "script", None), Some(true));
    assert_eq!(r.check("https://x.com/a.png", "image", None), None);
    assert_eq!(r.check("https://weird.com/", "image", None), None);
    assert_eq!(filename(Some("attachment; filename=\"a b.zip\""), "https://x/y"), "a b.zip");
    assert_eq!(filename(None, "https://x/dir/file%20.pdf?x=1"), "file .pdf");
    assert_eq!(filename(None, "https://x/"), "download");
}
