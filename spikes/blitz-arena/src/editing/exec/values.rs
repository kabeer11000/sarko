//! Command values for the inline formatting commands: relevant CSS properties, modifiable
//! elements, color/size normalisation, and effective/specified command values.
//! https://w3c.github.io/editing/docs/execCommand/#inline-formatting-commands

use super::super::dom::{self, Kind, N};
use super::util::*;
use super::V;
use crate::engine::Root;

/// The relevant CSS property of a command (kebab case), if any.
pub fn relevant_css(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "backcolor" | "hilitecolor" => "background-color",
        "bold" => "font-weight",
        "fontname" => "font-family",
        "fontsize" => "font-size",
        "forecolor" => "color",
        "italic" => "font-style",
        _ => return None,
    })
}

/// inlineCommandActivatedValues.
pub fn activated(cmd: &str) -> Option<&'static [&'static str]> {
    Some(match cmd {
        "bold" => &["bold", "600", "700", "800", "900"],
        "italic" => &["italic", "oblique"],
        "strikethrough" => &["line-through"],
        "subscript" => &["subscript"],
        "superscript" => &["superscript"],
        "underline" => &["underline"],
        _ => return None,
    })
}

pub(super) fn standard_value(cmd: &str) -> bool {
    matches!(cmd, "backcolor" | "fontname" | "forecolor" | "hilitecolor")
}

pub(super) fn is_act(cmd: &str, v: &V) -> bool {
    activated(cmd).is_some_and(|a| v.as_deref().is_some_and(|v| a.contains(&v)))
}

// ---------------------------------------------------------------------------------------
// Definitions.

const MODIFIABLE: &[&str] = &["b", "em", "i", "s", "span", "strike", "strong", "sub", "sup", "u"];

/// https://w3c.github.io/editing/docs/execCommand/#modifiable-element
pub fn is_modifiable_element(r: &Root, n: O) -> bool {
    let Some(n) = n.filter(|&n| is_html(r, Some(n))) else { return false };
    let name = dom::name(r, n);
    let count = dom::attr_count(r, n);
    let has = |a: &str| dom::attr(r, n, a).is_some();
    if MODIFIABLE.contains(&name) && (count == 0 || (count == 1 && has("style"))) {
        return true;
    }
    if name == "font" || name == "a" {
        let mut k = count;
        for a in ["style"].iter().chain(if name == "font" { &["color", "face", "size"][..] } else { &["href"][..] }) {
            if has(a) {
                k -= 1;
            }
        }
        return k == 0;
    }
    false
}

/// https://w3c.github.io/editing/docs/execCommand/#simple-modifiable-element
pub fn is_simple_modifiable_element(r: &Root, n: O) -> bool {
    let Some(n) = n.filter(|&n| is_html(r, Some(n))) else { return false };
    let name = dom::name(r, n);
    if !["a", "b", "em", "font", "i", "s", "span", "strike", "strong", "sub", "sup", "u"].contains(&name) {
        return false;
    }
    let count = dom::attr_count(r, n);
    if count == 0 {
        return true;
    }
    if count > 1 {
        return false;
    }
    let has = |a: &str| dom::attr(r, n, a).is_some();
    let decls = dom::style_decls(r, n);
    if has("style") && decls.is_empty() {
        return true;
    }
    if name == "a" && has("href") {
        return true;
    }
    if name == "font" && (has("color") || has("face") || has("size")) {
        return true;
    }
    if !has("style") || decls.len() != 1 {
        return false;
    }
    let sv = |p: &str| dom::style_get(r, n, p);
    if (name == "b" || name == "strong") && !sv("font-weight").is_empty() {
        return true;
    }
    if (name == "i" || name == "em") && !sv("font-style").is_empty() {
        return true;
    }
    let td = text_decoration(r, n);
    if ["a", "font", "span"].contains(&name) && td.is_empty() {
        return true;
    }
    ["a", "font", "s", "span", "strike", "u"].contains(&name) && ["line-through", "underline", "overline", "none"].contains(&td.as_str())
}

/// The inline text-decoration value (shorthand or line longhand).
pub(super) fn text_decoration(r: &Root, n: N) -> String {
    let v = dom::style_get(r, n, "text-decoration");
    if v.is_empty() { dom::style_get(r, n, "text-decoration-line") } else { v }
}

/// https://w3c.github.io/editing/docs/execCommand/#formattable-node
pub fn is_formattable_node(r: &mut Root, n: N) -> bool {
    is_editable(r, Some(n)) && is_visible(r, Some(n)) && (dom::is_text(r, n) || is_html_in(r, Some(n), &["img", "br"]))
}

