use super::*;
use crate::net::{fetch_kind, Response};
use std::io::{BufRead, BufReader, Read, Write};

fn pairs(h: &[(&str, &str)]) -> Vec<(String, String)> {
    h.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn get<'a>(h: &'a [(String, String)], n: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str())
}

/// Serves the response the query asks for: `h=<name>:<value>` (repeatable, ~ for a space),
/// `s=<status>`, `u=1` (asks for a password), `p=<query>` for the answer to OPTIONS instead. The body is what was asked: method,
/// Origin and Cookie. `log` gets "METHOD path-without-query".
fn serve(log: std::sync::Arc<Mutex<Vec<String>>>) -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let mut r = BufReader::new(s.try_clone().unwrap());
            let lines: Vec<String> = r.by_ref().lines().map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
            if lines.is_empty() {
                continue;
            }
            let field = |n: &str| lines.iter().find_map(|l| l.to_ascii_lowercase().strip_prefix(n).map(|v| v.trim().to_string())).unwrap_or_default();
            let mut n = vec![0; field("content-length:").parse().unwrap_or(0)];
            let _ = r.read_exact(&mut n);
            let mut w = lines[0].split(' ');
            let (method, target) = (w.next().unwrap(), w.next().unwrap());
            let url = Url::parse(&format!("http://x{target}")).unwrap();
            log.lock().unwrap().push(format!("{method} {} {}", url.path(), field("access-control-request-headers:")).trim().to_string());
            let q: Vec<(String, String)> = url.query_pairs().into_owned().collect();
            let pre = q.iter().find(|(k, _)| k == "p").map(|(_, v)| url::form_urlencoded::parse(v.replace('+', "&").as_bytes()).into_owned().collect::<Vec<_>>());
            let q = if method == "OPTIONS" { pre.unwrap_or_default() } else { q };
            let (status, challenge) = if q.iter().any(|(k, _)| k == "u") && field("authorization:").is_empty() { ("401", "www-authenticate: Basic realm=r\r\n") } else { ("200", "") };
            let status = q.iter().find(|(k, _)| k == "s").map_or(status, |(_, v)| v);
            let head: String = q.iter().filter(|(k, _)| k == "h").map(|(_, v)| format!("{}\r\n", v.replace('~', " "))).collect();
            let body = format!("{method}|{}|{}", field("origin:"), field("cookie:"));
            let _ = write!(s, "HTTP/1.1 {status} X\r\n{head}{challenge}connection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    base
}

fn ask(origin: &str, how: &str, method: &str, url: &str, set: &[(&str, &str)]) -> Result<Response, String> {
    let c = Client { origin: origin.into(), ..Default::default() }.asking(how);
    fetch_kind(url, method, None, &request_headers(&c, "", pairs(set)), "xhr")
}

fn text(r: Result<Response, String>) -> String {
    r.map_or_else(|_| "error".into(), |r| format!("{} {}", get(&r.headers, TYPE_HEADER).unwrap_or("-"), String::from_utf8_lossy(&r.body)))
}

#[test]
fn cross_origin_reads() {
    let _serial = super::super::TEST_LOCK.lock();
    let log = std::sync::Arc::new(Mutex::new(Vec::new()));
    let (a, b) = (serve(log.clone()), serve(log.clone()));
    let took = || std::mem::take(&mut *log.lock().unwrap());
    // 127.0.0.1 is one site whatever the port: the jar's cookie goes to both servers.
    super::super::set_cookie(&a, "sid=1").unwrap();
    let ok = format!("h=access-control-allow-origin:{a}");
    let cred = format!("{ok}&h=access-control-allow-credentials:true");
    let star = "h=access-control-allow-origin:*";
    let t = |how: &str, q: &str| text(ask(&a, how, "GET", &format!("{b}/x?{q}"), &[]));

    assert_eq!(text(ask(&a, "", "GET", &format!("{a}/x"), &[])), "basic GET||sid=1");
    assert_eq!(text(ask(&a, "cors omit", "GET", &format!("{a}/x"), &[])), "basic GET||");
    assert_eq!(t("", ""), "error", "no allow-origin");
    assert_eq!(t("", "h=access-control-allow-origin:http://other.test"), "error");
    assert_eq!(t("", &format!("{ok}&{star}")), "error", "two values");
    assert_eq!(t("", &ok), format!("cors GET|{a}|"), "no cookies by default");
    assert_eq!(t("", star), format!("cors GET|{a}|"));
    assert_eq!(t("cors include", &cred), format!("cors GET|{a}|sid=1"));
    assert_eq!(t("cors include", &ok), "error", "credentials not allowed");
    assert_eq!(t("cors include", &format!("{star}&h=access-control-allow-credentials:true")), "error");
    assert_eq!(t("same-origin", star), "error");
    // Opaque: sent, but nothing of it is told.
    took();
    let r = ask(&a, "no-cors include", "POST", &format!("{b}/o?s=404&h=x-secret:1"), &[("x-page", "1"), ("content-type", "text/plain")]).unwrap();
    assert!(r.status == 0 && r.body.is_empty() && r.url.is_empty() && r.content_type.is_empty() && r.headers.len() == 1, "{:?}", r.headers);
    assert_eq!((get(&r.headers, TYPE_HEADER), took()), (Some("opaque"), vec!["POST /o".to_string()]));
    assert!(ask(&a, "no-cors", "PUT", &format!("{a}/o"), &[]).is_err());
    // An opaque origin is "null", also to the server the document came from.
    assert_eq!(text(ask("null", "", "GET", &format!("{a}/x"), &[])), "error");
    assert_eq!(text(ask("null", "", "GET", &format!("{a}/x?h=access-control-allow-origin:null"), &[])), "cors GET|null|");
    // What the page may not read of the headers.
    let r = ask(&a, "", "GET", &format!("{b}/h?{ok}&h=x-a:1&h=x-b:2&h=set-cookie:q=1&h=sarko-response:basic&h=access-control-expose-headers:X-A,~set-cookie"), &[]).unwrap();
    let seen: Vec<&str> = r.headers.iter().map(|(k, _)| k.as_str()).collect();
    // (The status message is the page's to read: statusText.)
    assert_eq!(seen, [TYPE_HEADER, "x-a", "content-length", super::super::STATUS_TEXT]);
    // No way to speak for another origin, and none to go without a client.
    let r = ask(&a, "", "GET", &format!("{b}/x?{ok}"), &[("Origin", "http://evil"), ("sarko-client", "http://evil|0|cors|"), ("Cookie", "x=y"), ("Sec-Fetch-Site", "none")]);
    assert_eq!(text(r), format!("cors GET|{a}|"));
    assert!(fetch_kind(&format!("{b}/x?{star}"), "GET", None, &[], "xhr").is_err());
    assert!(ask(&a, "", "GET", "file:///C:/Windows/win.ini", &[]).is_err() && ask(&a, "", "GET", "about:home", &[]).is_err());
    assert_eq!(text(ask("null", "same-origin", "GET", "data:,hi", &[])), "- hi");
    super::super::remove_cookies(Some(&a), Some("sid"));
}

