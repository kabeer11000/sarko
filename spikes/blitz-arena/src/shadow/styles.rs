//! Approximate style scoping for shadow trees. Blitz has no shadow trees (the native tree is
//! the composed tree), so the text of each shadow `<style>` is rewritten for its rules to
//! reach that tree only. A shadow sheet becomes two pieces:
//! - shared: rules for the shadow content and slotted nodes, scoped to the tree's
//!   `<sarko-shadow-root>` element through an attribute named after the sheet's text
//!   (`sarko-shadow-root:where([sarko-c-<hash>]) .x`). Every host holding the same text shares
//!   one copy whatever its tag. Reddit adopts one 248 KB sheet into 31 component types: with
//!   tag prefixes the cascade held 31 copies (9.8 MB), parsed and rebuilt as each type appeared.
//! - host: rules whose subject is the host itself (`:host`, `:host(.x)`, `:host-context(x)`),
//!   which name the host's tag (`tag.x`): one copy per sheet and tag, usually small.
//!
//! The prefix counts as one type selector, like the tag prefix it replaced, so specificities
//! are unchanged. Each piece is written into one connected `<style>` that holds the sheet (its
//! carrier); the other copies stay empty, and a copy takes a piece over when its carrier
//! leaves the document.
//! ponytail: repeated rules are dropped, which only moves where identical rules sit in source
//! order; per-root cascade data (as browsers keep) is the real upgrade.

use super::{nid, Shadow};
use blitz_dom::{ns, BaseDocument, LocalName, NodeData, NodeId, QualName};
use std::borrow::Cow;
use super::HashMap;
use std::hash::BuildHasher;

#[derive(Default)]
pub(crate) struct Styles {
    /// style element -> hash of the text we last wrote into it (unchanged elements are skipped)
    written: HashMap<u64, u64>,
    /// style element -> (hash of its sheet text, the [shared, host] piece keys it needs, its
    /// tree's host); the host lets a promotion tell a reused node id from the element
    wants: HashMap<u64, (u64, [u64; 2], u64)>,
    /// style element -> the piece keys it carries, shared before host
    carried: HashMap<u64, Vec<u64>>,
    /// piece key -> (carrier element, css)
    canon: HashMap<u64, (u64, String)>,
    /// sheet hash -> its host piece with `TAG` for the host's compound: a sheet adopted by many
    /// component types is scanned once, not once per tag (Reddit: 248 KB, 31 tags).
    host_tmpl: HashMap<u64, String>,
    /// The last promotion left a piece whose carrier is out of the document.
    pub(super) orphaned: bool,
}

/// Deterministic across processes (keys and attribute names live in the arena).
pub(super) fn hash<T: std::hash::Hash>(seed: u64, v: T) -> u64 {
    foldhash::fast::FixedState::with_seed(seed).hash_one(v)
}

fn attr_name(sheet: u64) -> String {
    format!("sarko-c-{sheet:016x}")
}

const PREFIX: &str = "sarko-c-";
/// Stands for the host's compound in `Styles::host_tmpl` (a noncharacter: never in real CSS).
const TAG: &str = "\u{10FFFF}";

/// Set on a `<slot>` while it has assigned nodes: its children are then the page's, which the
/// tree's own rules must not match (fallback content is the tree's, and they do).
pub(super) const ASSIGNED: &str = "sarko-assigned";
/// A slotted node, or one inside it. Descendants stop at a shadow tree within the slotted
/// content: that tree's own nodes are not the outer page's, and its rules must reach them (a
/// component slotted into another lost its whole shadow style: DevTools' panes and tabs).
/// ponytail: a tree inside slotted content can style what is slotted deeper in its own slots.
const NOT_SLOTTED: &str = ":not(:where([sarko-assigned] > *, [sarko-assigned] > * *:not([sarko-assigned] > * sarko-shadow-root *)))";

