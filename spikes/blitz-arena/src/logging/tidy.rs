//! Making log messages safe to show and to send: `tidy` shortens a message for the log file
//! and console (data: URLs, base64 runs, long URLs, overall length), `signature` turns it into
//! a template without user data for telemetry ("net: request failed: <url> status <n>").

/// Longest line written to the log (chars, the message part).
pub const MAX_LINE: usize = 300;
/// Longest URL kept whole; longer ones keep scheme://host/path... and their length.
const MAX_URL: usize = 100;
/// Shortest run of base64 characters treated as encoded data.
const MIN_B64: usize = 100;

fn kb(n: usize) -> String {
    format!("{:.1} KB", n as f64 / 1024.0)
}

fn is_b64(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_')
}

/// Where a token that started at `i` ends (whitespace or a quote/bracket that closes it).
fn token_end(s: &[u8], i: usize) -> usize {
    s[i..].iter().position(|&b| b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b')' | b'>' | b'<' | b'`')).map_or(s.len(), |k| i + k)
}

/// Starts a token here (not in the middle of a word)?
fn at_word_start(s: &[u8], i: usize) -> bool {
    i == 0 || !s[i - 1].is_ascii_alphanumeric()
}

/// The message as written to the log: data: URLs and base64 runs replaced by their size, long
/// URLs shortened, at most MAX_LINE chars. Splits only at ASCII bytes, so UTF-8 stays valid.
pub fn tidy(msg: &str) -> String {
    let s = msg.as_bytes();
    let mut out = String::with_capacity(msg.len().min(MAX_LINE + 32));
    let (mut i, mut copied) = (0, 0);
    while i < s.len() {
        let rest = &s[i..];
        let replace = if rest.starts_with(b"data:") && at_word_start(s, i) {
            let end = token_end(s, i);
            let tok = &msg[i..end];
            let mime = tok[5..].split([';', ',']).next().unwrap_or("");
            let payload = tok.find(',').map_or(0, |c| tok.len() - c - 1);
            Some((end, format!("[data:{} {}]", if mime.is_empty() { "text/plain" } else { mime }, kb(payload))))
        } else if (rest.starts_with(b"http://") || rest.starts_with(b"https://")) && at_word_start(s, i) {
            let end = token_end(s, i);
            let url = &msg[i..end];
            (url.len() > MAX_URL).then(|| {
                let path_at = url.find("://").map_or(0, |k| k + 3);
                let path_at = url[path_at..].find('/').map_or(url.len(), |k| path_at + k);
                let cut = url[..path_at].len().max(path_at + url[path_at..].split(['?', '#']).next().unwrap_or("").len().min(60));
                let cut = (0..=cut).rev().find(|&k| url.is_char_boundary(k)).unwrap_or(0);
                (end, format!("{}... ({} chars)", &url[..cut], url.len()))
            })
        } else if is_b64(rest[0]) && at_word_start(s, i) {
            let run = rest.iter().take_while(|&&b| is_b64(b)).count();
            // Long words of plain letters are not base64: require digits or mixed case too.
            let mixed = rest[..run].iter().any(|b| b.is_ascii_digit()) || (rest[..run].iter().any(|b| b.is_ascii_uppercase()) && rest[..run].iter().any(|b| b.is_ascii_lowercase()));
            (run >= MIN_B64 && mixed).then(|| (i + run, format!("[base64 {}]", kb(run))))
        } else {
            None
        };
        match replace {
            Some((end, text)) => {
                out.push_str(&msg[copied..i]);
                out.push_str(&text);
                i = end;
                copied = end;
            }
            None => {
                // Skip the rest of a word, so the checks above only run at word starts.
                i += 1;
                while i < s.len() && s[i].is_ascii_alphanumeric() && s[i - 1].is_ascii_alphanumeric() {
                    i += 1;
                }
            }
        }
        if out.len() > MAX_LINE * 4 {
            break;
        }
    }
    if copied < s.len() && out.len() <= MAX_LINE * 4 {
        out.push_str(&msg[copied..]);
    }
    let n = out.chars().count();
    if n > MAX_LINE {
        let total = msg.chars().count();
        out = format!("{}... ({total} chars)", out.chars().take(MAX_LINE).collect::<String>());
    }
    out
}

/// Characters the analytics server accepts in a signature (its SIG pattern), besides
/// ASCII letters, digits and '_'.
fn sig_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || " _.-:/<>()=,'+#".contains(c)
}

fn is_hexish(t: &str) -> bool {
    let t = t.strip_prefix("0x").unwrap_or(t);
    t.len() >= 6 && t.bytes().all(|b| b.is_ascii_hexdigit()) && t.bytes().any(|b| b.is_ascii_digit())
}