#[test]
fn preflights_and_redirects() {
    let _serial = super::super::TEST_LOCK.lock();
    let log = std::sync::Arc::new(Mutex::new(Vec::new()));
    let (a, b, c) = (serve(log.clone()), serve(log.clone()), serve(log.clone()));
    let took = || std::mem::take(&mut *log.lock().unwrap());
    let star = "h=access-control-allow-origin:*";
    let send = |method: &str, url: String, set: &[(&str, &str)]| text(ask(&a, "", method, &url, set));
    let json = [("content-type", "application/json"), ("x-b", "1")];

    assert_eq!(send("POST", format!("{b}/1?{star}"), &json), "error", "the preflight was not answered");
    assert_eq!(took(), ["OPTIONS /1 content-type,x-b"], "and so the request was not sent");
    let q = format!("{star}&p={star}%2Bh=access-control-allow-headers:Content-Type,~x-b%2Bh=access-control-max-age:60");
    for sent in [vec!["OPTIONS /2 content-type,x-b", "POST /2"], vec!["POST /2"]] {
        assert!(send("POST", format!("{b}/2?{q}"), &json).starts_with("cors POST"));
        assert_eq!(took(), sent, "the second time from the preflight cache");
    }
    assert_eq!(send("PUT", format!("{b}/2?{q}"), &[]), "error", "method not allowed");
    assert_eq!(send("PUT", format!("{b}/3?{star}&p={star}%2Bh=access-control-allow-methods:*"), &[]), format!("cors PUT|{a}|"));
    let auth = [("authorization", "x")];
    assert_eq!(send("GET", format!("{b}/4?{star}&p={star}%2Bh=access-control-allow-headers:*"), &auth), "error", "* is not authorization");
    assert_eq!(send("GET", format!("{b}/5?{star}&p={star}%2Bs=404%2Bh=access-control-allow-headers:authorization"), &auth), "error");
    took();
    // Simple requests, and any to the own origin, have none.
    send("POST", format!("{b}/6?{star}"), &[("content-type", "text/plain;charset=UTF-8"), ("accept", "a/b")]);
    send("PUT", format!("{a}/6"), &json);
    assert_eq!(took(), ["POST /6", "PUT /6"]);

    // a -> b: a CORS request from here on; b -> c: the origin is tainted, and stays so back home.
    let to = |u: &str| format!("s=302&h=location:{}", url::form_urlencoded::byte_serialize(u.as_bytes()).collect::<String>());
    let end = format!("{b}/end?{star}");
    assert_eq!(send("GET", format!("{a}/r?{}", to(&end)), &[]), format!("cors redirected GET|{a}|"));
    assert_eq!(send("GET", format!("{b}/r?{}", to(&end)), &[]), "error", "the redirect itself must allow it");
    assert_eq!(send("GET", format!("{b}/r?{star}&{}", to(&format!("{c}/end?{star}"))), &[]), "cors redirected GET|null|");
    assert_eq!(send("GET", format!("{b}/r?{star}&{}", to(&format!("{a}/end"))), &[]), "error", "same-origin again, but tainted");
    assert_eq!(text(ask(&a, "same-origin", "GET", &format!("{a}/r?{}", to(&end)), &[])), "error");
    assert_eq!(text(ask(&a, "cors omit error", "GET", &format!("{a}/r?{}", to(&end)), &[])), "error");
    let r = ask(&a, "cors omit manual", "GET", &format!("{a}/r?{}", to(&end)), &[]).unwrap();
    assert_eq!((r.status, get(&r.headers, TYPE_HEADER)), (0, Some("opaqueredirect")));
    assert_eq!(send("GET", format!("{a}/r?{}", to("data:,x")), &[]), "error");
}

