//! What goes through a service worker: requests of controlled documents and navigations into a
//! scope are parked by the engine's Fetcher (`route`), decided on the main thread (`Net::pump`),
//! and answered by the worker's fetch event or passed on to the network. A worker that does not
//! answer in time is passed by. Also the script fetches of register() and update().

use super::registry::{self, Version};
use super::{host::Hosts, with, End, State};
use crate::arena;
use crate::engine::App;
use crate::net::{Fetcher, Response, Routed};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use url::Url;

/// How long a fetch event may take before the network is used instead.
const NAVIGATION: Duration = Duration::from_secs(5);
const SUBRESOURCE: Duration = Duration::from_secs(30);
const SOFT_UPDATE: Duration = Duration::from_secs(60);

static PARKED: Mutex<Vec<Routed>> = Mutex::new(Vec::new());

/// A script fetch of register() or update().
pub(super) struct Job {
    pub script: Url,
    pub scope: Url,
    pub origin: String,
    pub who: Option<(End, u64)>,
}

struct Pending {
    routed: Routed,
    deadline: Instant,
    version: u32,
    navigation: bool,
    mode: &'static str,
}

#[derive(Default)]
pub(super) struct Net {
    scripts: Option<Fetcher>,
    jobs: HashMap<u32, Job>,
    events: HashMap<u32, Pending>,
    checked: HashMap<String, Instant>,
    next: u32,
}

/// The engine's Fetcher asks us first from here on; loads the registrations.
pub fn install_router(app: &mut App) {
    if super::enabled() {
        let dir = app.dir.clone();
        with(|s| s.load(&dir));
        app.fetcher.set_router(route);
    }
}

fn origin_of(u: &str) -> Option<String> {
    Url::parse(u).ok().filter(|u| matches!(u.scheme(), "http" | "https")).map(|u| u.origin().ascii_serialization())
}

pub fn referer_of(headers: &[(String, String)]) -> Option<&str> {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("referer")).map(|(_, v)| v.as_str())
}

/// Park what a registration could be about; everything else goes straight on.
fn route(r: Routed) -> Option<Routed> {
    let Some(origin) = origin_of(&r.url) else { return Some(r) };
    let from = referer_of(&r.headers).and_then(origin_of);
    let ours = with(|s| s.regs.iter().any(|g| g.origin == origin || Some(&g.origin) == from.as_ref()));
    if !ours {
        return Some(r);
    }
    arena::outside(|| PARKED.lock().unwrap_or_else(|e| e.into_inner()).push(r));
    crate::net::wake();
    None
}

/// The scope that controls the request's client, deciding it for a document to be.
fn control(s: &mut State, r: &Routed, navigation: bool) -> Option<String> {
    let bare = |u: &str| u.split('#').next().unwrap_or(u).to_string();
    let reg_of = |s: &State, url: &str| registry::matching(&s.regs, url).filter(|g| g.active.is_some()).map(|g| g.scope.clone());
    if navigation {
        let url = bare(&r.url);
        let scope = reg_of(s, &url);
        if s.nav.len() > 10_000 {
            s.nav.clear();
        }
        s.nav.insert((r.tab, url), scope.clone());
        return scope;
    }
    let from = bare(referer_of(&r.headers)?);
    if let Some(known) = s.nav.get(&(r.tab, from.clone())) {
        return known.clone();
    }
    // A referrer cut down to its origin (another origin's resource).
    let origin = origin_of(&from)?;
    if from.trim_end_matches('/') == origin {
        if let Some(c) = s.clients.iter().find(|(k, c)| k.0 == r.tab && c.scope.is_some() && origin_of(&c.url).as_ref() == Some(&origin)) {
            return c.1.scope.clone();
        }
    }
    // A document from before this process (a revived tab).
    reg_of(s, &from)
}

/// Whether the document a request names as its referrer is controlled (no preloads for it:
/// they would pass the worker by).
pub fn controlled_url(tab: u64, url: &str) -> bool {
    super::enabled() && with(|s| registry::matching(&s.regs, url).is_some() || s.nav.get(&(tab, url.to_string())).is_some_and(Option::is_some))
}

