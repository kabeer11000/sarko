//! Element.classList (DOM "DOMTokenList" over the class attribute) for the common one-token
//! calls: contains, add, remove, toggle (`__sarko_b.tokens`, prelude.js ClassList). A direct
//! JSNative: no op dispatcher, one crossing per call, the attribute read in place and written
//! once.
//!
//! Hook points: mutations run natively only while the element is unobserved (no custom element
//! definitions, no MutationObservers); prelude.js takes its JS path otherwise, so reactions
//! and records stay exact. That path also throws for invalid tokens.

use super::dom::Dom;
use super::sm::{slot, unwrap_this, PROTO_NODE, SLOT_CTX};
use super::{convert, hooks};
use crate::engine::Root;
use crate::js_sm::SmCtx;
use mozjs::jsapi::{CallArgs, JSContext, Value};
use mozjs::jsval::{BooleanValue, UndefinedValue};
use mozjs::rooted;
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
fn class_list(r: &mut Root, n: NodeId, mode: i32, token: &str, force: Option<bool>) -> bool {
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

/// `tokens(element, mode, token, force)`: the result, or undefined when the JS path has to
/// run (not an element, an observed one, invalid token).
pub(super) unsafe extern "C" fn native(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let (el, mode, token, force) = (args.get(0).get(), args.get(1).get(), args.get(2).get(), args.get(3).get());
        args.rval().set(UndefinedValue());
        let Some((o, this)) = unwrap_this(el, PROTO_NODE) else { return true };
        let mode = if mode.is_int32() { mode.to_int32() } else { return true };
        if !token.is_string() {
            return true;
        }
        rooted!(in(cx) let obj = o);
        if mode != 0 && hooks::needs(obj.handle().into(), hooks::Hook::Attr, UndefinedValue()) {
            return true;
        }
        rooted!(in(cx) let s = convert::str_arg(cx, token));
        if s.get().is_null() {
            return false;
        }
        let host = (*(slot(obj.get(), SLOT_CTX).to_private() as *mut SmCtx)).host;
        if host.is_null() {
            return true;
        }
        let force = force.is_boolean().then(|| force.to_boolean());
        let id = super::sm::id_of_this(this);
        let Some(n) = Dom::of(host).node(id) else { return true };
        // Safety: the host is the live Root of this realm; nothing else borrows it here, and
        // class_list runs no JS and allocates no GC things (the chars stay borrowed).
        let out = convert::chars(cx, s.get(), |t| {
            if t.is_empty() || t.contains(ws) {
                return None;
            }
            Some(class_list(&mut *(host as *mut Root), n, mode, t, force))
        });
        if let Some(b) = out {
            if mode != 0 {
                hooks::mutated(obj.handle().into());
            }
            args.rval().set(BooleanValue(b));
        }
        true
    }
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
