//! Joining paragraphs whose `white-space` differs (Backspace/Delete across a block boundary).
//! The spec's "delete the selection" moves every child of the end block; Gecko and Blink move
//! only its first line and keep that line's `white-space` with `<span style="white-space:..">`
//! so preformatted text does not collapse (or normal text start preserving newlines) when it
//! lands in the other block. WPT editing/other/join-different-white-space-style-*.html,
//! join-pre-and-other-block.html. Paragraphs with the same `white-space` keep the spec
//! behaviour (editing/run/ expects it).

use super::super::dom::{self, N};
use super::inline::record_values;
use super::util::*;
use super::V;
use crate::engine::Root;

fn ws(r: &mut Root, n: N) -> String {
    dom::computed(r, n, "white-space")
}

fn preserves_newlines(ws: &str) -> bool {
    matches!(ws, "pre" | "pre-wrap" | "pre-line" | "break-spaces")
}

/// Whether the `white-space` value of `n` comes from author style: some inclusive ancestor
/// with the same computed value declares it. A UA-only value (`<pre>`, the initial `normal`)
/// on both sides is not preserved with a span (join-pre-and-other-block.html).
fn author_specified(r: &mut Root, n: N, value: &str) -> bool {
    let mut e = Some(n);
    while let Some(x) = e.filter(|&x| dom::is_element(r, x) && ws(r, x) == value) {
        if dom::author_white_space(r, x) {
            return true;
        }
        e = dom::parent(r, x);
    }
    false
}

/// Split the ancestors of the point (`c`, `k`) up to and including `top` so that everything
/// after the point moves to new shallow clones following them. Empty clones are not made.
fn split_after(r: &mut Root, mut c: N, mut k: usize, top: N) {
    if dom::is_text(r, c) {
        if k < dom::length(r, c) {
            let _ = dom::split_text(r, c, k);
        }
        if c == top {
            return;
        }
        k = dom::index(r, c) + 1;
        c = match dom::parent(r, c) {
            Some(p) => p,
            None => return,
        };
    }
    loop {
        let rest: Vec<N> = dom::kids(r, c).into_iter().skip(k).collect();
        if !rest.is_empty() {
            let clone = dom::clone_shallow(r, c);
            let p = dom::parent(r, c).unwrap_or(c);
            let next = dom::next_sibling(r, c);
            dom::insert_before(r, p, clone, next);
            for n in rest {
                move_preserving_ranges(r, n, clone, None);
            }
        }
        if c == top {
            return;
        }
        let Some(p) = dom::parent(r, c) else { return };
        k = dom::index(r, c) + 1;
        c = p;
    }
}

/// The first hard line break inside `top` (inclusive): a `<br>` or a newline in text whose
/// `white-space` preserves it. Returns (node, UTF-16 offset of the newline; 0 for a br).
fn first_break(r: &mut Root, top: N) -> Option<(N, usize)> {
    let mut n = Some(top);
    while let Some(x) = n {
        if is_tag(r, Some(x), "br") {
            return Some((x, 0));
        }
        if dom::is_text(r, x) {
            if let Some(b) = dom::data(r, x).find('\n') {
                let off = dom::u16len(&dom::data(r, x)[..b]);
                if preserves_newlines(&ws(r, x)) {
                    return Some((x, off));
                }
            }
        }
        n = dom::following(r, x, false).filter(|&f| dom::is_inclusive_ancestor(r, top, f));
    }
    None
}

/// Move the first line starting at `first` (inline siblings up to a line break) into `dest`
/// before `before`, when its `white-space` differs from `dest`'s. Returns the recorded
/// values of the moved nodes, or None when the caller should run the spec steps instead.
pub fn move_first_line(r: &mut Root, first: N, dest: N, before: Option<N>) -> Option<Vec<(N, &'static str, V)>> {
    let p = dom::parent(r, first)?;
    let mut line = Vec::new();
    let mut br = None;
    let mut n = Some(first);
    while let Some(x) = n {
        if is_tag(r, Some(x), "br") {
            br = Some(x);
            break;
        }
        if !is_inline(r, Some(x)) {
            break;
        }
        line.push(x);
        n = dom::next_sibling(r, x);
    }
    if line.is_empty() {
        return None;
    }
    let (ws_dest, ws_src) = (ws(r, dest), ws(r, p));
    let effs: Vec<String> = line.iter().map(|&x| if dom::is_element(r, x) { ws(r, x) } else { ws_src.clone() }).collect();
    if effs.iter().all(|e| *e == ws_dest) {
        return None;
    }
    let no_span = !author_specified(r, p, &ws_src) && !author_specified(r, dest, &ws_dest);
    // Cut the line at its first hard break.
    for i in 0..line.len() {
        let top = line[i];
        let Some((c, off)) = first_break(r, top) else { continue };
        if dom::is_text(r, c) {
            let _ = dom::replace_data(r, c, off, 1, "");
            split_after(r, c, off, top);
        } else {
            let (bp, bi) = (dom::parent(r, c).unwrap_or(top), dom::index(r, c));
            dom::remove(r, c);
            split_after(r, bp, bi, top);
        }
        line.truncate(i + 1);
        br = None;
        break;
    }
    if let Some(b) = br {
        dom::remove(r, b);
    }
    let mut kept = Vec::new();
    let mut kept_effs = Vec::new();
    for (x, e) in line.into_iter().zip(effs) {
        if dom::is_text(r, x) && dom::length(r, x) == 0 {
            dom::remove(r, x);
        } else {
            kept.push(x);
            kept_effs.push(e);
        }
    }
    let values = record_values(r, &kept);
    // An element keeps its value in its own style attribute; other nodes get a span.
    let mut span: Option<N> = None;
    for (x, eff) in kept.into_iter().zip(kept_effs) {
        let keep = !no_span && eff != ws_dest;
        if keep && dom::is_element(r, x) {
            dom::style_set(r, x, "white-space", &eff);
        }
        if keep && !dom::is_element(r, x) {
            let s = match span {
                Some(s) => s,
                None => {
                    let s = dom::create_element(r, "span");
                    dom::set_attr(r, s, "style", &format!("white-space:{eff}"));
                    dom::insert_before(r, dest, s, before);
                    span = Some(s);
                    s
                }
            };
            move_preserving_ranges(r, x, s, None);
        } else {
            span = None;
            let at = before.map(|b| dom::index(r, b));
            move_preserving_ranges(r, x, dest, at);
        }
    }
    Some(values)
}
