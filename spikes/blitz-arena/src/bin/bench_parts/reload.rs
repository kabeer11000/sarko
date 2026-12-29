//! Reload / revisit suite (bench `--only reload`): what a page costs the second time.
//! Per site, one child process runs, in order: a cold load (empty HTTP cache), reload (F5),
//! hard reload (Ctrl+Shift+R), the same URL in a new tab, and back after navigating away;
//! a second child process then loads it with the disk cache warm ("newproc"). Each scenario
//! is timed from the user action to the first frame showing the page (`paint`) and to the
//! last frame that changed (`stable`), with the load timeline breakdown (loading.rs) and the
//! HTTP cache counters. `heavy` is a generated page served from this process over loopback
//! (RTT emulated, see `serve`) with typical cache headers. Methodology: tasks/reload-cache.md.

use super::firstload::{drive, merge};
use super::*;
use std::io::{BufRead, BufReader, Read as _, Write as _};

const SCENARIOS: [&str; 6] = ["cold", "reload", "hard", "revisit", "back", "newproc"];

/// Emulated network round trip per response of the heavy fixture.
const RTT: Duration = Duration::from_millis(20);

/// --child-reload <profile> <url> <away url> <cap secs> <first|newproc>
pub fn child(args: &[String]) {
    let (profile, url, away, cap, mode) = (PathBuf::from(&args[0]), args[1].clone(), args[2].clone(), Duration::from_secs(args[3].parse().unwrap_or(20)), args[4].clone());
    if mode == "first" {
        let _ = std::fs::remove_dir_all(profile.join("http-cache"));
    }
    let (br, _statics) = boot(&profile);
    let mut app = br.app;
    app.renderer = Some(Renderer::offscreen(Want::Cpu, W as u32, H as u32));
    app.tick_js(); // first frame: profile store and HTTP cache folder (web::frame)
    let mut buf = vec![0u32; W * H];
    let mut out = json!({});
    if mode == "newproc" {
        out["newproc"] = scenario(&mut app, &mut buf, cap, 0, &|app| app.new_tab(&url));
    } else {
        out["cold"] = scenario(&mut app, &mut buf, cap, 0, &|app| app.new_tab(&url));
        out["reload"] = scenario(&mut app, &mut buf, cap, 0, &|app| app.reload(0));
        out["hard"] = scenario(&mut app, &mut buf, cap, 0, &|app| app.reload_hard(0));
        out["revisit"] = scenario(&mut app, &mut buf, cap, 1, &|app| app.new_tab(&url));
        app.close_tab(1);
        app.active = 0;
        app.load(0, away.clone(), true);
        drive(&mut app, 0, &mut buf, Instant::now(), cap);
        out["back"] = scenario(&mut app, &mut buf, cap, 0, &|app| app.go(0, -1));
    }
    out["arena_mb"] = app.tabs[0].arena().map_or(Value::Null, |a| r2(a.used() as f64 / 1048576.0));
    println!("CHILD {out}");
    std::process::exit(0); // skip teardown of in-flight fetch threads
}

/// Perform `action` (which shows its page in tab `i`) and measure until the tab settles.
fn scenario(app: &mut App, buf: &mut Vec<u32>, cap: Duration, i: usize, action: &dyn Fn(&mut App)) -> Value {
    let before = net::cache_stats();
    let t0 = Instant::now();
    action(app);
    app.active = i;
    let loading = app.tabs[i].doc_req.is_some();
    let d = drive(app, i, buf, t0, cap);
    let s = net::cache_stats();
    let t = &app.tabs[i].load.t;
    let mut v = if loading {
        json!({
            "response_ms": r2(t.response_ms), "parse_ms": r2(t.parse_ms), "js_ms": r2(t.js_ms), "css_done_ms": r2(t.css_done_ms),
            "image_ms": r2(t.image_ms), "images_done_ms": r2(t.images_done_ms), "sub_ms": r2(t.sub_ms), "layout_ms": r2(t.resolve_ms),
        })
    } else {
        json!({})
    };
    v["paint_ms"] = d.paint_ms.map_or(Value::Null, r2);
    v["stable_ms"] = r2(d.last_change_ms);
    v["loaded"] = json!(d.loaded);
    v["document_load"] = json!(loading);
    v["net"] = json!(s.network - before.network);
    v["revalidated"] = json!(s.revalidated - before.revalidated);
    v["hits"] = json!(s.hits - before.hits);
    v
}