/// `sel` with `NOT_SLOTTED` on its subject: before the last compound's pseudo-element, if any.
fn not_slotted(sel: &str) -> String {
    let (mut depth, mut last, mut pseudo) = (0i32, 0, None);
    let b = sel.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'>' | b'+' | b'~' if depth == 0 => (last, pseudo) = (i + 1, None),
            b':' if depth == 0 && pseudo.is_none() => {
                let r = &sel[i + 1..];
                if r.starts_with(':') || ["before", "after", "first-line", "first-letter"].iter().any(|p| r.eq_ignore_ascii_case(p)) {
                    pseudo = Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    let at = pseudo.unwrap_or(sel.len()).max(last);
    // A bare pseudo-element (`::before`) has no compound to hang it on: `*` supplies one.
    let any = if at == last { "*" } else { "" };
    format!("{}{any}{NOT_SLOTTED}{}", &sel[..at], &sel[at..])
}

/// Attribute of an adopted sheet's `<style>`: the hash of its text in `Shadow::adopted_text`.
pub(super) const ADOPTED: &str = "sarko-adopted";

impl Shadow {
    /// Scope the `<style>` elements `styles` of the shadow tree of `host` (root element `rid`).
    pub(super) fn scope_styles(&mut self, doc: &mut BaseDocument, host: u64, rid: NodeId, styles: &[NodeId]) {
        let tag = doc.get_node(nid(host)).and_then(|n| n.element_data()).map(|e| e.name.local.to_string()).unwrap_or_default();
        self.promote_styles(doc);
        let s = &mut self.styles;
        let texts = &self.adopted_text;
        let mut sheets: Vec<u64> = Vec::new();
        for &st in styles {
            let k = st.as_u64();
            // An adopted sheet's text comes from the registry under its hash (no copy per root).
            let adopted = doc.get_node(st).and_then(|n| n.attr(LocalName::from(ADOPTED))).and_then(|v| u64::from_str_radix(v, 16).ok()).filter(|h| texts.contains_key(h));
            let (text, h) = match adopted {
                Some(h) => (Cow::Borrowed(texts[&h].as_str()), h),
                None => {
                    let t = style_text(doc, st);
                    let h = hash(0, &*t);
                    (t, h)
                }
            };
            if s.written.get(&k) == Some(&h) || (adopted.is_some() && s.wants.get(&k).is_some_and(|w| w.0 == h)) {
                sheets.extend(s.wants.get(&k).map(|w| w.0));
                continue;
            }
            s.carried.remove(&k);
            if text.is_empty() || tag.is_empty() {
                s.wants.remove(&k);
                s.written.insert(k, h);
                continue;
            }
            let keys = [hash(1, h), hash(2, (h, &tag))];
            s.wants.insert(k, (h, keys, host));
            sheets.push(h);
            let need: Vec<usize> = (0..2).filter(|&i| !s.carried_elsewhere(doc, keys[i], k)).collect();
            let mut out = String::new();
            let mut carried = Vec::new();
            if !need.is_empty() {
                // A custom element's tag names its component. Any other host (`div`) shares its
                // tag with the rest of the page: `:host` also asks for the sheet's attribute,
                // which `sync_scope_attrs` sets on such hosts.
                let sel = if tag.contains('-') { tag.clone() } else { format!("{tag}:where([{}])", attr_name(h)) };
                let pieces = match s.host_tmpl.get(&h) {
                    Some(tmpl) if need == [1] => [String::new(), tmpl.replace(TAG, &sel)],
                    _ => {
                        let [shared, host] = scope_css(&text, &attr_name(h), TAG);
                        let out = [shared, host.replace(TAG, &sel)];
                        s.host_tmpl.insert(h, host);
                        out
                    }
                };
                for i in need {
                    out.push_str(&pieces[i]);
                    carried.push(keys[i]);
                    s.canon.insert(keys[i], (k, pieces[i].clone()));
                }
            }
            drop(text);
            s.carried.insert(k, carried);
            s.written.insert(k, hash(0, out.as_str()));
            set_text(doc, st, &out);
        }
        sync_scope_attrs(doc, rid, &sheets);
        if !tag.contains('-') {
            sync_scope_attrs(doc, nid(host), &sheets);
        }
    }
}

impl Styles {
    /// Some element other than `k` carries piece `key`.
    fn carried_elsewhere(&self, doc: &BaseDocument, key: u64, k: u64) -> bool {
        self.canon.get(&key).is_some_and(|&(c, _)| c != k && self.carries(doc, c, key))
    }

    /// `c` is in the document and carries piece `key`.
    fn carries(&self, doc: &BaseDocument, c: u64, key: u64) -> bool {
        self.carried.get(&c).is_some_and(|v| v.contains(&key)) && doc.get_node(nid(c)).is_some_and(|n| n.flags.is_in_document())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.canon.is_empty()
    }
}

impl Shadow {
    /// Pieces whose carrier left the document go to a connected copy that needs them. Without
    /// one the carrier keeps the piece: it carries again once reconnected (an element being
    /// inserted is detached first, so a host built off-document gets here before it connects).
    pub(super) fn promote_styles(&mut self, doc: &mut BaseDocument) {
        let s = &self.styles;
        let lost: Vec<u64> = s.canon.iter().filter(|&(&key, &(c, _))| !s.carries(doc, c, key)).map(|(&key, _)| key).collect();
        if lost.is_empty() {
            self.styles.orphaned = false;
            return;
        }
        let alive = |e: u64| doc.get_node(nid(e)).is_some();
        // An heir is still the element it was: a connected <style> in its recorded host's tree
        // (node ids are reused once freed).
        // An adopted sheet's <style> is a child of its host, not inside the host's tree.
        let tree_host = |e: u64| match doc.get_node(nid(e)) {
            Some(n) if n.attr(LocalName::from(ADOPTED)).is_some() => n.parent.map(|p| p.as_u64()),
            _ => self.host_of_tree(doc, nid(e)),
        };
        let heir_ok = |e: u64, host: u64| {
            doc.get_node(nid(e)).is_some_and(|n| n.flags.is_in_document() && n.element_data().is_some_and(|d| &*d.name.local == "style")) && tree_host(e) == Some(host)
        };
        let mut moves = Vec::new();
        let mut freed = Vec::new();
        // ponytail: a linear scan of `wants` per lost piece, repeated on each detach while a
        // carrier stays disconnected without an heir; index `wants` by piece key if a page
        // keeps many such carriers.
        let lost_len = lost.len();
        for key in lost {
            match s.wants.iter().find(|&(&e, &(_, keys, host))| keys.contains(&key) && heir_ok(e, host)) {
                Some((&e, &(_, keys, _))) => moves.push((key, e, keys)),
                // A freed carrier never comes back.
                None if s.canon.get(&key).is_some_and(|&(c, _)| !alive(c)) => freed.push(key),
                None => {}
            }
        }
        let orphaned = lost_len > moves.len() + freed.len();
        let s = &mut self.styles;
        s.orphaned = orphaned;
        if !freed.is_empty() {
            for key in &freed {
                s.canon.remove(key);
            }
            s.written.retain(|&e, _| alive(e));
            s.wants.retain(|&e, _| alive(e));
            s.carried.retain(|&e, _| alive(e));
        }
        for (key, e, keys) in moves {
            let Some(entry) = s.canon.get_mut(&key) else { continue };
            entry.0 = e;
            let carried = s.carried.entry(e).or_default();
            carried.retain(|x| *x != key);
            carried.push(key);
            carried.sort_by_key(|x| keys.iter().position(|y| y == x));
            // The pieces `e` still carries (others may have moved on to another copy).
            let text: String = carried.iter().filter_map(|x| s.canon.get(x).filter(|(c, _)| *c == e)).map(|(_, css)| css.as_str()).collect();
            s.written.insert(e, hash(0, text.as_str()));
            set_text(doc, nid(e), &text);
        }
    }
}

/// The text of a `<style>`, borrowed when it is one text node (the common case: copies are
/// read on every distribution, and a sheet can be hundreds of KB).
fn style_text(doc: &BaseDocument, st: NodeId) -> Cow<'_, str> {
    let Some(n) = doc.get_node(st) else { return Cow::Borrowed("") };
    match n.children.as_slice() {
        [] => Cow::Borrowed(""),
        [c] => match doc.get_node(*c).map(|c| &c.data) {
            Some(NodeData::Text(t)) => Cow::Borrowed(t.content.as_str()),
            _ => Cow::Owned(n.text_content()),
        },
        _ => Cow::Owned(n.text_content()),
    }
}

fn set_text(doc: &mut BaseDocument, st: NodeId, text: &str) {
    let mut m = doc.mutate();
    m.remove_and_drop_all_children(st);
    if !text.is_empty() {
        let t = m.create_text_node(text);
        m.append_children(st, &[t]);
    }
}

/// Give the shadow root element `rid` one `sarko-c-<hash>` attribute per sheet of its tree,
/// touching only the ones that changed (each change restyles the tree).
fn sync_scope_attrs(doc: &mut BaseDocument, rid: NodeId, sheets: &[u64]) {
    // The root's scope attributes as sheet hashes: nothing is formatted or allocated when they
    // already match, the usual case (each distribute ends here).
    let have: Vec<u64> = doc
        .get_node(rid)
        .and_then(|n| n.element_data())
        .map(|e| e.attrs().iter().filter_map(|a| a.name.local.strip_prefix(PREFIX).and_then(|h| u64::from_str_radix(h, 16).ok())).collect())
        .unwrap_or_default();
    if sheets.iter().all(|h| have.contains(h)) && have.iter().all(|h| sheets.contains(h)) {
        return;
    }
    let qn = |sheet: u64| QualName::new(None, ns!(), LocalName::from(attr_name(sheet)));
    let mut m = doc.mutate();
    for &h in have.iter().filter(|h| !sheets.contains(h)) {
        m.clear_attribute(rid, qn(h));
    }
    for &h in sheets.iter().filter(|h| !have.contains(h)) {
        m.set_attribute(rid, qn(h), "");
    }
}

/// Keep the slot's `ASSIGNED` mark (touched only on a change: it restyles the slot's subtree).
pub(super) fn mark_assigned(doc: &mut BaseDocument, slot: NodeId, assigned: bool) {
    let name = LocalName::from(ASSIGNED);
    if doc.get_node(slot).is_some_and(|n| n.attr(name.clone()).is_some() == assigned) {
        return;
    }
    let qn = QualName::new(None, ns!(), name);
    let mut m = doc.mutate();
    if assigned {
        m.set_attribute(slot, qn, "");
    } else {
        m.clear_attribute(slot, qn);
    }
}

/// Find `name(` ... `)` (balanced) in `s` starting at byte `at`; returns (inner, end).
fn paren_arg(s: &str, open: usize) -> (String, usize) {
    let mut depth = 0;
    for (i, c) in s[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return (s[open + 1..open + i].trim().to_string(), open + i + 1);
                }
            }
            _ => {}
        }
    }
    (s[open + 1..].to_string(), s.len())
}

