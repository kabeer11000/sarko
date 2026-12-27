//! Service worker registrations: scope and security rules, and the active versions kept in the
//! profile (`<profile>/serviceworkers/registrations.json`). System heap only.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use url::Url;

/// Script plus imported scripts of one registration.
pub const MAX_SCRIPT: usize = 5 << 20;
pub const MAX_PER_ORIGIN: usize = 32;
const MAX_TOTAL: usize = 256;

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Version {
    #[serde(default)]
    pub id: u32,
    pub script_url: String,
    pub script: String,
    /// importScripts() sources by URL: a later start needs no network.
    #[serde(default)]
    pub imports: BTreeMap<String, String>,
    /// It has a fetch listener; without one, requests never wait for it.
    #[serde(default)]
    pub has_fetch: bool,
    #[serde(skip)]
    pub state: &'static str,
    #[serde(skip)]
    pub skip_waiting: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Registration {
    /// The serialized origin; also the storage key (partitioned frames get no service workers).
    pub origin: String,
    pub scope: String,
    pub active: Option<Version>,
    #[serde(skip)]
    pub waiting: Option<Version>,
    #[serde(skip)]
    pub installing: Option<Version>,
    #[serde(skip)]
    pub uninstalling: bool,
}

impl Registration {
    pub fn versions(&self) -> impl Iterator<Item = &Version> {
        [&self.installing, &self.waiting, &self.active].into_iter().flatten()
    }
}

/// HTTPS, or HTTP on this machine ("potentially trustworthy").
pub fn secure(u: &Url) -> bool {
    u.scheme() == "https" || (u.scheme() == "http" && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
}

/// Register step checks before anything is fetched: (script, scope) for a client at `client`,
/// or the DOMException as "Name: message".
pub fn check(client: &str, script: &str, scope: Option<&str>) -> Result<(Url, Url), String> {
    let base = Url::parse(client).map_err(|_| "TypeError: bad client URL")?;
    let parse = |s: &str| {
        let mut u = base.join(s).map_err(|_| format!("TypeError: invalid URL '{s}'"))?;
        u.set_fragment(None);
        if !matches!(u.scheme(), "http" | "https") {
            return Err(format!("TypeError: the URL protocol '{}:' is not supported", u.scheme()));
        }
        let path = u.path().to_ascii_lowercase();
        if path.contains("%2f") || path.contains("%5c") {
            return Err("TypeError: the path may not contain an escaped slash or backslash".to_string());
        }
        Ok(u)
    };
    let script = parse(script)?;
    let scope = match scope {
        Some(s) => parse(s)?,
        None => script.join("./").map_err(|_| "TypeError: bad script URL")?,
    };
    if !secure(&base) || script.origin() != base.origin() || scope.origin() != base.origin() {
        return Err("SecurityError: the script and scope must be of this secure origin".into());
    }
    Ok((script, scope))
}

/// The scope may go no higher than the script's directory, or what Service-Worker-Allowed says.
pub fn scope_allowed(script: &Url, scope: &Url, allowed: Option<&str>) -> bool {
    let max = match allowed {
        Some(a) => match script.join(a) {
            Ok(m) if m.origin() == script.origin() => m.path().to_string(),
            _ => return false,
        },
        None => script.join("./").map(|u| u.path().to_string()).unwrap_or_default(),
    };
    scope.path().starts_with(&max)
}

/// The registration that controls `url`: the longest scope that is a prefix of it, and only of
/// its own origin.
pub fn matching<'a>(regs: &'a [Registration], url: &str) -> Option<&'a Registration> {
    let origin = Url::parse(url).ok()?.origin().ascii_serialization();
    let bare = url.split('#').next().unwrap_or(url);
    regs.iter().filter(|r| !r.uninstalling && r.origin == origin && bare.starts_with(&r.scope)).max_by_key(|r| r.scope.len())
}

