//! What the engine tells its host about tabs. A queue, not callbacks: a callback could
//! re-enter the engine mid-load or run inside an arena. Off (`None`) until `App::listen`, so
//! hosts that never drain it do not grow it. Events carry the stable tab id.
//!
//! Hibernation invariant: the queue and its strings are on the system heap (`push`).

use crate::arena;
use crate::engine::App;

#[derive(Clone, Debug, PartialEq)]
pub enum TabEvent {
    /// A document loaded (history).
    Visited { tab: u64, url: String, title: String },
    Title { tab: u64, url: String, title: String },
    Slept { tab: u64, ms: f64, bytes: usize },
    Woke { tab: u64, ms: f64 },
    /// A content process's answer about its selection (context menu).
    Selection { tab: u64, text: String, editable: bool },
    /// A content process's answer to a find.
    Found { tab: u64, count: usize, index: usize },
    /// The host's own page (`sarko:`) is to be shown: answer with `App::load_html`.
    HostPage { tab: u64, url: String, push: bool },
    /// A page or DevTools asked to close the tab.
    CloseRequested { tab: u64 },
    /// The document asked of a content process (view source, save page) has arrived;
    /// `save`: the folder to save into, None to view.
    Source { tab: u64, save: Option<std::path::PathBuf> },
}

/// Queue `f()` if somebody listens. `f` runs on the system heap: clone strings inside it.
pub(crate) fn push(events: &mut Option<Vec<TabEvent>>, f: impl FnOnce() -> TabEvent) {
    if let Some(q) = events {
        arena::outside(|| q.push(f()));
    }
}

impl App {
    /// Start queueing tab events. The host must drain them every loop turn, before rendering.
    pub fn listen(&mut self) {
        self.events.get_or_insert_with(Vec::new);
    }

    pub fn take_tab_events(&mut self) -> Vec<TabEvent> {
        self.events.as_mut().map(std::mem::take).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_pushed_inside_an_arena_outlives_it() {
        let a = arena::Arena::create().unwrap();
        let mut q = Some(Vec::new());
        a.enter(|| push(&mut q, || TabEvent::Title { tab: 1, url: "u".to_string(), title: "t".to_string() }));
        drop(a);
        assert_eq!(q.unwrap(), [TabEvent::Title { tab: 1, url: "u".into(), title: "t".into() }]);
    }
}