/// The next `:host...` or `::slotted(` in `s`.
fn next_token(s: &str) -> Option<usize> {
    match (s.find(":host"), s.find("::slotted(")) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// One selector of a shadow stylesheet for the host piece: `:host` becomes the host's tag.
fn scope_host(sel: &str, tag: &str) -> String {
    let mut out = String::new();
    let mut rest = sel;
    let mut has_host = false;
    while let Some(i) = next_token(rest) {
        let (pre, at) = rest.split_at(i);
        out.push_str(pre);
        if let Some(r) = at.strip_prefix("::slotted") {
            let (arg, end) = paren_arg(r, 0);
            out.push_str(&arg);
            rest = &r[end..];
        } else if let Some(r) = at.strip_prefix(":host-context") {
            has_host = true;
            let (arg, end) = if r.starts_with('(') { paren_arg(r, 0) } else { (String::new(), 0) };
            out.push_str(&format!("{arg} {tag}"));
            rest = &r[end..];
        } else {
            has_host = true;
            let r = &at[5..];
            if r.starts_with('(') {
                let (arg, end) = paren_arg(r, 0);
                if arg.starts_with(['.', '[', ':', '#']) {
                    out.push_str(&format!("{tag}{arg}"));
                } else {
                    out.push_str(&arg);
                }
                rest = &r[end..];
            } else {
                out.push_str(tag);
                rest = r;
            }
        }
    }
    out.push_str(rest);
    if has_host { out } else { format!("{tag} {out}") }
}

/// One selector for the shared piece (`scope` = the shadow root element's compound), or
/// `None` when its subject is the host or a `:host` compound goes on (`:host(.a):hover`):
/// those need the tag.
fn scope_shared(sel: &str, scope: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = sel;
    let (mut has_host, mut slotted) = (false, false);
    while let Some(i) = next_token(rest) {
        let (pre, at) = rest.split_at(i);
        out.push_str(pre);
        if let Some(r) = at.strip_prefix("::slotted") {
            let (arg, end) = paren_arg(r, 0);
            out.push_str(&arg);
            rest = &r[end..];
            slotted = true;
            continue;
        }
        has_host = true;
        if let Some(r) = at.strip_prefix(":host-context") {
            let (arg, end) = if r.starts_with('(') { paren_arg(r, 0) } else { (String::new(), 0) };
            out.push_str(&format!("{arg} {scope}"));
            rest = &r[end..];
        } else {
            // The shadow root element is the host's child: `:host(.a) .x` is `.a > root .x`.
            let r = &at[5..];
            if r.starts_with('(') {
                let (arg, end) = paren_arg(r, 0);
                out.push_str(&format!("{arg} > {scope}"));
                rest = &r[end..];
            } else {
                out.push_str(scope);
                rest = r;
            }
        }
        // Only a descendant or child combinator may follow: anything else is the host itself.
        let next = rest.trim_start();
        let descends = next.starts_with('>') || (rest.starts_with(char::is_whitespace) && !next.is_empty() && !next.starts_with(['+', '~']));
        if !descends {
            return None;
        }
    }
    out.push_str(rest);
    Some(match (slotted, has_host) {
        // The document's rules beat `::slotted` ones: the scope adds no specificity.
        (true, false) => format!(":where({scope}) {out}"),
        (true, true) => out,
        (false, true) => not_slotted(&out),
        (false, false) => not_slotted(&format!("{scope} {out}")),
    })
}

/// A selector list split into its shared and host parts (each `"a, b "` or empty).
fn split_selectors(list: &str, scope: &str, tag: &str) -> [String; 2] {
    let mut parts: [Vec<String>; 2] = Default::default();
    let mut add = |sel: &str| {
        let t = sel.trim();
        if t.is_empty() {
            return;
        }
        match scope_shared(t, scope) {
            Some(s) => parts[0].push(s),
            None => parts[1].push(scope_host(t, tag)),
        }
    };
    let (mut depth, mut start) = (0i32, 0);
    for (i, c) in list.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                add(&list[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    add(&list[start..]);
    parts.map(|p| if p.is_empty() { String::new() } else { format!("{} ", p.join(", ")) })
}

/// Rewrite a shadow stylesheet into its [shared, host] pieces for a tree whose sheet attribute
/// is `attr` and whose host is a `tag`. Style rules are split by selector; grouping at-rules
/// (@media, @supports, ...) are recursed into and written to a piece only around rules that
/// go there; other at-rules (@keyframes, @font-face, @import) go to the shared piece.
pub fn scope_css(css: &str, attr: &str, tag: &str) -> [String; 2] {
    let scope = format!("sarko-shadow-root:where([{attr}])");
    struct Block {
        rules: bool,       // holds rules (else declarations)
        mask: u8,          // the pieces it goes to (bit 0 shared, bit 1 host)
        prelude: String,   // grouping at-rule prelude with its `{`, written on first use
        open: [bool; 2],   // its `{` is written in that piece
    }
    fn open_to(out: &mut [String; 2], stack: &mut [Block], o: usize) {
        for b in stack.iter_mut().filter(|b| !b.open[o]) {
            out[o].push_str(&b.prelude);
            b.open[o] = true;
        }
    }
    let b = css.as_bytes();
    let mut out = [String::with_capacity(css.len() + css.len() / 2), String::new()];
    let mut stack: Vec<Block> = Vec::new();
    let (mut i, mut start) = (0, 0);
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = css[i + 2..].find("*/").map_or(b.len(), |e| i + 2 + e + 2);
                continue;
            }
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' => {
                let (rules, mask) = stack.last().map_or((true, 3), |b| (b.rules, b.mask));
                let prelude = &css[start..i];
                let t = prelude.trim_start();
                let kw: String = t.trim_start_matches('@').chars().take_while(|c| c.is_alphanumeric() || *c == '-').collect();
                if rules && !t.starts_with('@') {
                    let sels = split_selectors(prelude, &scope, tag);
                    let mut m = (!sels[0].is_empty() as u8) | ((!sels[1].is_empty() as u8) << 1);
                    if m == 0 {
                        m = 1; // no selector: keep the rule as it was (it matches nothing)
                    }
                    for o in (0..2).filter(|o| m & (1 << o) != 0) {
                        open_to(&mut out, &mut stack, o);
                        out[o].push_str(if sels[o].is_empty() { prelude } else { &sels[o] });
                        out[o].push('{');
                    }
                    stack.push(Block { rules: false, mask: m, prelude: String::new(), open: [m & 1 != 0, m & 2 != 0] });
                } else if rules && matches!(kw.as_str(), "media" | "supports" | "container" | "layer" | "scope" | "document") {
                    stack.push(Block { rules: true, mask, prelude: format!("{prelude}{{"), open: [false; 2] });
                } else {
                    let m = if rules { 1 } else { mask };
                    for o in (0..2).filter(|o| m & (1 << o) != 0) {
                        open_to(&mut out, &mut stack, o);
                        out[o].push_str(prelude);
                        out[o].push('{');
                    }
                    stack.push(Block { rules: false, mask: m, prelude: String::new(), open: [m & 1 != 0, m & 2 != 0] });
                }
                start = i + 1;
            }
            b'}' => {
                let open = stack.pop().map_or([true, false], |b| b.open);
                for o in (0..2).filter(|&o| open[o]) {
                    out[o].push_str(&css[start..=i]);
                }
                start = i + 1;
            }
            b';' if stack.last().is_none_or(|b| b.rules) => {
                open_to(&mut out, &mut stack, 0);
                out[0].push_str(&css[start..=i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out[0].push_str(&css[start.min(css.len())..]);
    out
}

#[cfg(test)]
mod tests {
    use super::scope_css;

    #[test]
    fn shadow_sheets_split_into_shared_and_host_pieces() {
        let css = "p, :host { color: red } :host(.a) .x { c: 1 } :host > i { c: 2 } \
                   ::slotted(b) { c: 3 } :host-context(.dark) .y { c: 4 } :host(:hover) { c: 5 } \
                   @media (min-width: 1px) { .m { c: 6 } :host { c: 7 } } @media print { .n { c: 8 } } \
                   @keyframes k { from { c: 9 } }";
        let [shared, host] = scope_css(css, "sarko-c-1", "x-a");
        let s = "sarko-shadow-root:where([sarko-c-1])";
        // The splitter writes no space after a `}`; that is not what this test is about.
        let norm = |t: &str| t.replace('{', " { ").replace('}', " } ").split_whitespace().collect::<Vec<_>>().join(" ");
        let n = super::NOT_SLOTTED;
        assert_eq!(
            norm(&shared),
            norm(&format!(
                "{s} p{n} {{ color: red }} .a > {s} .x{n} {{ c: 1 }} {s} > i{n} {{ c: 2 }} :where({s}) b {{ c: 3 }} \
                 .dark {s} .y{n} {{ c: 4 }} @media (min-width: 1px) {{ {s} .m{n} {{ c: 6 }} }} \
                 @media print {{ {s} .n{n} {{ c: 8 }} }} @keyframes k {{ from {{ c: 9 }} }}"
            ))
        );
        assert_eq!(super::not_slotted("r .a::before"), format!("r .a{n}::before"));
        assert_eq!(super::not_slotted("r ::after"), format!("r *{n}::after"));
        assert_eq!(super::not_slotted("r a:hover > .b\\:c:after"), format!("r a:hover > .b\\:c{n}:after"));
        assert_eq!(norm(&host), norm("x-a { color: red } x-a:hover { c: 5 } @media (min-width: 1px) { x-a { c: 7 } }"));
    }

    #[test]
    fn sheets_without_host_rules_have_an_empty_host_piece() {
        let [shared, host] = scope_css("a { b: c } @import url(x.css);", "sarko-c-2", "x-b");
        assert!(host.is_empty(), "{host}");
        assert!(shared.contains("sarko-shadow-root:where([sarko-c-2]) a:not("), "{shared}");
        assert!(shared.contains("@import url(x.css);"), "{shared}");
    }
}
