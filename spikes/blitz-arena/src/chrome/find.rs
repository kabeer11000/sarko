//! Find in page (Ctrl+F): case-insensitive search over the text of every inline formatting
//! context of the active document. The current match becomes the document's text selection
//! (Blitz paints it) and is scrolled into view. ponytail: only the current match is
//! highlighted; highlighting every match needs a paint hook (tasks/chrome-ui.md).

use crate::engine::{App, Root};
use blitz_dom::{BaseDocument, NodeId};

#[derive(Default, Clone)]
pub struct Find {
    pub query: String,
    /// Matches found by the last search, and the current one.
    pub count: usize,
    pub index: usize,
    /// Typing goes to the find field.
    pub focused: bool,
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

impl App {
    /// Open the find bar (or focus it again).
    pub fn find_open(&mut self) {
        let f = self.shell.find.get_or_insert_with(Find::default);
        f.focused = true;
        self.chrome_dirty = true;
    }

    pub fn find_close(&mut self) {
        if self.shell.find.take().is_some() {
            self.with_root(|doc, _| doc.clear_text_selection());
            self.content_dirty = true;
            self.chrome_dirty = true;
        }
    }

    /// Search again and select match `index + step` (0: re-run for an edited query).
    pub fn find_step(&mut self, step: isize) {
        let Some(f) = self.shell.find.clone() else { return };
        let (count, index) = self
            .with_root(|doc, scroll| {
                let m = matches(doc, &f.query);
                if m.is_empty() {
                    doc.clear_text_selection();
                    return (0, 0);
                }
                let n = m.len() as isize;
                let i = if step == 0 { f.index.min(m.len() - 1) } else { (f.index as isize + step).rem_euclid(n) as usize };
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
            })
            .unwrap_or((0, 0));
        if let Some(f) = &mut self.shell.find {
            (f.count, f.index) = (count, index);
        }
        self.content_dirty = true;
        self.chrome_dirty = true;
    }

    /// Run `f` on the active tab's document inside its arena.
    fn with_root<R>(&mut self, f: impl FnOnce(&mut BaseDocument, &mut f64) -> R) -> Option<R> {
        let tab = &self.tabs[self.active];
        let (a, r) = (tab.arena()?, tab.root()?);
        let p = r as *mut Root;
        // SAFETY: the tab's root lives in its arena, which stays mapped while the tab is live;
        // nothing else touches the document during this call.
        Some(a.enter(|| {
            let root = unsafe { &mut *p };
            f(&mut root.doc, &mut root.scroll)
        }))
    }
}