/// normalizeColor: the computed form of a specified color, None when invalid/currentcolor.
pub fn normalize_color(r: &mut Root, color: &str) -> V {
    if color.eq_ignore_ascii_case("currentcolor") {
        return None;
    }
    if let Some(v) = r.js.editing.exec.colors.get(color) {
        return v.clone();
    }
    let body = r.doc.query_selector("body").ok().flatten();
    let out = body.and_then(|body| {
        let outer = dom::create_element(r, "span");
        dom::append(r, body, outer);
        dom::style_set(r, outer, "color", "black");
        let inner = dom::create_element(r, "span");
        dom::append(r, outer, inner);
        dom::style_set(r, inner, "color", color);
        let mut c = dom::computed(r, inner, "color");
        if c == "rgb(0, 0, 0)" {
            dom::style_set(r, outer, "color", "white");
            if dom::computed(r, inner, "color") != "rgb(0, 0, 0)" {
                dom::remove(r, outer);
                return None;
            }
        }
        dom::remove(r, outer);
        if let Some(x) = c.strip_prefix("rgba(").and_then(|x| x.strip_suffix(", 1)")) {
            c = format!("rgb({x})");
        }
        if c == "transparent" {
            c = "rgba(0, 0, 0, 0)".into();
        }
        Some(c)
    });
    r.js.editing.exec.colors.insert(color.to_string(), out.clone());
    out
}

/// parseSimpleColor: "#rrggbb" for an opaque color.
pub fn parse_simple_color(r: &mut Root, color: &str) -> V {
    let c = normalize_color(r, color)?;
    let inner = c.strip_prefix("rgb(")?.strip_suffix(')')?;
    let v: Vec<u8> = inner.split(", ").map(|x| x.parse().ok()).collect::<Option<_>>()?;
    (v.len() == 3).then(|| format!("#{:02x}{:02x}{:02x}", v[0], v[1], v[2]))
}

pub(super) fn is_color_cmd(cmd: &str) -> bool {
    matches!(cmd, "backcolor" | "forecolor" | "hilitecolor")
}

/// https://w3c.github.io/editing/docs/execCommand/#equivalent-values
pub fn equivalent(r: &mut Root, cmd: &str, a: &V, b: &V) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            if is_color_cmd(cmd) {
                return normalize_color(r, x) == normalize_color(r, y);
            }
            if cmd == "bold" {
                return x == y || matches!((x.as_str(), y.as_str()), ("bold", "700") | ("700", "bold") | ("normal", "400") | ("400", "normal"));
            }
            x == y
        }
        _ => false,
    }
}

/// CSS absolute-size keyword -> computed px at the initial medium (16px).
pub(super) fn keyword_px(k: &str) -> Option<&'static str> {
    Some(match k {
        "x-small" => "10px",
        "small" => "13px",
        "medium" => "16px",
        "large" => "18px",
        "x-large" => "24px",
        "xx-large" => "32px",
        "xxx-large" => "48px",
        _ => return None,
    })
}

/// https://w3c.github.io/editing/docs/execCommand/#loosely-equivalent-values
pub fn loosely_equivalent(r: &mut Root, cmd: &str, a: &V, b: &V) -> bool {
    if equivalent(r, cmd, a, b) {
        return true;
    }
    if cmd != "fontsize" {
        return false;
    }
    let (Some(a), Some(b)) = (a, b) else { return false };
    keyword_px(b) == Some(a.as_str()) || keyword_px(a) == Some(b.as_str())
}

pub(super) fn computed(r: &mut Root, n: N, p: &str) -> String {
    dom::computed(r, n, p)
}

