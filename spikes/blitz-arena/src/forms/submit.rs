//! Form submission over the Blitz DOM: form owner, the entry list (HTML "constructing the
//! entry list"), and the request it becomes (GET query, urlencoded, multipart/form-data,
//! text/plain bodies). Runs inside the tab arena; the result is copied out by forms::tick.
//! Control state comes from Blitz (text editors, checkbox state) and, for file inputs, from
//! the files the tab chose (forms::FileRec).

use super::{FileRec, NavRequest};
use blitz_dom::{BaseDocument, LocalName, NodeId};
use blitz_dom::node::ElementData;
use encoding_rs::Encoding;
use std::collections::HashMap;

pub enum Value {
    Text(String),
    File { name: String, mime: String, bytes: Vec<u8> },
}

pub struct Entry {
    pub name: String,
    pub value: Value,
}

pub fn at<'a>(e: &'a ElementData, name: &str) -> Option<&'a str> {
    e.attr(LocalName::from(name))
}

fn el(doc: &BaseDocument, id: NodeId) -> Option<&ElementData> {
    doc.get_node(id)?.element_data()
}

fn tag(doc: &BaseDocument, id: NodeId) -> String {
    el(doc, id).map(|e| e.name.local.to_string()).unwrap_or_default()
}

/// Lowercased type attribute with the HTML defaults (input: text, button: submit).
pub fn control_type(e: &ElementData) -> String {
    let t = at(e, "type").unwrap_or("").trim().to_ascii_lowercase();
    match (&*e.name.local, t.as_str()) {
        ("input", "") => "text".into(),
        ("button", "reset" | "button") => t,
        ("button", _) => "submit".into(),
        _ => t,
    }
}

pub fn is_submit_button(e: &ElementData) -> bool {
    match &*e.name.local {
        "button" => control_type(e) == "submit",
        "input" => matches!(control_type(e).as_str(), "submit" | "image"),
        _ => false,
    }
}

/// The form a control belongs to: its form="id" attribute, else the nearest ancestor form.
pub fn form_owner(doc: &BaseDocument, id: NodeId) -> Option<NodeId> {
    let e = el(doc, id)?;
    if let Some(f) = at(e, "form") {
        return doc.get_element_by_id(f).filter(|&f| tag(doc, f) == "form");
    }
    let mut n = doc.get_node(id)?.parent;
    while let Some(p) = n {
        if tag(doc, p) == "form" {
            return Some(p);
        }
        n = doc.get_node(p)?.parent;
    }
    None
}

/// Disabled itself or inside a disabled fieldset.
pub fn disabled(doc: &BaseDocument, id: NodeId) -> bool {
    let mut n = Some(id);
    while let Some(x) = n {
        let Some(node) = doc.get_node(x) else { break };
        if let Some(e) = node.element_data() {
            let t = &*e.name.local;
            if (x == id || t == "fieldset") && at(e, "disabled").is_some() && matches!(t, "input" | "button" | "select" | "textarea" | "fieldset" | "option" | "optgroup") {
                return true;
            }
        }
        n = node.parent;
    }
    false
}

/// Descendants of `root` in tree order.
pub fn tree(doc: &BaseDocument, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        out.push(n);
        if let Some(node) = doc.get_node(n) {
            stack.extend(node.children.iter().rev().copied());
        }
    }
    out
}

/// Current value of a text-like control (Blitz's editor holds what the user typed).
pub fn text_value(doc: &BaseDocument, id: NodeId) -> String {
    crate::html::forms::current_value(doc, id) // wpt-html: the HTML value model (src/html/forms.rs)
}

pub fn checked(e: &ElementData) -> bool {
    e.sarko_checkedness() // wpt-html: checkedness with the dirty flag (blitz-dom patch)
}

