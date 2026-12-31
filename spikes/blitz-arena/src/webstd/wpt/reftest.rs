//! Reftest mode of a WPT worker (`--wpt-child --wpt-reftest`): renders a test and its
//! references at 800x600 with the deterministic offscreen CPU renderer (`SARKO_WPT_GPU=1`: GPU
//! with readback) and compares pixels the way wptrunner does.
//!
//! tests/wpt/MANIFEST-reftest.txt (scripts/wpt/select.py) gives every node's references and
//! upstream's fuzzy ranges. Semantics follow wptrunner's RefTestImplementation: a depth-first
//! walk from the test over its references; a comparison that holds continues into the
//! reference's own references (chains) and a leaf reached that way is a PASS; a comparison that
//! fails moves on to the next alternative; nothing left is a FAIL.
//! A page is shot once its load is complete (no document or subresource requests in flight,
//! scripts run, load events fired, first-paint gate open), the root element has no
//! `reftest-wait` class, and two more frames have painted (wptrunner waits for two animation
//! frames). `SARKO_WPT_PNG=<dir>` writes test and reference PNGs of failures.

use crate::chrome::CHROME_H;
use crate::engine::App;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const W: usize = 800;
pub const H: usize = 600;

/// `(min, max)` per-channel difference and differing-pixel count ranges.
type Fuzzy = ((u32, u32), (usize, usize));

struct Node {
    refs: Vec<(String, bool)>,
    /// Keyed by (test, ref) or None for "any reference".
    fuzzy: Vec<(Option<(String, String)>, Fuzzy)>,
}

pub struct Reftests {
    nodes: HashMap<String, Node>,
    /// Screenshots by URL (references are shared by many tests; the supervisor feeds tests in
    /// manifest order, so neighbours hit). Bounded below.
    shots: HashMap<String, Vec<u32>>,
}

fn range<T: serde::de::DeserializeOwned + Copy>(v: &Value) -> Option<(T, T)> {
    Some((serde_json::from_value(v.get(0)?.clone()).ok()?, serde_json::from_value(v.get(1)?.clone()).ok()?))
}

fn parse_line(line: &str) -> Option<(String, Node)> {
    let mut cols = line.splitn(3, '\t');
    let url = cols.next()?.trim();
    let _flags = cols.next()?;
    let v: Value = serde_json::from_str(cols.next()?).ok()?;
    let refs = v["refs"].as_array()?.iter().filter_map(|r| Some((r[0].as_str()?.to_string(), r[1].as_str()? == "=="))).collect();
    let fuzzy = v["fuzzy"]
        .as_array()
        .map_or(&[][..], |a| a.as_slice())
        .iter()
        .filter_map(|f| {
            let key = f[0].as_array().and_then(|k| Some((k.first()?.as_str()?.to_string(), k.get(1)?.as_str()?.to_string())));
            Some((key, (range(&f[1][0])?, range(&f[1][1])?)))
        })
        .collect();
    Some((format!("/{}", url.trim_start_matches('/')), Node { refs, fuzzy }))
}

