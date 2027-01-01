//! Which style sheets may be parsed on a pool thread (`App::parse_sheets`).

/// Nesting a pool thread's 512 KB stack surely holds; real sheets stay under ten.
const DEPTH: usize = 32;

/// Without `@import` (that starts a request, the page thread's work) and not nested so deep that the
/// parser's recursion needs the page thread's 32 MB stack. Reads brackets as the CSS tokenizer
/// does; whatever is unusual counts as not.
pub(super) fn parses_apart(css: &[u8]) -> bool {
    let mut open = Vec::new();
    let mut i = 0;
    while let Some(&b) = css.get(i) {
        i += 1;
        match b {
            b'\\' => i += 1,
            b'/' if css.get(i) == Some(&b'*') => match css[i + 1..].windows(2).position(|w| w == b"*/") {
                Some(n) => i += n + 3,
                None => return true, // a comment up to the end
            },
            b'"' | b'\'' => {
                while let Some(&c) = css.get(i) {
                    i += 1;
                    match c {
                        b'\\' => i += 1,
                        b'\n' | b'\r' | b'\x0c' => return false, // a broken string
                        _ if c == b => break,
                        _ => {}
                    }
                }
            }
            b'(' if css[..i - 1].len() >= 3 && css[i - 4..i - 1].eq_ignore_ascii_case(b"url") => {
                let at = i + css[i..].iter().take_while(|c| c.is_ascii_whitespace()).count();
                if matches!(css.get(at), Some(b'"' | b'\'')) {
                    open.push(b')');
                    continue;
                }
                // Unquoted: no brackets or quotes inside, up to the `)`.
                match css[i..].iter().position(|c| matches!(c, b')' | b'(' | b'"' | b'\'' | b'\\')) {
                    Some(n) if css[i + n] == b')' => i += n + 1,
                    _ => return false,
                }
            }
            b'{' => open.push(b'}'),
            b'(' => open.push(b')'),
            b'[' => open.push(b']'),
            // One that closes nothing open here is ignored by the parser too.
            b'}' | b')' | b']' if open.last() == Some(&b) => {
                open.pop();
            }
            b'@' => {
                let word = &css[i..css.len().min(i + 6)];
                if word.contains(&b'\\') || word.eq_ignore_ascii_case(b"import") {
                    return false;
                }
            }
            _ => {}
        }
        if open.len() > DEPTH {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::parses_apart;

    #[test]
    fn imports_and_deep_nesting_stay_on_the_page_thread() {
        let ok = |s: &str| parses_apart(s.as_bytes());
        assert!(ok(r#".md\:x{color:red}/* @import { */ a::after{content:"\"(((@import"} b{background:url(data:image/png;base64,a@import)}"#));
        assert!(ok("@media (min-width:1px){@supports (a:b){c{width:calc((1px + 2px)*3)}}}") && ok("") && ok("a{}/*"));
        assert!(!ok("@IMPORT 'a.css';") && !ok(r"@\69mport 'a.css';") && !ok("a{b:url(x'y)}") && !ok("a{b:'\n}"));
        let deep = |piece: &str| piece.repeat(40);
        // Plain, hidden behind closers in strings and comments, and closers that close nothing.
        for piece in ["a{", "a{b:')';", "a{/*}*/", "a{(})", "a{b:\"}\";", "a{]", "a{b:url('}');"] {
            assert!(!ok(&deep(piece)), "{piece}");
        }
        assert!(ok(&deep("a{b:c}")));
    }
}