fn option_value(doc: &BaseDocument, id: NodeId) -> String {
    match el(doc, id).and_then(|e| at(e, "value")) {
        Some(v) => v.to_string(),
        None => doc.get_node(id).map(|n| n.text_content().split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default(),
    }
}

/// Selected options of a <select>: `selected` attributes (forms.js keeps them in sync with
/// select.value), else the first enabled option of a single select.
pub fn selected_options(doc: &BaseDocument, select: NodeId) -> Vec<NodeId> {
    let multiple = el(doc, select).is_some_and(|e| at(e, "multiple").is_some());
    let opts: Vec<NodeId> = tree(doc, select).into_iter().filter(|&n| tag(doc, n) == "option").collect();
    let sel: Vec<NodeId> = opts.iter().copied().filter(|&o| el(doc, o).is_some_and(|e| at(e, "selected").is_some())).collect();
    if multiple {
        return sel;
    }
    match sel.last() {
        Some(&s) => vec![s],
        None => opts.into_iter().find(|&o| !disabled(doc, o)).into_iter().collect(),
    }
}

/// The entry list of `form` (submitter: the button that submitted it, if any; `charset`: the
/// submission's encoding, the value of a hidden `_charset_` control).
pub fn entries(doc: &BaseDocument, files: &HashMap<u64, Vec<FileRec>>, form: NodeId, submitter: Option<NodeId>, charset: &'static Encoding) -> Vec<Entry> {
    let mut out = Vec::new();
    let text = |out: &mut Vec<Entry>, name: &str, v: String| out.push(Entry { name: name.to_string(), value: Value::Text(v) });
    for id in tree(doc, doc.root_node().id) {
        let Some(e) = el(doc, id) else { continue };
        let t = &*e.name.local;
        if !matches!(t, "input" | "button" | "select" | "textarea") || form_owner(doc, id) != Some(form) || disabled(doc, id) {
            continue;
        }
        let mut anc = doc.get_node(id).and_then(|n| n.parent);
        let mut in_datalist = false;
        while let Some(a) = anc {
            in_datalist |= tag(doc, a) == "datalist";
            anc = doc.get_node(a).and_then(|n| n.parent);
        }
        let ty = control_type(e);
        let is_button = t == "button" || (t == "input" && matches!(ty.as_str(), "submit" | "image" | "reset" | "button"));
        if in_datalist || (is_button && Some(id) != submitter) || (matches!(ty.as_str(), "checkbox" | "radio") && t == "input" && !checked(e)) {
            continue;
        }
        let name = at(e, "name").unwrap_or("");
        if t == "input" && ty == "image" {
            let prefix = if name.is_empty() { String::new() } else { format!("{name}.") };
            text(&mut out, &format!("{prefix}x"), "0".into());
            text(&mut out, &format!("{prefix}y"), "0".into());
            continue;
        }
        if name.is_empty() || matches!(ty.as_str(), "reset" | "button") && t == "input" {
            continue;
        }
        match (t, ty.as_str()) {
            ("select", _) => {
                for o in selected_options(doc, id) {
                    if !disabled(doc, o) {
                        text(&mut out, name, option_value(doc, o));
                    }
                }
            }
            ("input", "checkbox" | "radio") => text(&mut out, name, at(e, "value").unwrap_or("on").to_string()),
            ("input", "file") => match files.get(&id.as_u64()).filter(|f| !f.is_empty()) {
                Some(fs) => {
                    for f in fs {
                        out.push(Entry { name: name.into(), value: Value::File { name: f.name.clone(), mime: f.mime.clone(), bytes: f.bytes.clone() } });
                    }
                }
                None => out.push(Entry { name: name.into(), value: Value::File { name: String::new(), mime: "application/octet-stream".into(), bytes: Vec::new() } }),
            },
            ("input", "hidden") if name.eq_ignore_ascii_case("_charset_") => text(&mut out, name, charset.name().into()),
            ("button", _) | ("input", "submit") => text(&mut out, name, at(e, "value").unwrap_or("").to_string()),
            _ => text(&mut out, name, text_value(doc, id)),
        }
    }
    out
}

/// CR or LF alone become CRLF (form submission line endings).
fn crlf(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\r' => {
                if it.peek() == Some(&'\n') {
                    it.next();
                }
                out.push_str("\r\n");
            }
            '\n' => out.push_str("\r\n"),
            c => out.push(c),
        }
    }
    out
}

fn pairs(entries: &[Entry]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|e| {
            let v = match &e.value {
                Value::Text(t) => crlf(t),
                Value::File { name, .. } => crlf(name),
            };
            (crlf(&e.name), v)
        })
        .collect()
}

/// Names and values in `enc`; unmappable characters become `&#N;` (encoding_rs `encode`).
pub fn urlencoded(entries: &[Entry], enc: &'static Encoding) -> String {
    let to = crate::webstd::encoding::encoder(enc);
    url::form_urlencoded::Serializer::new(String::new()).encoding_override(Some(&to)).extend_pairs(pairs(entries)).finish()
}

pub fn text_plain(entries: &[Entry], enc: &'static Encoding) -> Vec<u8> {
    pairs(entries).into_iter().flat_map(|(k, v)| enc.encode(&format!("{k}={v}\r\n")).0.into_owned()).collect()
}

pub fn boundary() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(1);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    format!("----sarkoFormBoundary{:016x}", t ^ N.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed))
}

