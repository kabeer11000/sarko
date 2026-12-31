//! Shadow root flags, `attachShadow`, declarative shadow roots and the HTML fragment
//! serialization algorithm, over the logical tree kept by `Shadow`.
//! https://dom.spec.whatwg.org/#concept-attach-a-shadow-root
//! https://html.spec.whatwg.org/multipage/parsing.html#parsing-main-inhead (template start tag)
//! https://html.spec.whatwg.org/multipage/parsing.html#serialising-html-fragments
//!
//! Native ops 900..=919 (webstd/shadow.js):
//! 900 getHTML(node, bits: 1 outer / 2 serializableShadowRoots, "root,root" ids)
//! 901 arm declarative shadow roots for the next innerHTML parse (setHTMLUnsafe), arg 0/1
//! 902 attachShadow(host, flags) -> root id, or the DOMException name
//! 903 flags of a shadow root (-1: not a shadow root)
//! 904 valid custom element name(str)
//! 905 valid element local name(str) (createElement)
//! 911 parse a whole document into a new inert root (Document.parseHTMLUnsafe): [root, quirks]; arg 1: how (DOMParser)
//! 914 registrable domain of a host (Origin.isSameSite)
//! 912 register a constructable sheet's text -> key (hex); 913 adoptedStyleSheets of a shadow
//!     root (root or host, comma-separated keys): see `Shadow::adopted_on`

use super::{nid, Shadow};
use crate::engine::Root;
use crate::js::{Arg, Ret};
use blitz_dom::{ns, BaseDocument, NodeData, NodeId};

pub const CLOSED: u32 = 1;
pub const DELEGATES_FOCUS: u32 = 2;
pub const CLONABLE: u32 = 4;
pub const SERIALIZABLE: u32 = 8;
pub const DECLARATIVE: u32 = 16;
pub const MANUAL_SLOTS: u32 = 32;
/// Shadow root "available to element internals".
pub const AVAIL_TO_INTERNALS: u32 = 64;

/// HTML "valid custom element name" (with the relaxed name production of whatwg/html#7991).
pub fn valid_custom_element_name(name: &str) -> bool {
    const RESERVED: [&str; 8] = ["annotation-xml", "color-profile", "font-face", "font-face-src", "font-face-uri", "font-face-format", "font-face-name", "missing-glyph"];
    name.as_bytes().first().is_some_and(|c| c.is_ascii_lowercase())
        && name.contains('-')
        && !name.chars().any(|c| c.is_ascii_uppercase() || matches!(c, '\0' | '\t' | '\n' | '\x0c' | '\r' | ' ' | '/' | '>'))
        && !RESERVED.contains(&name)
}

/// DOM "valid element local name".
pub fn valid_element_local_name(name: &str) -> bool {
    let mut cs = name.chars();
    match cs.next() {
        None => false,
        Some(c) if c.is_ascii_alphabetic() => !cs.any(|c| matches!(c, '\0' | '\t' | '\n' | '\x0c' | '\r' | ' ' | '/' | '>')),
        Some(c) if c == ':' || c == '_' || c >= '\u{80}' => cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':' | '_') || c >= '\u{80}'),
        _ => false,
    }
}

/// DOM "valid shadow host name".
fn valid_shadow_host_name(name: &str) -> bool {
    matches!(name, "article" | "aside" | "blockquote" | "body" | "div" | "footer" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "header" | "main" | "nav" | "p" | "section" | "span")
        || valid_custom_element_name(name)
}

fn can_host(doc: &BaseDocument, host: NodeId) -> bool {
    doc.get_node(host).and_then(|n| n.element_data()).is_some_and(|e| e.name.ns == ns!(html) && valid_shadow_host_name(&e.name.local))
}

