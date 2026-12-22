//! Import maps (HTML 8.1.5.3): parse an import map string, merge existing and new import maps
//! (with the resolved module set), resolve a module specifier.
//! https://html.spec.whatwg.org/multipage/webappapis.html#import-maps
//!
//! Written against the spec, with ZeroWeb's crates/script-sandbox/src/import_map.rs and its
//! tests as reference (Copyright 2026 LEI Zongmin, MIT). Differences from theirs: merging
//! follows the spec (first rule wins, rules that would change an already resolved module are
//! dropped) instead of overriding, and lookups are hash probes instead of sorted scans.
//!
//! Lookup without sorting: the spec walks each map in descending code-unit order and takes the
//! first key that equals the specifier or is a "/"-terminated prefix of it. An exact key sorts
//! before every proper prefix of it, and a longer prefix before a shorter one, so the first hit
//! is: the exact key, else the longest prefix ending at a "/" of the specifier. Probing those
//! substrings costs one hash lookup per "/" and allocates nothing. Scopes work the same way on
//! the referrer's base URL.
//!
//! Lives in the tab arena (JsState); std HashMap keeps its hasher keys inline, so lookups work
//! after a revive in another process.

use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::collections::{HashMap, HashSet};
use url::Url;

/// Normalized specifier key -> address; None is a null entry (blocks resolution).
type SpecifierMap = HashMap<String, Option<Url>>;

#[derive(Default)]
pub struct State {
    imports: SpecifierMap,
    scopes: HashMap<String, SpecifierMap>,
    /// Resolved module set: serialized base URL -> normalized specifiers resolved from it.
    resolved: HashMap<String, HashSet<String>>,
}

