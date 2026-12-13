//! CSS subset: rules, selector lists (type/#id/.class/[attr]/a few pseudo-classes,
//! all four combinators), declarations with !important, simple @media width queries.

use crate::dom::{Dom, NodeId, NONE};

pub struct Sheet {
    pub rules: Vec<Rule>,
}

pub struct Rule {
    pub selectors: Vec<Selector>,
    pub decls: Vec<Decl>,
    pub media: Option<Media>,
}

pub struct Decl {
    pub name: String,
    pub value: String,
    pub important: bool,
}

#[derive(Clone, Copy)]
pub struct Media {
    pub min_w: f32,
    pub max_w: f32,
}

impl Media {
    pub fn ok(&self, vw: f32) -> bool {
        vw >= self.min_w && vw <= self.max_w
    }
}

pub struct Selector {
    /// Left to right. `comb` is the combinator between this compound and the previous one.
    pub parts: Vec<(Compound, Comb)>,
    pub spec: u32,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Comb {
    None,
    Descendant,
    Child,
    Adjacent,
    Sibling,
}

#[derive(Default)]
pub struct Compound {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    attrs: Vec<(String, char, String)>, // op: ' ' exists, '=', '~', '^', '$', '*', '|'
    pseudos: Vec<Pseudo>,
    never: bool,
}

enum Pseudo {
    FirstChild,
    LastChild,
    OnlyChild,
    Nth(i32, i32, bool), // a, b, from_end
    Not(Box<Compound>),
    Root,
    Link,
    Empty,
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        rest = rest[i + 2..].find("*/").map_or("", |e| &rest[i + 2 + e + 2..]);
    }
    out.push_str(rest);
    out
}

/// Index of the matching close brace for the block starting at s[open] == '{'.
fn block_end(s: &[u8], open: usize) -> usize {
    let mut depth = 0;
    let mut quote = 0u8;
    for (i, &c) in s.iter().enumerate().skip(open) {
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
            continue;
        }
        match c {
            b'"' | b'\'' => quote = c,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    s.len()
}

pub fn parse_sheet(src: &str) -> Sheet {
    let src = strip_comments(src);
    let mut rules = Vec::new();
    parse_rules(&src, None, &mut rules);
    Sheet { rules }
}

fn parse_rules(s: &str, media: Option<Media>, out: &mut Vec<Rule>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b';' || b[i] == b'}') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let Some(open_rel) = s[i..].find(['{', ';']) else { break };
        let open = i + open_rel;
        let prelude = s[i..open].trim();
        if b[open] == b';' {
            i = open + 1; // @import / @charset
            continue;
        }
        let close = block_end(b, open);
        let body = &s[open + 1..close.min(s.len())];
        if let Some(at) = prelude.strip_prefix('@') {
            let lower = at.to_ascii_lowercase();
            if let Some(cond) = lower.strip_prefix("media") {
                if let Some(m) = parse_media(cond) {
                    let m = match media {
                        Some(o) => Media { min_w: m.min_w.max(o.min_w), max_w: m.max_w.min(o.max_w) },
                        None => m,
                    };
                    parse_rules(body, Some(m), out);
                }
            } else if lower.starts_with("supports") || lower.starts_with("layer") || lower.starts_with("container") {
                parse_rules(body, media, out);
            }
        } else {
            let selectors: Vec<Selector> = split_top(prelude, b',').iter().filter_map(|s| parse_selector(s)).collect();
            if !selectors.is_empty() {
                out.push(Rule { selectors, decls: parse_decls(body), media });
            }
        }
        i = close + 1;
    }
}

fn parse_media(cond: &str) -> Option<Media> {
    let cond = cond.trim();
    if cond.starts_with("not") || cond.contains("print") && !cond.contains("screen") || cond.contains("speech") {
        return None;
    }
    if cond.contains("prefers-color-scheme: dark") || cond.contains("prefers-color-scheme:dark") {
        return None;
    }
    let mut m = Media { min_w: 0.0, max_w: f32::INFINITY };
    // Only the first query of a comma list is considered.
    let first = cond.split(',').next().unwrap_or("");
    for part in first.split('(').skip(1) {
        let part = part.split(')').next().unwrap_or("").replace(' ', "");
        let num = |v: &str| -> f32 {
            let v = v.trim();
            if let Some(px) = v.strip_suffix("px") {
                px.parse().unwrap_or(0.0)
            } else if let Some(em) = v.strip_suffix("rem").or(v.strip_suffix("em")) {
                em.parse::<f32>().unwrap_or(0.0) * 16.0
            } else {
                v.parse().unwrap_or(0.0)
            }
        };
        if let Some(v) = part.strip_prefix("min-width:") {
            m.min_w = num(v);
        } else if let Some(v) = part.strip_prefix("max-width:") {
            m.max_w = num(v);
        } else if part.starts_with("hover:none") || part.starts_with("pointer:coarse") {
            return None;
        }
    }
    Some(m)
}

