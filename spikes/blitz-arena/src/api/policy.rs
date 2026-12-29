//! Policy hooks: decisions the engine leaves to whoever embeds it (tasks/embedding-api-plan.md
//! section 3). Every hook has a default that is the browser's behaviour, so a process that
//! installs nothing (browser, bench, content process) behaves as before.
//!
//! An embedder overrides hooks with `install(Box<dyn Policy>)`: a sync callback for in-process
//! Rust embedders. sarko-host installs one (embed/policy.rs) that applies declarative rules
//! first, then a Rust embedder's own policy, then asks the protocol client only for the hooks
//! it subscribed to (async, with a timeout and a stated default).
//!
//! Hibernation invariants: the policy lives on the system heap; hooks are called outside every
//! arena with system-heap arguments (tab ids and copied strings), so a policy can never capture
//! arena pointers.

use crate::arena;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::Mutex;

/// Outcome of `will_navigate`.
#[derive(Clone, Debug, PartialEq)]
pub enum Nav {
    Allow,
    Cancel,
    Redirect(String),
}

/// What the engine asks. Called on the engine thread, outside any arena; implementations must
/// not call back into the engine (the policy lock is held).
pub trait Policy: Send {
    /// Tab `tab` is about to load `url` as a new document (fragment and history-state changes
    /// within a document are not asked). Default: allow.
    fn will_navigate(&mut self, _tab: u64, _url: &str) -> Nav {
        Nav::Allow
    }
    /// A page asked for a new window (a form or link with a target, window.open from forms).
    /// true: the engine opens a tab itself (the browser). false: the embedder was told and
    /// opens one if it wants. Default: true.
    fn new_window(&mut self, _opener: u64, _url: &str) -> bool {
        true
    }
    /// `<input type=file>`: Some(receiver of the chosen paths, empty = cancelled) when the
    /// embedder picks; None shows the OS dialog. Default: None.
    fn file_chooser(&mut self, _tab: u64, _multiple: bool) -> Option<Receiver<Vec<PathBuf>>> {
        None
    }
    /// A page asks for a permission (notifications, geolocation, camera, microphone...).
    /// Some(granted) decides; None leaves it to the embedder's other means (default: deny).
    fn permission(&mut self, _tab: u64, _origin: &str, _name: &str) -> Option<bool> {
        None
    }
    /// The HTML of a failed load's page. Must not call the engine; None: the engine's plain
    /// page. Default: None.
    fn error_page(&mut self, _tab: u64, _url: &str, _error: &str) -> Option<String> {
        None
    }
    /// May tab `tab` run scripts (content setting)? Asked when a document arrives. Default: true.
    fn javascript(&mut self, _tab: u64) -> bool {
        true
    }
}

static POLICY: Mutex<Option<Box<dyn Policy>>> = Mutex::new(None);

/// Install (or with None remove) the process's policy.
pub fn install(p: Option<Box<dyn Policy>>) {
    let old = arena::outside(|| std::mem::replace(&mut *POLICY.lock().unwrap(), p));
    drop(old);
}

/// Run `f` on the installed policy, or return `default`. Always on the system heap.
fn ask<R>(default: R, f: impl FnOnce(&mut dyn Policy) -> R) -> R {
    arena::outside(|| match POLICY.lock() {
        Ok(mut g) => match g.as_mut() {
            Some(p) => f(p.as_mut()),
            None => default,
        },
        Err(_) => default,
    })
}

pub fn will_navigate(tab: u64, url: &str) -> Nav {
    ask(Nav::Allow, |p| p.will_navigate(tab, url))
}

pub fn new_window(opener: u64, url: &str) -> bool {
    ask(true, |p| p.new_window(opener, url))
}

pub fn file_chooser(tab: u64, multiple: bool) -> Option<Receiver<Vec<PathBuf>>> {
    ask(None, |p| p.file_chooser(tab, multiple))
}

pub fn permission(tab: u64, origin: &str, name: &str) -> Option<bool> {
    ask(None, |p| p.permission(tab, origin, name))
}

pub fn error_page(tab: u64, url: &str, error: &str) -> Option<String> {
    ask(None, |p| p.error_page(tab, url, error))
}

pub fn javascript(tab: u64) -> bool {
    ask(true, |p| p.javascript(tab))
}