/// A parse failure: the JS error class to report ("SyntaxError" or "TypeError") and a message.
pub type ParseError = (&'static str, String);

impl State {
    /// "Parse an import map string" then "merge existing and new import maps". On Err the
    /// caller reports the exception on the window and nothing is registered.
    pub fn register(&mut self, json: &str, base: &Url) -> Result<(), ParseError> {
        let (imports, scopes) = parse(json, base)?;
        self.merge(imports, scopes);
        Ok(())
    }

    fn merge(&mut self, mut imports: SpecifierMap, scopes: HashMap<String, SpecifierMap>) {
        for (prefix, mut scope) in scopes {
            for (base, specs) in &self.resolved {
                if *base == prefix || (prefix.ends_with('/') && base.starts_with(prefix.as_str())) {
                    scope.retain(|k, _| {
                        !specs.iter().any(|s| k == s || (k.ends_with('/') && s.starts_with(k.as_str()) && special_or_bare(s)))
                    });
                }
            }
            let old = self.scopes.entry(prefix).or_default();
            for (k, v) in scope {
                old.entry(k).or_insert(v);
            }
        }
        // ponytail: O(resolved x new keys) per merge, as written in the spec; merges are rare
        // (a page has a handful of maps). Index by first byte if pages with thousands show up.
        imports.retain(|k, _| !self.resolved.values().flatten().any(|s| k.starts_with(s.as_str())));
        for (k, v) in imports {
            self.imports.entry(k).or_insert(v);
        }
    }

    /// "Resolve a module specifier" for a referrer with base URL `base`. Err is the TypeError
    /// message (bare specifier not mapped, null entry, backtracking above a prefix target).
    pub fn resolve(&mut self, spec: &str, base: &Url) -> Result<Url, String> {
        let as_url = url_like(spec, base);
        let normalized = as_url.as_ref().map_or(spec, |u| u.as_str());
        let special = as_url.as_ref().is_none_or(|u| u.is_special());
        let base_s = base.as_str();
        let mut hit = None;
        if !self.scopes.is_empty() {
            for scope in std::iter::once(base_s).chain(slash_prefixes(base_s).filter(|p| p.len() < base_s.len())) {
                if let Some(map) = self.scopes.get(scope) {
                    hit = imports_match(normalized, special, map)?;
                    if hit.is_some() {
                        break;
                    }
                }
            }
        }
        if hit.is_none() && !self.imports.is_empty() {
            hit = imports_match(normalized, special, &self.imports)?;
        }
        if hit.is_none() && as_url.is_none() {
            return Err(format!("The specifier \"{spec}\" was a bare specifier, but was not remapped to anything."));
        }
        self.record(base_s, normalized);
        Ok(hit.or(as_url).expect("checked above"))
    }

    /// "Add module to resolved module set"; allocates only the first time a pair is seen.
    fn record(&mut self, base: &str, normalized: &str) {
        match self.resolved.get_mut(base) {
            Some(set) => {
                if !set.contains(normalized) {
                    set.insert(normalized.to_string());
                }
            }
            None => {
                self.resolved.insert(base.to_string(), HashSet::from([normalized.to_string()]));
            }
        }
    }
}

/// "/"-terminated prefixes of `s`, longest first.
fn slash_prefixes(s: &str) -> impl Iterator<Item = &str> {
    s.rmatch_indices('/').map(move |(i, _)| &s[..=i])
}

/// A record's "specifier as a URL is null or special". Normalized URL-like specifiers are
/// serialized absolute URLs and bare ones never parse as one, so the specifier tells which.
fn special_or_bare(normalized: &str) -> bool {
    Url::parse(normalized).map_or(true, |u| u.is_special())
}

/// "Resolve an imports match".
fn imports_match(normalized: &str, special: bool, map: &SpecifierMap) -> Result<Option<Url>, String> {
    let blocked = |k: &str| format!("Resolution of \"{k}\" was blocked by a null entry.");
    if let Some(v) = map.get(normalized) {
        return v.clone().map(Some).ok_or_else(|| blocked(normalized));
    }
    if !special {
        return Ok(None);
    }
    for key in slash_prefixes(normalized) {
        let Some(v) = map.get(key) else { continue };
        let Some(target) = v else { return Err(blocked(key)) };
        let after = &normalized[key.len()..];
        let url = target.join(after).map_err(|_| format!("Resolution of \"{normalized}\" failed: \"{after}\" does not parse against {target}."))?;
        if !url.as_str().starts_with(target.as_str()) {
            return Err(format!("Resolution of \"{normalized}\" backtracks above its prefix \"{key}\"."));
        }
        return Ok(Some(url));
    }
    Ok(None)
}

/// "Resolve a URL-like module specifier".
fn url_like(spec: &str, base: &Url) -> Option<Url> {
    if spec.starts_with('/') || spec.starts_with("./") || spec.starts_with("../") {
        return base.join(spec).ok();
    }
    Url::parse(spec).ok()
}

/// The JSON an import map needs, with object members in source order (serde_json's Map sorts
/// them; the spec's "last entry wins" for keys that normalize alike depends on the order).
enum Json {
    Obj(Vec<(String, Json)>),
    Str(String),
    Other,
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Json;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_str<E>(self, v: &str) -> Result<Json, E> {
                Ok(Json::Str(v.to_string()))
            }
            fn visit_string<E>(self, v: String) -> Result<Json, E> {
                Ok(Json::Str(v))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Json, A::Error> {
                let mut out = Vec::new();
                while let Some(kv) = m.next_entry::<String, Json>()? {
                    out.push(kv);
                }
                Ok(Json::Obj(out))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<Json, A::Error> {
                while s.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Json::Other)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Json, E> {
                Ok(Json::Other)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Json, E> {
                Ok(Json::Other)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Json, E> {
                Ok(Json::Other)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Json, E> {
                Ok(Json::Other)
            }
            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Other)
            }
        }
        d.deserialize_any(V)
    }
}

/// The last member named `key` (JSON parsing keeps the last of duplicate names).
fn member<'a>(obj: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    obj.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// "Parse an import map string": (imports, scopes). Integrity is validated, not kept (sarko
/// does no module SRI).
fn parse(json: &str, base: &Url) -> Result<(SpecifierMap, HashMap<String, SpecifierMap>), ParseError> {
    let top: Json = serde_json::from_str(json).map_err(|e| ("SyntaxError", format!("Import map is not valid JSON: {e}")))?;
    let Json::Obj(top) = top else {
        return Err(("TypeError", "The top-level value of an import map needs to be a JSON object.".into()));
    };
    let imports = match member(&top, "imports") {
        None => SpecifierMap::new(),
        Some(Json::Obj(m)) => specifier_map(m, base),
        Some(_) => return Err(("TypeError", "The value for the \"imports\" top-level key needs to be a JSON object.".into())),
    };
    let mut scopes = HashMap::new();
    match member(&top, "scopes") {
        None => {}
        Some(Json::Obj(m)) => {
            for (prefix, v) in m {
                let Json::Obj(inner) = v else {
                    return Err(("TypeError", format!("The value of the scope with prefix \"{prefix}\" needs to be a JSON object.")));
                };
                if let Ok(u) = base.join(prefix) {
                    scopes.insert(String::from(u), specifier_map(inner, base));
                }
            }
        }
        Some(_) => return Err(("TypeError", "The value for the \"scopes\" top-level key needs to be a JSON object.".into())),
    }
    if member(&top, "integrity").is_some_and(|v| !matches!(v, Json::Obj(_))) {
        return Err(("TypeError", "The value for the \"integrity\" top-level key needs to be a JSON object.".into()));
    }
    Ok((imports, scopes))
}

/// "Sort and normalize a module specifier map" (without the sort, see the module docs).
/// Members in source order, so a later key that normalizes like an earlier one wins.
fn specifier_map(m: &[(String, Json)], base: &Url) -> SpecifierMap {
    let mut out = SpecifierMap::with_capacity(m.len());
    for (k, v) in m {
        if k.is_empty() {
            continue;
        }
        let key = url_like(k, base).map_or_else(|| k.clone(), String::from);
        let addr = match v {
            Json::Str(s) => url_like(s, base).filter(|u| !k.ends_with('/') || u.as_str().ends_with('/')),
            _ => None,
        };
        out.insert(key, addr);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "https://example.com/app/main.html";

    fn map(json: &str) -> State {
        let mut s = State::default();
        s.register(json, &Url::parse(BASE).unwrap()).unwrap();
        s
    }

    fn res(s: &mut State, spec: &str, base: &str) -> Option<String> {
        s.resolve(spec, &Url::parse(base).unwrap()).ok().map(String::from)
    }

    #[test]
    fn exact_prefix_and_bare() {
        let mut s = map(r#"{"imports": {"a": "/a.js", "pkg/": "/node_modules/pkg/", "pkg/sub/": "/sub/", "/rel": "./r.js"}}"#);
        assert_eq!(res(&mut s, "a", BASE).as_deref(), Some("https://example.com/a.js"));
        assert_eq!(res(&mut s, "pkg/x.js", BASE).as_deref(), Some("https://example.com/node_modules/pkg/x.js"));
        assert_eq!(res(&mut s, "pkg/sub/y.js", BASE).as_deref(), Some("https://example.com/sub/y.js"), "longest prefix wins");
        assert_eq!(res(&mut s, "/rel", BASE).as_deref(), Some("https://example.com/app/r.js"), "URL-like keys normalize");
        assert_eq!(res(&mut s, "b", BASE), None, "unmapped bare specifier");
        assert_eq!(res(&mut s, "./c.js", BASE).as_deref(), Some("https://example.com/app/c.js"));
    }

    #[test]
    fn null_entries_and_backtracking_block() {
        let mut s = map(r#"{"imports": {"x": null, "y/": null, "z": 5, "t/": "/t", "p/": "/p/"}}"#);
        for spec in ["x", "y/a", "z", "t/a", "p/../escape.js"] {
            assert_eq!(res(&mut s, spec, BASE), None, "{spec}");
        }
        assert_eq!(res(&mut s, "p/ok.js", BASE).as_deref(), Some("https://example.com/p/ok.js"));
    }

    #[test]
    fn non_special_urls_skip_prefix_matching() {
        let mut s = map(r#"{"imports": {"data:text/": "/blocked/", "data:text/javascript,1": "/exact.js"}}"#);
        assert_eq!(res(&mut s, "data:text/javascript,1", BASE).as_deref(), Some("https://example.com/exact.js"));
        assert_eq!(res(&mut s, "data:text/javascript,2", BASE).as_deref(), Some("data:text/javascript,2"));
    }

    #[test]
    fn scopes_exact_then_longest_prefix_then_imports() {
        let mut s = map(
            r#"{"imports": {"a": "/top.js"},
                "scopes": {"/app/": {"a": "/app.js"}, "/app/deep/": {"a": "/deep.js"},
                           "/app/deep/x.js": {"a": "/exact.js"}, "/other": {"a": "/other.js"}}}"#,
        );
        assert_eq!(res(&mut s, "a", "https://example.com/app/deep/x.js").as_deref(), Some("https://example.com/exact.js"));
        assert_eq!(res(&mut s, "a", "https://example.com/app/deep/y.js").as_deref(), Some("https://example.com/deep.js"));
        assert_eq!(res(&mut s, "a", "https://example.com/app/z.js").as_deref(), Some("https://example.com/app.js"));
        assert_eq!(res(&mut s, "a", "https://example.com/other/q.js").as_deref(), Some("https://example.com/top.js"), "no slash: exact only");
        assert_eq!(res(&mut s, "a", "https://example.com/other").as_deref(), Some("https://example.com/other.js"));
    }

    #[test]
    fn trailing_slash_key_needs_trailing_slash_address() {
        let mut s = map(r#"{"imports": {"k/": "/no-slash", "": "/empty.js"}}"#);
        assert_eq!(res(&mut s, "k/a", BASE), None);
        assert!(s.imports.get("").is_none(), "empty keys are dropped");
    }

    #[test]
    fn merge_first_rule_wins_and_resolved_modules_stay() {
        let mut s = map(r#"{"imports": {"a": "/a1.js", "foo/bar": "/fb.js"}}"#);
        assert_eq!(res(&mut s, "foo/bar", BASE).as_deref(), Some("https://example.com/fb.js"));
        let base = Url::parse(BASE).unwrap();
        s.register(r#"{"imports": {"a": "/a2.js", "b": "/b.js", "foo/": "/foo/", "foo": "/foo.js"}}"#, &base).unwrap();
        assert_eq!(res(&mut s, "a", BASE).as_deref(), Some("https://example.com/a1.js"), "conflicting rule ignored");
        assert_eq!(res(&mut s, "b", BASE).as_deref(), Some("https://example.com/b.js"));
        assert_eq!(res(&mut s, "foo/bar", BASE).as_deref(), Some("https://example.com/fb.js"));
        assert_eq!(res(&mut s, "foo", BASE).as_deref(), Some("https://example.com/foo.js"));
        // A resolved module blocks a later scope rule that would change it.
        s.register(r#"{"scopes": {"/app/": {"b": "/scoped-b.js", "c": "/c.js"}}}"#, &base).unwrap();
        assert_eq!(res(&mut s, "b", BASE).as_deref(), Some("https://example.com/b.js"));
        assert_eq!(res(&mut s, "c", BASE).as_deref(), Some("https://example.com/c.js"));
    }

    #[test]
    fn later_member_wins_when_keys_normalize_alike() {
        let mut s = map(r#"{"imports": {"/test": "/lib/test1.mjs", "../test": "/lib/test2.mjs"}}"#);
        assert_eq!(res(&mut s, "/test", BASE).as_deref(), Some("https://example.com/lib/test2.mjs"));
    }

    #[test]
    fn parse_errors() {
        let base = Url::parse(BASE).unwrap();
        let mut s = State::default();
        assert_eq!(s.register("{", &base).unwrap_err().0, "SyntaxError");
        for bad in ["[]", r#"{"imports": []}"#, r#"{"scopes": 1}"#, r#"{"scopes": {"/x/": 1}}"#, r#"{"integrity": ""}"#] {
            assert_eq!(s.register(bad, &base).unwrap_err().0, "TypeError", "{bad}");
        }
        assert!(s.register(r#"{"scopes": {"http://[bad": {}}, "unknown": 1}"#, &base).is_ok());
    }
}
