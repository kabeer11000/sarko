//! Cascade and computed style.

use crate::css::{self, Selector, Sheet};
use crate::dom::{Dom, Kind, NodeId, DOCUMENT};
use std::collections::HashMap;

pub const UA_CSS: &str = r#"
html, address, blockquote, body, center, dd, details, dialog, dir, div, dl, dt, fieldset, figcaption,
figure, footer, form, h1, h2, h3, h4, h5, h6, header, hgroup, hr, legend, main, menu, nav, ol, p, pre,
section, summary, ul, article, aside, search { display: block }
head, script, style, link, meta, title, template, noscript, datalist, [hidden], input[type=hidden],
area, base, param, source, track, iframe, svg, canvas, video, audio, object, embed, dialog:not([open]) { display: none }
body { margin: 8px; line-height: 1.25 }
h1 { font-size: 2em; margin: 0.67em 0; font-weight: bold }
h2 { font-size: 1.5em; margin: 0.83em 0; font-weight: bold }
h3 { font-size: 1.17em; margin: 1em 0; font-weight: bold }
h4 { margin: 1.33em 0; font-weight: bold }
h5 { font-size: 0.83em; margin: 1.67em 0; font-weight: bold }
h6 { font-size: 0.67em; margin: 2.33em 0; font-weight: bold }
p, dl, blockquote, figure, pre { margin: 1em 0 }
blockquote, figure { margin-left: 40px; margin-right: 40px }
ul, ol, menu, dir { margin: 1em 0; padding-left: 40px }
ul ul, ol ul, ul ol, ol ol { margin: 0 }
ol { list-style-type: decimal }
li { display: list-item }
dd { margin-left: 40px }
b, strong, th { font-weight: bold }
i, em, cite, var, dfn, address { font-style: italic }
code, kbd, samp, tt, pre { font-family: monospace }
pre, xmp, listing, plaintext { white-space: pre }
a:link { color: #0645ad; text-decoration: underline }
u, ins { text-decoration: underline }
s, strike, del { text-decoration: line-through }
small { font-size: 0.83em }
big { font-size: 1.17em }
sub, sup { font-size: 0.83em }
mark { background-color: yellow; color: black }
center { text-align: center }
hr { border: 1px solid #a0a0a0; margin: 0.5em 0 }
table { display: table; border-spacing: 2px }
tr { display: table-row }
td, th { display: table-cell; padding: 1px; vertical-align: middle }
th { text-align: center }
caption { display: block; text-align: center }
thead, tbody, tfoot { display: table-row-group }
img { display: inline-block }
input, button, select, textarea { display: inline-block; font-size: 13.33px; border: 1px solid #767676;
  padding: 1px 4px; background-color: #ffffff; color: #000000 }
button, input[type=submit], input[type=button], input[type=reset] { background-color: #efefef; padding: 1px 6px }
textarea { font-family: monospace }
fieldset { border: 1px solid #c0c0c0; margin: 0 2px; padding: 0.35em 0.75em 0.625em }
legend { padding: 0 2px }
summary { display: block }
details:not([open]) > :not(summary) { display: none }
"#;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub const BLACK: Rgba = Rgba(0, 0, 0, 255);
    pub const NONE: Rgba = Rgba(0, 0, 0, 0);
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Len {
    Auto,
    Px(f32),
    Pct(f32),
}

impl Len {
    pub fn resolve(self, of: f32) -> Option<f32> {
        match self {
            Len::Auto => None,
            Len::Px(v) => Some(v),
            Len::Pct(p) => Some(p / 100.0 * of),
        }
    }
    pub fn or0(self, of: f32) -> f32 {
        self.resolve(of).unwrap_or(0.0)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Display {
    Inline,
    Block,
    InlineBlock,
    ListItem,
    Table,
    TableRow,
    TableCell,
    TableRowGroup,
    Flex,
    InlineFlex,
    None,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ListStyle {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
}

#[derive(Clone, Debug)]
pub struct Style {
    pub display: Display,
    pub color: Rgba,
    pub bg: Rgba,
    pub font_size: f32,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    pub underline: bool,
    pub strike: bool,
    pub align: Align,
    pub pre: bool,
    pub nowrap: bool,
    pub upper: bool,
    pub margin: [Len; 4], // top right bottom left
    pub padding: [Len; 4],
    pub border: [f32; 4],
    pub border_color: [Rgba; 4],
    pub width: Len,
    pub height: Len,
    pub max_width: Len,
    pub min_width: Len,
    pub border_box: bool,
    pub line_height: f32, // multiple of font size if < 0, absolute px otherwise
    pub list: ListStyle,
    pub visible: bool,
    pub flex_column: bool,
    pub float: bool,
    pub spacing: f32, // border-spacing
    pub valign: u8,   // 0 top/baseline, 1 middle, 2 bottom (table cells)
    pub justify: u8,  // flex: 0 start, 1 center, 2 end, 3 space-between
    pub items_center: bool,
}

impl Style {
    pub fn initial() -> Style {
        Style {
            display: Display::Inline,
            color: Rgba::BLACK,
            bg: Rgba::NONE,
            font_size: 16.0,
            bold: false,
            italic: false,
            mono: false,
            underline: false,
            strike: false,
            align: Align::Left,
            pre: false,
            nowrap: false,
            upper: false,
            margin: [Len::Px(0.0); 4],
            padding: [Len::Px(0.0); 4],
            border: [0.0; 4],
            border_color: [Rgba::BLACK; 4],
            width: Len::Auto,
            height: Len::Auto,
            max_width: Len::Auto,
            min_width: Len::Auto,
            border_box: false,
            line_height: -1.2,
            list: ListStyle::Disc,
            visible: true,
            flex_column: false,
            float: false,
            spacing: 0.0,
            valign: 0,
            justify: 0,
            items_center: false,
        }
    }

    /// Fresh style for a child: inherited properties copied, the rest reset.
    fn inherit(&self) -> Style {
        Style {
            color: self.color,
            font_size: self.font_size,
            bold: self.bold,
            italic: self.italic,
            mono: self.mono,
            underline: self.underline,
            strike: self.strike,
            align: self.align,
            pre: self.pre,
            nowrap: self.nowrap,
            upper: self.upper,
            line_height: self.line_height,
            list: self.list,
            visible: self.visible,
            spacing: self.spacing,
            ..Style::initial()
        }
    }

    pub fn line_px(&self) -> f32 {
        if self.line_height < 0.0 { -self.line_height * self.font_size } else { self.line_height }
    }

    pub fn is_blockish(&self) -> bool {
        matches!(
            self.display,
            Display::Block | Display::ListItem | Display::Table | Display::Flex | Display::TableRow | Display::TableRowGroup
        ) && !self.float
    }
}

fn named(name: &str) -> Option<Rgba> {
    let rgb = match name {
        "black" => 0x000000,
        "white" => 0xffffff,
        "red" => 0xff0000,
        "green" => 0x008000,
        "blue" => 0x0000ff,
        "yellow" => 0xffff00,
        "orange" => 0xffa500,
        "purple" => 0x800080,
        "gray" | "grey" => 0x808080,
        "silver" => 0xc0c0c0,
        "maroon" => 0x800000,
        "navy" => 0x000080,
        "teal" => 0x008080,
        "olive" => 0x808000,
        "lime" => 0x00ff00,
        "aqua" | "cyan" => 0x00ffff,
        "fuchsia" | "magenta" => 0xff00ff,
        "pink" => 0xffc0cb,
        "brown" => 0xa52a2a,
        "darkgray" | "darkgrey" => 0xa9a9a9,
        "lightgray" | "lightgrey" => 0xd3d3d3,
        "dimgray" | "dimgrey" => 0x696969,
        "whitesmoke" => 0xf5f5f5,
        "gainsboro" => 0xdcdcdc,
        "darkblue" => 0x00008b,
        "darkred" => 0x8b0000,
        "darkgreen" => 0x006400,
        "lightblue" => 0xadd8e6,
        "skyblue" => 0x87ceeb,
        "steelblue" => 0x4682b4,
        "royalblue" => 0x4169e1,
        "dodgerblue" => 0x1e90ff,
        "crimson" => 0xdc143c,
        "tomato" => 0xff6347,
        "gold" => 0xffd700,
        "beige" => 0xf5f5dc,
        "ivory" => 0xfffff0,
        "linen" => 0xfaf0e6,
        "lavender" => 0xe6e6fa,
        "coral" => 0xff7f50,
        "salmon" => 0xfa8072,
        "indigo" => 0x4b0082,
        "violet" => 0xee82ee,
        "tan" => 0xd2b48c,
        "khaki" => 0xf0e68c,
        "chocolate" => 0xd2691e,
        "firebrick" => 0xb22222,
        "seagreen" => 0x2e8b57,
        "forestgreen" => 0x228b22,
        "slategray" | "slategrey" => 0x708090,
        "darkslategray" | "darkslategrey" => 0x2f4f4f,
        "lightyellow" => 0xffffe0,
        "aliceblue" => 0xf0f8ff,
        "ghostwhite" => 0xf8f8ff,
        "honeydew" => 0xf0fff0,
        "mintcream" => 0xf5fffa,
        "snow" => 0xfffafa,
        "transparent" => return Some(Rgba::NONE),
        _ => return None,
    };
    Some(Rgba((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255))
}

pub fn parse_color(v: &str) -> Option<Rgba> {
    let v = v.trim().to_ascii_lowercase();
    if let Some(hex) = v.strip_prefix('#') {
        let h = |s: &str| u8::from_str_radix(s, 16).ok();
        let d = |c: char| h(&format!("{c}{c}"));
        let c: Vec<char> = hex.chars().collect();
        return match c.len() {
            3 => Some(Rgba(d(c[0])?, d(c[1])?, d(c[2])?, 255)),
            4 => Some(Rgba(d(c[0])?, d(c[1])?, d(c[2])?, d(c[3])?)),
            6 => Some(Rgba(h(&hex[0..2])?, h(&hex[2..4])?, h(&hex[4..6])?, 255)),
            8 => Some(Rgba(h(&hex[0..2])?, h(&hex[2..4])?, h(&hex[4..6])?, h(&hex[6..8])?)),
            _ => None,
        };
    }
    if let Some(args) = v.strip_prefix("rgba(").or(v.strip_prefix("rgb(")) {
        let args = args.trim_end_matches(')').replace(['/', ','], " ");
        let parts: Vec<&str> = args.split_whitespace().collect();
        if parts.len() < 3 {
            return None;
        }
        let ch = |s: &str| -> Option<u8> {
            Some(match s.strip_suffix('%') {
                Some(p) => (p.parse::<f32>().ok()? * 2.55) as u8,
                None => s.parse::<f32>().ok()?.clamp(0.0, 255.0) as u8,
            })
        };
        let a = match parts.get(3) {
            Some(a) => match a.strip_suffix('%') {
                Some(p) => (p.parse::<f32>().ok()? * 2.55) as u8,
                None => (a.parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0) as u8,
            },
            None => 255,
        };
        return Some(Rgba(ch(parts[0])?, ch(parts[1])?, ch(parts[2])?, a));
    }
    named(&v)
}

/// Parse a length. `em` is the element's font size, `rem` the root's.
pub fn parse_len(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<Len> {
    let v = v.trim().to_ascii_lowercase();
    if v == "auto" {
        return Some(Len::Auto);
    }
    if let Some(inner) = v.strip_prefix("calc(") {
        // ponytail: calc() only handles a single term; full expression parsing if sites need it.
        return parse_len(inner.trim_end_matches(')'), em, rem, vw, vh);
    }
    let split = v.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+')).unwrap_or(v.len());
    let (num, unit) = v.split_at(split);
    let n: f32 = num.parse().ok()?;
    Some(match unit {
        "px" | "" => Len::Px(n),
        "em" => Len::Px(n * em),
        "rem" => Len::Px(n * rem),
        "%" => Len::Pct(n),
        "pt" => Len::Px(n * 4.0 / 3.0),
        "pc" => Len::Px(n * 16.0),
        "in" => Len::Px(n * 96.0),
        "cm" => Len::Px(n * 96.0 / 2.54),
        "mm" => Len::Px(n * 96.0 / 25.4),
        "vw" => Len::Px(n * vw / 100.0),
        "vh" => Len::Px(n * vh / 100.0),
        "ch" | "ex" => Len::Px(n * em * 0.5),
        _ => return None,
    })
}

/// Rules indexed by the key of their rightmost compound so each element only tests
/// plausible selectors.
struct Index<'a> {
    by_id: HashMap<&'a str, Vec<Cand<'a>>>,
    by_class: HashMap<&'a str, Vec<Cand<'a>>>,
    by_tag: HashMap<&'a str, Vec<Cand<'a>>>,
    rest: Vec<Cand<'a>>,
}

#[derive(Clone, Copy)]
struct Cand<'a> {
    origin: u8,
    order: u32,
    sel: &'a Selector,
    rule: &'a css::Rule,
}

impl<'a> Index<'a> {
    fn new(sheets: &'a [(u8, Sheet)], vw: f32) -> Index<'a> {
        let mut ix = Index { by_id: HashMap::new(), by_class: HashMap::new(), by_tag: HashMap::new(), rest: Vec::new() };
        let mut order = 0;
        for (origin, sheet) in sheets {
            for rule in &sheet.rules {
                if rule.media.is_some_and(|m| !m.ok(vw)) {
                    continue;
                }
                for sel in &rule.selectors {
                    order += 1;
                    let c = Cand { origin: *origin, order, sel, rule };
                    let last = &sel.parts.last().unwrap().0;
                    if let Some(id) = &last.id {
                        ix.by_id.entry(id.as_str()).or_default().push(c);
                    } else if let Some(k) = last.classes.first() {
                        ix.by_class.entry(k.as_str()).or_default().push(c);
                    } else if let Some(t) = &last.tag {
                        ix.by_tag.entry(t.as_str()).or_default().push(c);
                    } else {
                        ix.rest.push(c);
                    }
                }
            }
        }
        ix
    }
}

pub struct Env {
    pub vw: f32,
    pub vh: f32,
}

/// Compute styles for every node (text nodes get their parent's style).
pub fn compute(dom: &Dom, sheets: &[(u8, Sheet)], env: &Env) -> Vec<Style> {
    let ix = Index::new(sheets, env.vw);
    let mut styles: Vec<Style> = vec![Style::initial(); dom.nodes.len()];
    let mut root_font = 16.0;
    for n in dom.descendants(DOCUMENT) {
        let p = dom.parent(n);
        let parent = if p == DOCUMENT { Style::initial() } else { styles[p as usize].clone() };
        styles[n as usize] = match &dom.node(n).kind {
            Kind::Element { tag, .. } => {
                let s = style_element(dom, n, tag, &parent, &ix, root_font, env);
                if tag == "html" {
                    root_font = s.font_size;
                }
                s
            }
            _ => parent,
        };
    }
    styles
}

fn style_element<'a>(dom: &Dom, n: NodeId, tag: &str, parent: &Style, ix: &Index<'a>, root_font: f32, env: &Env) -> Style {
    let mut cands: Vec<Cand<'a>> = Vec::new();
    let mut push = |list: Option<&Vec<Cand<'a>>>| {
        if let Some(list) = list {
            cands.extend(list.iter().filter(|c| css::matches(dom, n, c.sel)).copied());
        }
    };
    if let Some(id) = dom.attr(n, "id") {
        push(ix.by_id.get(id));
    }
    if let Some(cls) = dom.attr(n, "class") {
        for k in cls.split_ascii_whitespace() {
            push(ix.by_class.get(k));
        }
    }
    push(ix.by_tag.get(tag));
    push(Some(&ix.rest));

    // (important, origin, specificity, order, decl)
    let mut decls: Vec<(bool, u8, u32, u32, &str, &str)> = Vec::new();
    for c in &cands {
        for d in &c.rule.decls {
            decls.push((d.important, c.origin, c.sel.spec, c.order, &d.name, &d.value));
        }
    }
    let pres = presentational(dom, n, tag);
    for (k, v) in &pres {
        decls.push((false, 1, 0, 0, k, v));
    }
    let inline = dom.attr(n, "style").map(css::parse_decls).unwrap_or_default();
    for d in &inline {
        decls.push((d.important, 3, 0, 0, &d.name, &d.value));
    }
    decls.sort_by_key(|d| (d.0, d.1, d.2, d.3));

    let mut s = parent.inherit();
    // font-size first: em units depend on it.
    if let Some(d) = decls.iter().rev().find(|d| d.4 == "font-size") {
        s.font_size = font_size(d.5, parent.font_size, root_font, env).unwrap_or(parent.font_size);
    }
    for d in &decls {
        if d.4 == "font" {
            if let Some(sz) = d.5.split_whitespace().find_map(|t| font_size(t.split('/').next().unwrap(), parent.font_size, root_font, env)) {
                s.font_size = sz;
            }
        }
    }
    for d in &decls {
        apply(&mut s, parent, d.4, d.5, root_font, env);
    }
    if let Display::TableCell = s.display {
        if let Some(t) = table_of(dom, n) {
            if let Some(cp) = dom.attr(t, "cellpadding").and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok()) {
                if !decls.iter().any(|d| d.4.starts_with("padding") && d.1 > 0) {
                    s.padding = [Len::Px(cp); 4];
                }
            }
            if dom.attr(t, "border").is_some_and(|b| b != "0") && s.border == [0.0; 4] {
                s.border = [1.0; 4];
                s.border_color = [Rgba(128, 128, 128, 255); 4];
            }
        }
    }
    if tag == "table" {
        if let Some(cs) = dom.attr(n, "cellspacing").and_then(|v| v.trim().parse::<f32>().ok()) {
            s.spacing = cs;
        }
    }
    s
}

fn table_of(dom: &Dom, mut n: NodeId) -> Option<NodeId> {
    for _ in 0..3 {
        n = dom.parent(n);
        if dom.is_tag(n, "table") {
            return Some(n);
        }
    }
    None
}

/// Legacy HTML attributes mapped to CSS, at lowest author priority.
fn presentational(dom: &Dom, n: NodeId, tag: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let px = |v: &str| if v.ends_with('%') { v.to_string() } else { format!("{}px", v.trim_end_matches("px")) };
    if let Some(v) = dom.attr(n, "bgcolor") {
        out.push(("background-color".into(), v.to_string()));
    }
    if matches!(tag, "td" | "th" | "table" | "img" | "col" | "hr" | "iframe" | "canvas" | "video" | "input") {
        if let Some(v) = dom.attr(n, "width") {
            out.push(("width".into(), px(v)));
        }
        if let Some(v) = dom.attr(n, "height") {
            out.push(("height".into(), px(v)));
        }
    }
    if let Some(v) = dom.attr(n, "valign") {
        out.push(("vertical-align".into(), v.to_string()));
    }
    if let Some(v) = dom.attr(n, "align") {
        let v = v.to_ascii_lowercase();
        if tag == "table" && v == "center" {
            out.push(("margin-left".into(), "auto".into()));
            out.push(("margin-right".into(), "auto".into()));
        } else if matches!(tag, "td" | "th" | "tr" | "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
            out.push(("text-align".into(), v));
        }
    }
    if tag == "font" {
        if let Some(c) = dom.attr(n, "color") {
            out.push(("color".into(), c.to_string()));
        }
        if let Some(sz) = dom.attr(n, "size").and_then(|v| v.trim().parse::<i32>().ok()) {
            let px = [10, 13, 16, 18, 24, 32, 48][(sz.clamp(1, 7) - 1) as usize];
            out.push(("font-size".into(), format!("{px}px")));
        }
    }
    if tag == "body" {
        if let Some(c) = dom.attr(n, "text") {
            out.push(("color".into(), c.to_string()));
        }
    }
    if tag == "input" {
        let t = dom.attr(n, "type").unwrap_or("text").to_ascii_lowercase();
        if matches!(t.as_str(), "checkbox" | "radio") {
            out.push(("width".into(), "13px".into()));
            out.push(("height".into(), "13px".into()));
            out.push(("padding".into(), "0".into()));
        } else if let Some(sz) = dom.attr(n, "size").and_then(|v| v.parse::<f32>().ok()) {
            out.push(("width".into(), format!("{}px", sz * 7.0)));
        }
    }
    out
}

fn font_size(v: &str, parent: f32, root: f32, env: &Env) -> Option<f32> {
    let v = v.trim().to_ascii_lowercase();
    let kw = match v.as_str() {
        "xx-small" => Some(9.0),
        "x-small" => Some(10.0),
        "small" => Some(13.0),
        "medium" => Some(16.0),
        "large" => Some(18.0),
        "x-large" => Some(24.0),
        "xx-large" => Some(32.0),
        "smaller" => Some(parent / 1.2),
        "larger" => Some(parent * 1.2),
        "inherit" => Some(parent),
        _ => None,
    };
    if kw.is_some() {
        return kw;
    }
    match parse_len(&v, parent, root, env.vw, env.vh)? {
        Len::Px(p) if p > 0.0 => Some(p),
        Len::Pct(p) => Some(parent * p / 100.0),
        _ => None,
    }
}

fn sides<T: Copy>(vals: &[T]) -> Option<[T; 4]> {
    Some(match vals.len() {
        1 => [vals[0]; 4],
        2 => [vals[0], vals[1], vals[0], vals[1]],
        3 => [vals[0], vals[1], vals[2], vals[1]],
        4 => [vals[0], vals[1], vals[2], vals[3]],
        _ => return None,
    })
}

fn border_width(t: &str) -> Option<f32> {
    match t {
        "thin" => Some(1.0),
        "medium" => Some(3.0),
        "thick" => Some(5.0),
        _ => match parse_len(t, 16.0, 16.0, 0.0, 0.0)? {
            Len::Px(p) => Some(p),
            _ => None,
        },
    }
}

/// Parse `border` shorthand tokens: (width, color, hidden).
fn border_parts(v: &str, current: Rgba) -> (f32, Rgba) {
    let mut w = 3.0;
    let mut color = current;
    let mut none = false;
    for t in v.split_whitespace() {
        let t = t.to_ascii_lowercase();
        if t == "none" || t == "hidden" || t == "0" {
            none = true;
        } else if let Some(x) = border_width(&t) {
            w = x;
        } else if let Some(c) = parse_color(&t) {
            color = c;
        }
    }
    (if none { 0.0 } else { w }, color)
}

fn apply(s: &mut Style, parent: &Style, name: &str, value: &str, rem: f32, env: &Env) {
    let v = value.trim();
    let lower = v.to_ascii_lowercase();
    let em = s.font_size;
    let len = |t: &str| parse_len(t, em, rem, env.vw, env.vh);
    let lens = |t: &str| -> Option<[Len; 4]> {
        let parts: Option<Vec<Len>> = t.split_whitespace().map(|x| len(x)).collect();
        sides(&parts?)
    };
    if lower == "inherit" {
        match name {
            "color" => s.color = parent.color,
            "background-color" | "background" => s.bg = parent.bg,
            "display" => s.display = parent.display,
            "text-align" => s.align = parent.align,
            _ => {}
        }
        return;
    }
    match name {
        "display" => {
            let first = lower.split_whitespace().next().unwrap_or("");
            s.display = match first {
                "none" => Display::None,
                "block" | "flow-root" => Display::Block,
                "inline" | "contents" => Display::Inline,
                "inline-block" => Display::InlineBlock,
                "list-item" => Display::ListItem,
                "table" | "inline-table" => Display::Table,
                "table-row" => Display::TableRow,
                "table-cell" => Display::TableCell,
                "table-row-group" | "table-header-group" | "table-footer-group" => Display::TableRowGroup,
                "flex" | "grid" => Display::Flex,
                "inline-flex" | "inline-grid" => Display::InlineFlex,
                _ => s.display,
            };
            if first == "grid" {
                s.flex_column = true; // ponytail: grid is stacked, real track sizing later
            }
        }
        "flex-direction" => s.flex_column = lower.starts_with("column"),
        "float" => s.float = lower == "left" || lower == "right",
        "position" => {}
        "visibility" => s.visible = lower != "hidden" && lower != "collapse",
        "color" => {
            if let Some(c) = parse_color(&lower) {
                s.color = if lower == "currentcolor" { parent.color } else { c };
            }
        }
        "background-color" => {
            if let Some(c) = parse_color(&lower) {
                s.bg = c;
            }
        }
        "background" => {
            if lower == "none" || lower == "transparent" {
                s.bg = Rgba::NONE;
            }
            for t in css::split_top(&lower, b' ') {
                if let Some(c) = parse_color(t) {
                    s.bg = c;
                }
            }
        }
        "font-weight" => s.bold = matches!(lower.as_str(), "bold" | "bolder" | "600" | "700" | "800" | "900"),
        "font-style" => s.italic = lower == "italic" || lower == "oblique",
        "font-family" => s.mono = lower.contains("mono") || lower.contains("courier") || lower.contains("consol"),
        "font" => {
            s.bold = lower.split_whitespace().any(|t| matches!(t, "bold" | "600" | "700" | "800" | "900"));
            s.italic = lower.contains("italic");
            s.mono = lower.contains("mono") || lower.contains("courier");
            if let Some(lh) = lower.split_whitespace().find_map(|t| t.split_once('/').map(|x| x.1.to_string())) {
                apply(s, parent, "line-height", &lh, rem, env);
            }
        }
        "text-decoration" | "text-decoration-line" => {
            s.underline = lower.contains("underline");
            s.strike = lower.contains("line-through");
        }
        "text-align" => {
            s.align = match lower.as_str() {
                "center" | "-webkit-center" => Align::Center,
                "right" | "end" | "-webkit-right" => Align::Right,
                _ => Align::Left,
            }
        }
        "text-transform" => s.upper = lower == "uppercase",
        "white-space" => {
            s.pre = lower.starts_with("pre") && lower != "pre-line";
            s.nowrap = lower == "nowrap" || lower == "pre";
        }
        "line-height" => {
            if lower == "normal" {
                s.line_height = -1.2;
            } else if let Ok(f) = lower.parse::<f32>() {
                s.line_height = -f;
            } else if let Some(l) = len(&lower) {
                s.line_height = match l {
                    Len::Px(p) => p,
                    Len::Pct(p) => p / 100.0 * em,
                    Len::Auto => -1.2,
                };
            }
        }
        "list-style-type" | "list-style" => {
            for t in lower.split_whitespace() {
                s.list = match t {
                    "none" => ListStyle::None,
                    "disc" => ListStyle::Disc,
                    "circle" => ListStyle::Circle,
                    "square" => ListStyle::Square,
                    "decimal" | "decimal-leading-zero" | "lower-alpha" | "upper-alpha" | "lower-roman" | "upper-roman"
                    | "lower-latin" | "upper-latin" => ListStyle::Decimal,
                    _ => continue,
                };
            }
        }
        "margin" => {
            if let Some(m) = lens(&lower) {
                s.margin = m;
            }
        }
        "padding" => {
            if let Some(p) = lens(&lower) {
                s.padding = p;
            }
        }
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left" | "padding-top" | "padding-right"
        | "padding-bottom" | "padding-left" => {
            if let Some(l) = len(&lower) {
                let i = side_index(name);
                if name.starts_with("margin") { s.margin[i] = l } else { s.padding[i] = l }
            }
        }
        "margin-inline" | "padding-inline" | "margin-block" | "padding-block" => {
            let parts: Vec<Len> = lower.split_whitespace().filter_map(|x| len(x)).collect();
            if let (Some(&a), b) = (parts.first(), parts.get(1).copied()) {
                let b = b.unwrap_or(a);
                let arr = if name.starts_with("margin") { &mut s.margin } else { &mut s.padding };
                if name.ends_with("inline") {
                    arr[3] = a;
                    arr[1] = b;
                } else {
                    arr[0] = a;
                    arr[2] = b;
                }
            }
        }
        "border" => {
            let (w, c) = border_parts(&lower, s.color);
            s.border = [w; 4];
            s.border_color = [c; 4];
        }
        "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let (w, c) = border_parts(&lower, s.color);
            let i = side_index(name);
            s.border[i] = w;
            s.border_color[i] = c;
        }
        "border-width" => {
            let parts: Option<Vec<f32>> = lower.split_whitespace().map(border_width).collect();
            if let Some(w) = parts.as_deref().and_then(sides) {
                s.border = w;
            }
        }
        "border-color" => {
            let parts: Option<Vec<Rgba>> = lower.split_whitespace().map(parse_color).collect();
            if let Some(c) = parts.as_deref().and_then(sides) {
                s.border_color = c;
            }
        }
        "border-style" => {
            if lower == "none" || lower == "hidden" {
                s.border = [0.0; 4];
            }
        }
        "border-spacing" => {
            if let Some(Len::Px(p)) = lower.split_whitespace().next().and_then(len) {
                s.spacing = p;
            }
        }
        "border-collapse" => {
            if lower == "collapse" {
                s.spacing = 0.0;
            }
        }
        "width" => s.width = len(&lower).unwrap_or(s.width),
        "height" => s.height = len(&lower).unwrap_or(s.height),
        "max-width" => s.max_width = if lower == "none" { Len::Auto } else { len(&lower).unwrap_or(s.max_width) },
        "min-width" => s.min_width = len(&lower).unwrap_or(s.min_width),
        "box-sizing" => s.border_box = lower == "border-box",
        "vertical-align" => {
            s.valign = match lower.as_str() {
                "middle" | "center" => 1,
                "bottom" => 2,
                _ => 0,
            }
        }
        "justify-content" => {
            s.justify = match lower.as_str() {
                "center" => 1,
                "flex-end" | "end" | "right" => 2,
                "space-between" | "space-around" | "space-evenly" => 3,
                _ => 0,
            }
        }
        "align-items" => s.items_center = lower == "center",
        _ => {}
    }
}

fn side_index(name: &str) -> usize {
    if name.ends_with("top") {
        0
    } else if name.ends_with("right") {
        1
    } else if name.ends_with("bottom") {
        2
    } else {
        3
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styled(src: &str, css: &str) -> (Dom, Vec<Style>) {
        let dom = crate::html::parse(src);
        let sheets = vec![(0, css::parse_sheet(UA_CSS)), (2, css::parse_sheet(css))];
        let st = compute(&dom, &sheets, &Env { vw: 1000.0, vh: 800.0 });
        (dom, st)
    }

    fn by_id(dom: &Dom, id: &str) -> usize {
        dom.descendants(0).into_iter().find(|&n| dom.attr(n, "id") == Some(id)).unwrap() as usize
    }

    #[test]
    fn cascade_order_and_inheritance() {
        let (d, s) = styled(
            "<div id=a class=k style='color:#00f'><p id=b>x</p></div><p id=c class=k>y</p>",
            "p{color:red} .k{color:green; font-size:20px} #c{color:rgb(1,2,3)} div p{font-size:1.5em}",
        );
        assert_eq!(s[by_id(&d, "a")].color, Rgba(0, 0, 255, 255)); // inline beats class
        assert_eq!(s[by_id(&d, "b")].color, Rgba(255, 0, 0, 255)); // own rule beats inherited
        assert_eq!(s[by_id(&d, "b")].font_size, 30.0); // em of inherited 20px
        assert_eq!(s[by_id(&d, "c")].color, Rgba(1, 2, 3, 255)); // id beats class
        assert_eq!(s[by_id(&d, "c")].display, Display::Block); // UA sheet
    }

    #[test]
    fn important_and_shorthands() {
        let (d, s) = styled(
            "<div id=a style='margin:1px'></div><table id=t cellspacing=0><tr><td id=c bgcolor=#ff0000>x</td></tr></table>",
            "#a{margin:5px 10px !important; border:2px solid #0f0; padding:1em} @media (max-width:500px){#a{color:red}}",
        );
        let a = &s[by_id(&d, "a")];
        assert_eq!(a.margin, [Len::Px(5.0), Len::Px(10.0), Len::Px(5.0), Len::Px(10.0)]);
        assert_eq!(a.border, [2.0; 4]);
        assert_eq!(a.border_color[0], Rgba(0, 255, 0, 255));
        assert_eq!(a.padding[0], Len::Px(16.0));
        assert_eq!(a.color, Rgba::BLACK); // media query does not apply at 1000px
        assert_eq!(s[by_id(&d, "c")].bg, Rgba(255, 0, 0, 255));
        assert_eq!(s[by_id(&d, "t")].spacing, 0.0);
    }
}
