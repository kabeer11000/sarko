//! Service workers (tasks/service-workers.md), behind SARKO_SW=1.
//!
//! One instance per registration version in a hidden arena of its own (host.rs): a blank
//! document at the script's URL plus a worker. Never hibernated (a hibernated arena would keep
//! its slot): dropped when idle and started again from the stored script, which the spec allows.
//! Tabs and hosts never touch each other: realms queue commands (`native`), `tick` acts on them
//! and calls back into realms. Routing of requests: fetch.rs. Rules and storage: registry.rs.

mod fetch;
mod host;
pub mod registry;

use crate::arena;
use crate::engine::{App, Root};
use crate::js::{self, Arg, Ret};
use registry::{Registration, Version};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub use fetch::{controlled_url, install_router};

pub const OP_CLIENT: i32 = 380;
pub const OP_WORKER: i32 = 381;

/// Install and activate events (and their waitUntil) may take this long.
const LIFECYCLE: Duration = Duration::from_secs(60);

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| arena::outside(|| std::env::var("SARKO_SW").as_deref() == Ok("1")) && !crate::web::store::is_remote())
}

/// A document or a worker version: the two ends of a message.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum End {
    /// (tab, frame id)
    Client(u64, u32),
    Worker(u32),
}

pub(crate) struct Client {
    pub url: String,
    pub id: String,
    /// The scope of the registration that controls it.
    pub scope: Option<String>,
}

/// What a realm asked for: from it, the command, bytes.
struct In {
    /// Arena slot of the realm; a worker host's is its version's.
    slot: usize,
    frame: u32,
    worker: bool,
    /// A document's origin when it asked (the frame may hold another by the time it is read).
    origin: String,
    cmd: String,
}

#[derive(Default)]
pub(crate) struct State {
    pub dir: std::path::PathBuf,
    pub regs: Vec<Registration>,
    loaded: bool,
    /// Arena slot -> tab, and slot -> worker version for hosts.
    pub tabs: HashMap<usize, u64>,
    pub hosts: HashMap<usize, u32>,
    pub clients: HashMap<(u64, u32), Client>,
    /// What a navigation decided about a document to be: (tab, URL) -> controlling scope.
    pub nav: HashMap<(u64, String), Option<String>>,
    inbox: VecDeque<In>,
    /// Commands for worker versions (delivered once their host runs) and for documents.
    pub to_worker: VecDeque<(u32, Value)>,
    to_client: VecDeque<(u64, u32, Value)>,
    /// Message port bridges: id -> its two ends.
    ports: HashMap<String, (End, End)>,
    /// register()/update() waiting for the script to evaluate: version -> (who, request).
    pending: HashMap<u32, (End, u64)>,
    /// ready waiting for an active worker.
    ready: Vec<(End, u64)>,
    /// Fetch event answers: (version, message), for fetch.rs.
    pub responses: Vec<(u32, Value)>,
    /// Lifecycle events sent: version -> deadline.
    deadlines: HashMap<u32, Instant>,
    next: u32,
    saved_dirty: bool,
}

static SW: Mutex<Option<State>> = Mutex::new(None);

/// Never call into a realm while `f` runs: its natives take the same lock.
pub(crate) fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    arena::outside(|| {
        let mut g = SW.lock().unwrap_or_else(|e| e.into_inner());
        f(g.get_or_insert_with(State::default))
    })
}

impl State {
    pub fn next_id(&mut self) -> u32 {
        self.next += 1;
        self.next
    }

