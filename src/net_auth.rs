//! HTTP authentication for net.rs: Basic and Digest (RFC 7616, MD5 / MD5-sess, qop=auth).
//! Credentials are kept per (origin, realm), process-wide like the cookie jar. A 401 whose
//! realm has no credentials is recorded as a `Challenge`; the engine asks the user
//! (forms::tick) and reloads.
//! ponytail: credentials are session-only (never written to disk); no SHA-256 Digest, no
//! proxy auth (407).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

#[path = "md5.rs"]
mod md5;

struct Cred {
    origin: String,
    realm: String,
    user: String,
    pass: String,
    /// Basic worked here: send it up front for later requests to the origin.
    basic_ok: bool,
}

/// A 401 the user may answer: document URL, realm, "Basic" or "Digest".
#[derive(Clone, Debug, PartialEq)]
pub struct Challenge {
    pub url: String,
    pub realm: String,
    pub scheme: String,
}

static CREDS: Mutex<Vec<Cred>> = Mutex::new(Vec::new());
static CHALLENGES: Mutex<Vec<Challenge>> = Mutex::new(Vec::new());
static NC: AtomicU32 = AtomicU32::new(1);

fn origin(url: &str) -> Option<String> {
    url::Url::parse(url).ok().map(|u| u.origin().ascii_serialization())
}

/// "Digest realm=\"x\", nonce=\"y\", qop=\"auth,auth-int\"" -> ("digest", [(realm, x), ...]).
fn parse(header: &str) -> (String, Vec<(String, String)>) {
    let header = header.trim();
    let (scheme, rest) = header.split_once(' ').unwrap_or((header, ""));
    let mut out = Vec::new();
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i] == b',' || b[i].is_ascii_whitespace()) {
            i += 1;
        }
        let ks = i;
        while i < b.len() && b[i] != b'=' && b[i] != b',' {
            i += 1;
        }
        let key = rest[ks..i].trim().to_ascii_lowercase();
        if i >= b.len() || b[i] != b'=' {
            continue;
        }
        i += 1;
        let val = if b.get(i) == Some(&b'"') {
            let mut v = String::new();
            i += 1;
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 1;
                }
                let ch = rest[i..].chars().next().unwrap_or(' ');
                v.push(ch);
                i += ch.len_utf8();
            }
            i += 1;
            v
        } else {
            let vs = i;
            while i < b.len() && b[i] != b',' {
                i += 1;
            }
            rest[vs..i].trim().to_string()
        };
        if !key.is_empty() {
            out.push((key, val));
        }
    }
    (scheme.to_ascii_lowercase(), out)
}

