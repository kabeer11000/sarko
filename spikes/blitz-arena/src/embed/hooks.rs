//! Engine-facing hooks of the embedding host. engine.rs and jsdom.rs call these at a few
//! points (listed in tasks/embed.md); they do nothing until a `Host` calls `enable`.
//!
//! Page -> host messages travel on the console channel: bootstrap.js captures the prelude's
//! native console sink before any page script runs and tags host messages with a per-host
//! nonce. `on_log` diverts those and queues everything else as console output, so the host
//! drains one queue (`take`) for console messages, page errors, IPC, permission requests and
//! executeJavaScript results.

use crate::arena;
use crate::engine::Root;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Per-tab page configuration (set by the host, read when a JS context is created).
#[derive(Clone, Default)]
pub struct PageCfg {
    /// Runs in the page's context after the prelude and before page scripts.
    pub preload: Option<String>,
    /// The embedder vouches for this view: preload + IPC bridge on any origin.
    pub trusted: bool,
    pub user_agent: Option<String>,
    /// navigator.languages override (content setting).
    pub languages: Option<Vec<String>>,
}

pub enum PageMsg {
    /// Console output (level 0 log, 1 warn, 2 error).
    Console { level: i32, text: String },
    /// An uncaught exception or rejected promise.
    Error(String),
    /// Bootstrap channel message: kind letter and JSON payload.
    Channel { kind: char, payload: String },
}

struct State {
    /// Root pointer of each live document -> tab id.
    roots: HashMap<usize, u64>,
    /// Document generation per tab (bumped on every new document).
    docs: HashMap<u64, u64>,
    cfg: HashMap<u64, PageCfg>,
    /// Custom protocol schemes: count as local origins (preload allowed).
    schemes: Vec<String>,
    profile_ua: Option<String>,
    profile_languages: Option<Vec<String>>,
    /// confirm() / prompt() answers (set_policy).
    confirm: bool,
    prompt: Option<String>,
    nonce: String,
    out: Vec<(u64, PageMsg)>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Run `f` on the hook state, allocating on the system heap. None until enabled.
fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    arena::outside(|| STATE.lock().unwrap().as_mut().map(f))
}

/// An embedder is attached (sarko-host).
pub fn active() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn enable(nonce: String) {
    *STATE.lock().unwrap() = Some(State { roots: HashMap::new(), docs: HashMap::new(), cfg: HashMap::new(), schemes: Vec::new(), profile_ua: None, profile_languages: None, confirm: false, prompt: None, nonce, out: Vec::new() });
    ENABLED.store(true, Ordering::Relaxed);
}

pub fn set_cfg(tab: u64, f: impl FnOnce(&mut PageCfg)) {
    with(|s| f(s.cfg.entry(tab).or_default()));
}

pub fn cfg(tab: u64) -> PageCfg {
    with(|s| s.cfg.get(&tab).cloned()).flatten().unwrap_or_default()
}

pub fn forget_tab(tab: u64) {
    with(|s| {
        s.cfg.remove(&tab);
        s.docs.remove(&tab);
        s.roots.retain(|_, t| *t != tab);
        s.out.retain(|(t, _)| *t != tab);
    });
}

pub fn set_schemes(schemes: Vec<String>) {
    with(|s| s.schemes = schemes);
}

pub fn set_profile_ua(ua: Option<String>) {
    with(|s| s.profile_ua = ua);
}

pub fn set_profile_languages(l: Option<Vec<String>>) {
    with(|s| s.profile_languages = l);
}

pub fn set_dialogs(confirm: Option<bool>, prompt: Option<String>) {
    with(|s| {
        if let Some(c) = confirm {
            s.confirm = c;
        }
        if prompt.is_some() {
            s.prompt = prompt;
        }
    });
}

/// What the bootstrap needs besides nonce/allowed/ua: dialog answers and languages.
pub fn page_settings(tab: u64) -> serde_json::Value {
    with(|s| {
        let langs = s.cfg.get(&tab).and_then(|c| c.languages.clone()).or_else(|| s.profile_languages.clone());
        serde_json::json!({ "confirm": s.confirm, "prompt": s.prompt, "languages": langs })
    })
    .unwrap_or_default()
}

/// A document revived from a snapshot an earlier host wrote: register it with the page
/// channel (its JS context already ran the bootstrap with this profile's nonce).
pub fn adopt(tab: u64, p: *mut Root) {
    with(|s| {
        s.roots.retain(|_, t| *t != tab);
        s.roots.insert(p as usize, tab);
        s.docs.entry(tab).or_insert(1);
    });
}

