//! Find in page (Ctrl+F): the bar's state. The search is doc_query.rs: the current match
//! becomes the document's text selection (Blitz paints it) and is scrolled into view.
//! ponytail: only the current match is highlighted; highlighting every match needs a paint hook (tasks/chrome-ui.md).

use crate::doc_query;
use crate::engine::App;
use crate::ipc::{page_op, Msg};

#[derive(Default, Clone)]
pub struct Find {
    pub query: String,
    /// Matches found by the last search, and the current one.
    pub count: usize,
    pub index: usize,
    /// Typing goes to the find field.
    pub focused: bool,
    /// The address the count belongs to; None once the page started loading again.
    url: Option<String>,
}

impl App {
    /// Open the find bar (or focus it again).
    pub fn find_open(&mut self) {
        let f = self.shell.find.get_or_insert_with(Find::default);
        f.focused = true;
        self.chrome_dirty = true;
    }

    pub fn find_close(&mut self) {
        if self.shell.find.take().is_some() {
            self.remote_input(|| Msg::Page { op: page_op::FIND_CLOSE, n: 0.0, text: String::new() });
            self.find_clear(self.active);
        }
    }

    /// After a navigation or reload, count the matches of the new document (without moving
    /// its scroll position).
    pub(super) fn find_follow(&mut self) {
        let busy = self.busy(self.active);
        let url = self.tabs[self.active].url();
        let Some(f) = &mut self.shell.find else { return };
        if busy {
            f.url = None;
        } else if f.url.as_deref() != Some(url) {
            f.url = Some(url.to_string());
            f.index = 0;
            let id = self.tabs[self.active].id;
            // The new document may not have been laid out by a paint yet.
            self.with_doc(self.active, |doc, _| crate::anim::resolve(id, doc));
            let scroll = self.tabs[self.active].root().map(|r| r.scroll);
            self.find_step(0);
            if let (Some(r), Some(s)) = (self.tabs[self.active].root(), scroll) {
                r.scroll = s;
            }
        }
    }

    /// Search again and select match `index + step` (0: re-run for an edited query).
    pub fn find_step(&mut self, step: isize) {
        let Some(f) = self.shell.find.clone() else { return };
        // A tab in its own process searches there; the count comes back as `Found`.
        if self.remote_input(|| Msg::Page { op: page_op::FIND, n: step as f32, text: f.query.clone() }) {
            self.chrome_dirty = true;
            return;
        }
        let (count, index) = self.with_doc(self.active, |doc, scroll| doc_query::find_in(doc, scroll, &f.query, f.index, step)).unwrap_or((0, 0));
        if let Some(f) = &mut self.shell.find {
            (f.count, f.index) = (count, index);
        }
        self.content_dirty = true;
        self.chrome_dirty = true;
    }
}
