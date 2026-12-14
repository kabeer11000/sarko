//! The engine's policy hooks (src/api/policy.rs) as sarko-host answers them, plus the
//! host-side questions (permissions, HTTP auth, dialogs). Order for every decision:
//!   1. declarative rules (`set_policy`, `set_content_settings`): decided here, no round trip;
//!   2. a Rust embedder's own `api::policy::Policy` (`Shared::user`): a sync callback;
//!   3. the protocol client, only if it subscribed to that question (hello / set_policy
//!      `subscribe`): an event, an answer request, a timeout with a stated default;
//!   4. the default (allow navigations, deny permissions, OS file dialog, cancel auth).
//! Hooks are called outside arenas with tab ids and copied strings; nothing here points into
//! an arena (hibernation invariant 6).

use super::protocol::{Event, SUBSCRIBABLE};
use super::{hooks, Host};
use crate::api::policy::{Nav, Policy};
use crate::net;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Unanswered questions take their default after these.
const NAV_TIMEOUT: Duration = Duration::from_secs(10);
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(30);
const FILE_TIMEOUT: Duration = Duration::from_secs(120);
const AUTH_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Default)]
pub struct Shared {
    /// Questions the client answers.
    pub subscribed: HashSet<String>,
    /// origin ("*" = any) -> permission -> granted.
    pub permissions: BTreeMap<String, BTreeMap<String, bool>>,
    /// URL prefixes page-initiated navigations may not load.
    pub block_navigation: Vec<String>,
    /// Content settings by tab id (0 = profile default).
    pub javascript: HashMap<u64, bool>,
    pub popups: HashMap<u64, bool>,
    /// A Rust embedder's own policy, asked after the rules.
    pub user: Option<Box<dyn Policy>>,
    /// The host itself is loading (navigate/reload/history): not a page decision.
    pub host_nav: bool,
    /// A navigation the client allowed: let it through once.
    approved: Option<(u64, String)>,
    asks: Vec<Ask>,
}

impl Shared {
    fn setting(map: &HashMap<u64, bool>, tab: u64) -> Option<bool> {
        map.get(&tab).or_else(|| map.get(&0)).copied()
    }

    pub fn forget_tab(&mut self, tab: u64) {
        self.javascript.remove(&tab);
        self.popups.remove(&tab);
    }

    fn permission(&mut self, tab: u64, origin: &str, name: &str) -> Option<bool> {
        let rule = [origin, "*"].iter().find_map(|o| self.permissions.get(*o).and_then(|m| m.get(name)).copied());
        rule.or_else(|| self.user.as_mut().and_then(|u| u.permission(tab, origin, name)))
    }
}

/// Raised by a hook, turned into an event by `Host::drain_policy`.
enum Ask {
    Navigate { tab: u64, url: String },
    NewWindow { tab: u64, url: String },
    FileChooser { tab: u64, multiple: bool, tx: Sender<Vec<PathBuf>> },
}

/// A question the client has not answered yet.
pub enum Pending {
    Navigate { tab: u64, url: String, until: Instant },
    File { tx: Sender<Vec<PathBuf>>, until: Instant },
    Auth { tab: u64, ch: net::Challenge, until: Instant },
    /// A page's permission request (answered with the page's own id).
    Permission { tab: u64, id: u64, until: Instant },
}

impl Pending {
    fn until(&self) -> Instant {
        match self {
            Pending::Navigate { until, .. } | Pending::File { until, .. } | Pending::Auth { until, .. } | Pending::Permission { until, .. } => *until,
        }
    }
}

pub struct HostPolicy(pub Arc<Mutex<Shared>>);