fn get<'a>(p: &'a [(String, String)], k: &str) -> &'a str {
    p.iter().find(|(x, _)| x == k).map_or("", |(_, v)| v.as_str())
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            out.push(if k <= c.len() { T[(n >> (18 - 6 * k)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

fn basic(user: &str, pass: &str) -> String {
    format!("Basic {}", b64(format!("{user}:{pass}").as_bytes()))
}

/// MD5 hex digest (test servers verifying Digest answers).
pub fn md5_hex(data: &[u8]) -> String {
    md5::hex(data)
}

/// Remember credentials for `realm` at `url`'s origin (replacing earlier ones).
pub fn set_credentials(url: &str, realm: &str, user: &str, pass: &str) {
    let Some(o) = origin(url) else { return };
    let mut c = CREDS.lock().unwrap();
    c.retain(|x| !(x.origin == o && x.realm == realm));
    c.push(Cred { origin: o, realm: realm.into(), user: user.into(), pass: pass.into(), basic_ok: false });
}

/// 401s without usable credentials since the last call.
pub fn take_challenges() -> Vec<Challenge> {
    std::mem::take(&mut *CHALLENGES.lock().unwrap())
}

pub(super) fn preemptive(url: &str) -> Option<String> {
    let o = origin(url)?;
    let c = CREDS.lock().unwrap();
    c.iter().find(|x| x.origin == o && x.basic_ok).map(|x| basic(&x.user, &x.pass))
}

/// The Authorization header answering `challenge` for a request, if we hold credentials.
pub(super) fn answer(url: &str, method: &str, challenge: &str) -> Option<String> {
    let (scheme, p) = parse(challenge);
    let realm = get(&p, "realm");
    let o = origin(url)?;
    let creds = CREDS.lock().unwrap();
    let c = creds.iter().find(|x| x.origin == o && x.realm == realm)?;
    match scheme.as_str() {
        "basic" => Some(basic(&c.user, &c.pass)),
        "digest" => {
            let u = url::Url::parse(url).ok()?;
            let uri = match u.query() {
                Some(q) => format!("{}?{q}", u.path()),
                None => u.path().to_string(),
            };
            let (nonce, opaque, alg) = (get(&p, "nonce"), get(&p, "opaque"), get(&p, "algorithm"));
            let alg_l = alg.to_ascii_lowercase();
            if !(alg_l.is_empty() || alg_l == "md5" || alg_l == "md5-sess") {
                return None;
            }
            let qop = get(&p, "qop").split(',').map(str::trim).any(|q| q == "auth");
            let nc = format!("{:08x}", NC.fetch_add(1, Ordering::Relaxed));
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
            let cnonce = md5::hex(format!("{t}{nc}").as_bytes())[..16].to_string();
            let mut ha1 = md5::hex(format!("{}:{realm}:{}", c.user, c.pass).as_bytes());
            if alg_l == "md5-sess" {
                ha1 = md5::hex(format!("{ha1}:{nonce}:{cnonce}").as_bytes());
            }
            let ha2 = md5::hex(format!("{}:{uri}", method.to_ascii_uppercase()).as_bytes());
            let response = if qop { md5::hex(format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}").as_bytes()) } else { md5::hex(format!("{ha1}:{nonce}:{ha2}").as_bytes()) };
            let mut h = format!("Digest username=\"{}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", response=\"{response}\"", c.user);
            if !alg.is_empty() {
                h += &format!(", algorithm={alg}");
            }
            if qop {
                h += &format!(", qop=auth, nc={nc}, cnonce=\"{cnonce}\"");
            }
            if !opaque.is_empty() {
                h += &format!(", opaque=\"{opaque}\"");
            }
            Some(h)
        }
        _ => None,
    }
}

/// After a retry with credentials: remember Basic successes, forget rejected credentials
/// (so the user is asked again).
pub(super) fn result(url: &str, challenge: &str, ok: bool) {
    let (scheme, p) = parse(challenge);
    let realm = get(&p, "realm").to_string();
    let Some(o) = origin(url) else { return };
    let mut c = CREDS.lock().unwrap();
    if ok {
        if let Some(x) = c.iter_mut().find(|x| x.origin == o && x.realm == realm) {
            x.basic_ok = scheme == "basic";
        }
    } else {
        c.retain(|x| !(x.origin == o && x.realm == realm));
    }
}

pub(super) fn challenged(url: &str, challenge: &str) {
    let (scheme, p) = parse(challenge);
    if scheme != "basic" && scheme != "digest" {
        return;
    }
    let ch = Challenge { url: url.to_string(), realm: get(&p, "realm").to_string(), scheme: if scheme == "basic" { "Basic".into() } else { "Digest".into() } };
    let mut q = CHALLENGES.lock().unwrap();
    if !q.contains(&ch) {
        q.push(ch);
    }
}

#[test]
fn auth_headers() {
    let (s, p) = parse(r#"Digest realm="me@kennethreitz.com", nonce="abc", qop="auth,auth-int", opaque="o1", algorithm=MD5"#);
    assert_eq!(s, "digest");
    assert_eq!(get(&p, "realm"), "me@kennethreitz.com");
    assert_eq!(get(&p, "qop"), "auth,auth-int");
    assert_eq!(get(&p, "algorithm"), "MD5");
    assert_eq!(b64(b"Aladdin:open sesame"), "QWxhZGRpbjpvcGVuIHNlc2FtZQ==");
    // RFC 2617 section 3.5 example (no qop variant computed by hand: HA1/HA2 chain).
    assert_eq!(md5::hex(b"Mufasa:testrealm@host.com:Circle Of Life"), "939e7578ed9e3c518a452acee763bce9");
    set_credentials("https://h.test/x", "r", "u", "p");
    assert!(answer("https://h.test/y", "GET", "Basic realm=\"r\"").is_some_and(|a| a == basic("u", "p")));
    assert!(answer("https://other.test/", "GET", "Basic realm=\"r\"").is_none());
    let d = answer("https://h.test/y?q=1", "GET", "Digest realm=\"r\", nonce=\"n\", qop=\"auth\"").unwrap();
    assert!(d.contains("uri=\"/y?q=1\"") && d.contains("qop=auth"));
    result("https://h.test/", "Basic realm=\"r\"", false);
    assert!(answer("https://h.test/y", "GET", "Basic realm=\"r\"").is_none());
}
