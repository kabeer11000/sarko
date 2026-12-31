//! `browser --selftest --process`, media (tasks/process2.md section 7): sandboxed tab processes
//! play the tests/media fixtures through the normal shell; the players are in this process and
//! its compositor shows the frames.

use super::proc_selftest::{serve, turn, until};
use blitz_arena::chrome::Browser;
use blitz_arena::chrome::CHROME_H;
use blitz_arena::engine::App;
use blitz_arena::input::Mods;
use std::net::TcpListener;
use std::time::{Duration, Instant};

/// Appended to every fixture served as a page: reports the element in the title, takes commands
/// as keys (p play muted, a play with sound, q pause, s seek 2.5, d seek 3.2, m __more()).
pub const REPORT: &str = r#"<script>
(() => {
  const el = () => document.querySelector('video, audio');
  addEventListener('keydown', (e) => {
    const v = el();
    if (e.key === 'p') { v.muted = true; v.play(); }
    if (e.key === 'a') { v.muted = false; v.volume = 0.02; v.play(); }
    if (e.key === 'q') v.pause();
    if (e.key === 's') v.currentTime = 2.5;
    if (e.key === 'd') v.currentTime = 3.2;
    if (e.key === 'm') __more();
  });
  setInterval(() => {
    const v = el();
    if (!v) return;
    const r = v.getBoundingClientRect();
    const t = 's|' + [v.readyState, v.currentTime.toFixed(2), +v.paused, v.videoWidth, window.__mse || '-', v.buffered.length ? v.buffered.end(0).toFixed(2) : 0, r.left, r.top, r.width, r.height, +v.seeking].join('|');
    if (t !== document.title) document.title = t;
  }, 50);
})();
</script>"#;

/// The reporter's fields.
struct S {
    ready: u32,
    time: f64,
    paused: bool,
    width: u32,
    mse: String,
    buffered: f64,
    rect: [f64; 4],
    seeking: bool,
}

fn state(app: &Browser, i: usize) -> Option<S> {
    let t: Vec<&str> = app.app.tabs.get(i)?.title.strip_prefix("s|")?.split('|').collect();
    let n = |k: usize| t.get(k).and_then(|v| v.parse::<f64>().ok()).unwrap_or(f64::NAN);
    Some(S { ready: n(0) as u32, time: n(1), paused: n(2) != 0.0, width: n(3) as u32, mse: t.get(4)?.to_string(), buffered: n(5), rect: [n(6), n(7), n(8), n(9)], seeking: n(10) != 0.0 })
}

fn wait(app: &mut Browser, i: usize, done: impl Fn(&S) -> bool) -> bool {
    until(app, |a| state(a, i).is_some_and(|s| done(&s)))
}

fn run_for(app: &mut Browser, ms: u64) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(ms) {
        turn(app);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn key(app: &mut Browser, k: &str) {
    app.app.key_down(k, "", Mods::default());
    app.app.key_up(k, "", Mods::default());
}

/// The frame as the window would show it now.
fn grab(app: &mut Browser) -> Vec<u32> {
    let mut buf = vec![0u32; app.app.w * app.app.h];
    app.app.render_content(&mut buf);
    app.paint_chrome();
    if let Some(px) = app.app.renderer.as_mut().and_then(|r| r.present()) {
        buf.copy_from_slice(&px[..app.app.w * app.app.h]);
    }
    buf
}

/// The pixels of the upper half of the video box (below its middle are the controls).
fn video_pixels(app: &Browser, buf: &[u32], r: [f64; 4]) -> Vec<u32> {
    let (x, y, w, h) = (r[0] as usize, r[1] as usize + CHROME_H, r[2] as usize, r[3] as usize);
    (y + 4..y + h / 2).step_by(4).flat_map(|row| (x + 4..x + w - 4).step_by(4).map(move |col| (row, col))).filter_map(|(row, col)| buf.get(row * app.app.w + col).copied()).collect()
}

/// CPU time (ms) of another process.
fn cpu_of(pid: u32) -> f64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
        use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        let z = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut a, mut b, mut k, mut u) = (z(), z(), z(), z());
        // SAFETY: the handle is opened, checked and closed here; the out pointers are locals.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if !h.is_null() {
                GetProcessTimes(h, &mut a, &mut b, &mut k, &mut u);
                CloseHandle(h);
            }
        }
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e4;
        t(k) + t(u)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        0.0
    }
}