/// One whitespace-separated word of a message as it goes into a signature.
fn sig_word(w: &str) -> String {
    let core = w.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '.' | ':'));
    let lower = core.to_ascii_lowercase();
    let kind = if lower.contains("://") || lower.starts_with("www.") || lower.starts_with("data:") || lower.starts_with("blob:") {
        Some("<url>")
    } else if core.contains('@') {
        Some("<redacted>")
    } else if core.contains('\\') || (core.len() > 2 && core.as_bytes()[1] == b':' && core.as_bytes()[0].is_ascii_alphabetic()) || (core.starts_with('/') && core.matches('/').count() >= 2) {
        Some("<path>")
    } else if is_hexish(core) || (core.len() >= 16 && core.bytes().all(is_b64) && core.bytes().any(|b| b.is_ascii_digit()) && core.bytes().any(|b| b.is_ascii_alphabetic())) {
        Some("<id>")
    } else {
        None
    };
    match kind {
        Some(k) => w.replacen(core, k, 1),
        None => {
            // Numbers (with decimals) become <n>; everything else stays.
            let mut out = String::new();
            let mut chars = w.chars().peekable();
            while let Some(c) = chars.next() {
                if c.is_ascii_digit() {
                    while chars.peek().is_some_and(|d| d.is_ascii_digit() || *d == '.') {
                        chars.next();
                    }
                    out.push_str("<n>");
                } else {
                    out.push(c);
                }
            }
            out
        }
    }
}

/// "area: message template" for telemetry, or None when nothing useful is left. URLs, paths,
/// quoted text, ids, numbers and anything like an email or a token are replaced, characters
/// the server rejects are dropped, and the result is at most 160 chars.
pub fn signature(area: &str, msg: &str) -> Option<String> {
    // Quoted text first (it may hold spaces): '...', "...", `...`.
    let mut unq = String::with_capacity(msg.len());
    let mut chars = msg.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, '"' | '`') || (c == '\'' && unq.chars().last().is_none_or(|p| !p.is_alphanumeric())) {
            let close: String = chars.clone().take_while(|&d| d != c).collect();
            if chars.clone().nth(close.chars().count()).is_some() {
                for _ in 0..=close.chars().count() {
                    chars.next();
                }
                unq.push_str(" <str> ");
                continue;
            }
        }
        unq.push(c);
    }
    let words: Vec<String> = unq.split_whitespace().map(sig_word).collect();
    let mut sig = format!("{area}: {}", words.join(" "));
    sig.retain(sig_char);
    let sig = sig.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    let sig: String = sig.chars().take(160).collect();
    let lower = sig.to_ascii_lowercase();
    if sig.len() <= area.len() + 2 || lower.contains("http") || lower.contains("www.") {
        return None;
    }
    Some(sig)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidy_shortens() {
        let png = format!("img data:image/png;base64,{} done", "iVBORw0KGgo".repeat(1200));
        assert_eq!(tidy(&png), "img [data:image/png 12.9 KB] done");
        let b64 = format!("token {} end", "QUJDRGVmZ2g0NTY3".repeat(260));
        assert_eq!(tidy(&b64), "token [base64 4.1 KB] end");
        let url = format!("GET https://cdn.example.com/assets/app/{}.js?v=1 failed", "x".repeat(200));
        let t = tidy(&url);
        assert!(t.starts_with("GET https://cdn.example.com/assets/app/xxxxx") && t.contains("... (") && t.ends_with(" failed"), "{t}");
        assert_eq!(tidy("short https://example.com/a ok"), "short https://example.com/a ok");
        let long = "word ".repeat(200);
        let t = tidy(&long);
        assert!(t.chars().count() < MAX_LINE + 20 && t.ends_with("(1000 chars)"), "{t}");
        assert_eq!(tidy("naïve café ünïcode"), "naïve café ünïcode");
    }

    #[test]
    fn signature_has_no_user_data() {
        let s = |m: &str| signature("net", m).unwrap();
        assert_eq!(s("request failed: https://mail.example.com/u/0/?q=secret status 503"), "net: request failed: <url> status <n>");
        assert_eq!(s("login for alice@example.com rejected"), "net: login for <redacted> rejected");
        assert_eq!(s(r"cannot open C:\Users\alice\AppData\Local\sarko-blitz\slot-3.snap: denied"), "net: cannot open <path>: denied");
        assert_eq!(s("cannot read /home/alice/.local/share/sarko/x.txt"), "net: cannot read <path>");
        assert_eq!(s("slot 12 took 3.25 ms (stamp 7d9bdfad4a03a8af)"), "net: slot <n> took <n> ms (stamp <id>)");
        assert_eq!(s("bad token QUJDRGVmZ2g0NTY3QUJDRGVmZ2g0NTY3"), "net: bad token <id>");
        assert_eq!(s("element 'secret name' not found"), "net: element <str> not found");
        assert_eq!(s("fetch www.example.org timed out"), "net: fetch <url> timed out");
        assert_eq!(s("blocked data:image/png;base64,iVBORw0KGgoAAAANSUhEUg== here"), "net: blocked <url> here");
        assert_eq!(s("naïve ünïcode {braces} [x] it's"), "net: nave ncode braces x it's");
        let sig = s(&"long message ".repeat(30));
        assert!(sig.len() <= 160);
        // Every signature matches the server's pattern.
        for m in ["a\tb\u{1f}c", "x = {\"k\": [1, 2]}", "50% done; ok?"] {
            assert!(signature("js", m).unwrap().chars().all(sig_char));
        }
    }
}
