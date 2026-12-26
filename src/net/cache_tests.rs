use super::*;

fn list(h: &[(&str, &str)]) -> Vec<(String, String)> {
    h.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn cache_policy() {
    let now = 1_700_000_000;
    let f = |h: &[(&str, &str)]| freshness(&list(h), now);
    assert_eq!(f(&[("cache-control", "public, max-age=600"), ("age", "100")]), Some((500, 0)));
    assert_eq!(f(&[("cache-control", "no-store, max-age=600")]), None);
    assert_eq!(f(&[("cache-control", "no-cache")]), Some((0, 0)));
    assert_eq!(f(&[("vary", "*"), ("cache-control", "max-age=60")]), None);
    assert_eq!(f(&[("cache-control", "max-age=60, stale-while-revalidate=30")]), Some((60, 30)));
    assert_eq!(f(&[("cache-control", "max-age=60, must-revalidate, stale-while-revalidate=30")]), Some((60, 0)));
    assert_eq!(f(&[("cache-control", "max-agex=60")]), Some((0, 0)));
    assert_eq!(f(&[("date", "Wed, 21 Oct 2015 07:28:00 GMT"), ("expires", "Wed, 21 Oct 2015 08:28:00 GMT")]), Some((3600, 0)));
    assert_eq!(f(&[("expires", "0")]), Some((0, 0)));
    assert_eq!(f(&[("date", "Wed, 21 Oct 2015 07:28:00 GMT"), ("last-modified", "Wed, 11 Oct 2015 07:28:00 GMT")]), Some((86400, 0)));
}

#[test]
fn modes_and_request_headers() {
    let mut h = list(&[("accept", "*/*"), (MODE_HEADER, "no-cache")]);
    assert_eq!(take_mode(&mut h), Mode::NoCache);
    assert_eq!(h, list(&[("accept", "*/*"), ("cache-control", "max-age=0")]));
    let mut h = list(&[(MODE_HEADER, "reload")]);
    assert_eq!(take_mode(&mut h), Mode::Reload);
    assert_eq!(h, list(&[("pragma", "no-cache"), ("cache-control", "no-cache")]));
    let mut h = list(&[("If-None-Match", "\"x\"")]);
    assert_eq!(take_mode(&mut h), Mode::NoStore);
    let mut h = list(&[("Cache-Control", "no-cache")]);
    assert_eq!(take_mode(&mut h), Mode::NoCache);
    assert_eq!(h.len(), 1);
    let mut h = list(&[(MODE_HEADER, "force-cache")]);
    assert_eq!(take_mode(&mut h), Mode::ForceCache);
    assert!(h.is_empty());
}

#[test]
fn store_lookup_modes_vary() {
    let _serial = super::super::TEST_LOCK.lock();
    let dir = std::env::temp_dir().join(format!("sarko-cache-test-{}", std::process::id()));
    set_cache_dir(Some(dir.clone()));
    let url = "https://example.com/app.js";
    let sent = list(&[("accept", "*/*")]);
    let resp = list(&[("cache-control", "max-age=60"), ("etag", "\"v1\""), ("set-cookie", "a=b"), ("x-test", "1")]);
    after(url, &sent, Mode::Default, &resp, "text/javascript", &resp, b"let a = 1;\n\nlet b;");
    // Memory layer and disk give the same entry; Set-Cookie is not kept.
    for from_disk in [false, true] {
        if from_disk {
            hot().clear();
        }
        let Before::Hit(r) = before(url, &sent, Mode::Default, None, "script") else { panic!("fresh entry is a hit") };
        assert_eq!(r.body, b"let a = 1;\n\nlet b;");
        assert!(r.headers.iter().any(|(k, v)| k == "x-test" && v == "1") && !r.headers.iter().any(|(k, _)| k == "set-cookie"));
    }
    assert!(matches!(before(url, &sent, Mode::NoCache, None, "script"), Before::Validate(_)));
    assert!(matches!(before(url, &sent, Mode::Reload, None, "script"), Before::Miss));
    assert!(matches!(before(url, &sent, Mode::NoStore, None, "script"), Before::Miss));
    assert!(matches!(before("https://example.com/none", &sent, Mode::OnlyIfCached, None, "script"), Before::Fail(_)));

    // Stale with a validator: revalidate; a 304 refreshes it.
    let stale = list(&[("cache-control", "no-cache"), ("etag", "\"v2\"")]);
    after(url, &sent, Mode::Default, &stale, "text/javascript", &stale, b"x");
    let Before::Validate(e) = before(url, &sent, Mode::Default, None, "script") else { panic!("stale entry revalidates") };
    assert!(matches!(before(url, &sent, Mode::ForceCache, None, "script"), Before::Hit(_)));
    let r = revalidated(&e, &list(&[("cache-control", "max-age=60")]), &sent);
    assert_eq!(r.body, b"x");
    assert!(matches!(before(url, &sent, Mode::Default, None, "script"), Before::Hit(_)));

    // no-store mode does not store; nothing cacheable is not stored.
    after("https://example.com/ns", &sent, Mode::NoStore, &resp, "text/plain", &resp, b"x");
    assert!(lookup("https://example.com/ns").is_none());
    after("https://example.com/nothing", &sent, Mode::Default, &list(&[]), "text/plain", &[], b"x");
    assert!(lookup("https://example.com/nothing").is_none());

    // Vary: selected by the request headers it names.
    let vary = list(&[("cache-control", "max-age=60"), ("vary", "Accept-Language")]);
    let en = list(&[("accept-language", "en")]);
    after("https://example.com/v", &en, Mode::Default, &vary, "text/html", &vary, b"en");
    assert!(matches!(before("https://example.com/v", &en, Mode::Default, None, "document"), Before::Hit(_)));
    assert!(matches!(before("https://example.com/v", &list(&[("accept-language", "de")]), Mode::Default, None, "document"), Before::Miss));

    invalidate(url);
    assert!(lookup(url).is_none());
    set_cache_dir(None);
    let _ = std::fs::remove_dir_all(dir);
}
