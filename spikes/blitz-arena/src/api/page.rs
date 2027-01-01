//! Page control for hosts: run JS, inject CSS, find in page, read the DOM, scroll,
//! page metadata. Each verb works on tab `i` and enters its arena; whatever it
//! returns is built on the system heap (`arena::outside`) so nothing points into an arena
//! that may later be reset or hibernated.

use crate::arena;
use crate::engine::{App, Root, Tab};
use blitz_dom::{local_name, ns, BaseDocument, LocalName, NodeData, NodeId, QualName};
use serde_json::{json, Value};

const NO_DOC: &str = "view has no document (loading, hibernated or crashed)";
const CSS_ATTR: &str = "data-sarko-css";
const FIND_ATTR: &str = "data-sarko-find";
const MARK_STYLE: &str = "background-color:#fde047;color:#111";
const ACTIVE_STYLE: &str = "background-color:#fb923c;color:#111";

fn enter<R>(t: &Tab, f: impl FnOnce(&mut Root, *mut Root) -> R) -> Result<R, String> {
    let (Some(a), Some(r)) = (t.arena(), t.root()) else { return Err(NO_DOC.into()) };
    let p = r as *mut Root;
    Ok(a.enter(|| f(unsafe { &mut *p }, p)))
}

fn attr(name: &str) -> QualName {
    QualName::new(None, ns!(), LocalName::from(name))
}

/// Bring style and layout up to date at the current scroll position (client rects are then
/// relative to the viewport the embedder sees).
fn layout(r: &mut Root) {
    let doc = &mut r.doc;
    doc.handle_messages();
    doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: r.scroll });
    doc.resolve_at_time_origin();
}

/// Byte ranges of `needle` in `hay`. Without `match_case`, ASCII letters match either case.
// ponytail: case folding is ASCII-only (keeps byte offsets); Unicode folding if needed.
fn matches(hay: &str, needle: &str, match_case: bool) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    let (h, n) = if match_case { (hay.to_string(), needle.to_string()) } else { (hay.to_ascii_lowercase(), needle.to_ascii_lowercase()) };
    h.match_indices(&n).map(|(i, m)| (i, i + m.len())).collect()
}

impl App {
    /// Evaluate `code` in the page's JS context (created if the page has none yet).
    pub fn eval_page(&self, i: usize, code: &str) -> Result<(), String> {
        let ok = enter(&self.tabs[i], |_, p| {
            let ctx = crate::jsdom::ensure_ctx(p);
            !ctx.is_null() && {
                crate::js::eval(ctx, code, "sarko:embed");
                true
            }
        })?;
        if ok { Ok(()) } else { Err("cannot create a JS context".into()) }
    }

    /// JS heap bytes of the page (0 without a JS context).
    pub fn page_js_heap(&self, i: usize) -> usize {
        enter(&self.tabs[i], |r, _| if r.js.has_ctx() { crate::js::heap_size(r.js.ctx as *mut crate::js::Context) } else { 0 }).unwrap_or(0)
    }

    pub fn insert_css(&self, i: usize, key: &str, css: &str) -> Result<(), String> {
        let ok = enter(&self.tabs[i], |r, _| {
            let doc: &mut BaseDocument = &mut r.doc;
            let Some(head) = doc.query_selector("head").ok().flatten().or_else(|| doc.try_root_element().map(|n| n.id)) else { return false };
            let mut m = doc.mutate();
            let style = m.create_element(QualName::new(None, ns!(html), local_name!("style")), Vec::new());
            m.set_attribute(style, attr(CSS_ATTR), key);
            let text = m.create_text_node(css);
            m.append_children(style, &[text]);
            m.append_children(head, &[style]);
            true
        })?;
        if ok { Ok(()) } else { Err("document has no head".into()) }
    }

    /// Remove a stylesheet added by `insert_css`. False if there was none with that key.
    pub fn remove_css(&self, i: usize, key: &str) -> Result<bool, String> {
        enter(&self.tabs[i], |r, _| {
            let doc: &mut BaseDocument = &mut r.doc;
            let ids = doc.query_selector_all(&format!("style[{CSS_ATTR}]")).map(|v| v.to_vec()).unwrap_or_default();
            let hits: Vec<NodeId> = ids.into_iter().filter(|&n| doc.get_node(n).and_then(|n| n.attr(LocalName::from(CSS_ATTR))) == Some(key)).collect();
            let mut m = doc.mutate();
            for &n in &hits {
                m.remove_and_drop_node(n);
            }
            !hits.is_empty()
        })
    }