impl Policy for HostPolicy {
    fn will_navigate(&mut self, tab: u64, url: &str) -> Nav {
        let mut s = self.0.lock().unwrap();
        if s.approved.as_ref().is_some_and(|(t, u)| *t == tab && u == url) {
            s.approved = None;
            return Nav::Allow;
        }
        if s.host_nav {
            return Nav::Allow;
        }
        if s.block_navigation.iter().any(|p| url.starts_with(p.as_str())) {
            return Nav::Cancel;
        }
        if let Some(n) = s.user.as_mut().map(|u| u.will_navigate(tab, url)).filter(|n| *n != Nav::Allow) {
            return n;
        }
        if s.subscribed.contains("will_navigate") {
            s.asks.push(Ask::Navigate { tab, url: url.to_string() });
            return Nav::Cancel; // re-issued by navigation_decision
        }
        Nav::Allow
    }

    fn new_window(&mut self, opener: u64, url: &str) -> bool {
        let mut s = self.0.lock().unwrap();
        if Shared::setting(&s.popups, opener) != Some(false) {
            s.asks.push(Ask::NewWindow { tab: opener, url: url.to_string() });
        }
        false // the embedder opens views
    }

    fn file_chooser(&mut self, tab: u64, multiple: bool) -> Option<Receiver<Vec<PathBuf>>> {
        let mut s = self.0.lock().unwrap();
        if let Some(rx) = s.user.as_mut().and_then(|u| u.file_chooser(tab, multiple)) {
            return Some(rx);
        }
        if !s.subscribed.contains("file_chooser") {
            return None;
        }
        let (tx, rx) = channel();
        s.asks.push(Ask::FileChooser { tab, multiple, tx });
        Some(rx)
    }

    fn javascript(&mut self, tab: u64) -> bool {
        let mut s = self.0.lock().unwrap();
        Shared::setting(&s.javascript, tab) != Some(false) && s.user.as_mut().is_none_or(|u| u.javascript(tab))
    }
}

impl Host {
    pub(super) fn subscribed(&self, what: &str) -> bool {
        self.policy.lock().unwrap().subscribed.contains(what)
    }

    /// Set the questions the client answers; unknown names are an error.
    pub(super) fn subscribe(&mut self, list: &[String]) -> Result<(), String> {
        if let Some(bad) = list.iter().find(|w| !SUBSCRIBABLE.contains(&w.as_str())) {
            return Err(format!("cannot subscribe to '{bad}' (one of {})", SUBSCRIBABLE.join(", ")));
        }
        self.policy.lock().unwrap().subscribed = list.iter().cloned().collect();
        Ok(())
    }

    fn next_ask(&mut self, p: Pending) -> u64 {
        let id = self.next_exec;
        self.next_exec += 1;
        self.asks.insert(id, p);
        id
    }

    /// Questions raised by the engine's hooks, HTTP auth prompts, and expired questions.
    pub(super) fn drain_policy(&mut self) {
        let asks = std::mem::take(&mut self.policy.lock().unwrap().asks);
        for a in asks {
            match a {
                Ask::Navigate { tab, url } => {
                    let Some(view) = self.view_of(tab) else { continue };
                    let id = self.next_ask(Pending::Navigate { tab, url: url.clone(), until: Instant::now() + NAV_TIMEOUT });
                    self.events.push(Event::WillNavigate { id, view, url });
                }
                Ask::NewWindow { tab, url } => {
                    if let Some(view) = self.view_of(tab) {
                        self.events.push(Event::NavigationRequested { view, url, disposition: "foreground_tab".into() });
                    }
                }
                Ask::FileChooser { tab, multiple, tx } => {
                    let Some(view) = self.view_of(tab) else { continue }; // dropping tx cancels
                    let id = self.next_ask(Pending::File { tx, until: Instant::now() + FILE_TIMEOUT });
                    self.events.push(Event::FileChooser { id, view, multiple });
                }
            }
        }
        while let Some((tab, ch)) = crate::forms::take_auth_prompt() {
            let Some(view) = self.view_of(tab).filter(|_| self.subscribed("auth")) else { continue }; // default: cancel
            let (url, realm, scheme) = (ch.url.clone(), ch.realm.clone(), ch.scheme.clone());
            let id = self.next_ask(Pending::Auth { tab, ch, until: Instant::now() + AUTH_TIMEOUT });
            self.events.push(Event::AuthRequired { id, view, url, realm, scheme });
        }
        let now = Instant::now();
        let expired: Vec<u64> = self.asks.iter().filter(|(_, p)| p.until() <= now).map(|(k, _)| *k).collect();
        for id in expired {
            match self.asks.remove(&id) {
                // Defaults: a navigation goes ahead, a permission is denied, the rest cancel.
                Some(Pending::Navigate { .. }) => {
                    let _ = self.navigation_decision(id, true, None);
                }
                Some(Pending::Permission { tab, id, .. }) => self.settle_permission(tab, id, false, Value::Null),
                _ => {}
            }
        }
    }