impl Shadow {
    /// DOM "attach a shadow root" (the custom element definition checks are done in JS).
    pub(crate) fn attach_shadow(&mut self, doc: &mut BaseDocument, host: NodeId, flags: u32) -> Result<NodeId, &'static str> {
        if !can_host(doc, host) {
            return Err("NotSupportedError");
        }
        if let Some(&r) = self.roots.get(&host.as_u64()) {
            let f = self.flags.get(&r).copied().unwrap_or(0);
            if f & DECLARATIVE == 0 || (f & CLOSED) != (flags & CLOSED) {
                return Err("NotSupportedError");
            }
            // A declarative root is handed to the first attachShadow, emptied.
            self.clear(doc, nid(r));
            self.flags.insert(r, f & !DECLARATIVE);
            self.distribute(doc, host.as_u64());
            return Ok(nid(r));
        }
        let r = self.attach(doc, host);
        self.flags.insert(r.as_u64(), flags & !DECLARATIVE);
        self.distribute(doc, host.as_u64());
        Ok(r)
    }

    /// Declarative shadow roots in a freshly parsed subtree of `top` (document order, inside
    /// template contents too): what the parser does for `<template shadowrootmode>` when the
    /// adjusted current node can take a shadow root. With `fragment`, `top` is the context
    /// element of a fragment parse, which never becomes a host.
    pub(crate) fn declarative(&mut self, doc: &mut BaseDocument, top: NodeId, fragment: bool) {
        let mut stack = vec![top];
        while let Some(n) = stack.pop() {
            if let Some((host, flags)) = self.dsd_target(doc, n, top, fragment) {
                let tc = doc.mutate().template_contents(n);
                let kids = doc.get_node(tc).map(|c| c.children.to_vec()).unwrap_or_default();
                self.detach(doc, n);
                let r = self.attach(doc, host);
                self.flags.insert(r.as_u64(), flags | DECLARATIVE | AVAIL_TO_INTERNALS);
                for &k in &kids {
                    crate::jsdom::detach(doc, k);
                }
                doc.mutate().append_children(r, &kids);
                self.distribute(doc, host.as_u64());
                stack.push(r);
                continue;
            }
            let Some(node) = doc.get_node(n) else { continue };
            let tc = node.element_data().and_then(|e| e.template_contents);
            let mut kids = self.children(doc, n);
            kids.extend(tc);
            stack.extend(kids.into_iter().rev());
        }
    }

    fn dsd_target(&self, doc: &BaseDocument, t: NodeId, top: NodeId, fragment: bool) -> Option<(NodeId, u32)> {
        let node = doc.get_node(t)?;
        let e = node.element_data()?;
        if e.name.ns != ns!(html) || &*e.name.local != "template" {
            return None;
        }
        let has = |a: &str| e.attrs.iter().any(|x| x.name.ns == ns!() && &*x.name.local == a);
        let mode = e.attrs.iter().find(|x| x.name.ns == ns!() && &*x.name.local == "shadowrootmode")?.value.to_ascii_lowercase();
        let mut flags = match mode.as_str() {
            "open" => 0,
            "closed" => CLOSED,
            _ => return None,
        };
        let host = self.parent(doc, t)?;
        if (fragment && host == top) || self.roots.contains_key(&host.as_u64()) || !can_host(doc, host) {
            return None;
        }
        for (a, f) in [("shadowrootdelegatesfocus", DELEGATES_FOCUS), ("shadowrootclonable", CLONABLE), ("shadowrootserializable", SERIALIZABLE)] {
            if has(a) {
                flags |= f;
            }
        }
        if e.attrs.iter().any(|x| x.name.ns == ns!() && &*x.name.local == "shadowrootslotassignment" && x.value.eq_ignore_ascii_case("manual")) {
            flags |= MANUAL_SLOTS;
        }
        Some((host, flags))
    }

    /// DOM "clone a node" over the logical tree: light children, slot fallback content,
    /// template contents (HTML cloning steps) and clonable shadow roots.
    pub(crate) fn clone_node(&mut self, doc: &mut BaseDocument, n: NodeId, deep: bool) -> Option<NodeId> {
        enum Copy {
            El(blitz_dom::QualName, Vec<blitz_dom::Attribute>),
            Text(String),
            Comment(String, Option<String>),
            Other,
        }
        let node = doc.get_node(n)?;
        let template = node.element_data().and_then(|e| e.template_contents);
        let what = match &node.data {
            NodeData::Element(e) => Copy::El(e.name.clone(), e.attrs.to_vec()),
            NodeData::Text(t) => Copy::Text(t.content.clone()),
            NodeData::Comment { contents, pi } => Copy::Comment(contents.clone(), pi.clone()),
            _ => Copy::Other,
        };
        let mut m = doc.mutate();
        let copy = match what {
            Copy::El(name, attrs) => m.create_element(name, attrs),
            Copy::Text(s) => m.create_text_node(&s),
            Copy::Comment(s, None) => m.create_comment_node(&s),
            Copy::Comment(s, Some(target)) => m.create_pi_node(&target, &s),
            Copy::Other => return Some(m.deep_clone_node(n)),
        };
        drop(m);
        if let (true, Some(tc)) = (deep, template) {
            let ctc = doc.mutate().template_contents(copy);
            for c in self.children(doc, tc) {
                if let Some(k) = self.clone_node(doc, c, true) {
                    doc.mutate().append_children(ctc, &[k]);
                }
            }
        }
        let root = self.roots.get(&n.as_u64()).copied();
        let f = root.and_then(|r| self.flags.get(&r).copied()).unwrap_or(0);
        if let (Some(r), true) = (root, f & CLONABLE != 0) {
            let cr = self.attach(doc, copy);
            self.flags.insert(cr.as_u64(), f);
            for c in self.children(doc, nid(r)) {
                if let Some(k) = self.clone_node(doc, c, true) {
                    doc.mutate().append_children(cr, &[k]);
                }
            }
        }
        if deep {
            for c in self.children(doc, n) {
                if let Some(k) = self.clone_node(doc, c, true) {
                    self.insert(doc, copy, &[k], None);
                }
            }
        }
        if self.roots.contains_key(&copy.as_u64()) {
            self.distribute(doc, copy.as_u64());
        }
        Some(copy)
    }

    /// HTML fragment serialization of `n`'s children (`outer`: of `n` itself).
    /// `serializable`: serializableShadowRoots; `extra`: the shadowRoots option.
    pub(crate) fn html(&self, doc: &BaseDocument, n: NodeId, outer: bool, serializable: bool, extra: &[u64]) -> String {
        let o = Opts { serializable, extra };
        let mut out = String::new();
        if outer {
            let parent = self.parent(doc, n);
            self.node(doc, n, parent, &o, &mut out);
        } else {
            self.inner(doc, n, &o, &mut out);
        }
        out
    }

    fn inner(&self, doc: &BaseDocument, n: NodeId, o: &Opts, out: &mut String) {
        let Some(node) = doc.get_node(n) else { return };
        if let Some(&r) = self.roots.get(&n.as_u64()) {
            let f = self.flags.get(&r).copied().unwrap_or(0);
            if (o.serializable && f & SERIALIZABLE != 0) || o.extra.contains(&r) {
                out.push_str(if f & CLOSED != 0 { "<template shadowrootmode=\"closed\"" } else { "<template shadowrootmode=\"open\"" });
                for (flag, a) in [(DELEGATES_FOCUS, " shadowrootdelegatesfocus=\"\""), (SERIALIZABLE, " shadowrootserializable=\"\""), (CLONABLE, " shadowrootclonable=\"\"")] {
                    if f & flag != 0 {
                        out.push_str(a);
                    }
                }
                out.push('>');
                self.inner(doc, nid(r), o, out);
                out.push_str("</template>");
            }
        }
        // A template serializes its contents.
        let n = node.element_data().and_then(|e| e.template_contents).unwrap_or(n);
        // No Vec per node: walk the logical list or the native children in place.
        match self.list(n) {
            Some(v) => {
                for &c in v {
                    self.node(doc, nid(c), Some(n), o, out);
                }
            }
            None => {
                for &c in doc.get_node(n).map_or(&[][..], |x| &x.children[..]) {
                    self.node(doc, c, Some(n), o, out);
                }
            }
        }
    }

    fn node(&self, doc: &BaseDocument, n: NodeId, parent: Option<NodeId>, o: &Opts, out: &mut String) {
        let Some(node) = doc.get_node(n) else { return };
        match &node.data {
            NodeData::Element(e) => {
                let html = e.name.ns == ns!(html);
                let tag: &str = &e.name.local;
                let qualified = |out: &mut String| {
                    if !html && e.name.ns != ns!(svg) && e.name.ns != ns!(mathml) {
                        if let Some(p) = &e.name.prefix {
                            out.push_str(p);
                            out.push(':');
                        }
                    }
                    out.push_str(tag);
                };
                out.push('<');
                qualified(out);
                for a in e.attrs.iter().filter(|a| &*a.name.local != super::styles::ASSIGNED) {
                    out.push(' ');
                    let local: &str = &a.name.local;
                    if a.name.ns == ns!(xml) {
                        out.push_str("xml:");
                    } else if a.name.ns == ns!(xmlns) {
                        if local != "xmlns" {
                            out.push_str("xmlns:");
                        }
                    } else if a.name.ns == ns!(xlink) {
                        out.push_str("xlink:");
                    } else if let (false, Some(p)) = (a.name.ns == ns!(), &a.name.prefix) {
                        out.push_str(p);
                        out.push(':');
                    }
                    out.push_str(local);
                    out.push_str("=\"");
                    escape(&a.value, true, out);
                    out.push('"');
                }
                out.push('>');
                if html && is_void(tag) {
                    return;
                }
                self.inner(doc, n, o, out);
                out.push_str("</");
                qualified(out);
                out.push('>');
            }
            NodeData::Text(t) => {
                let raw = parent.and_then(|p| doc.get_node(p)?.element_data()).is_some_and(|e| {
                    e.name.ns == ns!(html) && matches!(&*e.name.local, "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext" | "noscript")
                });
                // <noscript> is raw text only where scripting is enabled: not in template
                // contents (their document has no browsing context).
                let raw = raw && !(parent.and_then(|p| doc.get_node(p)?.element_data()).is_some_and(|e| &*e.name.local == "noscript") && in_template_contents(doc, n));
                if raw {
                    out.push_str(&t.content);
                } else {
                    escape(&t.content, false, out);
                }
            }
            NodeData::Comment { contents, pi } => match pi {
                Some(target) => {
                    out.extend(["<?", target, " ", contents, "?>"]);
                }
                None => {
                    out.extend(["<!--", contents, "-->"]);
                }
            },
            _ => {}
        }
    }
}

