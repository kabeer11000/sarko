//! Read-only questions about a tab's document (HTML, icon link, selection) and find in page,
//! for the chrome and for content processes. Each runs inside the tab's arena and returns
//! system-heap copies.

use crate::engine::{App, Root, Tab, outside_copy};
use blitz_dom::{BaseDocument, NodeId, local_name};

/// The document of a live tab as HTML.
pub fn html(tab: &Tab) -> Option<String> {
    let (a, r) = (tab.arena()?, tab.root()?);
    a.enter(|| r.doc.try_root_element().map(|e| outside_copy(&format!("<!DOCTYPE html>\n{}\n", e.outer_html()))))
}

/// The icon the document names (`<link rel=icon>`), resolved. Call inside its arena.
pub fn icon_link(doc: &BaseDocument) -> Option<String> {
    for sel in ["link[rel~=icon][type='image/svg+xml']", "link[rel~=icon]", "link[rel='shortcut icon']", "link[rel~=apple-touch-icon]"] {
        let found = doc.query_selector(sel).ok().flatten().and_then(|n| doc.get_node(n));
        if let Some(href) = found.and_then(|n| n.attr(local_name!("href"))) {
            return doc.url().join(href).ok().map(|u| outside_copy(u.as_str()));
        }
    }
    None
}

/// (inline root, byte start, byte end) of every match, in document order. ASCII case folding
/// keeps byte offsets valid in the original text.
fn matches(doc: &BaseDocument, query: &str) -> Vec<(NodeId, usize, usize)> {
    let q = query.to_ascii_lowercase();
    let mut out = Vec::new();
    if q.is_empty() {
        return out;
    }
    let mut stack = vec![doc.root_node().id];
    while let Some(id) = stack.pop() {
        let Some(node) = doc.get_node(id) else { continue };
        if let Some(text) = node.element_data().and_then(|e| e.inline_layout_data.as_ref()).map(|l| &l.text) {
            let hay = text.to_ascii_lowercase();
            let mut at = 0;
            while let Some(k) = hay[at..].find(&q) {
                out.push((id, at + k, at + k + q.len()));
                at += k + q.len();
            }
        }
        stack.extend(node.children.iter().rev());
    }
    out
}

/// Select match `index + step` of `query` (step 0: `index`, for a new or edited query) and
/// scroll it into view. Returns (matches, current). Call inside the document's arena.
pub(crate) fn find_in(doc: &mut BaseDocument, scroll: &mut f64, query: &str, index: usize, step: isize) -> (usize, usize) {
    let m = matches(doc, query);
    if m.is_empty() {
        doc.clear_text_selection();
        return (0, 0);
    }
    let n = m.len() as isize;
    let i = if step == 0 { index.min(m.len() - 1) } else { (index as isize + step).rem_euclid(n) as usize };
    let (node, a, b) = m[i];
    doc.set_text_selection(node, a, node, b);
    // Bring the match's block into view: a third down the viewport.
    if let Some(n) = doc.get_node(node) {
        let y = n.absolute_position(0.0, 0.0).y as f64;
        let vh = doc.viewport().logical_size().1 as f64;
        let height = doc.try_root_element().map_or(0.0, |r| r.final_layout().size.height as f64);
        if y < *scroll || y + 20.0 > *scroll + vh {
            *scroll = (y - vh / 3.0).clamp(0.0, (height - vh).max(0.0));
        }
    }
    (m.len(), i)
}

impl App {
    /// Run `f` on tab `i`'s document and scroll position inside its arena.
    /// Tab `i`'s document as HTML: from its arena, or as its process last sent it.
    pub fn page_html(&self, i: usize) -> Option<String> {
        html(&self.tabs[i]).or_else(|| self.remote_tab(i)?.source.clone())
    }

    pub(crate) fn with_doc<R>(&mut self, i: usize, f: impl FnOnce(&mut BaseDocument, &mut f64) -> R) -> Option<R> {
        let tab = &self.tabs[i];
        let (a, r) = (tab.arena()?, tab.root()?);
        let p = r as *mut Root;
        // SAFETY: the tab's root lives in its arena, which stays mapped while the tab is live;
        // nothing else touches the document during this call.
        Some(a.enter(|| {
            let root = unsafe { &mut *p };
            f(&mut root.doc, &mut root.scroll)
        }))
    }

    /// Find in tab `i`'s page (case-insensitive): `find_in`, after laying out a document no
    /// paint has reached yet. (0, 0) without a live document.
    pub fn find(&mut self, i: usize, query: &str, index: usize, step: isize) -> (usize, usize) {
        let id = self.tabs[i].id;
        let found = self.with_doc(i, |doc, scroll| {
            crate::anim::resolve(id, doc);
            find_in(doc, scroll, query, index, step)
        });
        self.content_dirty = true;
        self.chrome_dirty = true;
        found.unwrap_or((0, 0))
    }

    /// Drop the selection `find` left in tab `i`.
    pub fn find_clear(&mut self, i: usize) {
        self.with_doc(i, |doc, _| doc.clear_text_selection());
        self.content_dirty = true;
        self.chrome_dirty = true;
    }

    /// The active page's selected text, and whether its focus takes text.
    pub fn selection(&self) -> (String, bool) {
        let t = &self.tabs[self.active];
        let text = match (t.arena(), t.root()) {
            (Some(a), Some(r)) => a.enter(|| r.doc.get_selected_text().map(|s| outside_copy(&s))).unwrap_or_default(),
            _ => String::new(),
        };
        let editable = self.editable_focus() || matches!((t.arena(), t.root()), (Some(a), Some(r)) if a.enter(|| r.doc.caret.is_some()));
        (text, editable)
    }
}