    pub(super) fn navigation_decision(&mut self, id: u64, allow: bool, url: Option<String>) -> Result<(), String> {
        let (tab, asked) = match self.asks.remove(&id) {
            Some(Pending::Navigate { tab, url, .. }) => (tab, url),
            Some(p) => {
                self.asks.insert(id, p);
                return Err(format!("question {id} is not a navigation"));
            }
            None => return Err(format!("no navigation {id} is waiting (answered or timed out)")),
        };
        let Some(i) = self.eng.tab_index(tab).filter(|_| allow) else { return Ok(()) };
        let url = url.unwrap_or(asked);
        self.policy.lock().unwrap().approved = Some((tab, url.clone()));
        self.eng.app.load(i, url, true);
        Ok(())
    }

    pub(super) fn file_chooser_reply(&mut self, id: u64, paths: Vec<String>) -> Result<(), String> {
        match self.asks.remove(&id) {
            Some(Pending::File { tx, .. }) => {
                let _ = tx.send(paths.into_iter().map(PathBuf::from).collect());
                Ok(())
            }
            Some(p) => {
                self.asks.insert(id, p);
                Err(format!("question {id} is not a file chooser"))
            }
            None => Err(format!("no file chooser {id} is waiting")),
        }
    }

    pub(super) fn auth_reply(&mut self, id: u64, user: Option<String>, password: Option<String>) -> Result<(), String> {
        match self.asks.remove(&id) {
            Some(Pending::Auth { tab, ch, .. }) => {
                if let Some(user) = user {
                    crate::forms::answer_auth(&mut self.eng.app, tab, &ch, &user, password.as_deref().unwrap_or(""));
                }
                Ok(())
            }
            Some(p) => {
                self.asks.insert(id, p);
                Err(format!("question {id} is not an auth challenge"))
            }
            None => Err(format!("no auth challenge {id} is waiting")),
        }
    }

    /// A page asked for a permission (bootstrap 'p'): rules, Rust policy, client, default deny.
    pub(super) fn permission_request(&mut self, tab: u64, view: String, id: u64, name: String, origin: String) {
        let decided = self.policy.lock().unwrap().permission(tab, &origin, &name);
        match decided {
            Some(granted) => self.settle_permission(tab, id, granted, Value::Null),
            None if self.subscribed("permission_request") => {
                self.next_ask(Pending::Permission { tab, id, until: Instant::now() + PERMISSION_TIMEOUT });
                self.events.push(Event::PermissionRequest { view, id, permission: name, origin });
            }
            None => self.settle_permission(tab, id, false, Value::Null),
        }
    }

    /// Answer the page's permission promise `id` (and forget its timeout).
    pub(super) fn settle_permission(&mut self, tab: u64, id: u64, granted: bool, data: Value) {
        self.asks.retain(|_, p| !matches!(p, Pending::Permission { tab: t, id: x, .. } if *t == tab && *x == id));
        if let Some(i) = self.eng.tab_index(tab) {
            self.deliver(i, "settle", json!([id, true, { "granted": granted, "data": data }]));
        }
    }

    /// Dialog answers and languages reach pages through the bootstrap (hooks.rs); live
    /// pages get the new values at once.
    pub(super) fn push_page_settings(&mut self) {
        for i in 0..self.eng.app.tabs.len() {
            if matches!(self.eng.app.tabs[i].state, crate::engine::State::Live(_)) {
                let p = hooks::page_settings(self.eng.app.tabs[i].id);
                self.deliver(i, "settings", p);
            }
        }
    }
}
