//! `browser --selftest --revive-probe [url,url,...]`: what a user sees when a real site is
//! hibernated and revived (tasks/revive-quality.md). Per site, with the offscreen GPU renderer
//! (the windowed browser's path):
//! - same process: the full hibernate (page freeze hooks + snapshot) and the chrome update;
//!   wake + first frame (resolve / scene / raster+readback) right after the hibernate and after
//!   a "long" sleep (another tab painted ~6 s, so per-frame caches age out), each frame
//!   compared with the frame before hibernation;
//! - cross process: the session is hibernated, a child restores it, times wake + first frame
//!   and compares pixels and page state (scroll positions, focus, selection, images, canvases,
//!   animations, media, timer and rAF liveness) with the parent's.
//! PROBE_OUT=<dir> keeps before/after PNGs of frames that differ.

use crate::chrome::Browser;
use crate::chrome::CHROME_H;
use crate::engine::{App, QUEUE};
use crate::js;
use std::time::{Duration, Instant};

const DEFAULT: &str = "https://en.wikipedia.org/wiki/Web_browser,https://github.com/servo/servo,https://www.reddit.com/r/rust/,https://www.youtube.com/watch?v=aqz-KE-bpKQ,https://www.instagram.com/nasa/";

/// Installed once before hibernation: counters the state dump reads to prove timers and rAF
/// keep running after a revive.
const LIVE: &str = "globalThis.__rq = { t: 0, r: 0 }; setInterval(() => __rq.t++, 50); (function f() { __rq.r++; requestAnimationFrame(f); })();";

/// Page state that should be identical before hibernation and after a revive (logged as one
/// console line). `__rq` counters are reported separately (they must move after the revive).
const STATE: &str = r#"(() => {
  const o = {};
  o.scroll = Math.round(scrollX) + ',' + Math.round(scrollY);
  const sc = [];
  for (const e of document.querySelectorAll('*')) if (e.scrollTop || e.scrollLeft) sc.push((e.id || e.localName) + ':' + e.scrollLeft + ',' + e.scrollTop);
  o.scrollers = sc.slice(0, 12).join(' ');
  const a = document.activeElement; o.focus = a ? a.localName + '#' + a.id : '-';
  const s = getSelection(); o.sel = s ? s.rangeCount + ':' + String(s).slice(0, 30) + ':' + s.anchorOffset : '-';
  o.nodes = document.getElementsByTagName('*').length;
  o.imgs = [...document.images].filter((i) => i.complete && i.naturalWidth > 0).length + '/' + document.images.length;
  o.canvas = [...document.querySelectorAll('canvas')].map((c) => c.width + 'x' + c.height).join(' ');
  o.anims = document.getAnimations ? document.getAnimations().length : -1;
  o.media = [...document.querySelectorAll('video,audio')].map((m) => m.paused + '/' + m.readyState).join(' ');
  o.fonts = document.fonts ? document.fonts.size + ':' + document.fonts.status : '-';
  o.vis = document.visibilityState;
  o.live = globalThis.__rq ? __rq.t + ',' + __rq.r : '-';
  console.log('__RQ ' + JSON.stringify(o));
})()"#;

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

fn urls() -> Vec<String> {
    let args: Vec<String> = std::env::args().collect();
    let list = args.iter().position(|a| a == "--revive-probe").and_then(|i| args.get(i + 1)).filter(|v| !v.starts_with("--")).cloned();
    list.or_else(|| std::env::var("PROBE_URLS").ok()).unwrap_or_else(|| DEFAULT.into()).split(',').map(String::from).collect()
}

fn eval(app: &App, i: usize, src: &str) -> bool {
    let tab = &app.tabs[i];
    match (tab.arena(), tab.root().filter(|r| r.js.has_ctx())) {
        (Some(a), Some(r)) => {
            let c = r.js.ctx as *mut js::Context;
            a.enter(|| js::eval(c, src, "revive-probe"))
        }
        _ => false,
    }
}