impl Reftests {
    pub fn load() -> Self {
        let file = std::env::var("SARKO_WPT_MANIFEST").unwrap_or_else(|_| "MANIFEST-reftest.txt".into());
        let text = std::fs::read_to_string(super::root().join(file)).unwrap_or_default();
        let nodes = text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).filter_map(parse_line).collect();
        Reftests { nodes, shots: HashMap::new() }
    }

    /// The fuzzy ranges for comparing `a` with `b` (wptrunner get_fuzzy: the exact pair first,
    /// then the entry without a key).
    fn fuzzy(&self, a: &str, b: &str) -> Option<Fuzzy> {
        let node = self.nodes.get(a)?;
        let exact = node.fuzzy.iter().find(|(k, _)| k.as_ref().is_some_and(|(t, r)| t == a && r == b));
        exact.or_else(|| node.fuzzy.iter().find(|(k, _)| k.is_none())).map(|(_, f)| *f)
    }

    fn shot(&mut self, app: &mut App, base: &str, url: &str, deadline: Instant) -> Result<Vec<u32>, (&'static str, String)> {
        if let Some(s) = self.shots.get(url) {
            return Ok(s.clone());
        }
        let s = screenshot(app, &format!("{base}{url}"), deadline)?;
        // ponytail: whole-cache reset when full; an LRU only if hit rates show it matters.
        if self.shots.len() >= 48 {
            self.shots.clear();
        }
        self.shots.insert(url.to_string(), s.clone());
        Ok(s)
    }

    /// Runs one reftest; returns a wptreport-style result (status PASS/FAIL/TIMEOUT/ERROR).
    pub fn run(&mut self, app: &mut App, base: &str, url: &str, limit: Duration) -> Value {
        let t0 = Instant::now();
        let deadline = t0 + limit;
        let (status, message) = self.walk(app, base, url, deadline);
        json!({ "test": url, "status": status, "message": message, "subtests": [], "reftest": true, "duration": t0.elapsed().as_millis() as u64 })
    }

    fn walk(&mut self, app: &mut App, base: &str, url: &str, deadline: Instant) -> (&'static str, Option<String>) {
        let Some(node) = self.nodes.get(url) else { return ("ERROR", Some("not in the reftest manifest".into())) };
        // Comparisons already in the graph are not followed again (wptrunner's `references_seen`):
        // reference chains can be cycles (A != B != A, A == B == A), and a reference whose
        // comparisons were all seen is a leaf.
        let mut seen: Vec<(bool, String, String)> = Vec::new();
        let mut unseen = |a: &str, b: &str, eq: bool| {
            let key = if a <= b { (eq, a.to_string(), b.to_string()) } else { (eq, b.to_string(), a.to_string()) };
            let new = !seen.contains(&key);
            if new {
                seen.push(key);
            }
            new
        };
        let mut stack: Vec<(String, String, bool)> = node.refs.iter().rev().filter(|(r, eq)| unseen(url, r, *eq)).map(|(r, eq)| (url.to_string(), r.clone(), *eq)).collect();
        if stack.is_empty() {
            return ("ERROR", Some("no references".into()));
        }
        let mut last = String::new();
        while let Some((a, b, eq)) = stack.pop() {
            let (sa, sb) = match (self.shot(app, base, &a, deadline), self.shot(app, base, &b, deadline)) {
                (Ok(sa), Ok(sb)) => (sa, sb),
                (Err((status, e)), _) | (_, Err((status, e))) => return (status, Some(e)),
            };
            let (max, count) = diff(&sa, &sb);
            let fuzzy = self.fuzzy(&a, &b);
            if equal(max, count, fuzzy) == eq {
                let next: Vec<_> = self.nodes.get(&b).map_or(Vec::new(), |n| {
                    n.refs.iter().rev().filter(|(r, e)| unseen(&b, r, *e)).map(|(r, e)| (b.clone(), r.clone(), *e)).collect()
                });
                if next.is_empty() {
                    return ("PASS", None);
                }
                stack.extend(next);
            } else {
                last = format!("{} {} {b}: max channel difference {max}, {count} pixels differ{}", a, if eq { "==" } else { "!=" }, fuzzy.map_or(String::new(), |f| format!(" (fuzzy {f:?})")));
                if let Ok(dir) = std::env::var("SARKO_WPT_PNG") {
                    let name = a.trim_start_matches('/').replace('/', "_");
                    write_png(&std::path::Path::new(&dir).join(format!("{name}.test.png")), &sa);
                    write_png(&std::path::Path::new(&dir).join(format!("{name}.ref.png")), &sb);
                }
            }
        }
        ("FAIL", Some(last))
    }
}

/// (largest per-channel difference, number of pixels that differ) of two 0RGB frames.
fn diff(a: &[u32], b: &[u32]) -> (u32, usize) {
    let (mut max, mut count) = (0, 0);
    for (&x, &y) in a.iter().zip(b) {
        if x != y {
            count += 1;
            for k in [0, 8, 16] {
                max = max.max(((x >> k) & 255).abs_diff((y >> k) & 255));
            }
        }
    }
    (max, count)
}

/// wptrunner check_pass for `==` (the caller negates for `!=`).
fn equal(max: u32, count: usize, fuzzy: Option<Fuzzy>) -> bool {
    match fuzzy {
        None | Some(((0, 0), (0, 0))) => count == 0,
        Some(((d0, d1), (p0, p1))) => (count == 0 && p0 == 0) || (max == 0 && d0 == 0) || ((d0..=d1).contains(&max) && (p0..=p1).contains(&count)),
    }
}

/// True while the page asks the harness to wait (`<html class="reftest-wait">`).
fn waiting(root: &crate::engine::Root) -> bool {
    let doc = &root.doc;
    doc.try_root_element().and_then(|e| e.attr(blitz_dom::local_name!("class"))).is_some_and(|c| c.split_ascii_whitespace().any(|w| w == "reftest-wait"))
}

