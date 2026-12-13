//! Tolerant HTML parser: tokenizer plus a simplified tree builder (implied html/head/body,
//! void elements, implicit closing of p/li/td/tr/option...). Not the full HTML5 algorithm:
//! no foster parenting or adoption agency.

use crate::dom::{Dom, Kind, NodeId, DOCUMENT, NONE};

pub fn is_void(tag: &str) -> bool {
    matches!(
        tag,
        "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta" | "source" | "track" | "wbr"
    )
}

fn is_head_tag(tag: &str) -> bool {
    matches!(tag, "title" | "meta" | "link" | "style" | "script" | "base" | "noscript")
}

fn closes_p(tag: &str) -> bool {
    matches!(
        tag,
        "address" | "article" | "aside" | "blockquote" | "center" | "details" | "dialog" | "dir" | "div" | "dl"
            | "fieldset" | "figcaption" | "figure" | "footer" | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
            | "header" | "hgroup" | "hr" | "main" | "menu" | "nav" | "ol" | "p" | "pre" | "section" | "table" | "ul"
    )
}

enum Token {
    Text(String),
    Start { tag: String, attrs: Vec<(String, String)>, self_closing: bool },
    End(String),
    Comment,
}

struct Tokenizer<'a> {
    s: &'a str,
    pos: usize,
    raw_until: Option<String>,
}

impl<'a> Tokenizer<'a> {
    fn next(&mut self) -> Option<Token> {
        let rest = &self.s[self.pos..];
        if rest.is_empty() {
            return None;
        }
        if let Some(tag) = self.raw_until.take() {
            let close = format!("</{tag}");
            let end = find_ci(rest, &close).unwrap_or(rest.len());
            self.pos += end;
            let text = &rest[..end];
            let text = if tag == "title" || tag == "textarea" { decode_entities(text) } else { text.to_string() };
            return Some(Token::Text(text));
        }
        if let Some(r) = rest.strip_prefix("<!--") {
            let end = r.find("-->").map_or(r.len(), |e| e + 3);
            self.pos += 4 + end;
            return Some(Token::Comment);
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            let end = rest.find('>').map_or(rest.len(), |e| e + 1);
            self.pos += end;
            return Some(Token::Comment);
        }
        if let Some(r) = rest.strip_prefix("</") {
            if r.starts_with(|c: char| c.is_ascii_alphabetic()) {
                let end = r.find('>').map_or(r.len(), |e| e + 1);
                let name: String = r[..end]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect();
                self.pos += 2 + end;
                return Some(Token::End(name.to_ascii_lowercase()));
            }
        }
        if rest.starts_with('<') && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
            return Some(self.start_tag());
        }
        // Text up to the next tag-looking '<'.
        let mut end = rest.len();
        let bytes = rest.as_bytes();
        for i in 1..bytes.len().max(1) {
            if bytes[i] == b'<' {
                let n = bytes.get(i + 1).copied().unwrap_or(0);
                if n.is_ascii_alphabetic() || n == b'/' || n == b'!' || n == b'?' {
                    end = i;
                    break;
                }
            }
        }
        self.pos += end;
        Some(Token::Text(decode_entities(&rest[..end])))
    }

    fn start_tag(&mut self) -> Token {
        let b = self.s.as_bytes();
        let mut i = self.pos + 1;
        let name_start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' && b[i] != b'/' {
            i += 1;
        }
        let tag = self.s[name_start..i].to_ascii_lowercase();
        let mut attrs = Vec::new();
        let mut self_closing = false;
        loop {
            while i < b.len() && (b[i].is_ascii_whitespace() || (b[i] == b'/' && b.get(i + 1) != Some(&b'>'))) {
                i += 1;
            }
            if i >= b.len() {
                break;
            }
            if b[i] == b'>' {
                i += 1;
                break;
            }
            if b[i] == b'/' {
                self_closing = true;
                i += 2;
                break;
            }
            let ks = i;
            while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>') && !(b[i] == b'/' && b.get(i + 1) == Some(&b'>')) {
                i += 1;
            }
            let key = self.s[ks..i].to_ascii_lowercase();
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            let mut value = String::new();
            if i < b.len() && b[i] == b'=' {
                i += 1;
                while i < b.len() && b[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                    let q = b[i];
                    i += 1;
                    let vs = i;
                    while i < b.len() && b[i] != q {
                        i += 1;
                    }
                    value = decode_entities(&self.s[vs..i]);
                    i = (i + 1).min(b.len());
                } else {
                    let vs = i;
                    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                        i += 1;
                    }
                    value = decode_entities(&self.s[vs..i]);
                }
            }
            if !key.is_empty() && !attrs.iter().any(|(k, _): &(String, String)| *k == key) {
                attrs.push((key, value));
            }
        }
        self.pos = i;
        if matches!(tag.as_str(), "script" | "style" | "title" | "textarea" | "xmp" | "noembed" | "iframe") && !self_closing {
            self.raw_until = Some(tag.clone());
        }
        Token::Start { tag, attrs, self_closing }
    }
}

fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    (0..h.len().saturating_sub(n.len() - 1)).find(|&i| h[i..i + n.len()].eq_ignore_ascii_case(n))
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[1..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '#')).map(|e| e + 1).unwrap_or(rest.len());
        let name = &rest[1..end];
        let decoded = if let Some(num) = name.strip_prefix('#') {
            let v = match num.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok(),
                None => num.parse().ok(),
            };
            v.and_then(char::from_u32)
        } else {
            named_entity(name)
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end..];
                if rest.starts_with(';') {
                    rest = &rest[1..];
                }
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn named_entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "mdash" => '—',
        "ndash" => '–',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "bull" => '•',
        "middot" => '·',
        "laquo" => '«',
        "raquo" => '»',
        "times" => '×',
        "divide" => '÷',
        "deg" => '°',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "sect" => '§',
        "para" => '¶',
        "larr" => '←',
        "rarr" => '→',
        "uarr" => '↑',
        "darr" => '↓',
        "hearts" => '♥',
        "check" => '✓',
        "eacute" => 'é',
        "egrave" => 'è',
        "aacute" => 'á',
        "agrave" => 'à',
        "uuml" => 'ü',
        "ouml" => 'ö',
        "auml" => 'ä',
        "szlig" => 'ß',
        "ntilde" => 'ñ',
        "ccedil" => 'ç',
        "zwj" => '\u{200d}',
        "zwnj" => '\u{200c}',
        "shy" => '\u{ad}',
        _ => return None,
    })
}

struct Builder<'d> {
    dom: &'d mut Dom,
    stack: Vec<NodeId>,
    head: NodeId,
    body: NodeId,
    in_body: bool,
    fragment: bool,
}

impl Builder<'_> {
    fn current(&self) -> NodeId {
        *self.stack.last().unwrap()
    }

    fn tag_of(&self, n: NodeId) -> &str {
        self.dom.tag(n).unwrap_or("")
    }

    fn enter_body(&mut self) {
        if !self.fragment && !self.in_body {
            self.in_body = true;
            self.stack.truncate(2); // [document, html]
            self.stack.push(self.body);
        }
    }

    /// Pop up to and including the nearest `tag`, but never past `boundary` tags.
    fn close(&mut self, tag: &str, boundary: &[&str]) -> bool {
        for i in (1..self.stack.len()).rev() {
            let t = self.tag_of(self.stack[i]);
            if t == tag {
                self.stack.truncate(i);
                return true;
            }
            if boundary.contains(&t) || (!self.fragment && matches!(t, "body" | "html")) {
                return false;
            }
        }
        false
    }

    fn text(&mut self, t: String) {
        let cur = self.current();
        if !self.fragment && !self.in_body && (cur == self.head || cur == self.stack[1]) {
            if t.trim().is_empty() {
                return;
            }
            self.enter_body();
        }
        let cur = self.current();
        if let Some(&last) = self.dom.node(cur).children.last() {
            if let Kind::Text(prev) = &mut self.dom.nodes[last as usize].kind {
                prev.push_str(&t);
                return;
            }
        }
        let n = self.dom.create(Kind::Text(t));
        self.dom.append(cur, n);
    }

    fn start(&mut self, tag: String, attrs: Vec<(String, String)>, self_closing: bool) {
        if !self.fragment {
            match tag.as_str() {
                "html" => {
                    for (k, v) in attrs {
                        self.dom.set_attr(self.stack[1], &k, &v);
                    }
                    return;
                }
                "head" => return,
                "body" => {
                    for (k, v) in attrs {
                        self.dom.set_attr(self.body, &k, &v);
                    }
                    self.enter_body();
                    return;
                }
                _ => {}
            }
            if !self.in_body && is_head_tag(&tag) {
                self.insert_into(self.head, tag, attrs, self_closing);
                return;
            }
            self.enter_body();
        }
        if closes_p(&tag) {
            self.close("p", &["button", "td", "th", "table"]);
        }
        match tag.as_str() {
            "li" => {
                self.close("li", &["ul", "ol", "menu"]);
            }
            "dt" | "dd" => {
                if !self.close("dt", &["dl"]) {
                    self.close("dd", &["dl"]);
                }
            }
            "option" => {
                self.close("option", &["select"]);
            }
            "tr" => {
                self.close("tr", &["table", "thead", "tbody", "tfoot"]);
            }
            "td" | "th" => {
                if !self.close("td", &["tr", "table"]) {
                    self.close("th", &["tr", "table"]);
                }
            }
            "thead" | "tbody" | "tfoot" => {
                for t in ["thead", "tbody", "tfoot"] {
                    self.close(t, &["table"]);
                }
            }
            "a" => {
                self.close("a", &["td", "th", "table"]);
            }
            _ => {}
        }
        let cur = self.current();
        self.insert_into(cur, tag, attrs, self_closing);
    }

    fn insert_into(&mut self, parent: NodeId, tag: String, attrs: Vec<(String, String)>, self_closing: bool) {
        let void = is_void(&tag);
        let n = self.dom.element(&tag, attrs);
        self.dom.append(parent, n);
        if !void && !self_closing {
            if parent == self.head {
                self.stack.truncate(2);
                self.stack.push(self.head);
            }
            self.stack.push(n);
        }
    }

    fn end(&mut self, tag: String) {
        match tag.as_str() {
            "html" | "body" if !self.fragment => {}
            "head" if !self.fragment => self.stack.truncate(2),
            "br" => self.start("br".into(), Vec::new(), true),
            "p" => {
                if !self.close("p", &["button", "td", "th", "table"]) {
                    self.start("p".into(), Vec::new(), true);
                }
            }
            _ => {
                self.close(&tag, &[]);
            }
        }
        if !self.fragment && self.stack.len() == 3 && self.current() == self.head {
            self.stack.truncate(2);
        }
    }
}