/// https://w3c.github.io/editing/docs/execCommand/#effective-command-value
pub fn effective_value(r: &mut Root, node: N, cmd: &str) -> V {
    let is_el = |r: &Root, n: N| dom::kind(r, n) == Kind::Element;
    let mut node = node;
    if !is_el(r, node) {
        node = dom::parent(r, node).filter(|&p| is_el(r, p))?;
    }
    match cmd {
        "createlink" | "unlink" => {
            let mut n = Some(node);
            while let Some(x) = n {
                if is_tag(r, Some(x), "a") && dom::attr(r, x, "href").is_some() {
                    return dom::attr(r, x, "href").map(str::to_string);
                }
                n = dom::parent(r, x);
            }
            None
        }
        "backcolor" | "hilitecolor" => {
            loop {
                let bg = computed(r, node, "background-color");
                let transparent = bg == "rgba(0, 0, 0, 0)" || bg.is_empty() || bg == "transparent";
                match dom::parent(r, node).filter(|&p| is_el(r, p)) {
                    Some(p) if transparent => node = p,
                    _ => return Some(bg),
                }
            }
        }
        "subscript" | "superscript" => {
            let (mut sub, mut sup) = (false, false);
            let mut n = Some(node);
            while is_inline(r, n) {
                if is_tag(r, n, "sub") {
                    sub = true;
                } else if is_tag(r, n, "sup") {
                    sup = true;
                }
                n = n.and_then(|x| dom::parent(r, x));
            }
            match (sub, sup) {
                (true, true) => Some("mixed".into()),
                (true, false) => Some("subscript".into()),
                (false, true) => Some("superscript".into()),
                _ => None,
            }
        }
        "strikethrough" | "underline" => {
            let want = if cmd == "underline" { "underline" } else { "line-through" };
            let mut n = Some(node);
            while let Some(x) = n.filter(|&x| is_el(r, x)) {
                if computed(r, x, "text-decoration-line").contains(want) {
                    return Some(want.into());
                }
                n = dom::parent(r, x);
            }
            None
        }
        _ => Some(computed(r, node, relevant_css(cmd)?)),
    }
}

/// https://w3c.github.io/editing/docs/execCommand/#specified-command-value
pub fn specified_value(r: &mut Root, el: N, cmd: &str) -> V {
    if (cmd == "backcolor" || cmd == "hilitecolor") && computed(r, el, "display") != "inline" {
        return None;
    }
    match cmd {
        "createlink" | "unlink" => {
            return if is_tag(r, Some(el), "a") { dom::attr(r, el, "href").map(str::to_string) } else { None };
        }
        "subscript" | "superscript" => {
            return if is_tag(r, Some(el), "sup") {
                Some("superscript".into())
            } else if is_tag(r, Some(el), "sub") {
                Some("subscript".into())
            } else {
                None
            };
        }
        "strikethrough" | "underline" => {
            let want = if cmd == "underline" { "underline" } else { "line-through" };
            let td = text_decoration(r, el);
            if !td.is_empty() {
                return td.contains(want).then(|| want.to_string());
            }
            let tags: &[&str] = if cmd == "underline" { &["u"] } else { &["s", "strike"] };
            return is_html_in(r, Some(el), tags).then(|| want.to_string());
        }
        _ => {}
    }
    let prop = relevant_css(cmd)?;
    let v = dom::style_get(r, el, prop);
    if !v.is_empty() {
        return Some(v);
    }
    if is_tag(r, Some(el), "font") {
        if prop == "color" {
            if let Some(c) = dom::attr(r, el, "color") {
                return Some(legacy_color(c));
            }
        }
        if prop == "font-family" {
            if let Some(f) = dom::attr(r, el, "face") {
                return Some(f.to_string());
            }
        }
        if prop == "font-size" {
            if let Some(s) = dom::attr(r, el, "size") {
                let n = legacy_size_attr(s);
                return Some(LEGACY_KEYWORDS[n as usize - 1].to_string());
            }
        }
    }
    let name = if is_html(r, Some(el)) { dom::name(r, el) } else { "" };
    if prop == "font-weight" && (name == "b" || name == "strong") {
        return Some("bold".into());
    }
    if prop == "font-style" && (name == "i" || name == "em") {
        return Some("italic".into());
    }
    None
}

/// HTMLFontElement.color reflects the attribute as-is.
pub(super) fn legacy_color(c: &str) -> String {
    c.to_string()
}

/// `<font size>`: parseInt, clamped to 1..=7 (relative values against 3).
pub(super) fn legacy_size_attr(s: &str) -> i32 {
    let t = s.trim();
    let (sign, digits) = match t.as_bytes().first() {
        Some(b'+') => (1, &t[1..]),
        Some(b'-') => (-1, &t[1..]),
        _ => (0, t),
    };
    let d: String = digits.chars().take_while(|c| c.is_ascii_digit()).collect();
    let v: i32 = d.parse().unwrap_or(if sign == 0 { 3 } else { 0 });
    let v = match sign {
        1 => 3 + v,
        -1 => 3 - v,
        _ => v,
    };
    v.clamp(1, 7)
}

pub const LEGACY_KEYWORDS: [&str; 7] = ["x-small", "small", "medium", "large", "x-large", "xx-large", "xxx-large"];