/// The page state of tab `i` (STATE's console line), as (key, value) pairs.
fn state(app: &App, i: usize) -> Vec<(String, String)> {
    let Some(slot) = app.tabs[i].arena().map(|a| a.slot()) else { return Vec::new() };
    eval(app, i, STATE);
    let line = crate::console::console_of(slot).into_iter().rev().find_map(|l| l.strip_prefix("__RQ ").map(String::from)).unwrap_or_default();
    let v: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
    v.as_object().map_or(Vec::new(), |o| o.iter().map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), String::from))).collect())
}

/// Keys whose values differ (the `live` counters excluded: they are checked for progress).
fn state_diff(a: &[(String, String)], b: &[(String, String)]) -> Vec<String> {
    a.iter()
        .filter(|(k, _)| k != "live")
        .filter_map(|(k, v)| {
            let w = b.iter().find(|(k2, _)| k2 == k).map_or("<none>", |(_, w)| w.as_str());
            (v != w).then(|| format!("{k}: {v:?} -> {w:?}"))
        })
        .collect()
}

fn live(s: &[(String, String)]) -> (i64, i64) {
    let v = s.iter().find(|(k, _)| k == "live").map_or("", |(_, v)| v.as_str());
    let mut it = v.split(',').map(|x| x.parse().unwrap_or(-1));
    (it.next().unwrap_or(-1), it.next().unwrap_or(-1))
}

/// Phases of one painted frame of the active tab (ms) and its content pixels.
#[derive(Default, Clone, Copy)]
struct Frame {
    total: f64,
    resolve: f64,
    scene: f64,
    raster: f64,
    /// Lazy image decodes during the frame and their time (imagecodec::pixel_stats).
    decodes: u64,
    decode_ms: f64,
}

fn frame(app: &mut App) -> (Frame, Vec<u32>) {
    let (d0, dms0, _, _) = crate::imagecodec::pixel_stats();
    let t0 = Instant::now();
    let mut buf = vec![0u32; app.w * app.h];
    // A frame that overflowed vello's buffers is held back (render_guard.rs): paint again,
    // as the browser loop does.
    for _ in 0..6 {
        app.content_dirty = false;
        app.render_content(&mut buf);
        let r = app.renderer.as_mut().expect("renderer");
        if let Some(px) = r.present() {
            let n = px.len().min(buf.len());
            buf[..n].copy_from_slice(&px[..n]);
            break;
        }
    }
    let total = ms(t0);
    let l = app.renderer.as_ref().unwrap().last;
    let (d1, dms1, _, _) = crate::imagecodec::pixel_stats();
    (Frame { total, resolve: l.resolve, scene: l.scene + l.effects, raster: l.raster, decodes: d1 - d0, decode_ms: dms1 - dms0 }, buf[CHROME_H * app.w..].to_vec())
}

/// Pixels that differ and their bounding box (x0, y0, x1, y1).
fn diff(a: &[u32], b: &[u32], w: usize) -> (usize, (usize, usize, usize, usize)) {
    let (mut n, mut bb) = (0, (usize::MAX, usize::MAX, 0, 0));
    for (k, (p, q)) in a.iter().zip(b).enumerate() {
        if (p & 0xffffff) != (q & 0xffffff) {
            n += 1;
            let (x, y) = (k % w, k / w);
            bb = (bb.0.min(x), bb.1.min(y), bb.2.max(x), bb.3.max(y));
        }
    }
    (n, bb)
}

fn png(path: &std::path::Path, px: &[u32], w: usize) {
    let h = px.len() / w;
    let rgb: Vec<u8> = px.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
    if let Ok(f) = std::fs::File::create(path) {
        let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w as u32, h as u32);
        enc.set_color(png::ColorType::Rgb);
        if let Ok(mut wr) = enc.write_header() {
            let _ = wr.write_image_data(&rgb);
        }
    }
}