/// `MEDIA_BENCH=<1080p mp4>` (with `--selftest --process`): ten seconds of playback composited at 30 Hz, for comparing the
/// tab in this process with the tab in its own (headless: each composite includes a readback).
pub fn cost(app: &mut Browser) {
    let Ok(l) = TcpListener::bind("127.0.0.1:0") else { return };
    let url = format!("http://127.0.0.1:{}/m/bench.html", l.local_addr().map_or(0, |a| a.port()));
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || serve(s));
        }
    });
    app.app.new_tab(&url);
    let i = app.app.active;
    wait(app, i, |s| s.ready == 4 && s.width > 0);
    key(app, "a");
    wait(app, i, |s| s.time > 2.0);
    let pid = app.app.remote_tab(i).and_then(|t| t.proc.as_ref()).map(|c| c.child.pid);
    let mode = if app.app.remote_live(i) { "own process" } else { "in the browser process" };
    let rect = state(app, i).map_or([0.0; 4], |s| s.rect);
    let (cpu, child) = (blitz_arena::common::process_cpu_ms(), pid.map_or(0.0, cpu_of));
    let scene = app.app.remote_tab(i).map_or(0, |t| t.frame_id);
    let (t0, mut next, mut times, mut frames, mut last) = (Instant::now(), Instant::now(), Vec::new(), 0u32, Vec::new());
    while t0.elapsed() < Duration::from_secs(10) {
        turn(app);
        if Instant::now() >= next {
            next += Duration::from_micros(33_333);
            let c = Instant::now();
            let buf = grab(app);
            times.push(c.elapsed().as_secs_f64() * 1e3);
            let now = video_pixels(app, &buf, rect);
            frames += (now != last) as u32;
            last = now;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let secs = t0.elapsed().as_secs_f64();
    let (cpu, child) = (blitz_arena::common::process_cpu_ms() - cpu, pid.map_or(0.0, cpu_of) - child);
    times.sort_by(f64::total_cmp);
    let pick = |q: f64| times.get((times.len() as f64 * q) as usize).copied().unwrap_or(0.0);
    let scenes = app.app.remote_tab(i).map_or(0, |t| t.frame_id) - scene;
    println!(
        "  media cost ({mode}): {:.1} new frames/s, composite median {:.1} ms p95 {:.1} ms, CPU {:.0} ms/s browser + {:.0} ms/s tab process, {:.1} scenes/s from the tab",
        frames as f64 / secs, pick(0.5), pick(0.95), cpu / secs, child / secs, scenes as f64 / secs
    );
}

pub fn run(app: &mut Browser, check: &mut impl FnMut(&str, bool)) {
    let Ok(l) = TcpListener::bind("127.0.0.1:0") else { return check("media: test server", false) };
    let base = format!("http://127.0.0.1:{}/m", l.local_addr().map_or(0, |a| a.port()));
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || serve(s));
        }
    });
    let players = blitz_arena::media::player_count;
    let page = |name: &str| format!("{base}/{name}");

    // Progressive MP4 with controls, from a sandboxed process.
    app.app.new_tab(&page("play.html"));
    let i = app.app.active;
    check("media: the tab is a content process", app.app.remote_live(i));
    let meta = wait(app, i, |s| s.ready == 4 && s.width > 0);
    check(&format!("media: progressive MP4 over HTTP loads in process mode ({})", app.app.tabs[i].title), meta);
    key(app, "p");
    let playing = wait(app, i, |s| !s.paused && s.time > 1.0);
    check(&format!("media: plays, currentTime advances ({})", app.app.tabs[i].title), playing);
    run_for(app, 100);
    if let Some(s) = state(app, i) {
        // The frames are this process's: two composites a moment apart differ inside the box,
        // without a new frame from the tab's process between them.
        let a = grab(app);
        let id = app.app.remote_tab(i).map_or(0, |t| t.frame_id);
        let videos = app.app.remote_tab(i).map_or(0, |t| t.videos.len() + t.page.as_ref().map_or(0, |p| p.videos()));
        std::thread::sleep(Duration::from_millis(400));
        let b = grab(app);
        let same_scene = app.app.remote_tab(i).map_or(1, |t| t.frame_id) == id;
        let (pa, pb) = (video_pixels(app, &a, s.rect), video_pixels(app, &b, s.rect));
        let coloured = pa.iter().filter(|&&p| p != 0xffffff && p != 0).count();
        let moved = pa.iter().zip(&pb).filter(|(x, y)| x != y).count();
        check(&format!("media: the broker composites the frame at the element ({videos} video cut; {coloured}/{} coloured)", pa.len()), videos == 1 && coloured * 2 > pa.len());
        // Something under the page's composite puts every frame through vello with the page as an
        // image of its atlas: live YouTube then flashed white.
        app.app.render_content(&mut vec![0u32; app.app.w * app.app.h]);
        let alone = app.app.renderer.as_ref().is_some_and(|r| r.composites_alone());
        let _ = app.app.renderer.as_mut().and_then(|r| r.present());
        check("media: the video page's composite is not drawn over another layer", alone);
        check(&format!("media: new frames show with no new scene from the tab ({moved} samples changed)"), moved > 0 && same_scene);
        let bar = b.get((s.rect[1] + s.rect[3] - 4.0) as usize * app.app.w + CHROME_H * app.app.w + s.rect[0] as usize + 60).copied().unwrap_or(0xffffff);
        check(&format!("media: controls painted above the video (bar {bar:06x})"), [16, 8, 0].iter().all(|k| (bar >> k) & 255 < 110));
        if let Some(path) = std::env::var_os("MEDIA_PNG") {
            let px: Vec<u8> = b.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
            if let Ok(f) = std::fs::File::create(&path) {
                let mut enc = png::Encoder::new(std::io::BufWriter::new(f), app.app.w as u32, app.app.h as u32);
                enc.set_color(png::ColorType::Rgb);
                let _ = enc.write_header().and_then(|mut w| w.write_image_data(&px));
            }
        }
    }
    key(app, "q");
    key(app, "s");
    let seeked = wait(app, i, |s| s.paused && !s.seeking && (s.time - 2.5).abs() < 0.1);
    check(&format!("media: pause and seek ({})", app.app.tabs[i].title), seeked);
    app.command(&format!("close-{i}"));
    let released = until(app, |_| players() == 0);
    check(&format!("media: closing the tab releases its player ({} left)", players()), released);

    // Audio only, unmuted (WASAPI's clock drives the time).
    app.app.new_tab(&page("audio.html"));
    let i = app.app.active;
    wait(app, i, |s| s.ready == 4);
    key(app, "a");
    check(&format!("media: audio plays ({})", app.app.tabs[i].title), wait(app, i, |s| !s.paused && s.time > 0.8));
    app.command(&format!("close-{i}"));

    // MSE: the bytes go from the page over the pipe to the broker's decoders.
    app.app.new_tab(&page("mse.html"));
    let i = app.app.active;
    let ended = wait(app, i, |s| s.mse == "ended" && s.ready == 4 && (s.buffered - 4.0).abs() < 0.15);
    check(&format!("media: MSE appends, buffered ranges, endOfStream ({})", app.app.tabs[i].title), ended);
    key(app, "p");
    check(&format!("media: MSE plays ({})", app.app.tabs[i].title), wait(app, i, |s| s.time > 1.0));
    app.command(&format!("close-{i}"));

    // MSE seek past what was appended, then the rest.
    app.app.new_tab(&page("mse-seek.html"));
    let i = app.app.active;
    wait(app, i, |s| s.mse == "half" && s.ready >= 3);
    key(app, "p");
    wait(app, i, |s| s.time > 0.2);
    key(app, "d");
    let holds = wait(app, i, |s| s.ready == 1 && (s.time - 3.2).abs() < 0.05);
    check(&format!("media: MSE seek past buffered waits, clock holds ({})", app.app.tabs[i].title), holds);
    key(app, "m");
    check(&format!("media: ... and resumes once appended ({})", app.app.tabs[i].title), wait(app, i, |s| s.time > 3.4 && !s.paused));
    app.command(&format!("close-{i}"));

    // Hibernate (the process ends, its players go) and revive: position and MSE data survive.
    app.app.new_tab(&page("mse-open.html"));
    let i = app.app.active;
    wait(app, i, |s| s.ready >= 3 && s.width > 0);
    key(app, "p");
    wait(app, i, |s| s.time > 0.8);
    key(app, "q");
    run_for(app, 200);
    let before = state(app, i).map_or(0.0, |s| s.time);
    app.command("new");
    let _ = app.app.sleep(i);
    let asleep = until(app, |a| a.app.remote_tab(i).is_some_and(|t| t.proc.is_none() && t.snapshot.is_some()));
    let gone = until(app, |_| players() == 0);
    check(&format!("media: a hibernated tab's players are gone ({} left)", players()), asleep && gone);
    let _ = app.app.wake(i);
    app.app.activate(i);
    let back = wait(app, i, |s| s.ready >= 3 && s.width > 0 && (s.time - before).abs() < 0.2);
    check(&format!("media: MSE data and position survive revive (was {before:.2}; {})", app.app.tabs[i].title), back);
    key(app, "p");
    check(&format!("media: plays after revive ({})", app.app.tabs[i].title), wait(app, i, |s| s.time > before + 0.5));
    while !app.app.tabs.is_empty() && app.app.tabs.len() > 1 {
        app.command(&format!("close-{}", app.app.tabs.len() - 1));
    }

    // A poster is fetched by the broker (the sandbox has no network).
    app.app.new_tab(&page("poster.html"));
    let i = app.app.active;
    wait(app, i, |s| s.ready == 0);
    run_for(app, 1500);
    app.app.content_dirty = true;
    let buf = grab(app);
    let c = buf.get((120 + CHROME_H) * app.app.w + 160).copied().unwrap_or(0);
    check(&format!("media: poster shown in a sandboxed process (centre {c:06x})"), [16, 8, 0].iter().all(|&k| ((c >> k) & 255).abs_diff((0x3366cc >> k) & 255) < 8));
    app.command(&format!("close-{i}"));
    check(&format!("media: no players left ({})", players()), until(app, |_| players() == 0));
}