    /// The document's markup (outer HTML of the root element).
    pub fn outer_html(&self, i: usize) -> Result<String, String> {
        enter(&self.tabs[i], |r, _| {
            let s = r.doc.try_root_element().map(|n| n.outer_html()).unwrap_or_default();
            arena::outside(|| s.clone())
        })
    }

    /// The text content of the body (of the root element without a body).
    pub fn page_text(&self, i: usize) -> Result<String, String> {
        enter(&self.tabs[i], |r, _| {
            let doc: &BaseDocument = &r.doc;
            let n = doc.query_selector("body").ok().flatten().or_else(|| doc.try_root_element().map(|n| n.id));
            let s = n.and_then(|n| doc.get_node(n)).map(|n| n.text_content()).unwrap_or_default();
            arena::outside(|| s.clone())
        })
    }

    /// Elements matching `selector` (the first only unless `all`): tag, id, text, and the
    /// border box in CSS pixels relative to the viewport (`y + scroll_y` = document position).
    pub fn query_page(&self, i: usize, selector: &str, all: bool) -> Result<Value, String> {
        let r = enter(&self.tabs[i], |r, _| {
            layout(r);
            let doc: &BaseDocument = &r.doc;
            let ids = match doc.query_selector_all(selector) {
                Ok(v) => v.to_vec(),
                Err(_) => return Err(()),
            };
            let mut out = arena::outside(Vec::new);
            for id in ids.into_iter().take(if all { 10_000 } else { 1 }) {
                let Some(node) = doc.get_node(id) else { continue };
                let tag = node.element_data().map(|e| e.name.local.to_string()).unwrap_or_default();
                let el_id = node.attr(local_name!("id")).unwrap_or("").to_string();
                let text: String = node.text_content().split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
                let b = doc.get_client_bounding_rect(id);
                let (x, y, w, h) = b.map_or((0.0, 0.0, 0.0, 0.0), |b| (b.x, b.y, b.width, b.height));
                arena::outside(|| out.push(json!({ "tag": tag, "id": el_id, "text": text, "x": x, "y": y, "width": w, "height": h })));
            }
            Ok(arena::outside(|| json!({ "elements": out, "scroll_y": r.scroll })))
        })?;
        r.map_err(|_| format!("'{selector}' is not a valid selector"))
    }

    /// Document y (CSS px) of the first element matching `selector`.
    pub fn element_y(&self, i: usize, selector: &str) -> Result<Option<f64>, String> {
        enter(&self.tabs[i], |r, _| {
            layout(r);
            let doc: &BaseDocument = &r.doc;
            let id = doc.query_selector(selector).ok().flatten()?;
            doc.get_client_bounding_rect(id).map(|b| b.y + r.scroll)
        })
    }

