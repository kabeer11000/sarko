//! WHATWG Encoding over encoding_rs (tasks/encoding.md): the TextDecoder / TextEncoder ops
//! behind webstd/encoding.js, the HTML encoding sniffing algorithm for documents (BOM,
//! transport-layer charset, `<meta>` prescan, fallback), classic script decoding, and the
//! legacy "encode" used by form submission and URL query parsing.
//!
//! Ops 840..=849 (JS table `OP` in webstd/encoding.js): 840 label, 841 decode, 842 new
//! decoder id, 843 drop decoder, 844 UTF-8 encode, 845 encodeInto prefix, 846 document
//! character encoding.
//!
//! Hibernation: streaming decoders live in the tab's JsState (arena memory). encoding_rs has
//! no lazy statics: its tables are consts and an `&'static Encoding` points into the exe image.

use crate::engine::Root;
use crate::js::{Arg, Ret};
use encoding_rs::{CoderResult, Decoder, DecoderResult, Encoding, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1252, X_USER_DEFINED};

/// Per document: its character encoding and the TextDecoder streams in progress.
#[derive(Default)]
pub struct State {
    /// The document's character encoding (None: UTF-8, the default for documents not parsed
    /// from network bytes: about:blank, srcdoc, DOMParser).
    pub doc: Option<&'static Encoding>,
    next: u32,
    decoders: Vec<(u32, Decoder)>,
}

impl State {
    pub fn encoding(&self) -> &'static Encoding {
        self.doc.unwrap_or(UTF_8)
    }
}

fn root<'a>(p: *mut Root) -> &'a mut Root {
    // SAFETY: p is the live root of the arena the calling page runs in (engine contract).
    unsafe { &mut *p }
}

/// Decode `src` with `d`; None on the first malformed sequence when `fatal`.
fn run(d: &mut Decoder, mut src: &[u8], last: bool, fatal: bool) -> Option<String> {
    let mut out = String::new();
    loop {
        if fatal {
            out.reserve(d.max_utf8_buffer_length_without_replacement(src.len()).unwrap_or(src.len() * 3 + 16));
            let (r, read) = d.decode_to_string_without_replacement(src, &mut out, last);
            src = &src[read..];
            match r {
                DecoderResult::InputEmpty => return Some(out),
                DecoderResult::OutputFull => {}
                DecoderResult::Malformed(..) => return None,
            }
        } else {
            out.reserve(d.max_utf8_buffer_length(src.len()).unwrap_or(src.len() * 3 + 16));
            let (r, read, _) = d.decode_to_string(src, &mut out, last);
            src = &src[read..];
            if r == CoderResult::InputEmpty {
                return Some(out);
            }
        }
    }
}

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let st = crate::web::worker_own(p).map_or_else(|| &mut root(p).js.text, |w| &mut w.text);
    match op {
        // TextDecoder's "get an encoding" (the replacement encoding is an error there).
        840 => Encoding::for_label_no_replacement(arg(0).str().as_bytes()).map_or(Ret::Null, |e| Ret::Str(e.name().to_ascii_lowercase())),
        841 => {
            // decode(stream id or 0, encoding label, bytes, flags: 1 fatal, 2 ignoreBOM, 4 stream,
            // 8 BOM sniffing (Encoding "decode": a BOM picks the encoding; XHR text)) -> string,
            // or Null for a fatal error (JS throws the TypeError) or an unknown label.
            let (id, flags) = (arg(0).int() as u32, arg(3).int());
            let Some(enc) = Encoding::for_label(arg(1).str().as_bytes()) else { return Ret::Null };
            let (fatal, stream) = (flags & 1 != 0, flags & 4 != 0);
            let fresh = || match flags & 10 {
                0 => enc.new_decoder_with_bom_removal(),
                8 => enc.new_decoder(),
                _ => enc.new_decoder_without_bom_handling(),
            };
            let out = if id == 0 {
                run(&mut fresh(), arg(2).bytes(), true, fatal)
            } else {
                let i = st.decoders.iter().position(|d| d.0 == id).unwrap_or_else(|| {
                    st.decoders.push((id, fresh()));
                    st.decoders.len() - 1
                });
                let out = run(&mut st.decoders[i].1, arg(2).bytes(), !stream, fatal);
                if !stream || out.is_none() {
                    st.decoders.swap_remove(i);
                }
                out
            };
            out.map_or(Ret::Null, Ret::Str)
        }
        842 => {
            st.next += 1;
            Ret::Num(st.next as f64)
        }
        843 => {
            let id = arg(0).int() as u32;
            st.decoders.retain(|d| d.0 != id);
            Ret::Undef
        }
        // The engine hands strings over as USVStrings (lone surrogates are U+FFFD already).
        844 => Ret::Bytes(arg(0).str().as_bytes().to_vec()),
        845 => {
            // encodeInto: the longest prefix of whole characters that fits arg 1 bytes.
            let s = arg(0).str();
            let mut end = s.len().min(arg(1).num().max(0.0) as usize);
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            Ret::Bytes(s.as_bytes()[..end].to_vec())
        }
        846 => Ret::Str(st.encoding().name().into()),
        _ => Ret::Throw(format!("unknown encoding op {op}")),
    }
}