fn run(b: &mut Builder, src: &str) {
    let mut tk = Tokenizer { s: src, pos: 0, raw_until: None };
    while let Some(t) = tk.next() {
        match t {
            Token::Text(s) => b.text(s),
            Token::Start { tag, attrs, self_closing } => b.start(tag, attrs, self_closing),
            Token::End(tag) => b.end(tag),
            Token::Comment => {}
        }
    }
}

/// Parse a full document into a fresh Dom: document > html > (head, body).
pub fn parse(src: &str) -> Dom {
    let mut dom = Dom::new();
    let html = dom.element("html", Vec::new());
    let head = dom.element("head", Vec::new());
    let body = dom.element("body", Vec::new());
    dom.append(DOCUMENT, html);
    dom.append(html, head);
    dom.append(html, body);
    let mut b = Builder { dom: &mut dom, stack: vec![DOCUMENT, html], head, body, in_body: false, fragment: false };
    run(&mut b, src);
    dom
}

/// Parse `src` as the new children of `context` (innerHTML).
pub fn parse_fragment(dom: &mut Dom, context: NodeId, src: &str) {
    dom.clear_children(context);
    let mut b = Builder { dom, stack: vec![context], head: NONE, body: NONE, in_body: true, fragment: true };
    run(&mut b, src);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outline(dom: &Dom, id: NodeId, out: &mut String) {
        match &dom.node(id).kind {
            Kind::Element { tag, .. } => {
                out.push_str(&format!("<{tag}>"));
                for &c in &dom.node(id).children {
                    outline(dom, c, out);
                }
                out.push_str(&format!("</{tag}>"));
            }
            Kind::Text(t) => out.push_str(t.trim()),
            _ => {
                for &c in &dom.node(id).children {
                    outline(dom, c, out);
                }
            }
        }
    }

    fn shape(src: &str) -> String {
        let d = parse(src);
        let mut s = String::new();
        outline(&d, DOCUMENT, &mut s);
        s
    }

    #[test]
    fn implied_structure() {
        assert_eq!(shape("<title>T</title><p>hi"), "<html><head><title>T</title></head><body><p>hi</p></body></html>");
        assert_eq!(shape("hello"), "<html><head></head><body>hello</body></html>");
    }

    #[test]
    fn implicit_closes() {
        assert_eq!(
            shape("<ul><li>a<li>b</ul><p>x<p>y<div>z</div>"),
            "<html><head></head><body><ul><li>a</li><li>b</li></ul><p>x</p><p>y</p><div>z</div></body></html>"
        );
        assert_eq!(
            shape("<table><tr><td>1<td>2<tr><td>3</table>"),
            "<html><head></head><body><table><tr><td>1</td><td>2</td></tr><tr><td>3</td></tr></table></body></html>"
        );
    }

    #[test]
    fn raw_text_and_attrs() {
        let d = parse("<script>if (a < b && c) x()</script><a href='/x?a=1&amp;b=2' class=k>l</a><br/>");
        let s = d.find_tag(DOCUMENT, "script");
        assert_eq!(d.text_content(s), "if (a < b && c) x()");
        let a = d.find_tag(DOCUMENT, "a");
        assert_eq!(d.attr(a, "href"), Some("/x?a=1&b=2"));
        assert_eq!(d.attr(a, "class"), Some("k"));
    }

    #[test]
    fn entities_and_stray_lt() {
        assert_eq!(decode_entities("a &amp; b &#65;&#x42; &nbsp;&bogus; c"), "a & b AB \u{a0}&bogus; c");
        assert_eq!(shape("<p>1 < 2</p>"), "<html><head></head><body><p>1 < 2</p></body></html>");
    }

    #[test]
    fn fragment() {
        let mut d = parse("<div id=x>old</div>");
        let x = d.find_tag(DOCUMENT, "div");
        parse_fragment(&mut d, x, "<b>new</b> text<p>p");
        assert_eq!(d.inner_html(x), "<b>new</b> text<p>p</p>");
    }
}
