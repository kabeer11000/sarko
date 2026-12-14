//! data: URLs, spec by spec (behaviour reference: Ladybird LibWeb/Fetch/Infrastructure/URL.cpp
//! and LibWeb/MimeSniff/MimeType.cpp):
//! - Fetch "data: URL processor": https://fetch.spec.whatwg.org/#data-url-processor
//! - Infra "forgiving-base64 decode": https://infra.spec.whatwg.org/#forgiving-base64-decode
//! - MIME Sniffing "parse a MIME type" / "serialize a MIME type":
//!   https://mimesniff.spec.whatwg.org/#parsing-a-mime-type
//! Checked by tests/wpt/fetch/data-urls (base64.any.js, processing.any.js).

/// Fetch's data: URL processor for `rest`, the URL after "data:". Returns the serialized MIME
/// type and the body, or None for failure (a network error).
pub fn process(rest: &str) -> Option<(String, Vec<u8>)> {
    // 2. Serialize with "exclude fragment": the fragment starts at the first '#'.
    let input = rest.split('#').next().unwrap_or("");
    // 5-6. The MIME type is everything before the first ',', ASCII whitespace stripped.
    let comma = input.find(',')?; // 7. no ',' -> failure
    let mut mime = input[..comma].trim_matches(is_ascii_ws).to_string();
    // 9-10. The body is the percent-decoded rest.
    let mut body = percent_decode(input[comma + 1..].as_bytes());
    // 11. ";" + spaces + "base64" (ASCII case-insensitive) at the end selects base64.
    if let Some(cut) = base64_suffix(&mime) {
        // 11.1-11.2 isomorphic decode, then forgiving-base64.
        let s: String = body.iter().map(|&b| b as char).collect();
        body = forgiving_base64_decode(&s)?;
        mime.truncate(cut); // 11.3-11.5: drop "base64", trailing spaces, the ';'
    }
    // 12. A type starting with ';' gets "text/plain" in front.
    if mime.starts_with(';') {
        mime.insert_str(0, "text/plain");
    }
    // 13-14. Parse; failure becomes text/plain;charset=US-ASCII.
    let ct = parse_mime(&mime).map_or_else(|| "text/plain;charset=US-ASCII".to_string(), |m| m.serialize());
    Some((ct, body))
}

fn is_ascii_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' ')
}

/// The byte index where ";" + U+0020* + "base64" starts, if `mime` ends with it.
fn base64_suffix(mime: &str) -> Option<usize> {
    let b = mime.as_bytes();
    if b.len() < 6 || !b[b.len() - 6..].eq_ignore_ascii_case(b"base64") {
        return None;
    }
    let mut i = b.len() - 6;
    while i > 0 && b[i - 1] == b' ' {
        i -= 1;
    }
    (i > 0 && b[i - 1] == b';').then_some(i - 1)
}