/// `n` is inside a template's contents (its native root is the contents fragment).
fn in_template_contents(doc: &BaseDocument, n: NodeId) -> bool {
    let mut top = n;
    while let Some(p) = doc.get_node(top).and_then(|x| x.parent) {
        top = p;
    }
    doc.get_node(top).and_then(|x| x.element_data()).is_some_and(|e| &*e.name.local == "#document-fragment")
}

struct Opts<'a> {
    serializable: bool,
    extra: &'a [u64],
}

fn is_void(tag: &str) -> bool {
    matches!(tag, "area" | "base" | "basefont" | "bgsound" | "br" | "col" | "embed" | "frame" | "hr" | "img" | "input" | "keygen" | "link" | "meta" | "param" | "source" | "track" | "wbr")
}

/// DOMParser's XML well-formedness check (xml5ever recovers from everything). An unknown entity
/// is let through: XHTML doctypes declare theirs in a DTD that is never loaded.
fn xml_error(xml: &str) -> Option<String> {
    let options = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    match roxmltree::Document::parse_with_options(xml.trim_start_matches('\u{feff}'), options) {
        Err(roxmltree::Error::UnknownEntityReference(..)) | Ok(_) => None,
        Err(e) => Some(e.to_string()),
    }
}

/// HTML "escaping a string" (attribute mode also escapes `"`; both escape `<` and `>`).
fn escape(s: &str, attr: bool, out: &mut String) {
    // Byte scan, copying unescaped runs whole (the common case is no escape at all).
    let b = s.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        let (rep, len) = match b[i] {
            b'&' => ("&amp;", 1),
            b'<' => ("&lt;", 1),
            b'>' => ("&gt;", 1),
            b'"' if attr => ("&quot;", 1),
            0xC2 if b.get(i + 1) == Some(&0xA0) => ("&nbsp;", 2),
            _ => {
                i += 1;
                continue;
            }
        };
        out.push_str(&s[start..i]);
        out.push_str(rep);
        i += len;
        start = i;
    }
    out.push_str(&s[start..]);
}

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    // SAFETY: the dispatcher passes the live Root of the realm making the call.
    let r = unsafe { &mut *p };
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let node = |doc: &BaseDocument, i: usize| crate::jsdom::id_of(arg(i)).filter(|&n| doc.get_node(n).is_some());
    if (906..=910).contains(&op) {
        return super::slots::native(p, op, a);
    }
    let doc: &mut BaseDocument = &mut r.doc;
    let sh = &mut r.js.shadow;
    match op {
        900 => {
            let Some(n) = node(doc, 0) else { return Ret::Str(String::new()) };
            let bits = arg(1).int();
            let extra: Vec<u64> = arg(2).str().split(',').filter_map(|s| s.parse().ok()).collect();
            Ret::Str(sh.html(doc, n, bits & 1 != 0, bits & 2 != 0, &extra))
        }
        901 => {
            sh.dsd = arg(0).int() != 0;
            Ret::Undef
        }
        902 => match node(doc, 0) {
            Some(n) => match sh.attach_shadow(doc, n, arg(1).int() as u32) {
                Ok(root) => {
                    r.js.dirty = true;
                    Ret::Num(root.as_u64() as f64)
                }
                Err(e) => Ret::Str(e.into()),
            },
            None => Ret::Str("NotSupportedError".into()),
        },
        903 => {
            let k = node(doc, 0).map_or(u64::MAX, |n| n.as_u64());
            match sh.hosts.contains_key(&k) {
                true => Ret::Num(sh.flags.get(&k).copied().unwrap_or(0) as f64),
                false => Ret::Num(-1.0),
            }
        }
        911 => {
            // The root stands in for the new Document; '#document-fragment' makes it inert
            // like the other script-made documents (platform.js inertDocument).
            let mut m = doc.mutate();
            let root = m.create_element(blitz_dom::QualName::new(None, ns!(html), blitz_dom::LocalName::from("#document-fragment")), Vec::new());
            // How: 0 parseHTMLUnsafe, 1 DOMParser HTML (no declarative shadow roots), 2 DOMParser XML.
            let how = arg(1).int();
            let mut quirks = false;
            if how == 2 {
                match xml_error(arg(0).str()) {
                    None => blitz_html::DocumentHtmlParser::parse_xml_document_into(&mut m, root, arg(0).str()),
                    Some(e) => {
                        let ns = blitz_dom::Namespace::from("http://www.mozilla.org/newlayout/xml/parsererror.xml");
                        let el = m.create_element(blitz_dom::QualName::new(None, ns, blitz_dom::LocalName::from("parsererror")), Vec::new());
                        let text = m.create_text_node(&e);
                        m.append_children(el, &[text]);
                        m.append_children(root, &[el]);
                    }
                }
            } else {
                quirks = blitz_html::DocumentHtmlParser::parse_document_into(&mut m, root, arg(0).str(), false);
            }
            drop(m);
            if how == 0 {
                sh.declarative(doc, root, false);
            }
            if how != 2 && super::may_patch(arg(0).str()) {
                sh.patch_templates(doc, root, true);
            }
            Ret::List(vec![root.as_u64() as f64, quirks as i32 as f64])
        }
        914 => Ret::Str(crate::net::site_of(arg(0).str())), // Origin.isSameSite (webstd/shadow.js)
        912 => {
            // Register a constructable sheet's text; answer its key (hex) for op 913.
            let t = arg(0).str();
            let k = super::styles::hash(0, t);
            sh.adopted_text.entry(k).or_insert_with(|| t.to_string());
            Ret::Str(format!("{k:x}"))
        }
        913 => {
            // shadowRoot.adoptedStyleSheets = sheets: (root or host, comma-separated keys).
            let Some(n) = node(doc, 0) else { return Ret::Undef };
            let k = n.as_u64();
            let Some(host) = (if sh.roots.contains_key(&k) { Some(k) } else { sh.hosts.get(&k).copied() }) else { return Ret::Undef };
            let olds: Vec<NodeId> = sh.adopted_on.remove(&host).unwrap_or_default().into_iter().map(super::nid).filter(|&o| doc.get_node(o).is_some()).collect();
            let mut m = doc.mutate();
            for old in olds {
                m.remove_and_drop_node(old);
            }
            let mut new = Vec::new();
            for key in arg(1).str().split(',').filter(|s| !s.is_empty()) {
                let st = m.create_element(blitz_dom::QualName::new(None, ns!(html), blitz_dom::local_name!("style")), Vec::new());
                m.set_attribute(st, blitz_dom::QualName::new(None, ns!(), blitz_dom::LocalName::from(super::styles::ADOPTED)), key);
                m.append_children(super::nid(host), &[st]);
                new.push(st.as_u64());
            }
            drop(m);
            sh.adopted_on.insert(host, new);
            sh.distribute(doc, host);
            r.js.dirty = true;
            Ret::Undef
        }
        904 => Ret::Bool(valid_custom_element_name(arg(0).str())),
        905 => Ret::Bool(valid_element_local_name(arg(0).str())),
        _ => Ret::Throw(format!("unknown native op {op}")),
    }
}

#[test]
fn names() {
    for ok in ["a-b", "x-\u{1f171}", "annotation-xml-custom", "a-.", "a\u{1f171}-x"] {
        assert!(valid_custom_element_name(ok), "{ok}");
    }
    for bad in ["", "a", "A-b", "a-B", "1-a", "-a", "a- b", "a-/", "font-face", "missing-glyph"] {
        assert!(!valid_custom_element_name(bad), "{bad}");
    }
    assert!(valid_element_local_name("div") && valid_element_local_name("_x") && valid_element_local_name("\u{e9}t\u{e9}"));
    assert!(!valid_element_local_name("") && !valid_element_local_name("1a") && !valid_element_local_name("a b") && !valid_element_local_name("_x y"));
}

#[test]
fn escaping() {
    let mut s = String::new();
    escape("a&b<c>\"\u{a0}", true, &mut s);
    assert_eq!(s, "a&amp;b&lt;c&gt;&quot;&nbsp;");
    s.clear();
    escape("\"", false, &mut s);
    assert_eq!(s, "\"");
}
