//! Web-standard platform ops for page JS (webstd stream, tasks/web-standards.md): CSSOM
//! View geometry and computed style from Blitz's layout and Stylo, WHATWG URL parsing via
//! the `url` crate, and crypto (random bytes, digests) via `ring`.
//!
//! Ops 52..=59 (names in src/prelude.js `OP`, the one table JS sees):
//! 52 geometry, 53 computed style, 54 URL parse, 55 URL setter, 56 random bytes, 57 digest;
//! 60 (requestAnimationFrame) and 58 (observers) are handled in jsdom.rs (JsState flags);
//! 820..=839 (clock, observer geometry) in observe.rs.
//! Binary data crosses as Latin-1 strings (one char per byte), like forms.js bodies.

pub mod compress; // Compression Streams: ops 1150..=1159
pub mod crypto; // instagram: Web Crypto ciphers, ops 1220..=1229
pub mod cssom; // cssom stream: ops 1100..=1119
pub mod device; // recaptcha stream: device facts (deviceMemory, battery, storage), ops 1211..=1219
pub mod encoding; // encoding stream: ops 840..=849
pub mod fonts; // sitefix: CSS Font Loading, ops 1140..=1149
pub mod import_map; // import maps (jsdom.rs resolve); no ops
pub mod inner_text; // recaptcha stream: innerText, ops 1210..=1219
pub mod observe; // observers stream: ops 820..=839
pub mod svg;
pub mod webaudio; // Web Audio (offline rendering): ops 1250..=1269
pub mod wpt;
pub mod xpath; // DOM XPath: ops 1240..=1249

use crate::engine::Root;
use crate::js::{Arg, Ret};
use blitz_dom::{BaseDocument, NodeId};
use std::sync::atomic::{AtomicU8, Ordering};
use style::selector_parser::PseudoElement;

/// Fullscreen API (webstd/fullscreen.js), ops 1200..=1209: 1200 setFullscreen(node, on) sets
/// the element's fullscreen flag (`:fullscreen`; the UA sheet makes it fill the viewport).
pub fn fullscreen(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    match op {
        1200 => {
            let node = NodeId::from_u64(a.first().map_or(0.0, Arg::num).max(0.0) as u64);
            let on = a.get(1).is_some_and(|v| v.num() != 0.0);
            root(p).doc.sarko_set_fullscreen(node, on);
            Ret::Undef
        }
        _ => Ret::Throw(format!("unknown fullscreen op {op}")),
    }
}

fn root<'a>(p: *mut Root) -> &'a mut Root {
    // SAFETY: p is the live root of the arena the calling page runs in (engine contract).
    unsafe { &mut *p }
}

/// Style and layout must reflect DOM changes made by the script so far (a forced reflow).
/// Skipped when the document has not changed since the last forced reflow of the same script
/// turn (a resolve walks the whole tree even when nothing changed: getBoundingClientRect in a
/// loop cost 0.4 ms per call). Between turns the engine may have changed the viewport, focus
/// or loaded resources, so a new turn always resolves once.
/// SARKO_FORCED_LOG=1 prints each forced reflow (caller, turn, ms) to stderr.
#[track_caller]
pub(crate) fn fresh(doc: &mut BaseDocument) {
    forced(doc, true);
}

/// Whether a read about `id` can depend on pending changes at all: a detached node has no
/// style or box to bring up to date (tasks/incremental-layout.md item 1).
pub(crate) fn in_document(doc: &BaseDocument, id: Option<NodeId>) -> bool {
    id.and_then(|id| doc.get_node(id)).is_some_and(|n| n.flags.is_in_document())
}

/// [`fresh`] for a read about one node, skipped when it is not in the document.
#[track_caller]
pub(crate) fn fresh_for(doc: &mut BaseDocument, id: Option<NodeId>) {
    if in_document(doc, id) {
        fresh(doc);
    }
}