/// A server that says "allow-origin: *" to everyone, with the user's data in it: what the cache
/// kept from the site itself is not for a request without credentials.
#[test]
fn the_cache_keeps_users_apart() {
    let _serial = super::super::TEST_LOCK.lock();
    let dir = std::env::temp_dir().join(format!("sarko-cors-test-{}", std::process::id()));
    super::super::set_cache_dir(Some(dir.clone()));
    let log = std::sync::Arc::new(Mutex::new(Vec::new()));
    let (a, b) = (serve(log.clone()), serve(log.clone()));
    super::super::set_cookie(&b, "sid=1").unwrap();
    let url = format!("{b}/me?h=access-control-allow-origin:*&h=cache-control:max-age=60");
    let own = || text(ask(&b, "", "GET", &url, &[]));
    assert_eq!((own(), own()), ("basic GET||sid=1".into(), "basic GET||sid=1".into()));
    assert_eq!(log.lock().unwrap().len(), 1, "a cache hit");
    assert_eq!(text(ask(&a, "", "GET", &url, &[])), format!("cors GET|{a}|"));
    assert_eq!(own(), "basic GET||sid=1");
    // Stored with one origin's permission (no Vary): another one's is asked for, not refused.
    let echo = |o: &str, u: &str| text(ask(o, "", "GET", &format!("{b}/{u}?h=cache-control:max-age=60&h=access-control-allow-origin:{a}"), &[]));
    assert_eq!((echo(&a, "e"), echo("http://evil.test", "e")), (format!("cors GET|{a}|"), "error".into()));
    // What a page's own header got is its origin's, not another's (nor its requests without).
    let tok = format!("{b}/tok?p=h=access-control-allow-origin:*%2Bh=access-control-allow-headers:x-token&h=access-control-allow-origin:*&h=cache-control:max-age=60");
    let get_tok = |o: &str, set: &[(&str, &str)]| { log.lock().unwrap().clear(); text(ask(o, "cors omit", "GET", &tok, set)); log.lock().unwrap().iter().filter(|l| l.starts_with("GET")).count() };
    let x = [("x-token", "1")];
    assert_eq!([get_tok(&b, &x), get_tok(&b, &x)], [1, 0], "its own: stored, then a hit");
    assert_eq!([get_tok(&a, &[]), get_tok(&b, &x)], [1, 0], "a's plain answer is anyone's");
    super::super::cache::invalidate(&tok);
    assert_eq!([get_tok(&b, &x), get_tok(&a, &x)], [1, 1]);
    assert_eq!([get_tok("null", &x), get_tok("null", &x)], [1, 1], "an opaque origin's: not stored");
    // Nor what a password got (the 401 is answered on the second try).
    super::super::set_credentials(&b, "r", "u", "p");
    let pw = format!("{b}/pw?u=1&h=access-control-allow-origin:*&h=cache-control:max-age=60");
    let from = |o: &str| ask(o, "", "GET", &pw, &[]).map(|r| r.status);
    assert_eq!((from(&b), from(&a)), (Ok(200), Ok(401)));
    super::super::remove_cookies(Some(&b), Some("sid"));
    super::super::set_cache_dir(None);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn safelist() {
    for (k, v, ok) in [
        ("accept", "text/html", true), ("accept", "a\"b", false), ("accept-language", "en-US,en;q=0.9", true), ("accept-language", "en@", false),
        ("content-type", "Text/Plain; charset=utf-8", true), ("content-type", "application/json", false), ("content-type", "text/plain, application/json", false),
        ("range", "bytes=0-", true), ("range", "bytes=-5", false), ("range", "bytes=5-1", false), ("x-a", "1", false),
    ] {
        assert_eq!(safelisted(k, v), ok, "{k}: {v}");
    }
    assert!(!safelisted("accept", &"a".repeat(129)));
    let long = "a".repeat(128);
    let many: Vec<(String, String)> = (0..9).map(|_| ("accept".to_string(), long.clone())).collect();
    assert_eq!((unsafe_names(&many[..8]).len(), unsafe_names(&many).len()), (0, 1), "1024 bytes in all");
}

#[test]
fn a_malformed_list_names_nothing() {
    assert_eq!(tokens(" a,, B-8 \t,*").unwrap(), ["a", "B-8", "*"]);
    assert!(tokens("a, no no").is_none() && tokens("a\u{b}").is_none() && tokens("\"a\",a").is_none());
    assert!(safelisted("content-type", "text/plain ;x=1") && !safelisted("content-type", "text/plain\u{b}"));
}