pub fn room(regs: &[Registration], origin: &str) -> bool {
    regs.len() < MAX_TOTAL && regs.iter().filter(|r| r.origin == origin).count() < MAX_PER_ORIGIN
}

fn file(dir: &Path) -> std::path::PathBuf {
    dir.join("serviceworkers").join("registrations.json")
}

/// The stored registrations; what does not pass the rules again is dropped.
pub fn load(dir: &Path) -> Vec<Registration> {
    let mut regs: Vec<Registration> = std::fs::read(file(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    regs.retain_mut(|r| {
        let Some(v) = &mut r.active else { return false };
        v.state = "activated";
        check(&r.scope, &v.script_url, Some(&r.scope)).is_ok() && Url::parse(&r.scope).is_ok_and(|u| u.origin().ascii_serialization() == r.origin)
    });
    regs.truncate(MAX_TOTAL);
    regs
}

pub fn save(dir: &Path, regs: &[Registration]) {
    let path = file(dir);
    let kept: Vec<&Registration> = regs.iter().filter(|r| r.active.is_some() && !r.uninstalling).collect();
    let tmp = path.with_extension("tmp");
    let res = std::fs::create_dir_all(path.parent().unwrap_or(dir))
        .and_then(|_| std::fs::write(&tmp, serde_json::to_vec(&kept).unwrap_or_default()))
        .and_then(|_| std::fs::rename(&tmp, &path));
    if let Err(e) = res {
        log::warn!(target: "js", "service worker registrations not saved: {}", e.kind());
    }
}

#[test]
fn scope_and_origin_rules() {
    let c = "https://a.test/app/page.html";
    let (script, scope) = check(c, "sw.js", None).unwrap();
    assert_eq!(scope.as_str(), "https://a.test/app/");
    assert!(scope_allowed(&script, &scope, None));
    let up = check(c, "sw.js", Some("/")).unwrap().1;
    assert!(!scope_allowed(&script, &up, None) && scope_allowed(&script, &up, Some("/")));
    assert!(!scope_allowed(&script, &up, Some("https://b.test/")));
    for (client, script, scope) in [
        (c, "https://b.test/sw.js", None),
        (c, "sw.js", Some("https://b.test/")),
        ("http://a.test/", "sw.js", None),
        (c, "data:text/javascript,", None),
        (c, "a%2fsw.js", None),
    ] {
        assert!(check(client, script, scope).is_err(), "{script} {scope:?}");
    }
    assert!(check("http://127.0.0.1:8000/x", "sw.js", None).is_ok());
    let reg = |scope: &str| Registration { origin: "https://a.test".into(), scope: scope.into(), active: None, waiting: None, installing: None, uninstalling: false };
    let regs = [reg("https://a.test/"), reg("https://a.test/app/")];
    assert_eq!(matching(&regs, "https://a.test/app/x").unwrap().scope, "https://a.test/app/");
    assert_eq!(matching(&regs, "https://a.test/y#f").unwrap().scope, "https://a.test/");
    assert!(matching(&regs, "https://a.test.evil/app/").is_none() && matching(&regs, "http://a.test/app/").is_none());
    // A stored file edited to claim another origin's scope is dropped on load.
    let dir = std::env::temp_dir().join(format!("sarko-sw-test-{}", std::process::id()));
    let stored = |origin: &str, scope: &str| Registration { active: Some(Version { script_url: "https://a.test/sw.js".into(), ..Default::default() }), origin: origin.into(), ..reg(scope) };
    save(&dir, &[stored("https://a.test", "https://a.test/"), stored("https://a.test", "https://b.test/"), stored("https://b.test", "https://a.test/x/")]);
    let back = load(&dir);
    assert!(back.len() == 1 && back[0].scope == "https://a.test/" && back[0].active.as_ref().is_some_and(|v| v.state == "activated"));
    let _ = std::fs::remove_dir_all(&dir);
}
