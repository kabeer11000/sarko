//! Find in page (Ctrl+F): the bar's state. The search is doc_query.rs: the current match
//! becomes the document's text selection (Blitz paints it) and is scrolled into view.
//! ponytail: only the current match is highlighted; highlighting every match needs a paint hook (tasks/chrome-ui.md).

use super::Browser;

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

impl Browser {
    /// Open the find bar (or focus it again).
    pub fn find_open(&mut self) {
        let f = self.shell.find.get_or_insert_with(Find::default);
        f.focused = true;
        self.app.invalidate_chrome();
    }

    pub fn find_close(&mut self) {
        if self.shell.find.take().is_some() {
            self.app.find_close();
        }
    }

    /// After a navigation or reload, count the matches of the new document (without moving
    /// its scroll position).
    pub(super) fn find_follow(&mut self) {
        let busy = self.busy(self.app.active);
        let Some(f) = self.shell.find.as_ref() else { return };
        let url = self.app.active_tab().url;
        let url = (!busy && f.url.as_deref() != Some(url)).then(|| url.to_string());
        let Some(f) = &mut self.shell.find else { return };
        if busy {
            f.url = None;
        } else if url.is_some() {
            f.url = url;
            f.index = 0;
            let scroll = self.app.scroll_pos(self.app.active);
            self.find_step(0);
            self.app.restore_scroll(self.app.active, scroll);
        }
    }

    /// Search again and select match `index + step` (0: re-run for an edited query).
    pub fn find_step(&mut self, step: isize) {
        let Some(f) = self.shell.find.clone() else { return };
        // None: a tab in its own process searches there; the count comes back as `Found`.
        if let (Some(found), Some(f)) = (self.app.find_in_page(&f.query, f.index, step), &mut self.shell.find) {
            (f.count, f.index) = found;
        }
        self.app.invalidate_chrome();
    }
}