    fn load(&mut self, dir: &std::path::Path) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.dir = dir.to_path_buf();
        self.regs = registry::load(dir);
        for i in 0..self.regs.len() {
            let id = self.next_id();
            if let Some(v) = &mut self.regs[i].active {
                v.id = id;
            }
        }
    }

    pub fn version(&mut self, id: u32) -> Option<(usize, &mut Version)> {
        self.regs.iter_mut().enumerate().find_map(|(i, r)| {
            [&mut r.installing, &mut r.waiting, &mut r.active].into_iter().flatten().find(|v| v.id == id).map(|v| (i, v))
        })
    }

    fn reg(&self, scope: &str) -> Option<usize> {
        self.regs.iter().position(|r| r.scope == scope)
    }

    fn send(&mut self, to: End, msg: Value) {
        match to {
            End::Client(tab, frame) => self.to_client.push_back((tab, frame, msg)),
            End::Worker(v) => self.to_worker.push_back((v, msg)),
        }
    }

    pub fn origin(&self, end: End) -> Option<String> {
        match end {
            End::Client(tab, frame) => self.clients.get(&(tab, frame)).and_then(|c| url::Url::parse(&c.url).ok()).map(|u| u.origin().ascii_serialization()),
            End::Worker(v) => self.regs.iter().find(|r| r.versions().any(|x| x.id == v)).map(|r| r.origin.clone()),
        }
    }

    fn reply(&mut self, to: End, rid: u64, value: Result<Value, String>) {
        let msg = match value {
            Ok(v) => json!({ "t": "reply", "rid": rid, "ok": true, "value": v }),
            Err(e) => json!({ "t": "reply", "rid": rid, "ok": false, "value": e }),
        };
        self.send(to, msg);
    }

    fn worker_json(v: &Version) -> Value {
        json!({ "id": v.id, "url": v.script_url, "state": v.state })
    }

    pub fn snapshot(r: &Registration) -> Value {
        let w = |v: &Option<Version>| v.as_ref().map_or(Value::Null, Self::worker_json);
        json!({ "scope": r.scope, "installing": w(&r.installing), "waiting": w(&r.waiting), "active": w(&r.active) })
    }

    /// Tell every client of the origin, and its workers, how registration `i` stands now.
    /// `redundant`: versions that left it.
    fn changed(&mut self, i: usize, found: bool, redundant: &[u32]) {
        let r = &self.regs[i];
        let msg = json!({ "t": "reg", "reg": Self::snapshot(r), "found": found, "redundant": redundant });
        let origin = r.origin.clone();
        let mut to: Vec<End> = self.clients.keys().map(|&(t, f)| End::Client(t, f)).filter(|&e| self.origin(e).as_deref() == Some(origin.as_str())).collect();
        to.extend(r.versions().map(|v| End::Worker(v.id)).chain(redundant.iter().map(|&v| End::Worker(v))));
        for e in to {
            self.send(e, msg.clone());
        }
    }

    pub fn controls(&self, scope: &str) -> bool {
        self.clients.values().any(|c| c.scope.as_deref() == Some(scope))
    }

    /// Make `waiting` the active worker if nothing holds it back.
    fn try_activate(&mut self, i: usize) {
        let r = &self.regs[i];
        let Some(w) = &r.waiting else { return };
        if r.active.as_ref().is_some_and(|a| a.state == "activating" || (!w.skip_waiting && self.controls(&r.scope))) {
            return;
        }
        let skip = w.skip_waiting;
        let r = &mut self.regs[i];
        let old = r.active.take().map(|v| v.id);
        r.active = r.waiting.take();
        let Some(a) = &mut r.active else { return };
        a.state = "activating";
        let (id, scope) = (a.id, r.scope.clone());
        let ctl = json!({ "t": "controller", "sw": Self::worker_json(a) });
        self.changed(i, false, &old.into_iter().collect::<Vec<_>>());
        // Clients the old worker controlled are the new one's.
        if skip || old.is_some() {
            let held: Vec<End> = self.clients.iter().filter(|(_, c)| c.scope.as_deref() == Some(scope.as_str())).map(|(&(t, f), _)| End::Client(t, f)).collect();
            held.into_iter().for_each(|e| self.send(e, ctl.clone()));
        }
        self.deadlines.insert(id, Instant::now() + LIFECYCLE);
        self.send(End::Worker(id), json!({ "t": "activate" }));
    }

    fn activated(&mut self, id: u32) {
        let Some((i, v)) = self.version(id) else { return };
        if v.state != "activating" {
            return;
        }
        v.state = "activated";
        self.deadlines.remove(&id);
        self.saved_dirty = true;
        self.changed(i, false, &[]);
        self.try_activate(i);
    }

    /// The install event of `id` ended.
    fn installed(&mut self, id: u32, ok: bool) {
        let Some((i, v)) = self.version(id) else { return };
        if v.state != "installing" {
            return;
        }
        self.deadlines.remove(&id);
        if !ok {
            return self.discard(id);
        }
        let r = &mut self.regs[i];
        let old = r.waiting.take().map(|v| v.id);
        r.waiting = r.installing.take();
        if let Some(w) = &mut r.waiting {
            w.state = "installed";
        }
        self.changed(i, false, &old.into_iter().collect::<Vec<_>>());
        self.try_activate(i);
    }

    /// Version `id` will never run: it is redundant, and an empty registration goes.
    pub fn discard(&mut self, id: u32) {
        let Some((i, _)) = self.version(id) else { return };
        let r = &mut self.regs[i];
        for slot in [&mut r.installing, &mut r.waiting, &mut r.active] {
            if slot.as_ref().is_some_and(|v| v.id == id) {
                *slot = None;
            }
        }
        self.deadlines.remove(&id);
        self.saved_dirty = true;
        self.changed(i, false, &[id]);
        if let Some((who, rid)) = self.pending.remove(&id) {
            self.reply(who, rid, Err("TypeError: ServiceWorker script evaluation failed".into()));
        }
        if self.regs[i].versions().next().is_none() {
            self.regs.remove(i);
        }
    }

    /// A new version of a registration: its host evaluates it first.
    pub fn install(&mut self, origin: &str, scope: &str, mut v: Version, who: Option<(End, u64)>) {
        v.id = self.next_id();
        v.state = "installing";
        let id = v.id;
        let i = match self.reg(scope) {
            Some(i) => i,
            None => {
                self.regs.push(Registration { origin: origin.into(), scope: scope.into(), active: None, waiting: None, installing: None, uninstalling: false });
                self.regs.len() - 1
            }
        };
        let old = self.regs[i].installing.replace(v).map(|v| v.id);
        self.regs[i].uninstalling = false;
        if let Some(old) = old {
            self.pending.remove(&old);
            self.changed(i, false, &[old]);
        }
        if let Some(w) = who {
            self.pending.insert(id, w);
        }
        self.deadlines.insert(id, Instant::now() + LIFECYCLE);
        self.send(End::Worker(id), json!({ "t": "install" }));
    }

    /// A command from a document.
    fn client_cmd(&mut self, from: End, c: &Value, jobs: &mut Vec<fetch::Job>) {
        let End::Client(tab, frame) = from else { return };
        let rid = c["rid"].as_u64().unwrap_or(0);
        let Some(url) = self.clients.get(&(tab, frame)).map(|c| c.url.clone()) else { return };
        let origin = url::Url::parse(&url).map(|u| u.origin().ascii_serialization()).unwrap_or_default();
        let s = |k: &str| c[k].as_str().unwrap_or("").to_string();
        let own = |st: &State| st.reg(&s("scope")).filter(|&i| st.regs[i].origin == origin);
        match c["t"].as_str().unwrap_or("") {
            "register" => match registry::check(&url, &s("script"), c["scope"].as_str()) {
                Err(e) => self.reply(from, rid, Err(e)),
                // Imports of a module worker would have to be stored with it: not yet.
                Ok(_) if s("type") == "module" => self.reply(from, rid, Err("NotSupportedError: module service workers are not supported".into())),
                Ok((script, scope)) => {
                    // Unregistered and unused: gone now, not at the end of the tick.
                    if let Some(i) = self.reg(scope.as_str()).filter(|&i| self.regs[i].uninstalling && !self.controls(scope.as_str())) {
                        self.remove(i);
                    }
                    match self.reg(scope.as_str()) {
                        // The same registration again: nothing to fetch.
                        Some(i) if self.regs[i].versions().next().is_some_and(|v| v.script_url == script.as_str()) => {
                            self.regs[i].uninstalling = false;
                            let snap = Self::snapshot(&self.regs[i]);
                            self.reply(from, rid, Ok(snap));
                        }
                        None if !registry::room(&self.regs, &origin) => self.reply(from, rid, Err("QuotaExceededError: too many service worker registrations".into())),
                        _ => jobs.push(fetch::Job { script, scope, origin, who: Some((from, rid)) }),
                    }
                }
            },
            "update" => match own(self).and_then(|i| self.regs[i].versions().next().map(|v| v.script_url.clone())) {
                Some(script) => match (url::Url::parse(&script), url::Url::parse(&s("scope"))) {
                    (Ok(script), Ok(scope)) => jobs.push(fetch::Job { script, scope, origin, who: Some((from, rid)) }),
                    _ => self.reply(from, rid, Err("TypeError: bad registration".into())),
                },
                None => self.reply(from, rid, Err("InvalidStateError: the registration is gone".into())),
            },
            "unregister" => {
                let found = own(self).filter(|&i| !self.regs[i].uninstalling);
                if let Some(i) = found {
                    self.regs[i].uninstalling = true;
                    self.saved_dirty = true;
                }
                self.reply(from, rid, Ok(json!(found.is_some())));
            }
            "get" => {
                let target = url::Url::parse(&url).and_then(|u| u.join(&s("url")));
                match target {
                    Ok(t) if t.origin().ascii_serialization() == origin => {
                        let v = registry::matching(&self.regs, t.as_str()).map_or(Value::Null, Self::snapshot);
                        self.reply(from, rid, Ok(v));
                    }
                    Ok(_) => self.reply(from, rid, Err("SecurityError: another origin's registration".into())),
                    Err(_) => self.reply(from, rid, Err("TypeError: invalid URL".into())),
                }
            }
            "getAll" => {
                let all: Vec<Value> = self.regs.iter().filter(|r| r.origin == origin && !r.uninstalling).map(Self::snapshot).collect();
                self.reply(from, rid, Ok(json!(all)));
            }
            "ready" => self.ready.push((from, rid)),
            "post" => self.post(from, c),
            "port" => self.port(from, c),
            _ => {}
        }
    }

    /// postMessage() to a worker version or a client, of the sender's origin only.
    fn post(&mut self, from: End, c: &Value) {
        let to = match (c["to"].as_u64(), c["client"].as_str()) {
            (Some(v), _) => Some(End::Worker(v as u32)),
            (None, Some(id)) => self.clients.iter().find(|(_, x)| x.id == id).map(|(&(t, f), _)| End::Client(t, f)),
            _ => None,
        };
        let Some(to) = to.filter(|&to| self.origin(to).is_some() && self.origin(to) == self.origin(from)) else { return };
        for p in c["ports"].as_array().into_iter().flatten().filter_map(|p| p.as_str()).take(16) {
            // ponytail: bridges live as long as the process.
            if self.ports.len() < 10_000 {
                self.ports.entry(p.to_string()).or_insert((from, to));
            }
        }
        let source = match from {
            End::Client(t, f) => self.clients.get(&(t, f)).map(|c| Self::client_json(c)),
            End::Worker(v) => self.version(v).map(|(_, x)| Self::worker_json(x)),
        };
        self.send(to, json!({ "t": "message", "data": c["data"], "bytes": c["bytes"], "ports": c["ports"], "source": source }));
    }

    fn port(&mut self, from: End, c: &Value) {
        let id = c["port"].as_str().unwrap_or("");
        let Some(&(a, b)) = self.ports.get(id) else { return };
        let to = if from == a { b } else if from == b { a } else { return };
        self.send(to, json!({ "t": "port", "port": id, "data": c["data"], "bytes": c["bytes"] }));
    }

    fn client_json(c: &Client) -> Value {
        json!({ "id": c.id, "url": c.url })
    }

    /// A command from worker version `v`.
    fn worker_cmd(&mut self, v: u32, c: &Value) {
        let me = End::Worker(v);
        let rid = c["rid"].as_u64().unwrap_or(0);
        let Some((i, _)) = self.version(v) else { return };
        let (origin, scope) = (self.regs[i].origin.clone(), self.regs[i].scope.clone());
        match c["t"].as_str().unwrap_or("") {
            // The script ran (or threw): register() settles.
            "evaluated" => {
                if c["ok"].as_bool() != Some(true) {
                    return self.discard(v);
                }
                if let Some((who, rid)) = self.pending.remove(&v) {
                    // register() resolves, then updatefound fires.
                    let snap = Self::snapshot(&self.regs[i]);
                    self.reply(who, rid, Ok(snap));
                    self.changed(i, true, &[]);
                }
            }
            "installed" => {
                if let Some((_, x)) = self.version(v) {
                    x.has_fetch = c["fetch"].as_bool() == Some(true);
                }
                self.installed(v, c["ok"].as_bool() == Some(true));
            }
            "activated" => self.activated(v),
            "skipWaiting" => {
                if let Some((i, x)) = self.version(v) {
                    x.skip_waiting = true;
                    self.try_activate(i);
                }
                self.reply(me, rid, Ok(Value::Null));
            }
            "claim" => {
                let active = self.regs[i].active.as_ref().filter(|a| a.id == v).map(|a| Self::worker_json(a));
                let Some(active) = active else { return self.reply(me, rid, Err("InvalidStateError: only the active worker can claim".into())) };
                let mut taken = Vec::new();
                let regs = &self.regs;
                for (&(t, f), client) in &mut self.clients {
                    if client.scope.as_deref() != Some(scope.as_str()) && registry::matching(regs, &client.url).is_some_and(|r| r.scope == scope) {
                        client.scope = Some(scope.clone());
                        taken.push((t, f, client.url.clone()));
                    }
                }
                for (t, f, url) in taken {
                    self.nav.insert((t, url), Some(scope.clone()));
                    self.send(End::Client(t, f), json!({ "t": "controller", "sw": active }));
                }
                self.reply(me, rid, Ok(Value::Null));
            }
            "matchAll" => {
                let all = c["uncontrolled"].as_bool() == Some(true);
                let mut list: Vec<(&(u64, u32), &Client)> = self
                    .clients
                    .iter()
                    .filter(|(_, x)| url::Url::parse(&x.url).is_ok_and(|u| u.origin().ascii_serialization() == origin))
                    .filter(|(_, x)| all || x.scope.as_deref() == Some(scope.as_str()))
                    .collect();
                list.sort_by_key(|(k, _)| **k);
                let list: Vec<Value> = list.into_iter().map(|(k, x)| json!({ "id": x.id, "url": x.url, "nested": k.1 != 0 })).collect();
                self.reply(me, rid, Ok(json!(list)));
            }
            "respond" => self.responses.push((v, c.clone())),
            "post" => self.post(me, c),
            "port" => self.port(me, c),
            _ => {}
        }
    }

    /// Registration `i` ends; its workers are redundant.
    fn remove(&mut self, i: usize) {
        let gone: Vec<u32> = self.regs[i].versions().map(|v| v.id).collect();
        let r = &mut self.regs[i];
        (r.installing, r.waiting, r.active) = (None, None, None);
        self.changed(i, false, &gone);
        self.regs.remove(i);
        self.saved_dirty = true;
        gone.iter().for_each(|v| {
            self.deadlines.remove(v);
            self.pending.remove(v);
        });
    }

    /// Lifecycle timeouts, waiting workers whose clients left, ready, unregistered scopes.
    fn settle(&mut self) {
        let late: Vec<u32> = self.deadlines.iter().filter(|(_, d)| **d < Instant::now()).map(|(&v, _)| v).collect();
        for v in late {
            self.deadlines.remove(&v);
            match self.version(v).map(|(_, x)| x.state) {
                Some("installing") => self.discard(v),
                Some("activating") => self.activated(v),
                _ => {}
            }
        }
        for i in (0..self.regs.len()).rev() {
            if self.regs[i].uninstalling && !self.controls(&self.regs[i].scope.clone()) {
                self.remove(i);
            } else {
                self.try_activate(i);
            }
        }
        for (who, rid) in std::mem::take(&mut self.ready) {
            let End::Client(t, f) = who else { continue };
            let Some(url) = self.clients.get(&(t, f)).map(|c| c.url.clone()) else { continue };
            match registry::matching(&self.regs, &url).filter(|r| r.active.is_some()) {
                Some(r) => {
                    let snap = Self::snapshot(r);
                    self.reply(who, rid, Ok(snap));
                }
                None => self.ready.push((who, rid)),
            }
        }
        if std::mem::take(&mut self.saved_dirty) {
            registry::save(&self.dir, &self.regs);
        }
    }
}