// ---------------------------------------------------------------------------------------
// Documents and scripts

/// The `charset` parameter of a Content-Type value, if it names an encoding.
pub fn charset_param(content_type: &str) -> Option<&'static Encoding> {
    content_type.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim().eq_ignore_ascii_case("charset").then(|| Encoding::for_label(v.trim().trim_matches(|c| c == '"' || c == '\'').as_bytes()))?
    })
}

/// HTML "encoding sniffing algorithm" over a whole response: the BOM wins, then the
/// transport-layer charset, then a `<meta>` in the first 1024 bytes, then the fallback
/// (windows-1252 for HTTP documents: no UTF-8 sniffing, as in Firefox; UTF-8 for local and
/// generated ones; a frame's parent encoding, `parent`, when not UTF-16). XML is UTF-8 unless
/// labelled. Returns the text and the encoding used.
/// ponytail: no "change the encoding" re-parse for a late `<meta>`, no chardetng-style guess.
pub fn decode_document(bytes: &[u8], content_type: &str, url: &str, parent: Option<&'static Encoding>) -> (String, &'static Encoding) {
    // XML and JSON are UTF-8 unless labelled (no <meta>, no parent or locale fallback).
    let xml = content_type.contains("xml") || content_type.contains("json");
    let enc = charset_param(content_type)
        .or_else(|| if xml { None } else { let head = &bytes[..bytes.len().min(1024)]; prescan(head).or_else(|| xml_declaration(head)) })
        .or(parent.filter(|e| *e != UTF_16BE && *e != UTF_16LE && !xml))
        .unwrap_or(if url.starts_with("http") && !xml { WINDOWS_1252 } else { UTF_8 });
    let (text, used, _) = enc.decode(bytes);
    (text.into_owned(), used)
}

/// A classic script's source: its BOM, else its Content-Type charset, else the document's
/// encoding (HTML "fetch a classic script").
pub fn decode_script(bytes: &[u8], content_type: &str, doc: &'static Encoding) -> String {
    charset_param(content_type).unwrap_or(doc).decode(bytes).0.into_owned()
}

