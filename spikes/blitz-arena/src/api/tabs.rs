//! Navigation verbs on `App`, one path for the chrome, devtools, content processes and
//! embedders (`Engine::history_step` / `Engine::stop` forward here).

use crate::engine::App;
use crate::net::CacheMode;

impl App {
    /// Back/forward (history.go(delta) too; 0 reloads): the page kept in the back/forward
    /// cache, else the document from the HTTP cache even if stale (Fetch "force-cache").
    pub fn go(&mut self, i: usize, delta: isize) {
        if delta == 0 {
            return self.reload(i);
        }
        if self.remote_go(i, delta) {
            return;
        }
        let t = &mut self.tabs[i];
        let to = t.hist as isize + delta;
        if to < 0 || to as usize >= t.history.len() {
            return;
        }
        t.hist = to as usize;
        let url = t.url().to_string();
        self.load_mode(i, url, false, None, CacheMode::ForceCache);
    }

    /// F5 / Ctrl+R: the document is revalidated, its sub-resources come from the cache while
    /// fresh (Fetch "no-cache" for the document only, as Chromium does).
    pub fn reload(&mut self, i: usize) {
        let url = self.tabs[i].url().to_string();
        self.load_mode(i, url, false, None, CacheMode::NoCache);
    }

    /// Ctrl+Shift+R / Shift+F5 / Ctrl+F5: everything from the network (Fetch "reload"; the
    /// responses still refresh the cache).
    pub fn reload_hard(&mut self, i: usize) {
        let url = self.tabs[i].url().to_string();
        self.load_mode(i, url, false, None, CacheMode::Reload);
    }

    /// Stop loading: drop the document request (the old page stays) and every pending
    /// sub-resource. ponytail: page fetch()/XHR and scripts already requested still arrive,
    /// and the pending URL stays in history (as Chromium shows it).
    pub fn stop(&mut self, i: usize) {
        let stop = crate::ipc::Msg::Page { op: crate::ipc::page_op::STOP, n: 0.0, text: String::new() };
        if self.remote_with(i, |tabs, j| tabs.send(j, &stop)).is_some() {
            return;
        }
        let id = self.tabs[i].id;
        if let Some(req) = self.tabs[i].doc_req.take() {
            self.doc_reqs.remove(&req);
            self.refresh_title(i);
        }
        self.forget_handlers(id);
        self.chrome_dirty = true;
    }
}