fn event(s: &mut State, version: u32, ev: u32, r: &Routed, navigation: bool) -> (Value, &'static str) {
    let (mode, credentials) = if navigation { ("navigate", "include") } else { crate::net::cors::mode_of(&r.headers) };
    let headers: Vec<&(String, String)> = r.headers.iter().filter(|(k, _)| !crate::net::cors::private(k) && !matches!(k.to_ascii_lowercase().as_str(), "referer" | "cookie")).collect();
    let body: Option<String> = r.body.as_ref().map(|b| b.iter().map(|&c| c as char).collect());
    let referrer = referer_of(&r.headers).unwrap_or("");
    let client = s.clients.iter().find(|(k, c)| k.0 == r.tab && c.url == referrer.split('#').next().unwrap_or("")).map(|(_, c)| c.id.clone());
    let msg = json!({
        "t": "fetch", "ev": ev, "url": r.url, "method": r.method, "headers": headers, "body": body,
        "mode": mode, "credentials": credentials, "referrer": referrer,
        "destination": match r.kind { "stylesheet" => "style", k @ ("document" | "script" | "image" | "font") => k, _ => "" },
        "client": if navigation { None } else { client },
    });
    s.to_worker.push_back((version, msg));
    (Value::Null, mode)
}

/// The worker's answer as the engine's response; Err(true): use the network.
fn response(p: &Pending, c: &Value) -> Result<Response, bool> {
    let ty = match c["type"].as_str().unwrap_or("default") {
        // Its body is not here to hand on; the same request may be made without the worker.
        "opaque" => return Err(p.mode == "no-cors"),
        "opaqueredirect" => return Err(p.navigation),
        "error" => return Err(false),
        "cors" if p.mode == "same-origin" => return Err(false),
        "cors" => "cors",
        "basic" => "basic",
        _ => "default",
    };
    let status = c["status"].as_u64().unwrap_or(0);
    if !(200..600).contains(&status) {
        return Err(false);
    }
    // Only the page's own headers: nothing of ours, no cookies.
    let mut headers: Vec<(String, String)> = c["headers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| Some((h[0].as_str()?.to_ascii_lowercase(), h[1].as_str()?.to_string())))
        .filter(|(k, v)| !crate::net::cors::private(k) && !matches!(k.as_str(), "set-cookie" | "set-cookie2") && !v.contains(['\r', '\n']) && !k.contains(['\r', '\n', ':']))
        .collect();
    let content_type = headers.iter().find(|h| h.0 == "content-type").map(|h| h.1.clone()).unwrap_or_default();
    headers.push(("sarko-response".into(), ty.into()));
    let body = c["body"].as_str().unwrap_or("").chars().map(|c| c as u32 as u8).collect();
    // A navigation keeps the URL that was asked for, whatever the response came from.
    Ok(Response { url: p.routed.url.clone(), status: status as u16, content_type, body, headers })
}

/// Send `r` to another URL, as a redirect the worker's answer stands for.
fn redirected(mut r: Routed, to: &str) -> Option<Routed> {
    let to = Url::parse(&r.url).ok()?.join(to).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    if origin_of(to.as_str()) != origin_of(&r.url) {
        r.headers.retain(|(k, _)| !matches!(k.to_ascii_lowercase().as_str(), "authorization" | "cookie"));
    }
    r.url = to.to_string();
    r.method = "GET".into();
    r.body = None;
    Some(r)
}

/// Whether an iframe asking for `url` has an opaque origin (sandbox without allow-same-origin):
/// no worker's. Errs towards passing the worker by.
fn sandboxed(app: &App, tab: u64, url: &str) -> bool {
    let Some(t) = app.tabs.iter().find(|t| t.id == tab) else { return true };
    let (Some(a), Some(r)) = (t.arena(), t.root()) else { return true };
    let top = r as *mut crate::engine::Root;
    a.enter(|| {
        crate::frames::roots(top).into_iter().any(|p| {
            // SAFETY: roots() lists live documents of this tab.
            let doc = &unsafe { &*p }.doc;
            let frames = doc.query_selector_all("iframe[sandbox]").unwrap_or_default();
            frames.iter().any(|&n| {
                let Some(e) = doc.get_node(n).and_then(|n| n.element_data()) else { return false };
                let attr = |name: &str| e.attrs().iter().find(|a| &*a.name.local == name).map(|a| a.value.as_str());
                let opaque = attr("sandbox").is_some_and(|v| !v.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("allow-same-origin")));
                opaque && attr("src").and_then(|s| doc.url().join(s).ok()).is_some_and(|u| u.as_str().split('#').next() == url.split('#').next())
            })
        })
    })
}