pub fn suite(cfg: &Cfg) -> Value {
    let runs = if cfg.quick { 1 } else { 3 };
    let cap = if cfg.quick { 15 } else { 25 };
    let profile = bench_dir().join("reload-data");
    let port = serve();
    let base = format!("http://127.0.0.1:{port}");
    let mut sites: Vec<(String, String, String)> = ["example", "wikipedia", "mdn"]
        .iter()
        .filter_map(|n| cfg.sites.iter().find(|(s, _)| s == n))
        .map(|(n, u)| (n.clone(), u.clone(), "about:blank".to_string()))
        .collect();
    sites.push(("heavy".into(), format!("{base}/heavy.html"), format!("{base}/other.html")));
    let mut rows = Vec::new();
    for (name, url, away) in &sites {
        eprintln!("bench: reload {name}");
        let mut per: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for _ in 0..runs {
            let arg = |mode: &str| vec!["--child-reload".to_string(), profile.display().to_string(), url.clone(), away.clone(), cap.to_string(), mode.to_string()];
            let (first, _) = spawn_child(&arg("first"));
            let (second, _) = spawn_child(&arg("newproc"));
            for sc in SCENARIOS {
                let v = if sc == "newproc" { &second[sc] } else { &first[sc] };
                let mut v = if v.is_object() { v.clone() } else { json!({ "error": first.get("error").or(second.get("error")).cloned().unwrap_or(json!("missing")) }) };
                v["arena_mb"] = if sc == "newproc" { second["arena_mb"].clone() } else { first["arena_mb"].clone() };
                per.entry(sc).or_default().push(v);
            }
        }
        for sc in SCENARIOS {
            let mut row = merge(&per[sc]);
            row["name"] = json!(format!("{name}/{sc}"));
            rows.push(row);
        }
    }
    json!({ "runs": runs, "rtt_ms": RTT.as_millis() as u64, "pages": rows })
}

pub fn markdown(s: &mut String, r: &Value) {
    let _ = writeln!(
        s,
        "## 7. Reload and revisit (ms from the user action; median of {} runs; heavy = loopback, {} ms RTT emulated)\n",
        f(&r["runs"]),
        f(&r["rtt_ms"])
    );
    let _ = writeln!(s, "| site/scenario | **paint** | stable | response | parse | JS | css done | image decode | images done | other handlers | layout | requests net / revalidated / cache hits | arena MB |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for p in r["pages"].as_array().into_iter().flatten() {
        if let Some(e) = p.get("error") {
            let _ = writeln!(s, "| {} | {} ||||||||||||", f(&p["name"]), f(e));
            continue;
        }
        let cap = if p["loaded"] == false { " (cap)" } else { "" };
        let bf = if p["document_load"] == false { " (no load)" } else { "" };
        let _ = writeln!(
            s,
            "| {}{bf} | **{}** | {}{cap} | {} | {} | {} | {} | {} | {} | {} | {} | {} / {} / {} | {} |",
            f(&p["name"]), f(&p["paint_ms"]), f(&p["stable_ms"]), f(&p["response_ms"]), f(&p["parse_ms"]), f(&p["js_ms"]), f(&p["css_done_ms"]), f(&p["image_ms"]), f(&p["images_done_ms"]),
            f(&p["sub_ms"]), f(&p["layout_ms"]), f(&p["net"]), f(&p["revalidated"]), f(&p["hits"]), f(&p["arena_mb"])
        );
    }
    let _ = writeln!(s);
}

// ------------------------------------------------------------------- heavy fixture server