pub fn multipart(entries: &[Entry], boundary: &str, enc: &'static Encoding) -> Vec<u8> {
    // Names have their line breaks normalized first; file names are only escaped (HTML
    // "multipart/form-data encoding algorithm").
    let esc = |s: &str| s.replace('\r', "%0D").replace('\n', "%0A").replace('"', "%22");
    let mut out = Vec::new();
    for e in entries {
        out.extend_from_slice(&enc.encode(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"", esc(&crlf(&e.name)))).0);
        match &e.value {
            Value::Text(t) => {
                out.extend_from_slice(b"\r\n\r\n");
                out.extend_from_slice(&enc.encode(&crlf(t)).0);
            }
            Value::File { name, mime, bytes } => {
                let mime = if mime.is_empty() { "application/octet-stream" } else { mime };
                out.extend_from_slice(&enc.encode(&format!("; filename=\"{}\"\r\nContent-Type: {mime}\r\n\r\n", esc(name))).0);
                out.extend_from_slice(bytes);
            }
        }
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

/// Encode `entries` as `enctype` in `enc` -> (body, content type).
pub fn encode(entries: &[Entry], enctype: &str, enc: &'static Encoding) -> (Vec<u8>, String) {
    match enctype {
        "multipart/form-data" => {
            let b = boundary();
            (multipart(entries, &b, enc), format!("multipart/form-data; boundary={b}"))
        }
        "text/plain" => (text_plain(entries, enc), format!("text/plain;charset={}", enc.name())),
        _ => (urlencoded(entries, enc).into_bytes(), "application/x-www-form-urlencoded".into()),
    }
}

/// The navigation submitting `form` would make (None: nothing to do, e.g. method=dialog).
/// `doc_enc`: the document's character encoding (webstd/encoding.rs).
pub fn submission(doc: &BaseDocument, doc_enc: &'static Encoding, files: &HashMap<u64, Vec<FileRec>>, form: NodeId, submitter: Option<NodeId>, changed: Option<Vec<Entry>>) -> Option<NavRequest> {
    let fe = el(doc, form)?;
    let sub = submitter.and_then(|s| el(doc, s)).filter(|e| is_submit_button(e));
    let attr = |form_name: &str, sub_name: &str| sub.and_then(|s| at(s, sub_name)).or_else(|| at(fe, form_name)).map(str::trim).unwrap_or("").to_string();
    let method = attr("method", "formmethod").to_ascii_lowercase();
    let enctype = attr("enctype", "formenctype").to_ascii_lowercase();
    let action = attr("action", "formaction");
    let target = attr("target", "formtarget");
    if method == "dialog" {
        return None; // ponytail: <dialog> forms close their dialog; no dialog support yet.
    }
    let mut url = if action.is_empty() { doc.url().clone() } else { doc.url().join(&action).ok()? };
    if url.scheme() == "javascript" {
        return None;
    }
    let enc = crate::webstd::encoding::form_encoding(at(fe, "accept-charset"), doc_enc);
    // `changed`: the list as a `formdata` listener left it.
    let list = changed.unwrap_or_else(|| entries(doc, files, form, submitter, enc));
    let mut req = NavRequest { url: String::new(), method: "GET".into(), body: None, content_type: None, replace: false, target, download: false, form: true };
    if method == "post" && matches!(url.scheme(), "http" | "https") {
        let (body, ct) = encode(&list, &enctype, enc);
        req.method = "POST".into();
        req.body = Some(body);
        req.content_type = Some(ct);
    } else if url.scheme() == "mailto" {
        return None;
    } else {
        url.set_query(Some(&urlencoded(&list, enc)));
    }
    req.url = url.to_string();
    Some(req)
}

#[test]
fn encodings() {
    use encoding_rs::UTF_8;
    let e = vec![
        Entry { name: "a b".into(), value: Value::Text("x&y\nz".into()) },
        Entry { name: "f\"".into(), value: Value::File { name: "t.txt".into(), mime: "text/plain".into(), bytes: b"hi\0".to_vec() } },
    ];
    assert_eq!(urlencoded(&e, UTF_8), "a+b=x%26y%0D%0Az&f%22=t.txt");
    assert_eq!(text_plain(&e[..1], UTF_8), b"a b=x&y\r\nz\r\n");
    assert_eq!(urlencoded(&[Entry { name: "a".into(), value: Value::Text("\u{20AC}\u{4E02}".into()) }], encoding_rs::GBK), "a=%80%81%40");
    let m = multipart(&e, "B", UTF_8);
    let want = b"--B\r\nContent-Disposition: form-data; name=\"a b\"\r\n\r\nx&y\r\nz\r\n--B\r\nContent-Disposition: form-data; name=\"f%22\"; filename=\"t.txt\"\r\nContent-Type: text/plain\r\n\r\nhi\0\r\n--B--\r\n";
    assert_eq!(m, want.to_vec());
}