/// Split on `sep` outside parentheses, brackets and quotes.
pub fn split_top(s: &str, sep: u8) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, 0u8, 0);
    for (i, &c) in s.as_bytes().iter().enumerate() {
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
            continue;
        }
        match c {
            b'"' | b'\'' => quote = c,
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            _ if c == sep && depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

pub fn parse_decls(body: &str) -> Vec<Decl> {
    let mut out = Vec::new();
    for d in split_top(body, b';') {
        let Some((name, value)) = d.split_once(':') else { continue };
        let name = name.trim().to_ascii_lowercase();
        let mut value = value.trim();
        let mut important = false;
        if let Some(i) = value.to_ascii_lowercase().rfind("!important") {
            value = value[..i].trim();
            important = true;
        }
        if !name.is_empty() && !value.is_empty() {
            out.push(Decl { name, value: value.to_string(), important });
        }
    }
    out
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_' || c == '\\' || !c.is_ascii()
}

pub fn parse_selector(s: &str) -> Option<Selector> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut parts: Vec<(Compound, Comb)> = Vec::new();
    let mut comb = Comb::None;
    let mut spec = 0u32;
    loop {
        // combinator
        let mut saw_space = false;
        while i < chars.len() && chars[i].is_whitespace() {
            saw_space = true;
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        match chars[i] {
            '>' => {
                comb = Comb::Child;
                i += 1;
                continue;
            }
            '+' => {
                comb = Comb::Adjacent;
                i += 1;
                continue;
            }
            '~' => {
                comb = Comb::Sibling;
                i += 1;
                continue;
            }
            _ => {}
        }
        if saw_space && comb == Comb::None && !parts.is_empty() {
            comb = Comb::Descendant;
        }
        let (c, sp, next) = parse_compound(&chars, i)?;
        if next == i {
            return None;
        }
        spec += sp;
        parts.push((c, if parts.is_empty() { Comb::None } else { comb }));
        comb = Comb::None;
        i = next;
    }
    if parts.is_empty() { None } else { Some(Selector { parts, spec }) }
}

fn ident(chars: &[char], mut i: usize) -> (String, usize) {
    let start = i;
    while i < chars.len() && is_ident(chars[i]) {
        i += 1;
    }
    (chars[start..i].iter().collect(), i)
}

fn parse_compound(chars: &[char], mut i: usize) -> Option<(Compound, u32, usize)> {
    let mut c = Compound::default();
    let mut spec = 0;
    if i < chars.len() && chars[i] == '*' {
        i += 1;
    } else if i < chars.len() && is_ident(chars[i]) {
        let (t, n) = ident(chars, i);
        c.tag = Some(t.to_ascii_lowercase());
        spec += 1;
        i = n;
    }
    while i < chars.len() {
        match chars[i] {
            '#' => {
                let (t, n) = ident(chars, i + 1);
                c.id = Some(t);
                spec += 10000;
                i = n;
            }
            '.' => {
                let (t, n) = ident(chars, i + 1);
                c.classes.push(t);
                spec += 100;
                i = n;
            }
            '[' => {
                let end = chars[i..].iter().position(|&x| x == ']')? + i;
                let inner: String = chars[i + 1..end].iter().collect();
                let ops = ["~=", "^=", "$=", "*=", "|=", "="];
                let (name, op, val) = match ops.iter().find_map(|op| inner.find(op).map(|p| (p, *op))) {
                    Some((p, op)) => {
                        let v = inner[p + op.len()..].trim();
                        let v = v.trim_end_matches([' ', 'i', 's']).trim_matches(['"', '\'']);
                        (inner[..p].trim().to_ascii_lowercase(), op.chars().next().unwrap(), v.to_string())
                    }
                    None => (inner.trim().to_ascii_lowercase(), ' ', String::new()),
                };
                c.attrs.push((name, op, val));
                spec += 100;
                i = end + 1;
            }
            ':' => {
                let double = chars.get(i + 1) == Some(&':');
                let (name, mut n) = ident(chars, i + if double { 2 } else { 1 });
                let name = name.to_ascii_lowercase();
                let mut arg = String::new();
                if chars.get(n) == Some(&'(') {
                    let mut depth = 0;
                    let start = n + 1;
                    while n < chars.len() {
                        match chars[n] {
                            '(' => depth += 1,
                            ')' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                        n += 1;
                    }
                    arg = chars[start..n.min(chars.len())].iter().collect();
                    n += 1;
                }
                spec += 100;
                if double {
                    c.never = true; // pseudo-elements are not generated
                } else {
                    match name.as_str() {
                        "first-child" => c.pseudos.push(Pseudo::FirstChild),
                        "last-child" => c.pseudos.push(Pseudo::LastChild),
                        "only-child" => c.pseudos.push(Pseudo::OnlyChild),
                        "root" => c.pseudos.push(Pseudo::Root),
                        "link" | "any-link" => c.pseudos.push(Pseudo::Link),
                        "empty" => c.pseudos.push(Pseudo::Empty),
                        "nth-child" | "nth-last-child" => {
                            let (a, b) = parse_nth(&arg)?;
                            c.pseudos.push(Pseudo::Nth(a, b, name == "nth-last-child"));
                        }
                        "first-of-type" => c.pseudos.push(Pseudo::FirstChild),
                        "not" => {
                            let inner: Vec<char> = arg.trim().chars().collect();
                            let (nc, _, end) = parse_compound(&inner, 0)?;
                            if end == inner.len() {
                                c.pseudos.push(Pseudo::Not(Box::new(nc)));
                            } else {
                                c.never = true;
                            }
                        }
                        "is" | "where" | "visited" | "hover" | "focus" | "active" | "focus-within"
                        | "focus-visible" | "checked" | "disabled" | "target" | "before" | "after" => c.never = true,
                        _ => c.never = true,
                    }
                }
                i = n;
            }
            _ => break,
        }
    }
    Some((c, spec, i))
}

fn parse_nth(arg: &str) -> Option<(i32, i32)> {
    let a = arg.trim().to_ascii_lowercase().replace(' ', "");
    match a.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    if let Some((x, y)) = a.split_once('n') {
        let x = match x {
            "" | "+" => 1,
            "-" => -1,
            _ => x.parse().ok()?,
        };
        let y = if y.is_empty() { 0 } else { y.parse().ok()? };
        Some((x, y))
    } else {
        Some((0, a.parse().ok()?))
    }
}

fn prev_element(dom: &Dom, n: NodeId) -> NodeId {
    let p = dom.parent(n);
    if p == NONE {
        return NONE;
    }
    let mut prev = NONE;
    for c in dom.element_children(p) {
        if c == n {
            return prev;
        }
        prev = c;
    }
    NONE
}

fn compound_matches(dom: &Dom, n: NodeId, c: &Compound) -> bool {
    if c.never {
        return false;
    }
    let Some(tag) = dom.tag(n) else { return false };
    if c.tag.as_deref().is_some_and(|t| t != tag) {
        return false;
    }
    if let Some(id) = &c.id {
        if dom.attr(n, "id") != Some(id.as_str()) {
            return false;
        }
    }
    if !c.classes.iter().all(|k| dom.has_class(n, k)) {
        return false;
    }
    for (name, op, val) in &c.attrs {
        let Some(v) = dom.attr(n, name) else { return false };
        let ok = match op {
            ' ' => true,
            '=' => v == val,
            '~' => v.split_ascii_whitespace().any(|x| x == val),
            '^' => !val.is_empty() && v.starts_with(val.as_str()),
            '$' => !val.is_empty() && v.ends_with(val.as_str()),
            '*' => !val.is_empty() && v.contains(val.as_str()),
            '|' => v == val || v.starts_with(&format!("{val}-")),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    for p in &c.pseudos {
        let ok = match p {
            Pseudo::Root => tag == "html",
            Pseudo::Link => tag == "a" && dom.attr(n, "href").is_some(),
            Pseudo::Empty => dom.node(n).children.is_empty(),
            Pseudo::Not(inner) => !compound_matches(dom, n, inner),
            Pseudo::FirstChild | Pseudo::LastChild | Pseudo::OnlyChild | Pseudo::Nth(..) => {
                let par = dom.parent(n);
                if par == NONE {
                    return false;
                }
                let sibs: Vec<NodeId> = dom.element_children(par).collect();
                let idx = sibs.iter().position(|&x| x == n).unwrap_or(0) as i32;
                let len = sibs.len() as i32;
                match p {
                    Pseudo::FirstChild => idx == 0,
                    Pseudo::LastChild => idx == len - 1,
                    Pseudo::OnlyChild => len == 1,
                    Pseudo::Nth(a, b, from_end) => {
                        let pos = if *from_end { len - idx } else { idx + 1 };
                        if *a == 0 { pos == *b } else { (pos - b) % a == 0 && (pos - b) / a >= 0 }
                    }
                    _ => unreachable!(),
                }
            }
        };
        if !ok {
            return false;
        }
    }
    true
}

fn matches_from(dom: &Dom, sel: &Selector, idx: usize, n: NodeId) -> bool {
    let (c, comb) = &sel.parts[idx];
    if !compound_matches(dom, n, c) {
        return false;
    }
    if idx == 0 {
        return true;
    }
    match comb {
        Comb::Child => {
            let p = dom.parent(n);
            p != NONE && matches_from(dom, sel, idx - 1, p)
        }
        Comb::Descendant | Comb::None => {
            let mut p = dom.parent(n);
            while p != NONE {
                if matches_from(dom, sel, idx - 1, p) {
                    return true;
                }
                p = dom.parent(p);
            }
            false
        }
        Comb::Adjacent => {
            let s = prev_element(dom, n);
            s != NONE && matches_from(dom, sel, idx - 1, s)
        }
        Comb::Sibling => {
            let mut s = prev_element(dom, n);
            while s != NONE {
                if matches_from(dom, sel, idx - 1, s) {
                    return true;
                }
                s = prev_element(dom, s);
            }
            false
        }
    }
}

pub fn matches(dom: &Dom, n: NodeId, sel: &Selector) -> bool {
    matches_from(dom, sel, sel.parts.len() - 1, n)
}

/// Selector list match, for querySelector / matches().
pub fn matches_list(dom: &Dom, n: NodeId, sels: &[Selector]) -> bool {
    sels.iter().any(|s| matches(dom, n, s))
}

pub fn parse_selector_list(s: &str) -> Vec<Selector> {
    split_top(s, b',').iter().filter_map(|x| parse_selector(x)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html::parse;

    fn q(src: &str, sel: &str) -> Vec<String> {
        let d = parse(src);
        let sels = parse_selector_list(sel);
        d.descendants(0)
            .into_iter()
            .filter(|&n| matches_list(&d, n, &sels))
            .map(|n| d.attr(n, "id").unwrap_or("?").to_string())
            .collect()
    }

    #[test]
    fn selectors() {
        let src = "<div id=a class='x y'><p id=b class=x>t</p><span id=c></span><p id=d></p></div><p id=e lang=en-US></p>";
        assert_eq!(q(src, "div .x"), ["b"]);
        assert_eq!(q(src, ".x.y"), ["a"]);
        assert_eq!(q(src, "div > p"), ["b", "d"]);
        assert_eq!(q(src, "p + span"), ["c"]);
        assert_eq!(q(src, "p ~ p"), ["d"]);
        assert_eq!(q(src, "#a p:last-child"), ["d"]);
        assert_eq!(q(src, "p:not(.x)"), ["d", "e"]);
        assert_eq!(q(src, "[lang|=en]"), ["e"]);
        assert_eq!(q(src, "p:hover, #c"), ["c"]);
        assert_eq!(q(src, "div p:nth-child(odd)"), ["b", "d"]);
    }

    #[test]
    fn sheet_parsing() {
        let s = parse_sheet(
            "/* c */ @charset 'x'; a{color:red !important; margin: 0 auto} @media (max-width: 600px){p{x:y}} @font-face{src:url(a)} b,i{}",
        );
        assert_eq!(s.rules.len(), 3);
        assert!(s.rules[0].decls[0].important && s.rules[0].decls[0].value == "red");
        assert_eq!(s.rules[0].decls[1].value, "0 auto");
        let m = s.rules[1].media.unwrap();
        assert!(m.ok(500.0) && !m.ok(800.0));
        assert_eq!(s.rules[2].selectors.len(), 2);
    }
}