/// URL "percent-decode" on bytes: %XX with two hex digits becomes the byte; anything else stays.
fn percent_decode(b: &[u8]) -> Vec<u8> {
    let hex = |c: u8| (c as char).to_digit(16);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Infra forgiving-base64 decode; None is failure.
pub fn forgiving_base64_decode(data: &str) -> Option<Vec<u8>> {
    // 1. Remove all ASCII whitespace.
    let mut d: Vec<u8> = data.bytes().filter(|&b| !matches!(b, b'\t' | b'\n' | b'\x0C' | b'\r' | b' ')).collect();
    // 2. Length divisible by 4: drop one or two trailing '='.
    if d.len() % 4 == 0 {
        for _ in 0..2 {
            if d.last() == Some(&b'=') {
                d.pop();
            }
        }
    }
    // 3. Length % 4 == 1 is failure.
    if d.len() % 4 == 1 {
        return None;
    }
    // 4-7. Only the base64 alphabet; 6 bits each; 12 or 18 leftover bits drop 4 or 2.
    let mut out = Vec::with_capacity(d.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in d {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6 | v as u32) & 0xFF_FFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// A parsed MIME type: lowercase type and subtype, parameters in order (names lowercase).
#[derive(Debug, PartialEq)]
pub struct Mime {
    pub essence: String,
    pub params: Vec<(String, String)>,
}

fn is_token(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

fn is_http_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' ')
}

fn is_quoted_token(c: char) -> bool {
    c == '\t' || ('\u{20}'..='\u{7E}').contains(&c) || ('\u{80}'..='\u{FF}').contains(&c)
}

/// MIME Sniffing "parse a MIME type"; None is failure.
pub fn parse_mime(input: &str) -> Option<Mime> {
    // 1. Strip leading and trailing HTTP whitespace.
    let s: Vec<char> = input.trim_matches(is_http_ws).chars().collect();
    let mut p = 0;
    let collect = |p: &mut usize, stop: &dyn Fn(char) -> bool| -> String {
        let start = *p;
        while *p < s.len() && !stop(s[*p]) {
            *p += 1;
        }
        s[start..*p].iter().collect()
    };
    // 3-6. type up to '/', non-empty token; '/' must follow.
    let ty = collect(&mut p, &|c| c == '/');
    if ty.is_empty() || !ty.chars().all(is_token) || p >= s.len() {
        return None;
    }
    p += 1;
    // 7-9. subtype up to ';', trailing HTTP whitespace removed, non-empty token.
    let sub = collect(&mut p, &|c| c == ';');
    let sub = sub.trim_end_matches(is_http_ws);
    if sub.is_empty() || !sub.chars().all(is_token) {
        return None;
    }
    let mut mime = Mime { essence: format!("{}/{}", ty.to_ascii_lowercase(), sub.to_ascii_lowercase()), params: Vec::new() };
    // 11. Parameters.
    while p < s.len() {
        p += 1; // ';'
        while p < s.len() && is_http_ws(s[p]) {
            p += 1;
        }
        let name = collect(&mut p, &|c| c == ';' || c == '=').to_ascii_lowercase();
        if p < s.len() {
            if s[p] == ';' {
                continue;
            }
            p += 1; // '='
        }
        if p >= s.len() {
            break;
        }
        let value = if s[p] == '"' {
            let v = collect_quoted(&s, &mut p);
            collect(&mut p, &|c| c == ';');
            v
        } else {
            let v = collect(&mut p, &|c| c == ';');
            let v = v.trim_end_matches(is_http_ws).to_string();
            if v.is_empty() {
                continue;
            }
            v
        };
        if !name.is_empty() && name.chars().all(is_token) && value.chars().all(is_quoted_token) && !mime.params.iter().any(|(n, _)| *n == name) {
            mime.params.push((name, value));
        }
    }
    Some(mime)
}

/// Fetch "collect an HTTP quoted string" with extract-value; `p` is at the opening '"'.
fn collect_quoted(s: &[char], p: &mut usize) -> String {
    let mut value = String::new();
    *p += 1;
    loop {
        while *p < s.len() && s[*p] != '"' && s[*p] != '\\' {
            value.push(s[*p]);
            *p += 1;
        }
        if *p >= s.len() {
            break;
        }
        let q = s[*p];
        *p += 1;
        if q == '\\' {
            if *p >= s.len() {
                value.push('\\');
                break;
            }
            value.push(s[*p]);
            *p += 1;
        } else {
            break;
        }
    }
    value
}

impl Mime {
    /// MIME Sniffing "serialize a MIME type".
    pub fn serialize(&self) -> String {
        let mut out = self.essence.clone();
        for (n, v) in &self.params {
            out.push(';');
            out.push_str(n);
            out.push('=');
            if v.is_empty() || !v.chars().all(is_token) {
                out.push('"');
                for c in v.chars() {
                    if c == '"' || c == '\\' {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push('"');
            } else {
                out.push_str(v);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_url_processor() {
        assert_eq!(process("text/css,a%20b").unwrap(), ("text/css".into(), b"a b".to_vec()));
        assert_eq!(process(";base64,aGk=").unwrap(), ("text/plain;charset=US-ASCII".into(), b"hi".to_vec()));
        assert_eq!(process("font/woff;charset=utf-8;base64,d09G Rg==").unwrap(), ("font/woff;charset=utf-8".into(), b"wOFF".to_vec()));
        assert!(process("image/png;base64,***").is_none());
        assert_eq!(process(",x").unwrap().0, "text/plain;charset=US-ASCII");
        assert!(process("text/plain;base64 ,x").is_none()); // whitespace is stripped first: base64 of "x" fails
        assert_eq!(process("a/b ; Charset=\"x\\\"y\" ,").unwrap().0, "a/b;charset=\"x\\\"y\"");
        assert_eq!(process("x,y#frag").unwrap().1, b"y");
        assert!(process("nocomma").is_none());
    }

    #[test]
    fn forgiving_base64() {
        for (i, o) in [("", Some(&b""[..])), ("abcd", Some(b"\x69\xb7\x1d")), (" abcd ", Some(b"\x69\xb7\x1d")), ("ab==", Some(b"\x69")), ("ab", Some(b"\x69"))] {
            assert_eq!(forgiving_base64_decode(i).as_deref(), o, "{i:?}");
        }
        for i in ["a", "abcde", "=", "a=", "abcd===", "ab=c", "ab-_", "a=b="] {
            assert!(forgiving_base64_decode(i).is_none(), "{i:?}");
        }
    }
}