const FAILED: &str = "net::ERR_FAILED (service worker)";

impl Net {
    fn fetch_script(&mut self, job: Job) {
        self.next += 1;
        let headers = vec![("service-worker".into(), "script".into()), ("sarko-cache-mode".into(), "no-cache".into())];
        self.scripts.get_or_insert_with(Fetcher::new).start_kind_with(0, self.next, job.script.to_string(), "GET".into(), None, headers, "script");
        self.jobs.insert(self.next, job);
    }

    fn script_arrived(&mut self, job: Job, res: Result<Response, String>) {
        let checked = res.map_err(|e| format!("TypeError: Failed to fetch a ServiceWorker script: {e}")).and_then(|r| {
            let header = |n: &str| r.headers.iter().find(|h| h.0 == n).map(|h| h.1.as_str());
            if r.status != 200 {
                Err(format!("TypeError: A bad HTTP response code ({}) was received when fetching the script", r.status))
            } else if r.url != job.script.as_str() {
                Err("SecurityError: the ServiceWorker script may not be redirected".into())
            } else if !crate::modules::is_js(&r.content_type) {
                Err(format!("SecurityError: the script has an unsupported MIME type ('{}')", r.content_type))
            } else if !registry::scope_allowed(&job.script, &job.scope, header("service-worker-allowed")) {
                Err("SecurityError: the scope is above the script's directory and Service-Worker-Allowed does not permit it".into())
            } else if r.body.len() > registry::MAX_SCRIPT {
                Err("TypeError: the ServiceWorker script is too large".into())
            } else {
                Ok(crate::webstd::encoding::decode_script(&r.body, "text/javascript;charset=utf-8", encoding_rs::UTF_8))
            }
        });
        with(|s| match checked {
            Err(e) => match job.who {
                Some((who, rid)) => s.reply(who, rid, Err(e)),
                None => log::warn!(target: "js", "service worker update: {e}"),
            },
            Ok(script) => {
                let current = s.regs.iter().find(|g| g.scope == job.scope.as_str()).and_then(|g| g.versions().next().filter(|v| v.script == script && v.script_url == job.script.as_str()).map(|_| State::snapshot(g)));
                match current {
                    Some(snap) => {
                        if let Some((who, rid)) = job.who {
                            s.reply(who, rid, Ok(snap));
                        }
                    }
                    None => {
                        let v = Version { script_url: job.script.to_string(), script, ..Default::default() };
                        s.install(&job.origin, job.scope.as_str(), v, job.who);
                    }
                }
            }
        });
    }

    /// Decide one parked request.
    fn take(&mut self, app: &mut App, r: Routed) {
        let top = app.doc_reqs.contains_key(&r.req) && app.tabs.iter().any(|t| t.id == r.tab);
        let frame = !top && app.requests_frame(r.req);
        // A frame of another site is partitioned: no worker there.
        let site = |u: &str| Url::parse(u).ok().and_then(|u| Some(format!("{}://{}", u.scheme(), crate::net::site_of(u.host_str()?))));
        if frame && (app.tabs.iter().find(|t| t.id == r.tab).is_none_or(|t| site(t.url()) != site(&r.url)) || sandboxed(app, r.tab, &r.url)) {
            with(|s| s.nav.insert((r.tab, r.url.split('#').next().unwrap_or_default().to_string()), None));
            return app.fetcher.pass(r);
        }
        let navigation = top || frame;
        let chosen = with(|s| {
            let scope = control(s, &r, navigation)?;
            let v = s.regs.iter().find(|g| g.scope == scope)?.active.as_ref()?;
            Some((v.id, v.has_fetch, v.script_url.clone(), scope, v.script.len()))
        });
        let Some((version, has_fetch, script, scope, _)) = chosen else { return app.fetcher.pass(r) };
        if navigation && self.checked.get(&scope).is_none_or(|t| t.elapsed() > SOFT_UPDATE) {
            self.checked.insert(scope.clone(), Instant::now());
            if let (Ok(script), Ok(scope)) = (Url::parse(&script), Url::parse(&scope)) {
                let origin = scope.origin().ascii_serialization();
                self.fetch_script(Job { script, scope, origin, who: None });
            }
        }
        if !has_fetch {
            return app.fetcher.pass(r);
        }
        self.next += 1;
        let ev = self.next;
        let (_, mode) = with(|s| event(s, version, ev, &r, navigation));
        let deadline = Instant::now() + if navigation { NAVIGATION } else { SUBRESOURCE };
        self.events.insert(ev, Pending { routed: r, deadline, version, navigation, mode });
    }