/// `enc`'s "encode" (unmappable characters become `&#N;`) as a url/form_urlencoded override.
pub fn encoder(enc: &'static Encoding) -> impl for<'a> Fn(&'a str) -> std::borrow::Cow<'a, [u8]> {
    move |s| enc.encode(s).0
}

/// The URL parser's query encoding override: as `encoder`, but an unmappable character becomes
/// `%26%23N%3B` (URL "percent-encode after encoding" percent-encodes its `&#N;` whatever the
/// set; the url crate leaves `%` alone in queries).
pub fn url_encoder(enc: &'static Encoding) -> impl for<'a> Fn(&'a str) -> std::borrow::Cow<'a, [u8]> {
    move |s| {
        let (b, _, errors) = enc.encode(s);
        if !errors {
            return b;
        }
        let (mut e, mut out, mut src) = (enc.new_encoder(), Vec::new(), s);
        loop {
            out.reserve(e.max_buffer_length_from_utf8_without_replacement(src.len()).unwrap_or(src.len() * 4) + 16);
            let (r, read) = e.encode_from_utf8_to_vec_without_replacement(src, &mut out, true);
            src = &src[read..];
            match r {
                encoding_rs::EncoderResult::InputEmpty => return out.into(),
                encoding_rs::EncoderResult::OutputFull => {}
                encoding_rs::EncoderResult::Unmappable(c) => out.extend_from_slice(format!("%26%23{}%3B", c as u32).as_bytes()),
            }
        }
    }
}

/// Form submission's encoding: the first label of accept-charset that names an encoding,
/// else the document's; then its output encoding.
pub fn form_encoding(accept_charset: Option<&str>, doc: &'static Encoding) -> &'static Encoding {
    accept_charset
        .and_then(|a| a.split_ascii_whitespace().find_map(|l| Encoding::for_label(l.as_bytes())))
        .unwrap_or(doc)
        .output_encoding()
}

const fn ws(b: u8) -> bool {
    matches!(b, 0x09 | 0x0a | 0x0c | 0x0d | 0x20)
}

/// HTML "get an XML encoding": `<?xml ... encoding="..."?>` at the very start.
fn xml_declaration(b: &[u8]) -> Option<&'static Encoding> {
    let decl = b.strip_prefix(b"<?xml")?;
    let decl = &decl[..decl.iter().position(|&c| c == b'>')?];
    let at = decl.windows(8).position(|w| w == b"encoding")? + 8;
    let rest = decl[at..].trim_ascii_start().strip_prefix(b"=")?.trim_ascii_start();
    let (&quote, rest) = rest.split_first().filter(|(q, _)| matches!(q, b'"' | b'\''))?;
    let label = &rest[..rest.iter().position(|&c| c == quote)?];
    Encoding::for_label(label).map(|e| if e == UTF_16BE || e == UTF_16LE { UTF_8 } else { e })
}

/// HTML "prescan a byte stream to determine its encoding".
fn prescan(b: &[u8]) -> Option<&'static Encoding> {
    let mut i = 0;
    let at = |i: usize, s: &[u8]| b.len() >= i + s.len() && b[i..i + s.len()].eq_ignore_ascii_case(s);
    while i < b.len() {
        if at(i, b"<!--") {
            // To the end of the first "-->" that ends after "<!--" ("<!-->" closes).
            i = i + 2 + b[i + 2..].windows(3).position(|w| w == b"-->")? + 3;
            continue;
        }
        if at(i, b"<meta") && b.get(i + 5).is_some_and(|&c| ws(c) || c == b'/') {
            i += 5;
            let (mut seen, mut got_pragma, mut need_pragma, mut charset) = (Vec::<Vec<u8>>::new(), false, None, None);
            while let Some((name, value, next)) = attribute(b, i) {
                i = next;
                if seen.contains(&name) {
                    continue;
                }
                match name.as_slice() {
                    b"http-equiv" if value == b"content-type" => got_pragma = true,
                    b"content" if charset.is_none() => {
                        if let Some(e) = from_content(&value) {
                            charset = Some(e);
                            need_pragma = Some(true);
                        }
                    }
                    b"charset" => {
                        charset = Encoding::for_label(&value);
                        need_pragma = Some(false);
                    }
                    _ => {}
                }
                seen.push(name);
            }
            // The attribute loop stops at '>' or at the end of the input.
            if i >= b.len() {
                return None;
            }
            match (need_pragma, charset) {
                (Some(need), Some(e)) if !need || got_pragma => {
                    return Some(if e == UTF_16BE || e == UTF_16LE { UTF_8 } else if e == X_USER_DEFINED { WINDOWS_1252 } else { e });
                }
                _ => {}
            }
        } else if b[i] == b'<' && (b.get(i + 1).is_some_and(u8::is_ascii_alphabetic) || b.get(i + 1) == Some(&b'/') && b.get(i + 2).is_some_and(u8::is_ascii_alphabetic)) {
            // Another tag: skip its name and attributes.
            while i < b.len() && !ws(b[i]) && b[i] != b'>' {
                i += 1;
            }
            while let Some((_, _, next)) = attribute(b, i) {
                i = next;
            }
            if i >= b.len() {
                return None;
            }
        } else if at(i, b"<!") || at(i, b"</") || at(i, b"<?") {
            i += b[i..].iter().position(|&c| c == b'>')?;
        }
        i += 1;
    }
    None
}

/// HTML prescan "get an attribute" at `i`: (lowercased name, lowercased value, position after
/// it), or None when there is no attribute (at '>' or the end of the input).
fn attribute(b: &[u8], mut i: usize) -> Option<(Vec<u8>, Vec<u8>, usize)> {
    while i < b.len() && (ws(b[i]) || b[i] == b'/') {
        i += 1;
    }
    if *b.get(i)? == b'>' {
        return None;
    }
    let (mut name, mut value) = (Vec::new(), Vec::new());
    loop {
        let c = *b.get(i)?;
        if c == b'=' && !name.is_empty() {
            i += 1;
            break;
        }
        if ws(c) {
            while i < b.len() && ws(b[i]) {
                i += 1;
            }
            if *b.get(i)? != b'=' {
                return Some((name, value, i));
            }
            i += 1;
            break;
        }
        if c == b'/' || c == b'>' {
            return Some((name, value, i));
        }
        name.push(c.to_ascii_lowercase());
        i += 1;
    }
    while i < b.len() && ws(b[i]) {
        i += 1;
    }
    let c = *b.get(i)?;
    if c == b'"' || c == b'\'' {
        let end = i + 1 + b[i + 1..].iter().position(|&x| x == c)?;
        value.extend(b[i + 1..end].iter().map(u8::to_ascii_lowercase));
        return Some((name, value, end + 1));
    }
    if c == b'>' {
        return Some((name, value, i));
    }
    while let Some(&c) = b.get(i) {
        if ws(c) || c == b'>' {
            return Some((name, value, i));
        }
        value.push(c.to_ascii_lowercase());
        i += 1;
    }
    None
}

/// HTML "extract a character encoding from a meta element" (its content attribute).
fn from_content(v: &[u8]) -> Option<&'static Encoding> {
    let mut i = 0;
    loop {
        i += v.get(i..)?.windows(7).position(|w| w.eq_ignore_ascii_case(b"charset"))? + 7;
        while i < v.len() && ws(v[i]) {
            i += 1;
        }
        if v.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        while i < v.len() && ws(v[i]) {
            i += 1;
        }
        let c = *v.get(i)?;
        if c == b'"' || c == b'\'' {
            let end = i + 1 + v[i + 1..].iter().position(|&x| x == c)?;
            return Encoding::for_label(&v[i + 1..end]);
        }
        let end = v[i..].iter().position(|&x| ws(x) || x == b';').map_or(v.len(), |k| i + k);
        return Encoding::for_label(&v[i..end]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::{BIG5, GB18030, SHIFT_JIS};

    #[test]
    fn sniffing() {
        let d = |b: &[u8], ct: &str| decode_document(b, ct, "http://x/", None).1;
        assert_eq!(d(b"<meta charset=big5>", "text/html"), BIG5);
        assert_eq!(d(b"<meta charset='gb18030'>", "text/html; charset=shift_jis"), SHIFT_JIS);
        assert_eq!(d(b"<!-- <meta charset=big5> --><META HTTP-EQUIV=Content-Type CONTENT='text/html; charset=\"gb18030\"'>", "text/html"), GB18030);
        assert_eq!(d(b"<meta content='text/html; charset=big5'>", "text/html"), WINDOWS_1252); // no http-equiv
        assert_eq!(d(b"<meta charset=utf-16le>", "text/html"), UTF_8);
        assert_eq!(d(b"\xEF\xBB\xBF<meta charset=big5>", "text/html; charset=big5"), UTF_8);
        assert_eq!(d(b"<title x='<meta charset=big5>'>", "text/html"), WINDOWS_1252);
        assert_eq!(d(b"<p>", "text/html"), WINDOWS_1252);
        assert_eq!(decode_document(b"<p>", "text/html", "file:///x.html", None).1, UTF_8);
        assert_eq!(&*GB18030.encode("\u{20AC}\u{E5E5}").0, b"\xA2\xE3&#58853;");
        assert_eq!(&*url_encoder(GB18030)("a\u{E5E5}b"), b"a%26%2358853%3Bb");
        assert_eq!(form_encoding(Some("bogus  BIG5"), UTF_8), BIG5);
        assert_eq!(form_encoding(None, UTF_16LE), UTF_8);
    }
}