/// engine.rs document_arrived: which tab an arena belongs to.
pub fn document_created(slot: usize, tab: u64) {
    if enabled() {
        with(|s| {
            s.tabs.insert(slot, tab);
        });
    }
}

/// importScripts() of a service worker (web/worker.rs): None: not one. Some(None): fetch it
/// (still installing); Some(Some): the stored source, or why not.
pub(crate) fn import(p: *mut Root, url: &str) -> Option<Option<Result<String, ()>>> {
    let slot = arena::slot_of(p as usize).filter(|_| enabled())?;
    with(|s| {
        let v = *s.hosts.get(&slot)?;
        let (_, v) = s.version(v)?;
        Some(match v.imports.get(url) {
            Some(code) => Some(Ok(code.clone())),
            None if v.state == "installing" => None,
            None => Some(Err(())),
        })
    })
}

/// Keep an imported script with its version.
pub(crate) fn imported(p: *mut Root, url: &str, code: &str) {
    let Some(slot) = arena::slot_of(p as usize).filter(|_| enabled()) else { return };
    with(|s| {
        let Some(&v) = s.hosts.get(&slot) else { return };
        let Some((_, v)) = s.version(v) else { return };
        if v.script.len() + v.imports.values().map(String::len).sum::<usize>() + code.len() <= registry::MAX_SCRIPT {
            v.imports.insert(url.to_string(), code.to_string());
        }
    });
}

