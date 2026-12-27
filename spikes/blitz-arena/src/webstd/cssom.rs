//! CSSOM natives (cssom stream, tasks/cssom.md), ops 1100..=1119: CSSStyleDeclaration of
//! `style` attributes, CSS.supports, the computed style's property list,
//! document.styleSheets rules, matchMedia (1104/1105) and window.screen (1106). All of it is Stylo's own parsing and serialization through
//! Blitz (vendor/blitz-dom resolved_style.rs and cssom.rs); webstd/dom.js wraps it.
//!
//! Strings cross joined by U+001F. Rule paths are dot-joined indices from a sheet's
//! top-level rule list ("" is the list itself). Failures that are DOMExceptions come back as
//! the exception name (a string where the op otherwise returns a number or nothing).

use crate::engine::Root;
use crate::js::{Arg, Ret};
use blitz_dom::{BaseDocument, NodeId};

const SEP: &str = "\u{1f}";

fn doc<'a>(p: *mut Root) -> &'a mut BaseDocument {
    // SAFETY: p is the live root of the arena the calling page runs in (engine contract).
    unsafe { &mut (*p).doc }
}

fn path(a: &Arg) -> Vec<usize> {
    a.str().split('.').filter_map(|s| s.parse().ok()).collect()
}

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let d = doc(p);
    match op {
        // Style attribute (cmd, text, property, value, important).
        1100 => {
            let (text, prop) = (arg(1).str(), arg(2).str());
            match arg(0).int() {
                0 => Ret::Str(d.style_attr_serialize(text)),
                1 => Ret::Str(d.style_attr_get_property(text, prop)),
                2 => Ret::Bool(d.sarko_style_attr_important(text, prop)),
                3 => d.style_attr_set_property(text, prop, arg(3).str(), arg(4).int() != 0).map_or(Ret::Null, Ret::Str),
                4 => d.style_attr_remove_property(text, prop).map_or(Ret::Null, |(css, _)| Ret::Str(css)),
                _ => Ret::Str(d.sarko_style_attr_items(text).into_iter().map(|(n, _)| n).collect::<Vec<_>>().join(SEP)),
            }
        }
        // getComputedStyle's indexed properties: every enabled longhand, sorted. The list is a
        // process-wide lazy static in Blitz: built on the system heap, never in a tab arena.
        1101 => Ret::Str(crate::arena::outside(blitz_dom::resolved_style_property_names).join(SEP)),
        // CSS.supports(condition) / CSS.supports(property, value).
        1102 => Ret::Bool(match a.len() {
            1 => d.css_supports_condition(arg(0).str()),
            _ => d.css_declaration_is_valid(arg(0).str(), arg(1).str()),
        }),
        // window.matchMedia: evaluate (1104) or serialize (1105) a media query list against this
        // document's device (Stylo, the same evaluation as @media rules).
        1104 => Ret::Bool(d.match_media(arg(0).str())),
        1105 => Ret::Str(d.match_media_serialized(arg(0).str())),
        // window.screen: [width, height, availWidth, availHeight] in CSS pixels at this
        // document's scale (DPI x zoom, as Chrome), or Null when the embedder reported no
        // caretPositionFromPoint / caretRangeFromPoint (x, y): webstd::caret_from_point.
        1107 => crate::webstd::caret_from_point(p, arg(0).num(), arg(1).num()),
        // screen (the viewport stands in).
        1106 => match blitz_dom::sarko_screen() {
            Some(s) => {
                let k = d.viewport().scale().max(0.01);
                Ret::List(s.iter().map(|v| (v / k).round() as f64).collect())
            }
            None => Ret::Null,
        },
        // Style sheets (cmd, owner node, rule path, ...).
        1103 => {
            let owner = NodeId::from_u64(arg(1).num().max(0.0) as u64);
            let at = path(arg(2));
            let err = |e: blitz_dom::CssomError| Ret::Str(e.dom_exception_name().into());
            let cmd = arg(0).int();
            d.flush_pending_styles(); // <style> text set since the last tick
            if matches!(cmd, 3 | 4 | 8..=11 | 13) {
                // Rules change style without a DOM change: the next forced reflow must resolve,
                // and a frame callback that only edits rules must still repaint (jsdom run_frame).
                d.forced_layout_key = (u64::MAX, u64::MAX);
                d.sarko_forced_style_key = (u64::MAX, u64::MAX);
                // SAFETY: `p` is the live root of the calling page (jsdom::native contract); the
                // write goes to a field disjoint from the `doc` borrow.
                unsafe { (*p).js.dirty = true };
            }
            match cmd {
                0 => Ret::List(d.stylesheet_owner_nodes().map(|n| n.as_u64() as f64).collect()),
                1 => d.stylesheet_rule_count(owner, &at).map_or(Ret::Null, |n| Ret::Num(n as f64)),
                2 => match d.stylesheet_rule_info(owner, &at) {
                    // interface, type, cssText, has rules, has style, then attribute name/value pairs
                    Some(i) => {
                        let mut v = vec![i.interface.to_string(), i.rule_type.to_string(), i.css_text, (i.has_child_rules as u8).to_string(), (i.has_style as u8).to_string()];
                        for (k, val) in i.attributes {
                            v.push(k.to_string());
                            v.push(val);
                        }
                        Ret::Str(v.join(SEP))
                    }
                    None => Ret::Null,
                },
                3 => d.stylesheet_insert_rule(owner, &at, arg(3).str(), arg(4).num().max(0.0) as usize).map_or_else(err, |n| Ret::Num(n as f64)),
                4 => d.stylesheet_delete_rule(owner, &at, arg(3).num().max(0.0) as usize).map_or_else(err, |_| Ret::Undef),
                5 => d.stylesheet_rule_style_css_text(owner, &at).map_or(Ret::Null, Ret::Str),
                6 => d.stylesheet_rule_style_property_names(owner, &at).map_or(Ret::Null, |v| Ret::Str(v.join(SEP))),
                7 => d.stylesheet_rule_style_get_property(owner, &at, arg(3).str()).map_or(Ret::Null, |(v, imp)| Ret::Str(format!("{v}{SEP}{}", if imp { "important" } else { "" }))),
                8 => d.stylesheet_rule_style_set_property(owner, &at, arg(3).str(), arg(4).str(), arg(5).int() != 0).map_or_else(err, |_| Ret::Undef),
                9 => d.stylesheet_rule_style_remove_property(owner, &at, arg(3).str()).map_or_else(err, Ret::Str),
                10 => d.stylesheet_rule_set_selector_text(owner, &at, arg(3).str()).map_or_else(err, |_| Ret::Undef),
                11 => d.stylesheet_rule_style_set_css_text(owner, &at, arg(3).str()).map_or_else(err, |_| Ret::Undef),
                14 => {
                    d.sarko_parse_inert_style(owner);
                    Ret::Undef
                }
                12 => Ret::Bool(d.stylesheet_disabled(owner)),
                13 => Ret::Bool(d.set_stylesheet_disabled(owner, arg(3).int() != 0)),
                _ => Ret::Num(d.stylesheet_generation() as f64),
            }
        }
        _ => Ret::Throw(format!("unknown cssom op {op}")),
    }
}
