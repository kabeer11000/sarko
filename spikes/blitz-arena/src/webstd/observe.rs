//! Native parts of the observers stream (tasks/observers.md): the clock behind
//! performance.now() and the layout reads of the HTML "update the rendering" steps
//! (IntersectionObserver geometry, ResizeObserver box sizes). JS side: webstd/perf.js,
//! webstd/observers.js. Ops 820..=839 (names in src/prelude.js `OP`):
//! 820 now, 821 intersect, 822 boxSizes.
//! Pure functions of the tab's document: nothing is kept between calls (hibernation-neutral).

use super::{fresh, node, root};
use crate::js::{Arg, Ret};
use blitz_dom::{BaseDocument, NodeId};
use style::values::computed::Overflow;

type R = [f64; 4]; // x, y, width, height (client coordinates, CSS px)

/// Edge-inclusive intersection (IntersectionObserver counts touching rects as intersecting).
fn inter(a: R, b: R) -> Option<R> {
    let (x0, y0) = (a[0].max(b[0]), a[1].max(b[1]));
    let (x1, y1) = ((a[0] + a[2]).min(b[0] + b[2]), (a[1] + a[3]).min(b[1] + b[3]));
    (x1 >= x0 && y1 >= y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

fn border_box(doc: &BaseDocument, id: NodeId) -> Option<R> {
    doc.get_client_bounding_rect(id).map(|b| [b.x, b.y, b.width, b.height])
}

/// Whether the element clips its content (overflow other than visible on either axis). The
/// root element's overflow applies to the viewport, and so does body's when the root's is
/// visible (CSS Overflow 3 "overflow viewport propagation").
fn clips(doc: &BaseDocument, id: NodeId) -> bool {
    let Some(n) = doc.get_node(id) else { return false };
    let Some(el) = n.element_data() else { return false };
    let vis = |s: &style::properties::ComputedValues| {
        let b = s.get_box();
        b.overflow_x == Overflow::Visible && b.overflow_y == Overflow::Visible
    };
    let Some(s) = n.primary_styles() else { return false };
    if vis(&s) {
        return false;
    }
    let parent = n.parent.and_then(|p| doc.get_node(p));
    let is_root = parent.is_some_and(|p| p.element_data().is_none());
    match &*el.name.local {
        "html" if is_root => false,
        "body" => !parent.is_some_and(|p| p.element_data().is_some_and(|e| &*e.name.local == "html") && p.primary_styles().is_some_and(|ps| vis(&ps))),
        _ => true,
    }
}

/// Padding box in client coordinates (the overflow clip of a scroll container).
fn padding_box(doc: &BaseDocument, id: NodeId) -> Option<R> {
    let b = border_box(doc, id)?;
    let l = doc.get_node(id)?.final_layout();
    let (bl, bt) = (l.border.left as f64, l.border.top as f64);
    let w = (b[2] - bl - l.border.right as f64 - l.scrollbar_size.width as f64).max(0.0);
    let h = (b[3] - bt - l.border.bottom as f64 - l.scrollbar_size.height as f64).max(0.0);
    Some([b[0] + bl, b[1] + bt, w, h])
}

/// scroll-margin-like 4-value list ("10px 5% 0px 0px", top right bottom left) applied to a
/// scrollport: grows the clip rect (percentages of the scrollport's width/height).
fn grow(r: R, m: &str) -> R {
    let v: Vec<f64> = m
        .split_ascii_whitespace()
        .enumerate()
        .map(|(i, t)| match t.strip_suffix('%') {
            Some(p) => p.parse::<f64>().unwrap_or(0.0) / 100.0 * if i % 2 == 0 { r[3] } else { r[2] },
            None => t.trim_end_matches("px").parse().unwrap_or(0.0),
        })
        .collect();
    let g = |i: usize| v.get(i).copied().unwrap_or(0.0);
    [r[0] - g(3), r[1] - g(0), r[2] + g(1) + g(3), r[3] + g(0) + g(2)]
}

/// IntersectionObserver "compute the intersection" (https://w3c.github.io/IntersectionObserver/#calculate-intersection-rect-algo)
/// and the root intersection rectangle before rootMargin. root: element id, or < 0 for the
/// implicit root / a document root (the viewport). Result: [flags, target rect, root rect,
/// clipped rect]; flags: 1 target has a box, 2 target is in root's containing block chain,
/// 4 the clipped rect is not empty (edge-inclusive).
fn intersect(doc: &mut BaseDocument, target: Option<NodeId>, root_el: Option<NodeId>, scroll_margin: &str) -> Ret {
    // A detached target has no intersection, whatever is pending.
    if !super::in_document(doc, target) {
        return Ret::List(vec![0.0; 13]);
    }
    fresh(doc);
    let doc = &*doc;
    let vp = doc.viewport();
    let view = [0.0, 0.0, vp.window_size.0 as f64 / vp.scale_f64(), vp.window_size.1 as f64 / vp.scale_f64()];
    let root_rect = match root_el {
        Some(r) if clips(doc, r) => padding_box(doc, r),
        Some(r) => border_box(doc, r),
        None => Some(view),
    }
    .unwrap_or([0.0; 4]);
    let shown = |id: NodeId| doc.get_node(id).is_some_and(|n| n.flags.is_in_document() && n.primary_styles().is_some_and(|s| s.get_box().display != style::values::computed::Display::None));
    let Some(t) = target.filter(|&t| shown(t)) else { return Ret::List(vec![0.0; 13]) };
    let Some(tr) = border_box(doc, t) else { return Ret::List(vec![0.0; 13]) };
    let mut flags = 1.0;
    let mut clip = Some(tr);
    // Walk the containing block chain up to the root, clipping by every scroll container.
    let mut c = doc.get_node(t).and_then(|n| n.containing_block().or(n.parent));
    let mut in_chain = root_el.is_none();
    while let Some(id) = c {
        if Some(id) == root_el {
            in_chain = true;
            break;
        }
        let Some(n) = doc.get_node(id) else { break };
        if n.element_data().is_some() && clips(doc, id) {
            if !shown(id) {
                clip = None;
            }
            clip = clip.and_then(|r| padding_box(doc, id).and_then(|p| inter(r, if scroll_margin.is_empty() { p } else { grow(p, scroll_margin) })));
        }
        c = n.containing_block().or(n.parent);
    }
    if in_chain {
        flags += 2.0;
    }
    if clip.is_some() {
        flags += 4.0;
    }
    let ir = clip.unwrap_or([0.0; 4]);
    let mut out = vec![flags];
    out.extend(tr);
    out.extend(root_rect);
    out.extend(ir);
    Ret::List(out)
}

/// ResizeObserver box sizes (https://drafts.csswg.org/resize-observer/#calculate-box-size):
/// [kind, content w, content h, border w, border h, padding left, padding top, vertical].
/// kind: 0 CSS box, 1 no box (not rendered or a non-replaced inline: all sizes 0), 2 an SVG
/// element other than the outer <svg> (sizes from its bounding box, x/y from its origin).
fn box_sizes(doc: &mut BaseDocument, id: Option<NodeId>) -> Ret {
    super::fresh_for(doc, id);
    let none = Ret::List(vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let Some(n) = id.and_then(|i| doc.get_node(i)) else { return none };
    let (Some(el), Some(s)) = (n.element_data(), n.primary_styles()) else { return none };
    if !n.flags.is_in_document() || s.get_box().display == style::values::computed::Display::None {
        return none;
    }
    let vertical = s.writing_mode.is_vertical() as i32 as f64;
    let svg = el.name.ns == blitz_dom::ns!(svg);
    if svg && n.parent.and_then(|p| doc.get_node(p)).and_then(|p| p.element_data()).is_some_and(|p| p.name.ns == blitz_dom::ns!(svg)) {
        let b = super::svg::bbox(doc, n.id).unwrap_or_default();
        return Ret::List(vec![2.0, b.width(), b.height(), b.width(), b.height(), b.x0, b.y0, vertical]);
    }
    // Non-atomic inlines have no box of their own, only line fragments.
    if doc.get_client_bounding_rect(n.id).is_none() || doc.inline_fragment_rects(n.id).is_some() {
        return none;
    }
    // Unrounded: ResizeObserver reports fractional sizes (200.5px stays 200.5).
    let l = n.unrounded_layout();
    let (bw, bh) = (l.size.width as f64, l.size.height as f64);
    let cw = (l.size.width - l.border.left - l.border.right - l.padding.left - l.padding.right - l.scrollbar_size.width).max(0.0) as f64;
    let ch = (l.size.height - l.border.top - l.border.bottom - l.padding.top - l.padding.bottom - l.scrollbar_size.height).max(0.0) as f64;
    Ret::List(vec![0.0, cw, ch, bw, bh, l.padding.left as f64, l.padding.top as f64, vertical])
}

/// Resource Timing for a page sub-resource the engine fetched (engine.rs pump_network): one
/// PerformanceResourceTiming entry via webstd/perf.js `__sarko_resource`. Times are wall ms;
/// the response head and body arrive together here, so responseStart = responseEnd = now.
/// ponytail: no per-phase network timings (DNS/connect/TLS); net.rs would have to report them.
pub fn resource(p: *mut super::Root, res: &crate::net::Response, initiator: &str, t0: f64) {
    let r = root(p);
    let end = crate::jsdom::now_ms();
    // Called inside the tab's arena (engine contract): the JSON is page data.
    let json = {
        let q = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        format!(
            "{{\"name\":\"{}\",\"initiatorType\":\"{initiator}\",\"start\":{t0},\"responseStart\":{end},\"responseEnd\":{end},\"status\":{},\"contentType\":\"{}\",\"size\":{}}}",
            q(&res.url),
            res.status,
            q(&res.content_type),
            res.body.len()
        )
    };
    // Scripts in the head arrive before the realm exists: their entries wait in JsState.
    if r.js.has_ctx() {
        crate::js::call(r.js.ctx as *mut crate::js::Context, "__sarko_resource", 0.0, Some(&json));
    } else {
        r.js.early_resources.push(json);
    }
}

pub fn native(p: *mut super::Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    match op {
        820 => Ret::Num(crate::jsdom::now_ms()),
        821 => {
            let doc: &mut BaseDocument = &mut root(p).doc;
            let target = node(doc, arg(0));
            let root_el = if arg(1).num() > 0.0 { node(doc, arg(1)) } else { None };
            intersect(doc, target, root_el, arg(2).str())
        }
        822 => {
            let doc: &mut BaseDocument = &mut root(p).doc;
            let id = node(doc, arg(0));
            box_sizes(doc, id)
        }
        _ => Ret::Throw(format!("unknown native op {op}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_inclusive_and_margins() {
        assert_eq!(inter([0.0, 0.0, 10.0, 10.0], [10.0, 0.0, 5.0, 5.0]), Some([10.0, 0.0, 0.0, 5.0]));
        assert_eq!(inter([0.0, 0.0, 10.0, 10.0], [11.0, 0.0, 5.0, 5.0]), None);
        assert_eq!(grow([0.0, 0.0, 100.0, 50.0], "10px 10% 0px 0px"), [0.0, -10.0, 110.0, 60.0]);
    }
}