/// Ops 380 (documents) and 381 (service worker realms). Runs inside an arena.
pub(crate) fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let Some(slot) = arena::slot_of(p as usize).filter(|_| enabled()) else { return Ret::Throw("service workers are off".into()) };
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let in_worker = crate::web::calling_worker(p) != 0;
    // SAFETY: p is the live root of the arena we are running in.
    let frame = unsafe { &*p }.frame.id;
    let worker = op == OP_WORKER;
    // A worker's op only from a host's worker; a document's only from a document.
    if worker != in_worker || worker != with(|s| s.hosts.contains_key(&slot)) {
        return Ret::Throw("not for this realm".into());
    }
    if !worker && arg(0).str() == "hello" {
        // A secure, unpartitioned document only (its origin is its storage key).
        let url = crate::web::page_url(p);
        let url = url.split('#').next().unwrap_or_default();
        let origin = crate::frames::origin_str(p);
        if crate::frames::storage_key(p, None) != origin || !url::Url::parse(url).is_ok_and(|u| registry::secure(&u) && u.origin().ascii_serialization() == origin) {
            return Ret::Null;
        }
        let out = with(|s| {
            let tab = *s.tabs.get(&slot)?;
            let scope = s.nav.get(&(tab, url.to_string())).cloned().flatten();
            let controller = scope.as_ref().and_then(|sc| s.regs.iter().find(|r| &r.scope == sc)).and_then(|r| r.active.as_ref()).map(State::worker_json);
            // Loaded without being routed: uncontrolled.
            s.nav.entry((tab, url.to_string())).or_insert(None);
            let n = s.next_id();
            s.clients.insert((tab, frame), Client { url: url.to_string(), id: format!("{:08x}-{:04x}-{n:04x}", std::process::id(), tab), scope });
            Some(json!({ "controller": controller }).to_string())
        });
        return out.map_or(Ret::Null, Ret::Str);
    }
    let cmd = arg(0).str();
    // A worker's answer carries the response body.
    if cmd.len() > if worker { 64 << 20 } else { 8 << 20 } {
        return Ret::Throw("DataCloneError: message too large".into());
    }
    with(|s| {
        if s.inbox.len() < 10_000 {
            let origin = if worker { String::new() } else { crate::frames::origin_str(p) };
            s.inbox.push_back(In { slot, frame, worker, origin, cmd: cmd.to_string() });
        }
    });
    crate::net::wake();
    Ret::Undef
}

