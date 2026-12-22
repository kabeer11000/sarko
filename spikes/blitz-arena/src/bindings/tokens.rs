//! Element.classList (DOM "DOMTokenList" over the class attribute) for the common one-token
//! calls: contains, add, remove, toggle (op 923, prelude.js ClassList). The JS shim split and
//! joined the attribute with regexes and crossed into native code two or three times per call
//! (~3 us per toggle + contains); this reads the attribute in place and writes it once.
//!
//! Hook points: only used while Element.prototype.setAttribute is the native fast member
//! (no custom element definitions, no MutationObservers); prelude.js keeps the JS path
//! otherwise, so reactions and records stay exact. Token validation (SyntaxError,
//! InvalidCharacterError) stays in JS.

use crate::engine::Root;
use crate::jsdom::{find_attr, is_element, set_attr};
use blitz_dom::NodeId;

/// ASCII whitespace as the DOM's ordered set parser splits on it.
fn ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0c' | '\r' | ' ')
}

/// Whether `value`'s token set contains `token`.
pub fn has_token(value: &str, token: &str) -> bool {
    value.split(ws).any(|t| t == token)
}

/// The ordered set serializer: tokens without duplicates, joined by single spaces.
fn serialize<'a>(tokens: impl Iterator<Item = &'a str>, out: &mut String) {
    for t in tokens {
        if t.is_empty() || out.split(' ').any(|x| x == t) {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(t);
    }
}

/// mode: 0 contains, 1 add, 2 remove, 3 toggle; force (toggle only): None, Some(bool).
/// Returns the DOMTokenList result (contains/toggle; true for add/remove).
pub fn class_list(r: &mut Root, n: NodeId, mode: i32, token: &str, force: Option<bool>) -> bool {
    if !is_element(&r.doc, n) {
        return false;
    }
    let cur = find_attr(&r.doc, n, "class");
    let has = cur.is_some_and(|v| has_token(v, token));
    // DOMTokenList update steps: add/remove always write the serialized set, except that a
    // missing attribute stays missing when the set is empty.
    let (add, result) = match mode {
        0 => return has,
        1 => (true, true),
        2 => (false, true),
        _ => match (has, force) {
            (true, Some(true)) => return true,
            (false, Some(false)) => return false,
            (true, _) => (false, false),
            (false, _) => (true, true),
        },
    };
    let old = cur.unwrap_or("");
    let mut out = String::with_capacity(old.len() + token.len() + 1);
    if add {
        serialize(old.split(ws).chain(std::iter::once(token)), &mut out);
    } else {
        serialize(old.split(ws).filter(|t| *t != token), &mut out);
    }
    if cur.is_none() && out.is_empty() {
        return result;
    }
    // Writing an identical value changes nothing a page can see (no observers are
    // registered on this path) but would snapshot and restyle the element.
    if cur != Some(out.as_str()) {
        set_attr(r, n, "class", &out);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn serializes_like_the_ordered_set() {
        let mut s = String::new();
        serialize("a  b\ta c".split(ws).chain(std::iter::once("d")), &mut s);
        assert_eq!(s, "a b c d");
        assert!(has_token("x\ny z", "y") && !has_token("xy", "y") && !has_token("", "y"));
    }
}
