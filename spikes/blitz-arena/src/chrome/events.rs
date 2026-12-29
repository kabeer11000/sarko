//! The engine's tab events (api/events.rs) applied to the chrome: history, diagnostics, the
//! context menu and find answers of content processes, its own pages and close requests.

use crate::api::TabEvent;
use crate::engine::App;

impl App {
    /// Drain the engine's events. Call every loop turn before rendering (`chrome_tick` does);
    /// selftest pumps that close or navigate tabs call it too.
    pub fn apply_tab_events(&mut self) {
        // Applying one event can queue more (a page of ours loads: history, title).
        loop {
            let events = self.take_tab_events();
            if events.is_empty() {
                return;
            }
            for e in events {
                self.apply_tab_event(e);
            }
        }
    }

    fn apply_tab_event(&mut self, e: TabEvent) {
        let active = self.tabs.get(self.active).map(|t| t.id);
        match e {
            TabEvent::Visited { url, title, .. } => self.shell.profile.visit(&url, &title),
            TabEvent::Title { url, title, .. } => self.shell.profile.title(&url, &title),
            TabEvent::Slept { tab, ms, bytes } => self.shell.note_sleep(tab, ms, bytes),
            TabEvent::Woke { tab, ms } => self.shell.note_wake(tab, ms),
            TabEvent::Selection { tab, text, editable } if active == Some(tab) => {
                (self.shell.ctx_text, self.shell.ctx_editable) = (text, editable);
                self.chrome_dirty = true;
            }
            TabEvent::Found { tab, count, index } if active == Some(tab) => {
                if let Some(f) = self.shell.find.as_mut() {
                    (f.count, f.index) = (count, index);
                    self.chrome_dirty = true;
                }
            }
            TabEvent::Selection { .. } | TabEvent::Found { .. } => {}
            TabEvent::HostPage { tab, url, push } => {
                if let Some(i) = self.tabs.iter().position(|t| t.id == tab) {
                    self.visit(i, url, push);
                }
            }
            TabEvent::CloseRequested { tab } => {
                if let Some(i) = self.tabs.iter().position(|t| t.id == tab) {
                    self.close_tab_remembered(i);
                }
            }
        }
    }
}
