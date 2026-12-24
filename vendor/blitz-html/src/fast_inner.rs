//! sarko patch: innerHTML fast path for plain, well-formed markup (tasks/speedometer.md).
//!
//! The whole string is checked before the DOM is touched. Anything the HTML parser would treat
//! specially (implied end tags, tables, scripts, comments, other entities, unquoted values,
//! upper case) is refused and goes to html5ever. The tests compare both on the same input.

use blitz_dom::node::Attribute;
use blitz_dom::{DocumentMutator, NodeId};
use html5ever::{LocalName, QualName};
use std::borrow::Cow;

enum Token<'a> {
    Open { tag: &'a str, attrs: Vec<(&'a str, Cow<'a, str>)> },
    Close,
    Text(Cow<'a, str>),
}

fn is_void(tag: &str) -> bool {
    matches!(tag, "br" | "img" | "input")
}

/// Elements whose start tag closes an open `<p>`.
fn is_block(tag: &str) -> bool {
    matches!(
        tag,
        "div" | "ul" | "ol" | "li" | "p" | "section" | "article" | "header" | "footer" | "nav" | "main"
    ) || is_heading(tag)
}

fn is_heading(tag: &str) -> bool {
    matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

fn is_known(tag: &str) -> bool {
    is_block(tag) || is_void(tag) || matches!(tag, "span" | "a" | "b" | "i" | "em" | "strong" | "label" | "button")
}

/// Elements whose content parses in the "in body" mode with no rule of their own.
fn is_context(tag: &str) -> bool {
    matches!(
        tag,
        "div" | "span" | "body" | "ul" | "ol" | "li" | "section" | "article" | "header" | "footer" | "nav" | "main" | "label"
    )
}

/// Text or an attribute value, with the few character references templates use decoded.
fn decode(s: &str) -> Option<Cow<'_, str>> {
    if s.bytes().any(|b| b == b'\r' || b == 0) {
        return None;
    }
    if !s.contains('&') {
        return Some(Cow::Borrowed(s));
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let (name, c) = [("&amp;", '&'), ("&lt;", '<'), ("&gt;", '>'), ("&quot;", '"'), ("&#39;", '\''), ("&nbsp;", '\u{a0}')]
            .into_iter()
            .find(|(name, _)| rest.starts_with(name))?;
        out.push(c);
        rest = &rest[name.len()..];
    }
    out.push_str(rest);
    Some(Cow::Owned(out))
}

/// Length of the lower-case tag or attribute name at the start of `s`.
fn name_len(s: &str) -> usize {
    let b = s.as_bytes();
    if !b.first().is_some_and(u8::is_ascii_lowercase) {
        return 0;
    }
    b.iter().position(|&c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')).unwrap_or(b.len())
}

fn skip_space(s: &str) -> &str {
    s.trim_start_matches([' ', '\t', '\n', '\x0c'])
}

fn tokenize<'a>(context: &'a str, html: &'a str) -> Option<Vec<Token<'a>>> {
    if html.starts_with('\u{feff}') {
        return None;
    }
    let mut out = Vec::new();
    let mut open: Vec<&str> = vec![context];
    let mut s = html;
    while !s.is_empty() {
        if let Some(rest) = s.strip_prefix("</") {
            let n = name_len(rest);
            // The context element cannot be closed from inside.
            if open.len() == 1 || &rest[..n] != *open.last()? {
                return None;
            }
            s = skip_space(&rest[n..]).strip_prefix('>')?;
            open.pop();
            out.push(Token::Close);
        } else if let Some(rest) = s.strip_prefix('<') {
            let n = name_len(rest);
            let tag = &rest[..n];
            if !is_known(tag)
                || open.len() > 64
                || (tag == "li" && !matches!(*open.last()?, "ul" | "ol"))
                || (is_block(tag) && open.contains(&"p"))
                || (matches!(tag, "a" | "button") && open.contains(&tag))
                || (is_heading(tag) && open.iter().any(|t| is_heading(t)))
            {
                return None;
            }
            s = &rest[n..];
            let mut attrs: Vec<(&str, Cow<str>)> = Vec::new();
            loop {
                let after = skip_space(s);
                if let Some(r) = after.strip_prefix('>') {
                    s = r;
                    break;
                }
                if let Some(r) = after.strip_prefix("/>") {
                    if !is_void(tag) {
                        return None;
                    }
                    s = r;
                    break;
                }
                // An attribute needs white space before it.
                if after.len() == s.len() {
                    return None;
                }
                let n = name_len(after);
                let name = &after[..n];
                if n == 0 || name == "is" || attrs.iter().any(|a| a.0 == name) {
                    return None;
                }
                s = &after[n..];
                let value = match skip_space(s).strip_prefix('=') {
                    Some(r) => {
                        let r = skip_space(r);
                        let quote = r.chars().next().filter(|&c| c == '"' || c == '\'')?;
                        let end = r[1..].find(quote)? + 1;
                        s = &r[end + 1..];
                        decode(&r[1..end])?
                    }
                    None => Cow::Borrowed(""),
                };
                attrs.push((name, value));
            }
            out.push(Token::Open { tag, attrs });
            if !is_void(tag) {
                open.push(tag);
            }
        } else {
            let end = s.find('<').unwrap_or(s.len());
            out.push(Token::Text(decode(&s[..end])?));
            s = &s[end..];
        }
    }
    (open.len() == 1).then_some(out)
}

/// Append the nodes of `html` to `element_id` (which has no children). False, with nothing
/// changed, when the markup needs the full parser.
pub(crate) fn parse(mutr: &mut DocumentMutator<'_>, element_id: NodeId, html: &str) -> bool {
    let Some(context) = mutr.element_name(element_id).filter(|n| n.ns == html5ever::ns!(html)).map(|n| n.local.clone()) else {
        return false;
    };
    if !is_context(&context) {
        return false;
    }
    let Some(tokens) = tokenize(&context, html) else { return false };
    let mut top = Vec::new();
    let mut open: Vec<NodeId> = Vec::new();
    for token in tokens {
        let (node, opens) = match token {
            Token::Close => {
                open.pop();
                continue;
            }
            Token::Text(text) => (mutr.create_text_node(&text), false),
            Token::Open { tag, attrs } => {
                let attrs = attrs
                    .into_iter()
                    .map(|(name, value)| Attribute {
                        name: QualName::new(None, html5ever::ns!(), LocalName::from(name)),
                        value: value.into_owned(),
                    })
                    .collect();
                let name = QualName::new(None, html5ever::ns!(html), LocalName::from(tag));
                (mutr.create_element(name, attrs), !is_void(tag))
            }
        };
        match open.last() {
            Some(&parent) => mutr.append_children(parent, &[node]),
            None => top.push(node),
        }
        if opens {
            open.push(node);
        }
    }
    mutr.append_children(element_id, &top);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DocumentHtmlParser, HtmlDocument, HtmlProvider};
    use blitz_dom::{BaseDocument, DocumentConfig};

    fn dump(doc: &BaseDocument, id: NodeId, out: &mut String) {
        for &c in &doc.get_node(id).unwrap().children {
            let node = doc.get_node(c).unwrap();
            match node.element_data() {
                Some(e) => {
                    let attrs: Vec<_> = e.attrs().iter().map(|a| (a.name.local.to_string(), a.value.clone())).collect();
                    *out += &format!("<{} {attrs:?}>", e.name.local);
                    dump(doc, c, out);
                    *out += "</>";
                }
                None => *out += &format!("{:?}", node.text_content()),
            }
        }
    }

    /// (fast path taken, its DOM) and html5ever's DOM for the same input.
    fn both(context: &str, html: &str) -> (bool, String, String) {
        let config = DocumentConfig {
            html_parser_provider: Some(std::sync::Arc::new(HtmlProvider)),
            ..Default::default()
        };
        let page = format!("<!DOCTYPE html><body><{context} id=a></{context}><{context} id=b></{context}></body>");
        let mut doc = HtmlDocument::from_html(&page, config);
        let a = doc.query_selector("#a").unwrap().unwrap();
        let b = doc.query_selector("#b").unwrap().unwrap();
        let fast = parse(&mut doc.mutate(), a, html);
        DocumentHtmlParser::parse_inner_html_slow(&mut doc.mutate(), b, html);
        let (mut x, mut y) = (String::new(), String::new());
        dump(&doc, a, &mut x);
        dump(&doc, b, &mut y);
        (fast, x, y)
    }

    #[test]
    fn the_fast_path_matches_the_parser() {
        for (context, html) in [
            ("ul", r#"<li data-id="1" class="done"><div class="view"><input class="toggle" type="checkbox" checked><label>a &amp; b</label><button class="destroy"></button></div><input class="edit" value="x &lt; &#39;y&#39;"></li>"#),
            ("div", "  text <span>one</span>\n<b><i>two</i></b> &nbsp;<br/><img src='x.png' alt=\"\"> "),
            ("div", "<p>para <a href=\"#\">link</a></p><h2>head</h2><ul>\n<li>x</li>\n</ul>"),
            ("span", ""),
        ] {
            let (fast, x, y) = both(context, html);
            assert!(fast, "refused: {html}");
            assert_eq!(x, y, "{html}");
        }
    }

    #[test]
    fn anything_special_goes_to_the_parser() {
        for (context, html) in [
            ("div", "<li>a</li>"),
            ("ul", "<li><div><li>x</li></div></li>"),
            ("div", "<p><div></div></p>"),
            ("div", "<a><a></a></a>"),
            ("div", "<div></span></div>"),
            ("div", "<div>"),
            ("div", "</div>"),
            ("div", "<div/>"),
            ("div", "<DIV></DIV>"),
            ("div", "<table></table>"),
            ("div", "<script></script>"),
            ("div", "<!-- c -->"),
            ("div", "a &copy; b"),
            ("div", "a < b"),
            ("div", "a\r\nb"),
            ("div", "<span a=b></span>"),
            ("div", "<span a=\"1\"b=\"2\"></span>"),
            ("div", "<span a=\"1\" a=\"2\"></span>"),
            ("table", "<span></span>"),
        ] {
            let (fast, x, _) = both(context, html);
            assert!(!fast, "accepted: {html}");
            assert_eq!(x, "", "nothing changes when refused: {html}");
        }
    }
}
