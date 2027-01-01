//! View source (Ctrl+U, `sarko://source?tab=N`) and Save page (Ctrl+S). Both serialize the
//! tab's current document, after scripts ran: the response bytes are not kept.
//! ponytail: the original source needs the body kept per document or an HTTP cache lookup.
//! A tab in its own process is asked for its document and both run when it answers.

use super::Browser;
use std::path::Path;

/// A file name for a saved page: the title without the characters file systems reject.
fn file_name(title: &str) -> String {
    let clean: String = title.chars().map(|c| if c.is_control() || "<>:\"/\\|?*;".contains(c) { ' ' } else { c }).take(80).collect();
    let clean = clean.trim().trim_matches('.').trim();
    format!("{}.html", if clean.is_empty() { "page" } else { clean })
}

impl Browser {
    pub(super) fn view_source(&mut self) {
        if self.app.ask_source(None) {
            return;
        }
        self.open_source(self.app.active);
    }

    /// Open the source page of tab `i`.
    pub(crate) fn open_source(&mut self, i: usize) {
        let Some(t) = self.app.tab_info(i) else { return };
        if !t.url.starts_with("sarko:") {
            let url = format!("sarko://source?tab={}", t.id);
            self.open_tab_url(&url);
        }
    }

    /// Write the active page into `dir` and list it with the downloads.
    pub fn save_page(&mut self, dir: &Path) {
        if !self.app.ask_source(Some(dir.to_path_buf())) {
            self.save_tab(self.app.active, dir);
        }
    }

    pub(crate) fn save_tab(&mut self, i: usize, dir: &Path) {
        let Some(mut html) = self.app.page_html(i) else { return };
        let Some(t) = self.app.tab_info(i) else { return };
        if t.url.starts_with("sarko:") {
            return;
        }
        // Relative links and images keep pointing at the site.
        if t.url.starts_with("http") {
            let base = format!("<head><base href=\"{}\">", t.url.replace('&', "&amp;").replace('"', "&quot;"));
            html = html.replacen("<head>", &base, 1);
        }
        let head = crate::net::Head {
            url: t.url.to_string(),
            status: 200,
            content_type: "text/html".into(),
            disposition: Some(format!("attachment; filename=\"{}\"", file_name(t.title))),
            length: Some(html.len() as u64),
        };
        self.app.set_status(match crate::api::downloads::save_download(dir, &head, &mut html.as_bytes()) {
            Ok(p) => format!("saved {}", p.display()),
            Err(e) => format!("could not save the page: {e}"),
        });
        self.app.invalidate_chrome();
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