/// Like `fresh`, style only: for getComputedStyle of a property whose resolved value needs no
/// layout (`BaseDocument::sarko_value_needs_layout`). Reddit called it 34 times during load,
/// each a full layout of a growing page (177 ms in all).
#[track_caller]
pub(crate) fn fresh_style(doc: &mut BaseDocument) {
    forced(doc, false);
}

#[track_caller]
fn forced(doc: &mut BaseDocument, layout: bool) {
    let turn = crate::js::turn();
    let key = (doc.change_gen(), turn);
    if doc.forced_layout_key == key || !layout && doc.sarko_forced_style_key == key {
        return;
    }
    static LOG: AtomicU8 = AtomicU8::new(2);
    let t = env_flag(&LOG, "SARKO_FORCED_LOG").then(std::time::Instant::now);
    // With the log on, a full reflow runs style alone first, so the log splits style from
    // box construction + layout (the second traversal only revisits damaged elements).
    let style_us = t.filter(|_| layout).map(|t| {
        doc.sarko_resolve_style_forced();
        t.elapsed().as_micros()
    });
    if layout {
        doc.sarko_resolve_forced();
        doc.forced_layout_key = (doc.change_gen(), turn);
    } else {
        doc.sarko_resolve_style_forced();
        doc.sarko_forced_style_key = (doc.change_gen(), turn);
    }
    if let Some(t) = t {
        let at = std::panic::Location::caller();
        let us = t.elapsed().as_micros();
        let what = if layout { "" } else { " style" };
        let split = style_us.map_or(0, |s| s);
        crate::arena::outside(|| log::info!(target: "dom", "[forced{what}] {}:{} turn {turn} {us} us style {split} us", at.file(), at.line()));
    }
}

/// Whether the diagnostic env var `name` is set, read once into `cell` (2 = not read yet),
/// outside the arena (the OsString would land in the page's arena).
pub(crate) fn env_flag(cell: &AtomicU8, name: &str) -> bool {
    match cell.load(Ordering::Relaxed) {
        2 => {
            let on = crate::arena::outside(|| std::env::var_os(name).is_some());
            cell.store(on as u8, Ordering::Relaxed);
            on
        }
        v => v == 1,
    }
}

fn node(doc: &BaseDocument, a: &Arg) -> Option<NodeId> {
    let n = a.num();
    (n >= 0.0).then(|| if n == 0.0 { doc.root_node().id } else { NodeId::from_u64(n as u64) }).filter(|&id| doc.get_node(id).is_some())
}

/// Op 65 elementsFromPoint(x, y, all): CSSOM View document.elementFromPoint (all = 0, the
/// topmost element) / elementsFromPoint (all = 1, topmost first), viewport CSS pixels; layout
/// is brought up to date first. https://drafts.csswg.org/cssom-view/#dom-document-elementfrompoint
pub fn elements_from_point(p: *mut Root, x: f64, y: f64, all: bool) -> Ret {
    let scroll = root(p).scroll;
    let doc: &mut BaseDocument = &mut root(p).doc;
    fresh(doc);
    // The page scroll as of now (a script may have scrolled since the last frame set it).
    doc.sarko_set_scroll_y(scroll);
    let (x, y) = (x as f32, y as f32);
    let ids: Vec<NodeId> = if all { doc.elements_from_point(x, y) } else { doc.element_from_point(x, y).into_iter().collect() };
    Ret::List(ids.into_iter().map(|n| n.as_u64() as f64).collect())
}