/// Generation of the tab's current document (changes on every navigation).
pub fn doc_gen(tab: u64) -> u64 {
    with(|s| s.docs.get(&tab).copied()).flatten().unwrap_or(0)
}

pub fn take() -> Vec<(u64, PageMsg)> {
    with(|s| std::mem::take(&mut s.out)).unwrap_or_default()
}

/// May a document at `url` in a view with `cfg` use the preload and the IPC bridge?
/// Trusted views always; otherwise only local origins (file:, about:, custom schemes).
// ponytail: the preload shares the page's JS context (no isolated world yet), so a remote
// page could reach whatever the preload exposes; hence the gate.
pub fn allowed(tab: u64, url: &str) -> bool {
    let scheme = url.split(':').next().unwrap_or("").to_ascii_lowercase();
    with(|s| s.cfg.get(&tab).is_some_and(|c| c.trusted) || scheme == "file" || scheme == "about" || s.schemes.contains(&scheme)).unwrap_or(false)
}

// ---------------------------------------------------------------------------------------
// Called by the engine.

/// engine.rs `document_arrived`, inside the new document's arena, before page scripts run.
pub fn document_created(tab: u64, p: *mut Root) {
    let Some(wants_ctx) = with(|s| {
        s.roots.retain(|_, t| *t != tab);
        s.roots.insert(p as usize, tab);
        *s.docs.entry(tab).or_default() += 1;
        s.cfg.get(&tab).is_some_and(|c| c.preload.is_some() || c.user_agent.is_some()) || s.profile_ua.is_some()
    }) else {
        return;
    };
    // A preload (or UA override) must be in place even if the page has no scripts.
    if wants_ctx {
        crate::jsdom::ensure_ctx(p);
    }
}

/// jsdom.rs `ensure_ctx`, right after prelude.js and platform.js ran in a new JS context.
pub fn context_created(p: *mut Root, ctx: *mut crate::js::Context) {
    let url = unsafe { &*p }.doc.url().to_string();
    let Some(Some((tab, nonce, cfg, ua))) = with(|s| {
        let tab = *s.roots.get(&(p as usize))?;
        let cfg = s.cfg.get(&tab).cloned().unwrap_or_default();
        let ua = cfg.user_agent.clone().or_else(|| s.profile_ua.clone());
        Some((tab, s.nonce.clone(), cfg, ua))
    }) else {
        return;
    };
    let ok = allowed(tab, &url);
    let ua = serde_json::to_string(&ua).unwrap_or_else(|_| "null".into());
    let settings = page_settings(tab);
    let boot = format!("({})({:?}, {ok}, {ua}, {settings});", boot_js!("embed/bootstrap.js").trim_end().trim_end_matches(';'), nonce);
    crate::js::eval(ctx, &boot, "sarko:embed");
    if let (true, Some(pre)) = (ok, cfg.preload.as_deref()) {
        // CommonJS-style wrapper, as Electron runs preloads: `require('electron')` works.
        crate::js::eval(ctx, &format!("(function (require, module, exports) {{\n{pre}\n}})(__sarko_embed('require'), {{ exports: {{}} }}, {{}});"), "sarko:preload");
    }
}

/// jsdom.rs `log`: every console message and uncaught error of a page. True = the message
/// was for the host (bootstrap channel) and must not be logged.
pub fn on_log(host: *mut c_void, level: i32, msg: &str) -> bool {
    with(|s| {
        let Some(&tab) = s.roots.get(&(host as usize)) else { return false };
        let channel = msg.strip_prefix('\u{1}').and_then(|m| m.strip_prefix(s.nonce.as_str()));
        let (internal, m) = match channel {
            Some(rest) => {
                let mut c = rest.chars();
                let kind = c.next().unwrap_or(' ');
                (true, PageMsg::Channel { kind, payload: c.as_str().to_string() })
            }
            None if level >= 2 => (false, PageMsg::Error(msg.chars().take(4000).collect())),
            None => (false, PageMsg::Console { level, text: msg.chars().take(4000).collect() }),
        };
        // ponytail: unbounded until the host drains it (every loop turn); cap if a page
        // can log faster than the host loop runs.
        s.out.push((tab, m));
        internal
    })
    .unwrap_or(false)
}