    /// Favicon URL and theme-color of the document.
    pub fn page_meta(&self, i: usize) -> (Option<String>, Option<String>) {
        enter(&self.tabs[i], |r, _| {
            let doc: &BaseDocument = &r.doc;
            let url = doc.url().to_string();
            let icon = doc
                .query_selector_all("link[rel]")
                .map(|v| v.to_vec())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|n| doc.get_node(n))
                .find(|n| n.attr(local_name!("rel")).is_some_and(|rel| rel.split_ascii_whitespace().any(|w| w.eq_ignore_ascii_case("icon"))))
                .and_then(|n| n.attr(local_name!("href")).and_then(|h| doc.url().join(h.trim()).ok()).map(|u| u.to_string()))
                .or_else(|| url.starts_with("http").then(|| doc.url().join("/favicon.ico").ok().map(|u| u.to_string())).flatten());
            let theme = doc
                .query_selector("meta[name=theme-color]")
                .ok()
                .flatten()
                .and_then(|n| doc.get_node(n)?.attr(LocalName::from("content")).map(|c| c.trim().to_string()))
                .filter(|c| !c.is_empty());
            arena::outside(|| (icon.clone(), theme.clone()))
        })
        .unwrap_or((None, None))
    }

    // ---------------------------------------------------------------------------------------
    // Find in page: every match is wrapped in a <mark> (the page's own layout draws the
    // highlight and gives the rects); clear_marks unwraps them again.

    /// Mark every match of `needle`; returns how many.
    pub fn mark_matches(&self, i: usize, needle: &str, match_case: bool) -> Result<usize, String> {
        self.clear_marks(i)?;
        enter(&self.tabs[i], |r, _| {
            let doc: &mut BaseDocument = &mut r.doc;
            let Some(body) = doc.query_selector("body").ok().flatten() else { return 0 };
            // Text nodes under <body>, outside elements whose text is not rendered.
            let mut texts = Vec::new();
            let mut stack = vec![body];
            while let Some(n) = stack.pop() {
                let Some(node) = doc.get_node(n) else { continue };
                match &node.data {
                    NodeData::Text(t) => {
                        let found = matches(&t.content, needle, match_case);
                        if !found.is_empty() {
                            texts.push((n, t.content.clone(), found));
                        }
                    }
                    NodeData::Element(e) if matches!(e.name.local.as_ref(), "script" | "style" | "noscript" | "template" | "textarea" | "title" | "head") => {}
                    _ => stack.extend(node.children.iter().rev().copied()),
                }
            }
            let mut count = 0;
            // Document order (the stack walk visits in order; replacing keeps it).
            let mut m = doc.mutate();
            for (n, content, found) in texts {
                let mut parts = Vec::new();
                let mut at = 0;
                for (s, e) in found {
                    if s > at {
                        parts.push(m.create_text_node(&content[at..s]));
                    }
                    let mark = m.create_element(QualName::new(None, ns!(html), LocalName::from("mark")), Vec::new());
                    m.set_attribute(mark, attr(FIND_ATTR), &count.to_string());
                    m.set_attribute(mark, attr("style"), MARK_STYLE);
                    let tn = m.create_text_node(&content[s..e]);
                    m.append_children(mark, &[tn]);
                    parts.push(mark);
                    count += 1;
                    at = e;
                }
                if at < content.len() {
                    parts.push(m.create_text_node(&content[at..]));
                }
                m.replace_node_with(n, &parts);
            }
            count
        })
    }

    /// Make match `index` the active one; returns its document y and height (CSS px).
    pub fn select_mark(&self, i: usize, index: usize) -> Result<Option<(f64, f64)>, String> {
        enter(&self.tabs[i], |r, _| {
            let marks = r.doc.query_selector_all(&format!("mark[{FIND_ATTR}]")).map(|v| v.to_vec()).unwrap_or_default();
            {
                let mut m = r.doc.mutate();
                for (k, &n) in marks.iter().enumerate() {
                    m.set_attribute(n, attr("style"), if k == index { ACTIVE_STYLE } else { MARK_STYLE });
                }
            }
            layout(r);
            let n = *marks.get(index)?;
            r.doc.get_client_bounding_rect(n).map(|b| (b.y + r.scroll, b.height))
        })
    }

    /// Remove find highlights.
    pub fn clear_marks(&self, i: usize) -> Result<(), String> {
        enter(&self.tabs[i], |r, _| {
            let doc: &mut BaseDocument = &mut r.doc;
            let marks = doc.query_selector_all(&format!("mark[{FIND_ATTR}]")).map(|v| v.to_vec()).unwrap_or_default();
            let texts: Vec<(NodeId, String)> = marks.iter().filter_map(|&n| Some((n, doc.get_node(n)?.text_content()))).collect();
            let mut m = doc.mutate();
            for (n, text) in texts {
                let tn = m.create_text_node(&text);
                m.replace_node_with(n, &[tn]);
            }
        })
    }
}

#[test]
fn find_matches() {
    assert_eq!(matches("Hello hello HELLO", "hello", false), vec![(0, 5), (6, 11), (12, 17)]);
    assert_eq!(matches("Hello hello", "hello", true), vec![(6, 11)]);
    assert_eq!(matches("caf\u{e9} Caf\u{e9}", "caf\u{e9}", false).len(), 2);
    assert!(matches("abc", "", false).is_empty());
}