/// Op 1107 caretPositionFromPoint(x, y): the DOM boundary point (node, UTF-16 offset) of the
/// text under a viewport point, or an empty list (no text there). Blitz's text hit test gives
/// (inline root, layout byte offset); editing::caret::to_dom maps it through the layout's
/// offset map (white-space collapsing included).
/// https://drafts.csswg.org/cssom-view/#dom-document-caretpositionfrompoint
pub fn caret_from_point(p: *mut Root, x: f64, y: f64) -> Ret {
    let scroll = root(p).scroll;
    let doc: &mut BaseDocument = &mut root(p).doc;
    fresh(doc);
    doc.sarko_set_scroll_y(scroll);
    let r = root(p);
    let hit = r.doc.find_text_position(x as f32, (y + scroll) as f32);
    match hit.and_then(|(inline_root, off)| crate::editing::caret::to_dom(r, inline_root, off)) {
        Some(bp) => Ret::List(vec![bp.node.as_u64() as f64, bp.off as f64]),
        None => Ret::List(Vec::new()),
    }
}

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    match op {
        52 => {
            let r = root(p);
            let doc: &mut BaseDocument = &mut r.doc;
            let id = node(doc, arg(0));
            fresh_for(doc, id);
            let Some(id) = id else { return Ret::List(Vec::new()) };
            let n = doc.get_node(id).unwrap();
            let off = doc.offset_rect(id).map_or((0.0, 0.0, 0.0, 0.0), |b| (b.x, b.y, b.width, b.height));
            let parent = n.offset_parent().map_or(-1.0, |x| x.id.as_u64() as f64);
            let l = n.final_layout();
            let sc = n.scroll_offset();
            // The borders of a collapsed table are its cells': its client area is the whole box,
            // as in other engines.
            let collapsed = matches!(n.element_data().map(|e| &e.special_data), Some(blitz_dom::node::SpecialElementData::TableRoot(t)) if t.collapsed.is_some());
            let client = if collapsed { (l.size.width, l.size.height) } else { (n.client_width(), n.client_height()) };
            // CSSOM View: clientTop/Left/Width/Height of an inline box are 0.
            let [left, top, width, height] = if n.is_non_atomic_inline() { [0.0; 4] } else { [l.border.left, l.border.top, client.0, client.1] };
            Ret::List(vec![
                off.0, off.1, off.2, off.3, parent,
                left as f64, top as f64, width as f64, height as f64,
                n.scroll_width() as f64, n.scroll_height() as f64, sc.x, sc.y,
                l.padding.left as f64, l.padding.top as f64, l.padding.right as f64, l.padding.bottom as f64,
            ])
        }
        53 => {
            // (element, property, pseudo: 0 none, 1 ::before, 2 ::after, 3.. see below)
            crate::html::before_style(root(p));
            let doc: &mut BaseDocument = &mut root(p).doc;
            // Pseudo-element boxes are made at box construction, so they need the full pass.
            if arg(2).int() == 0 && !BaseDocument::sarko_value_needs_layout(arg(1).str()) {
                fresh_style(doc);
            } else {
                fresh(doc);
            }
            let Some(mut id) = node(doc, arg(0)) else { return Ret::Str(String::new()) };
            if let pseudo @ (1 | 2) = arg(2).int() {
                let el = doc.get_node(id).and_then(|n| n.element_data());
                match el.and_then(|e| if pseudo == 1 { e.before } else { e.after }) {
                    Some(pid) => id = pid,
                    None => {
                        let which = if pseudo == 1 { PseudoElement::Before } else { PseudoElement::After };
                        return Ret::Str(doc.sarko_pseudo_style_value(id, &which, arg(1).str().trim()));
                    }
                }
            }
            let which = match arg(2).int() {
                3 => Some(PseudoElement::Marker),
                4 => Some(PseudoElement::FirstLine),
                5 => Some(PseudoElement::FirstLetter),
                6 => Some(PseudoElement::Selection),
                7 => Some(PseudoElement::Placeholder),
                8 => Some(PseudoElement::Backdrop),
                _ => None,
            };
            if let Some(which) = which {
                return Ret::Str(doc.sarko_pseudo_style_value(id, &which, arg(1).str().trim()));
            }
            Ret::Str(computed_value(doc, id, arg(1).str()))
        }
        54 => {
            // URL parse: href, protocol, username, password, host, hostname, port, pathname,
            // search, hash, origin joined by U+001F; Null when invalid. arg 2 = 1: the query
            // in the document's encoding (HTML "encoding-parse a URL", e.g. <a>.href).
            let base = match arg(1) {
                Arg::None => None,
                b => match url::Url::parse(b.str()) {
                    Ok(u) => Some(u),
                    Err(_) => return Ret::Null,
                },
            };
            let enc = if arg(2).int() != 0 { root(p).js.text.encoding().output_encoding() } else { encoding_rs::UTF_8 };
            let to = crate::webstd::encoding::url_encoder(enc);
            let opts = url::Url::options().base_url(base.as_ref());
            match if enc == encoding_rs::UTF_8 { opts } else { opts.encoding_override(Some(&to)) }.parse(arg(0).str()) {
                Ok(u) => Ret::Str(parts(&u)),
                Err(_) => Ret::Null,
            }
        }
        55 => {
            // URL setter (href, part, value): new parts, or Null when href is invalid.
            let Ok(mut u) = url::Url::parse(arg(0).str()) else { return Ret::Null };
            let v = arg(2).str();
            use url::quirks;
            let _ = match arg(1).str() {
                "protocol" => quirks::set_protocol(&mut u, v),
                "username" => quirks::set_username(&mut u, v),
                "password" => quirks::set_password(&mut u, v),
                "host" => quirks::set_host(&mut u, v),
                "hostname" => quirks::set_hostname(&mut u, v),
                "port" => quirks::set_port(&mut u, v),
                "pathname" => {
                    quirks::set_pathname(&mut u, v);
                    Ok(())
                }
                "search" => {
                    quirks::set_search(&mut u, v);
                    Ok(())
                }
                "hash" => {
                    quirks::set_hash(&mut u, v);
                    Ok(())
                }
                _ => Err(()),
            };
            Ret::Str(parts(&u))
        }
        56 => {
            use ring::rand::SecureRandom;
            let n = arg(0).int().clamp(0, 65536) as usize;
            let mut buf = vec![0u8; n];
            if ring::rand::SystemRandom::new().fill(&mut buf).is_err() {
                return Ret::Throw("OperationError: no system randomness".into());
            }
            Ret::Str(buf.iter().map(|&b| b as char).collect())
        }
        57 => {
            use ring::digest;
            let alg = match arg(0).str().to_ascii_uppercase().as_str() {
                "SHA-1" => &digest::SHA1_FOR_LEGACY_USE_ONLY,
                "SHA-256" => &digest::SHA256,
                "SHA-384" => &digest::SHA384,
                "SHA-512" => &digest::SHA512,
                other => return Ret::Throw(format!("NotSupportedError: digest algorithm {other}")),
            };
            let data: Vec<u8> = arg(1).str().chars().map(|c| c as u32 as u8).collect();
            Ret::Str(digest::digest(alg, &data).as_ref().iter().map(|&b| b as char).collect())
        }
        _ => Ret::Throw(format!("unknown native op {op}")),
    }
}

fn parts(u: &url::Url) -> String {
    use url::quirks as q;
    [q::href(u), q::protocol(u), q::username(u), q::password(u), q::host(u), q::hostname(u), q::port(u), q::pathname(u), q::search(u), q::hash(u)]
        .iter()
        .map(|s| s.to_string())
        .chain(std::iter::once(q::origin(u)))
        .collect::<Vec<_>>()
        .join("\u{1f}")
}

/// CSSOM resolved value of `prop` for element `id` (getComputedStyle(el).getPropertyValue):
/// Stylo's computed values, and the used values from layout where CSSOM asks for them
/// (Blitz `resolved_style_value`). Style must be fresh (see `fresh`). "" for unknown
/// properties and unstyled nodes. https://drafts.csswg.org/cssom/#resolved-values
pub(crate) fn computed_value(doc: &BaseDocument, id: NodeId, prop: &str) -> String {
    doc.resolved_style_value(id, prop.trim())
}
