//! View source (Ctrl+U, `sarko://source?tab=N`) and Save page (Ctrl+S). Both serialize the
//! tab's current document, after scripts ran: the response bytes are not kept.
//! ponytail: the original source needs the body kept per document or an HTTP cache lookup.
//! A tab in its own process is asked for its document and both run when it answers.

use crate::engine::{App, Tab, outside_copy};
use std::path::Path;

/// The document of a live tab as HTML, on the system heap.
pub fn document_html(tab: &Tab) -> Option<String> {
    let (a, r) = (tab.arena()?, tab.root()?);
    a.enter(|| r.doc.try_root_element().map(|e| outside_copy(&format!("<!DOCTYPE html>\n{}\n", e.outer_html()))))
}

/// A file name for a saved page: the title without the characters file systems reject.
fn file_name(title: &str) -> String {
    let clean: String = title.chars().map(|c| if c.is_control() || "<>:\"/\\|?*;".contains(c) { ' ' } else { c }).take(80).collect();
    let clean = clean.trim().trim_matches('.').trim();
    format!("{}.html", if clean.is_empty() { "page" } else { clean })
}

impl App {
    /// Tab `i`'s document: from its arena, or as its process last sent it.
    pub(super) fn html_of(&self, i: usize) -> Option<String> {
        document_html(&self.tabs[i]).or_else(|| self.remote_tab(i)?.source.clone())
    }

    pub(super) fn view_source(&mut self) {
        if self.ask_source(None) {
            return;
        }
        self.open_source(self.active);
    }

    /// Open the source page of tab `i`.
    pub(crate) fn open_source(&mut self, i: usize) {
        let t = &self.tabs[i];
        if !t.url().starts_with("sarko:") {
            let url = format!("sarko://source?tab={}", t.id);
            self.new_tab(&url);
        }
    }

    /// Write the active page into `dir` and list it with the downloads.
    pub fn save_page(&mut self, dir: &Path) {
        if !self.ask_source(Some(dir.to_path_buf())) {
            self.save_tab(self.active, dir);
        }
    }

    pub(crate) fn save_tab(&mut self, i: usize, dir: &Path) {
        let Some(mut html) = self.html_of(i) else { return };
        let t = &self.tabs[i];
        if t.url().starts_with("sarko:") {
            return;
        }
        // Relative links and images keep pointing at the site.
        if t.url().starts_with("http") {
            let base = format!("<head><base href=\"{}\">", t.url().replace('&', "&amp;").replace('"', "&quot;"));
            html = html.replacen("<head>", &base, 1);
        }
        let head = crate::net::Head {
            url: t.url().to_string(),
            status: 200,
            content_type: "text/html".into(),
            disposition: Some(format!("attachment; filename=\"{}\"", file_name(&t.title))),
            length: Some(html.len() as u64),
        };
        self.status = match crate::forms::save_download(dir, &head, &mut html.as_bytes()) {
            Ok(p) => format!("saved {}", p.display()),
            Err(e) => format!("could not save the page: {e}"),
        };
        self.chrome_dirty = true;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn file_names_are_safe() {
        assert_eq!(super::file_name("a/b: c?"), "a b  c.html");
        assert_eq!(super::file_name("..\\.."), "page.html");
    }
}