fn report_diff(what: &str, name: &str, before: &[u32], after: &[u32], w: usize) -> usize {
    let (n, bb) = diff(before, after, w);
    if n > 0 {
        println!("  {what}: {n} pixels differ, box {bb:?}");
        if let Ok(dir) = std::env::var("PROBE_OUT") {
            let d = std::path::Path::new(&dir);
            let _ = std::fs::create_dir_all(d);
            png(&d.join(format!("{name}-{what}-before.png")), before, w);
            png(&d.join(format!("{name}-{what}-after.png")), after, w);
        }
    } else {
        println!("  {what}: pixels identical");
    }
    n
}

fn line(f: &Frame) -> String {
    format!("{:.1} ms (resolve {:.1}, scene {:.1}, raster+readback {:.1}, {} decodes {:.1} ms)", f.total, f.resolve, f.scene, f.raster, f.decodes, f.decode_ms)
}

fn pump(app: &mut App, d: Duration, paint: bool) {
    let t0 = Instant::now();
    while t0.elapsed() < d {
        app.pump_network();
        app.tick_js();
        if paint {
            frame(app);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn settle(app: &mut App, secs: u64) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        app.pump_network();
        app.tick_js();
        if app.content_dirty {
            frame(app);
        }
        let idle = app.tabs.iter().all(|t| t.doc_req.is_none() && t.pending == 0 && !t.root().is_some_and(|r| r.js.busy()));
        if idle && QUEUE.lock().unwrap().is_empty() && t0.elapsed() > Duration::from_secs(3) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Hibernate tab `i` until it is quiet enough (pages keep fetching), at most 10 s.
fn sleep(app: &mut App, i: usize) -> Result<(f64, f64), String> {
    let t0 = Instant::now();
    loop {
        let t = Instant::now();
        crate::framelog::take_causes();
        match app.sleep(i) {
            Ok((snap, bytes)) => {
                let total = ms(t);
                println!("  sleep steps: total {total:.1} ms, {} MB{}", bytes >> 20, crate::framelog::describe(&crate::framelog::take_causes()));                return Ok((total, snap));
            }
            Err(e) if t0.elapsed() > Duration::from_secs(10) => return Err(e),
            Err(_) => pump(app, Duration::from_millis(20), false),
        }
    }
}

fn chrome_ms(br: &mut Browser) -> f64 {
    let t = Instant::now();
    br.render_chrome();
    br.paint_chrome();
    ms(t)
}

fn name(url: &str) -> String {
    url.split("//").nth(1).unwrap_or(url).chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).take(40).collect()
}

/// Paint until no decode is pending (imagecodec workers): (ms, frames, last pixels).
fn complete(app: &mut App) -> (f64, usize, Vec<u32>) {
    let t = Instant::now();
    let mut n = 0;
    loop {
        let (_, px) = frame(app);
        n += 1;
        let landed = crate::imagecodec::take_landed();
        if (crate::imagecodec::pending() == 0 && !landed) || t.elapsed() > Duration::from_secs(5) {
            return (ms(t), n, px);
        }
        if !landed {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

pub fn run(br: &mut Browser, child: bool) -> bool {
    // The windowed browser decodes on workers: measure what the user sees.
    crate::imagecodec::set_sync(false);
    br.app.renderer = Some(crate::render::Renderer::offscreen(crate::render::Want::Gpu, br.app.w as u32, br.app.h as u32));
    let w = br.app.w;
    if child {
        println!("child: restoring the session");
        assert!(br.app.restore_session(), "no session");
        let dir = br.app.dir.clone();
        let mut ok = true;
        for i in 0..br.app.tabs.len() {
            let n = name(br.app.tabs[i].url());
            let want: Vec<u32> = std::fs::read(dir.join(format!("probe-{i}.px"))).map(|b| b.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()).unwrap_or_default();
            let pre: Vec<(String, String)> = std::fs::read_to_string(dir.join(format!("probe-{i}.state"))).unwrap_or_default().lines().filter_map(|l| l.split_once('\t').map(|(k, v)| (k.into(), v.into()))).collect();
            println!("[{n}] child");
            let t = Instant::now();
            br.app.active = i;
            br.app.ensure_live();
            br.app.tick_js(); // the browser loop ticks (visibility, timers) before it paints
            let wake = ms(t);
            if br.app.tabs[i].arena().is_none() {
                println!("  revive failed: {}", br.app.status);
                ok = false;
                continue;
            }
            let (f, _) = frame(&mut br.app);
            let (rest, nf, px) = complete(&mut br.app);
            println!("  wake {wake:.1} ms ({}), first frame {}, click to frame {:.1} ms, to complete {:.1} ms ({nf} more frames)", br.app.tabs[i].note, line(&f), wake + f.total, wake + f.total + rest);
            let d = report_diff("child", &n, &want, &px, w);
            let s0 = state(&mut br.app, i);
            let diffs = state_diff(&pre, &s0);
            println!("  state: {}", if diffs.is_empty() { "identical".into() } else { diffs.join("; ") });
            pump(&mut br.app, Duration::from_secs(1), true);
            let s1 = state(&mut br.app, i);
            let d1 = state_diff(&pre, &s1);
            println!("  state after 1 s: {}", if d1.is_empty() { "identical".into() } else { d1.join("; ") });
            let (a, b) = (live(&s0), live(&s1));
            println!("  live after revive (1 s): timers {} -> {}, rAF {} -> {}", a.0, b.0, a.1, b.1);
            let alive = b.0 > a.0 + 5 && b.1 > a.1 + 5;
            ok &= d == 0 && diffs.is_empty() && alive;
        }
        println!("REVIVE PROBE CHILD {}", if ok { "OK" } else { "DIFFERS" });
        return ok;
    }
    let _ = std::fs::remove_file(br.app.dir.join("session.txt"));
    let list = urls();
    let mut before = Vec::new();
    for url in &list {
        let n = name(url);
        println!("[{n}] {url}");
        br.app.new_tab(url);
        let i = br.app.tabs.len() - 1;
        br.app.active = i;
        settle(&mut br.app, 30);
        eval(&mut br.app, i, LIVE);
        pump(&mut br.app, Duration::from_secs(1), true);
        let mut warm = Vec::new();
        let mut px0 = Vec::new();
        complete(&mut br.app);
        for _ in 0..5 {
            br.app.content_dirty = true;
            let (f, px) = frame(&mut br.app);
            warm.push(f);
            px0 = px;
        }
        warm.sort_by(|a, b| a.total.total_cmp(&b.total));
        let wf = warm[2];
        println!("  title {:?}, arena {} MB, warm frame {}", br.app.tabs[i].title, br.app.tabs[i].arena().map_or(0, |a| a.used()) >> 20, line(&wf));
        let s0 = state(&mut br.app, i);
        // 1. Hibernate + wake right away.
        let r = (|| -> Result<(), String> {
            let (total, snap) = sleep(&mut br.app, i)?;
            let chrome = chrome_ms(br);
            let t = Instant::now();
            br.app.wake(i)?;
            let wake = ms(t);
            let (f, _) = frame(&mut br.app);
            let (rest, _, px) = complete(&mut br.app);
            let (f2, _) = frame(&mut br.app);
            println!("  short: to complete {:.1} ms;", wake + f.total + rest);
            println!("  short: hibernate {total:.1} ms (snapshot {snap:.1}) + chrome {chrome:.1}; wake {wake:.2} ms, first frame {}, second {:.1} ms", line(&f), f2.total);
            report_diff("short", &n, &px0, &px, w);
            let diffs = state_diff(&s0, &state(&mut br.app, i));
            println!("  short state: {}", if diffs.is_empty() { "identical".into() } else { diffs.join("; ") });
            // 2. Long sleep: another tab paints ~6 s (caches keyed by frame and idle time age).
            sleep(&mut br.app, i)?;
            br.app.new_tab("data:text/html,<p>other tab");
            let k = br.app.tabs.len() - 1;
            br.app.active = k;
            pump(&mut br.app, Duration::from_millis(6500), true);
            br.app.close_tab(k);
            // close_tab activates (and wakes) a neighbour: make sure tab i is the asleep one again.
            if br.app.tabs[i].arena().is_some() {
                sleep(&mut br.app, i)?;
            }
            // As the browser loop: the click (activate), a tick, a frame (the kept last frame,
            // render/last.rs); the next tick wakes the tab, frames follow until all is drawn.
            let (d0, dms0, _, _) = crate::imagecodec::pixel_stats();
            let t = Instant::now();
            br.app.activate(i);
            br.app.tick_js();
            let (f, px_first) = frame(&mut br.app);
            let first = ms(t);
            let asleep = br.app.tabs[i].arena().is_none();
            let t2 = Instant::now();
            br.app.tick_js();
            let wake = ms(t2);
            let (rest, nf, px) = complete(&mut br.app);
            let (f2, _) = frame(&mut br.app);
            println!("  long: click to first frame {first:.1} ms (tab still asleep: {asleep}, frame {}), wake tick {wake:.1} ms, to complete {:.1} ms ({nf} more frames), then frames {:.1} ms", line(&f), first + wake + rest, f2.total);
            // Input waits for the loop turn in progress: the longest turns in the 2 s after the
            // wake are the input latency a user sees right after a wake.
            let mut turns = Vec::new();
            let t3 = Instant::now();
            while t3.elapsed() < Duration::from_secs(2) {
                let t = Instant::now();
                br.app.pump_network();
                br.app.tick_js();
                if br.app.content_dirty {
                    frame(&mut br.app);
                }
                turns.push(ms(t));
                std::thread::sleep(Duration::from_millis(4));
            }
            let mut sorted = turns.clone();
            sorted.sort_by(f64::total_cmp);
            println!("  long: loop turns after wake: wake turn {:.1} ms, then max {:.1} ms, p95 {:.1} ms over {} turns", wake + rest, sorted.last().unwrap_or(&0.0), sorted.get(sorted.len() * 95 / 100).unwrap_or(&0.0), turns.len());
            let (d1, dms1, _, _) = crate::imagecodec::pixel_stats();
            println!("  long: decodes until complete: {} in {:.1} ms (workers and paint calls)", d1 - d0, dms1 - dms0);
            report_diff("long-first", &n, &px0, &px_first, w);
            report_diff("long", &n, &px0, &px, w);
            Ok(())
        })();
        if let Err(e) = r {
            println!("  error: {e}");
            br.app.active = i;
            br.app.ensure_live();
            settle(&mut br.app, 10);
        }
        // The reference for the child: a fresh frame and state just before the session save.
        br.app.active = i;
        br.app.content_dirty = true;
        let (_, _, px) = complete(&mut br.app);
        before.push((px, state(&mut br.app, i)));
    }
    for (i, (px, s)) in before.iter().enumerate() {
        let bytes: Vec<u8> = px.iter().flat_map(|p| p.to_le_bytes()).collect();
        let _ = std::fs::write(br.app.dir.join(format!("probe-{i}.px")), bytes);
        let text: String = s.iter().map(|(k, v)| format!("{k}\t{v}\n")).collect();
        let _ = std::fs::write(br.app.dir.join(format!("probe-{i}.state")), text);
    }
    println!("saving the session (hibernates every tab) and restoring it in a new process");
    let t = Instant::now();
    br.app.save_session();
    println!("  save_session {:.1} ms", ms(t));
    let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["--selftest-child", "--revive-probe"]).output().unwrap();
    print!("{}", String::from_utf8_lossy(&out.stdout));
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() && !out.status.success() {
        println!("--- child stderr ---\n{}", err.lines().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n"));
    }
    out.status.success()
}