/// The main thread's part: hosts, script fetches, parked requests.
#[derive(Default)]
struct Main {
    hosts: host::Hosts,
    net: fetch::Net,
}

thread_local!(static MAIN: std::cell::RefCell<Main> = Default::default());

/// App::tick_js.
pub fn tick(app: &mut App) {
    if !enabled() {
        return;
    }
    let dir = app.dir.clone();
    let live: Vec<(usize, u64)> = app.tabs.iter().filter_map(|t| Some((t.arena()?.slot(), t.id))).collect();
    MAIN.with(|m| {
        let Ok(mut m) = m.try_borrow_mut() else { return };
        let m = &mut *m;
        let mut jobs = Vec::new();
        with(|s| {
            s.load(&dir);
            for &(slot, tab) in &live {
                s.tabs.insert(slot, tab);
            }
            while let Some(In { slot, frame, worker, origin, cmd }) = s.inbox.pop_front() {
                let Ok(c) = serde_json::from_str::<Value>(&cmd) else { continue };
                if worker {
                    if let Some(&v) = s.hosts.get(&slot) {
                        s.worker_cmd(v, &c);
                    }
                } else if let Some(&tab) = s.tabs.get(&slot).filter(|&&t| s.origin(End::Client(t, frame)).as_ref() == Some(&origin)) {
                    s.client_cmd(End::Client(tab, frame), &c, &mut jobs);
                }
            }
        });
        m.net.pump(app, &mut m.hosts, jobs);
        with(State::settle);
        m.hosts.tick(app);
        deliver(app);
    });
}