    fn answered(&mut self, app: &mut App, version: u32, c: &Value) {
        let ev = c["ev"].as_u64().unwrap_or(0) as u32;
        if self.events.get(&ev).is_none_or(|p| p.version != version) {
            return;
        }
        let Some(p) = self.events.remove(&ev) else { return };
        match c["kind"].as_str() {
            Some("fallback") => app.fetcher.pass(p.routed),
            Some("response") => {
                let status = c["status"].as_u64().unwrap_or(0);
                let location = c["headers"].as_array().into_iter().flatten().find(|h| h[0].as_str().is_some_and(|n| n.eq_ignore_ascii_case("location"))).and_then(|h| h[1].as_str());
                let moved = c["url"].as_str().filter(|u| p.navigation && c["redirected"].as_bool() == Some(true) && !u.is_empty());
                // A redirect (or, for a navigation, what one led to): the network follows it.
                let next = moved.or(location.filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308)));
                match next {
                    Some(to) => match redirected(p.routed.clone(), to) {
                        Some(r) => app.fetcher.pass(r),
                        None => app.fetcher.answer(&p.routed, Err(FAILED.into())),
                    },
                    None => match response(&p, c) {
                        Ok(res) => app.fetcher.answer(&p.routed, Ok(res)),
                        Err(true) => app.fetcher.pass(p.routed),
                        Err(false) => app.fetcher.answer(&p.routed, Err(FAILED.into())),
                    },
                }
            }
            _ => app.fetcher.answer(&p.routed, Err(FAILED.into())),
        }
    }

    pub fn pump(&mut self, app: &mut App, hosts: &mut Hosts, jobs: Vec<Job>) {
        jobs.into_iter().for_each(|j| self.fetch_script(j));
        let done = self.scripts.as_ref().map_or(Vec::new(), Fetcher::poll);
        for (_, req, res) in done {
            if let Some(job) = self.jobs.remove(&req) {
                self.script_arrived(job, res);
            }
        }
        for r in std::mem::take(&mut *PARKED.lock().unwrap_or_else(|e| e.into_inner())) {
            self.take(app, r);
        }
        for (version, c) in with(|s| std::mem::take(&mut s.responses)) {
            self.answered(app, version, &c);
        }
        // Too slow, or its worker is gone: the network answers.
        let now = Instant::now();
        let late: Vec<u32> = self.events.iter().filter(|(_, p)| p.deadline < now || with(|s| s.version(p.version).is_none())).map(|(&e, _)| e).collect();
        let mut seen = HashSet::new();
        for ev in late {
            let Some(p) = self.events.remove(&ev) else { continue };
            if p.navigation && seen.insert(p.version) {
                log::warn!(target: "js", "service worker did not answer a navigation in time");
                hosts.stop(p.version);
                with(|s| s.to_worker.retain(|m| m.0 != p.version || m.1["t"] != "fetch"));
            }
            app.fetcher.pass(p.routed);
        }
    }

    pub fn next_due(&self) -> Option<f64> {
        let now = crate::jsdom::now_ms();
        if !PARKED.lock().is_ok_and(|p| p.is_empty()) {
            return Some(now);
        }
        (!self.jobs.is_empty() || !self.events.is_empty()).then_some(now + 4.0)
    }
}