/// Loads `url` in a new tab, waits until it is ready (module doc), and returns the 800x600
/// content pixels. Errors: TIMEOUT, or ERROR when a load failed in transport (the page shot
/// would be an error page or miss a stylesheet or font: a harness failure, never a FAIL).
fn screenshot(app: &mut App, url: &str, deadline: Instant) -> Result<Vec<u32>, (&'static str, String)> {
    app.new_tab(url);
    let i = app.tabs.len() - 1;
    app.active = i;
    let mut buf = vec![0u32; app.w * app.h];
    let mut ready_frames = 0;
    let mut last_frame = Instant::now() - Duration::from_secs(1);
    let result = loop {
        if Instant::now() > deadline {
            let t = &app.tabs[i];
            let why = match t.root() {
                Some(r) if waiting(r) => "reftest-wait was never removed".to_string(),
                Some(r) => format!("load did not complete (requests {}, doc {}, scripts {:?}, loaded {})", t.pending, t.doc_req.is_some(), r.js.progress(), r.js.loaded()),
                None => "no document".into(),
            };
            break Err(("TIMEOUT", format!("{url}: {why}")));
        }
        app.pump_network();
        app.tick_js();
        // Frames at ~60 Hz: they open the first-paint gate and run animation frames.
        if last_frame.elapsed() >= Duration::from_millis(16) {
            last_frame = Instant::now();
            let t = &app.tabs[i];
            let ready = t.doc_req.is_none() && t.pending == 0 && t.root().is_some_and(|r| (!r.js.has_ctx() || (r.js.loaded() && !r.js.busy())) && !waiting(r));
            let shot = frame(app, &mut buf);
            let open = app.tabs[i].load.gate.is_none();
            ready_frames = if ready && open { ready_frames + 1 } else { 0 };
            if ready_frames >= 3 {
                break shot.ok_or_else(|| ("ERROR", "the renderer returned no frame".to_string()));
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let result = match app.tabs[i].load.t.net_error.take() {
        Some(e) => Err(("ERROR", format!("{url}: network error: {e}"))),
        None => result,
    };
    app.close_tab(i);
    result
}

/// Paints one frame and returns its content pixels.
fn frame(app: &mut App, buf: &mut [u32]) -> Option<Vec<u32>> {
    app.content_dirty = true;
    app.render_content(buf);
    let shot = app.renderer.as_mut().and_then(|r| r.present()).map(|f| f[CHROME_H * W..(CHROME_H + H) * W].to_vec());
    app.tick_js(); // rAF callbacks and promise jobs queued by the frame
    shot
}

fn write_png(path: &std::path::Path, px: &[u32]) {
    let rgb: Vec<u8> = px.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
    let Ok(f) = std::fs::File::create(path) else { return };
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), W as u32, H as u32);
    enc.set_color(png::ColorType::Rgb);
    let _ = enc.write_header().and_then(|mut w| w.write_image_data(&rgb));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_matches_wptrunner() {
        assert!(equal(0, 0, None));
        assert!(!equal(1, 1, None));
        let f = Some(((0, 2), (0, 100)));
        assert!(equal(2, 100, f));
        assert!(!equal(3, 10, f));
        assert!(!equal(1, 101, f));
        // A minimum above zero: identical images still pass, near ones must be in range.
        let f = Some(((5, 10), (10, 20)));
        assert!(!equal(1, 15, f));
        assert!(equal(7, 15, f));
        assert_eq!(diff(&[0x000000, 0x102030], &[0x000000, 0x112035]), (5, 1));
    }

    #[test]
    fn manifest_line() {
        let (url, n) = parse_line("css/a.html\tlong\t{\"refs\":[[\"/css/a-ref.html\",\"==\"],[\"/css/b.html\",\"!=\"]],\"fuzzy\":[[null,[[0,2],[0,50]]],[[\"/css/a.html\",\"/css/b.html\",\"!=\"],[[1,1],[3,4]]]]}").unwrap();
        assert_eq!(url, "/css/a.html");
        assert_eq!(n.refs, vec![("/css/a-ref.html".to_string(), true), ("/css/b.html".to_string(), false)]);
        let r = Reftests { nodes: [(url, n)].into_iter().collect(), shots: HashMap::new() };
        assert_eq!(r.fuzzy("/css/a.html", "/css/a-ref.html"), Some(((0, 2), (0, 50))));
        assert_eq!(r.fuzzy("/css/a.html", "/css/b.html"), Some(((1, 1), (3, 4))));
    }
}
