//! Waking the event loop from any thread.

use super::Fetcher;
use std::sync::{Arc, Mutex};

/// The event loop's wake-up (`Fetcher::set_waker`), for threads that queue their events
/// elsewhere (web/mod.rs `post`). System heap; holds no arena memory.
static WAKER: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

pub fn has_waker() -> bool {
    WAKER.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Wake the event loop, if it installed a waker. From any thread, also from page code: what a
/// waker allocates (a channel's block) outlives the tab, so it runs outside the arena.
pub fn wake() {
    crate::arena::outside(|| {
        let w = WAKER.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(w) = w {
            w();
        }
    });
}

impl Fetcher {
    /// Install (or remove) the function called whenever a result is ready to `poll`, or an event
    /// of a socket or worker is queued (`wake`).
    pub fn set_waker(&mut self, w: Option<Arc<dyn Fn() + Send + Sync>>) {
        *WAKER.lock().unwrap_or_else(|e| e.into_inner()) = w.clone();
        self.waker = w;
    }
}