/// One generated page with what makes reloads expensive: a large document, several
/// stylesheets, ~1.2 MB of script (parse) and noisy PNGs (decode). Sub-resources are
/// `max-age=3600` with an ETag; the documents are `no-cache` with an ETag (revalidated on
/// every use, 304 when unchanged), like most sites.
fn resource(path: &str) -> Option<(Vec<u8>, &'static str, bool)> {
    let js_dir = blitz_arena::tests_dir().join("bench/js");
    Some(match path {
        "/heavy.html" => {
            let mut h = String::from("<!doctype html><meta charset=utf-8><title>heavy</title>\n");
            for k in 0..3 {
                h += &format!("<link rel=stylesheet href=/s{k}.css>\n");
            }
            for f in ["base", "richards", "deltablue", "raytrace", "navier-stokes"] {
                h += &format!("<script src=/js/{f}.js></script>\n");
            }
            h += "<script src=/big.js></script>\n<h1>Heavy fixture</h1>\n";
            for k in 0..12 {
                h += &format!("<img src=/img{k}.png width=200 height=150>\n");
            }
            for k in 0..1500 {
                h += &format!("<p class=c{}>Paragraph {k}: the quick brown fox jumps over the lazy dog, <a href=#p{k}>link {k}</a> and <b>bold</b> text.</p>\n", k % 300);
            }
            (h.into_bytes(), "text/html; charset=utf-8", false)
        }
        "/other.html" => (b"<!doctype html><title>other</title><p>another page".to_vec(), "text/html; charset=utf-8", false),
        p if p.starts_with("/s") && p.ends_with(".css") => {
            let mut c = String::new();
            for k in 0..300 {
                c += &format!(".c{k} {{ color: rgb({}, {}, {}); margin: {}px 0; padding-left: {}px }}\n.c{k} b, .c{k} a:hover {{ font-weight: {} }}\n", k % 255, (k * 7) % 255, (k * 13) % 255, k % 9, k % 17, 400 + (k % 5) * 100);
            }
            (c.into_bytes(), "text/css", true)
        }
        p if p.starts_with("/js/") => (std::fs::read(js_dir.join(&p[4..])).ok()?, "text/javascript", true),
        "/big.js" => {
            // Code that is parsed but never run (the work a framework bundle costs).
            let mut j = String::from("var big = {};\n");
            for k in 0..6000 {
                j += &format!("big.f{k} = function (a, b) {{ var x = a * {k} + b; for (var i = 0; i < 3; i++) {{ x = (x << 1) ^ i; }} return {{ k: {k}, x: x, s: 'item ' + x }}; }};\n");
            }
            (j.into_bytes(), "text/javascript", true)
        }
        p if p.starts_with("/img") && p.ends_with(".png") => {
            let k: u32 = p[4..p.len() - 4].parse().ok()?;
            let (w, h) = (400u32, 300u32);
            let mut seed = 0x9e37_79b9u32.wrapping_mul(k + 1);
            let px: Vec<u8> = (0..w * h * 3)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    (seed >> 24) as u8
                })
                .collect();
            let mut out = Vec::new();
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgb);
            enc.write_header().ok()?.write_image_data(&px).ok()?;
            (out, "image/png", true)
        }
        _ => return None,
    })
}

/// Serve the heavy fixture on a loopback port (one thread per connection, kept for the
/// whole run). Every response waits `RTT`; If-None-Match with the current ETag gets a 304.
fn serve() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind bench server");
    let port = listener.local_addr().expect("bench server address").port();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut s = s;
                let mut r = BufReader::new(s.try_clone().expect("socket clone"));
                let mut line = String::new();
                if r.read_line(&mut line).is_err() {
                    return;
                }
                let mut inm = None;
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).map_or(true, |n| n == 0) || h == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.eq_ignore_ascii_case("if-none-match") {
                            inm = Some(v.trim().to_string());
                        }
                    }
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").split(['?', '#']).next().unwrap_or("/").to_string();
                std::thread::sleep(RTT);
                let etag = format!("\"{}\"", path.len()); // content never changes within a run
                let resp = match resource(&path) {
                    Some((_, _, sub)) if inm.as_deref() == Some(etag.as_str()) => {
                        let cc = if sub { "max-age=3600" } else { "no-cache" };
                        format!("HTTP/1.1 304 Not Modified\r\ncache-control: {cc}\r\netag: {etag}\r\nconnection: close\r\n\r\n").into_bytes()
                    }
                    Some((body, ty, sub)) => {
                        let cc = if sub { "max-age=3600" } else { "no-cache" };
                        let mut v = format!("HTTP/1.1 200 OK\r\ncontent-type: {ty}\r\ncontent-length: {}\r\ncache-control: {cc}\r\netag: {etag}\r\nconnection: close\r\n\r\n", body.len()).into_bytes();
                        v.extend(body);
                        v
                    }
                    None => b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_vec(),
                };
                let _ = s.write_all(&resp);
                let _ = r.read(&mut [0u8; 1]);
            });
        }
    });
    port
}