/// Messages to documents. A hibernated tab's wait for it.
fn deliver(app: &mut App) {
    let queue = with(|s| std::mem::take(&mut s.to_client));
    let mut later = Vec::new();
    for (tab, frame, msg) in queue {
        let Some(t) = app.tabs.iter().find(|t| t.id == tab) else {
            with(|s| s.clients.retain(|k, _| k.0 != tab));
            continue;
        };
        let (Some(a), Some(r)) = (t.arena(), t.root()) else {
            later.push((tab, frame, msg));
            continue;
        };
        let top = r as *mut Root;
        let text = arena::outside(|| msg.to_string());
        let found = a.enter(|| {
            let Some(p) = crate::frames::find(top, frame) else { return false };
            // SAFETY: a live document of this tab.
            let doc = unsafe { &mut *p };
            if !doc.js.has_ctx() {
                return false;
            }
            let url = crate::web::page_url(p);
            let url = url.split('#').next().unwrap_or_default();
            // The frame may hold another document by now.
            let same = with(|s| s.clients.get(&(tab, frame)).is_some_and(|c| c.url == url));
            if same {
                js::call(doc.js.ctx as *mut js::Context, "__sarko_sw", 0.0, Some(&text));
                doc.js.dirty = true;
            }
            same
        });
        if !found {
            with(|s| {
                s.clients.remove(&(tab, frame));
            });
        }
    }
    with(|s| s.to_client.extend(later));
}

/// Wall-clock ms at which `tick` has more to do.
pub fn next_due() -> Option<f64> {
    if !enabled() {
        return None;
    }
    let busy = with(|s| !s.inbox.is_empty() || !s.to_worker.is_empty());
    let now = crate::jsdom::now_ms();
    MAIN.with(|m| {
        let m = m.try_borrow().ok()?;
        if busy {
            return Some(now);
        }
        crate::caret::earliest(m.hosts.next_due(), m.net.next_due())
    })
}

/// A tab needs an arena slot: give up a service worker's.
pub fn free_one() -> bool {
    enabled() && MAIN.with(|m| m.try_borrow_mut().is_ok_and(|mut m| m.hosts.drop_one()))
}
