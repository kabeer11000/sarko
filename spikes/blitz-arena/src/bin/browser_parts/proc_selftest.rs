//! `browser --selftest --process`: tabs as processes, hibernate = process exit, revive in a
//! new process pixel-identical, session restore across brokers, and the brokered features
//! (storage shared per origin across processes and persisted by the broker). tasks/process2.md.

use blitz_arena::chrome::Browser;
use blitz_arena::chrome::pages::NEWTAB;
use blitz_arena::chrome::CHROME_H;
use blitz_arena::engine::App;
use blitz_arena::input::Mods;
use blitz_arena::remote::new_tabs;
use blitz_arena::render::{Renderer, Want};
use blitz_arena::ipc::tabs::Tabs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub fn selftest(exe: PathBuf, dir: &Path, files: &blitz_arena::engine::Files) -> bool {
    let mut ok = true;
    let mut check = |name: &str, pass: bool| {
        println!("  [{}] {name}", if pass { "PASS" } else { "FAIL" });
        ok &= pass;
    };
    // Scratch folder for tab snapshots, the session and the profile store (never the user's).
    let scratch = std::env::var_os("SARKO_DATA").map_or_else(|| std::env::temp_dir().join("sarko-proc-selftest"), |d| PathBuf::from(d).join("proc-selftest"));
    let _ = std::fs::remove_dir_all(&scratch);
    let _ = std::fs::create_dir_all(&scratch);
    println!("process selftest: tab folders in {}", scratch.display());
    // The broker's clipboard, file dialog and Downloads folder stand in for the user's.
    blitz_arena::input::use_fake_clipboard();
    let pick = scratch.join("pick.txt");
    let _ = std::fs::write(&pick, "picked-bytes");
    blitz_arena::forms::set_test_files(Some(vec![pick]));
    // SAFETY: no other thread of this process reads the environment yet (no tabs started).
    unsafe { std::env::set_var("SARKO_DOWNLOADS", scratch.join("downloads")) };
    // SAFETY: as above. Content processes inherit it: the audio page needs no gesture.
    unsafe { std::env::set_var("SARKO_AUTOPLAY", "1") };
    blitz_arena::web::store::frame(&scratch);
    let mut tabs = new_tabs(exe.clone(), dir, Some(&scratch), 1100, 800 - CHROME_H);
    let sites = ["https://example.com/", "https://en.wikipedia.org/wiki/Hibernation_(computing)"];
    for s in sites {
        tabs.open(s);
    }
    let mut hashes = Vec::new();
    let mut frames: Vec<Vec<u32>> = Vec::new(); // for a diff report when a restore differs
    for i in 0..sites.len() {
        tabs.active = i;
        match settle(&mut tabs, i) {
            Some(h) => {
                hashes.push(h);
                frames.push(tabs.tabs[i].frame.clone());
            }
            None => {
                println!("  tab {i} never settled: {}", tabs.tabs[i].note);
                return false;
            }
        }
        let pid = tabs.tabs[i].proc.as_ref().map_or(0, |c| c.child.pid);
        println!("  tab {i} pid {pid}: {}", tabs.tabs[i].title);
        let proto = tabs.tabs[i].proc.as_ref().map_or(0, |c| c.proto);
        check(&format!("tab {i} content process said Hello (dialect {proto})"), proto == blitz_arena::ipc::IPC_PROTO);
    }
    for i in 0..sites.len() {
        let pid = tabs.tabs[i].proc.as_ref().map_or(0, |c| c.child.pid);
        let r = tabs.hibernate(i, false);
        println!("  tab {i}: {}", tabs.tabs[i].note);
        check(&format!("tab {i} hibernated, process {pid} gone"), r.is_ok() && tabs.tabs[i].proc.is_none());
        let t0 = Instant::now();
        let r = tabs.revive(i);
        println!("  tab {i}: {} ({:.1} ms until live)", tabs.tabs[i].note, t0.elapsed().as_secs_f64() * 1000.0);
        tabs.tabs[i].dirty = true;
        let h = settle(&mut tabs, i);
        check(&format!("tab {i} revived in a new process, pixel-identical"), r.is_ok() && h == Some(hashes[i]));
    }
    // Session: hibernate everything durably, then a second broker restores and revives.
    tabs.save_session();
    drop(tabs);
    let mut tabs = new_tabs(exe.clone(), dir, Some(&scratch), 1100, 800 - CHROME_H);
    check("session restored", tabs.restore_session() && tabs.tabs.len() == sites.len());
    for i in 0..sites.len().min(tabs.tabs.len()) {
        tabs.activate(i);
        let h = settle(&mut tabs, i);
        println!("  tab {i}: {}", tabs.tabs[i].note);
        if h != Some(hashes[i]) {
            let (a, b) = (&frames[i], &tabs.tabs[i].frame);
            let w = tabs.tabs[i].frame_w as usize;
            let diff: Vec<usize> = a.iter().zip(b.iter()).enumerate().filter(|(_, (x, y))| x != y).map(|(k, _)| k).collect();
            let bbox = diff.iter().fold((usize::MAX, usize::MAX, 0, 0), |(x0, y0, x1, y1), &k| (x0.min(k % w.max(1)), y0.min(k / w.max(1)), x1.max(k % w.max(1)), y1.max(k / w.max(1))));
            println!("  tab {i}: {} of {} pixels differ (sizes {} / {}), box {bbox:?}", diff.len(), a.len(), a.len(), b.len());
            if let Some(dir) = std::env::var_os("SARKO_PROC_SHOT") {
                for (name, px) in [("before", a), ("after", b)] {
                    let h = px.len() / w.max(1);
                    let rgb: Vec<u8> = px.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8]).collect();
                    if let Ok(f) = std::fs::File::create(std::path::Path::new(&dir).join(format!("tab{i}-{name}.png"))) {
                        let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w as u32, h as u32);
                        enc.set_color(png::ColorType::Rgb);
                        let _ = enc.write_header().and_then(|mut wr| wr.write_image_data(&rgb));
                    }
                }
            }
        }
        check(&format!("tab {i} restored in a new broker, pixel-identical"), h == Some(hashes[i]));
    }
    drop(tabs);
    storage(&exe, dir, &scratch, &mut check);
    gpu(&exe, dir, &scratch, files, &mut check);
    kept_engine(&exe, dir, &scratch, &mut check);
    stuck(&exe, dir, &scratch, &mut check);
    println!("{}", if ok { "PROCESS SELFTEST PASS" } else { "PROCESS SELFTEST FAIL" });
    ok
}

/// A tab in an endless script loop: other tabs still scroll and paint, the shell's hibernate
/// does not wait for it, and closing it ends its process.
fn stuck(exe: &Path, dir: &Path, scratch: &Path, check: &mut impl FnMut(&str, bool)) {
    use blitz_arena::ipc::Msg;
    let Ok(l) = TcpListener::bind("127.0.0.1:0") else { return check("stuck: test server", false) };
    let base = format!("http://127.0.0.1:{}", l.local_addr().map_or(0, |a| a.port()));
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || serve(s));
        }
    });
    let mut tabs = new_tabs(exe.to_path_buf(), dir, Some(&scratch.join("stuck")), 800, 600 - CHROME_H);
    let spin = tabs.open(&format!("{base}/spin"));
    let title = wait_title(&mut tabs, spin, "spin|");
    let tall = tabs.open(&format!("{base}/tall"));
    tabs.active = tall;
    if settle(&mut tabs, tall).is_none() {
        return check(&format!("stuck: the other tab settles ({title}; {})", tabs.tabs[tall].note), false);
    }
    // The loop is running: the stuck tab cannot answer a Render.
    tabs.tabs[spin].dirty = true;
    tabs.request_frame(spin);
    // One wheel notch in the other tab -> a changed frame.
    let scroll = |tabs: &mut Tabs| -> Option<f64> {
        let before = tabs.tabs[tall].frame.clone();
        let t0 = Instant::now();
        tabs.send(tall, &Msg::Wheel { x: 100.0, y: 300.0, dy: 40.0 });
        while t0.elapsed() < Duration::from_secs(5) {
            tabs.pump();
            tabs.request_frame(tall);
            if tabs.tabs[tall].frame != before && !tabs.tabs[tall].rendering {
                return Some(t0.elapsed().as_secs_f64() * 1e3);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    };
    let mut times: Vec<f64> = (0..30).filter_map(|_| scroll(&mut tabs)).collect();
    times.sort_by(f64::total_cmp);
    let (median, max) = (times.get(times.len() / 2).copied().unwrap_or(0.0), times.last().copied().unwrap_or(0.0));
    let busy = tabs.tabs[spin].rendering;
    check(&format!("stuck: another tab scrolled and painted {}/30 frames (median {median:.1} ms, max {max:.1} ms) while the looping tab answered nothing", times.len()), times.len() == 30 && max < 1000.0 && busy);
    let t0 = Instant::now();
    tabs.begin_hibernate(spin, false, false);
    tabs.pump();
    let asked = t0.elapsed().as_secs_f64() * 1e3;
    let ok = scroll(&mut tabs).is_some();
    check(&format!("stuck: hibernating the looping tab does not block the shell ({asked:.2} ms)"), asked < 200.0 && ok);
    // Scrolled ahead of its process (src/offthread.rs): the page ends where the window showed it.
    let at = |tabs: &Tabs| tabs.tabs[tall].proc.as_ref().and_then(|c| Some((c.at?.pos, c.moves.1)));
    let was = at(&tabs);
    tabs.send(tall, &Msg::Alone { x: 0.0, y: 0.0, wheel: 0.0, view: 70.0, forced: false });
    let t0 = Instant::now();
    while at(&tabs).is_none_or(|a| a.1 != 70.0) && t0.elapsed() < Duration::from_secs(5) {
        tabs.pump();
        tabs.request_frame(tall);
        std::thread::sleep(Duration::from_millis(1));
    }
    let now = at(&tabs);
    check(&format!("a page scrolled ahead of its process catches up ({was:?} -> {now:?})"), was.zip(now).is_some_and(|(a, b)| (b.0 - a.0, b.1) == (70.0, 70.0)));
    // Idle hibernation of a responsive background tab finishes through `pump`.
    tabs.active = spin;
    tabs.begin_hibernate(tall, false, false);
    let t0 = Instant::now();
    while tabs.tabs[tall].snapshot.is_none() && t0.elapsed() < Duration::from_secs(10) {
        tabs.pump();
        std::thread::sleep(Duration::from_millis(5));
    }
    check(&format!("stuck: a background tab still hibernates ({})", tabs.tabs[tall].note), tabs.tabs[tall].snapshot.is_some() && tabs.tabs[tall].proc.is_none());
    // By pid: holding the `Child` would keep its job, and so the process, alive.
    let pid = tabs.tabs[spin].proc.as_ref().map_or(0, |c| c.child.pid);
    tabs.close(spin);
    let running = || {
        if cfg!(windows) {
            let out = std::process::Command::new("tasklist").args(["/NH", "/FI", &format!("PID eq {pid}")]).output();
            out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&exe.file_name().unwrap_or_default().to_string_lossy()[..12.min(exe.file_name().map_or(0, |n| n.len()))]))
        } else {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
        }
    };
    let t0 = Instant::now();
    while running() && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
    check("stuck: closing the looping tab ends its process", pid != 0 && !running());
}

/// Writes in one content process are visible in another (same origin), in both directions
/// between `document.cookie` and HTTP, survive hibernation and reach the profile on disk.
fn storage(exe: &Path, dir: &Path, scratch: &Path, check: &mut impl FnMut(&str, bool)) {
    let l = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => return check(&format!("storage: test server: {e}"), false),
    };
    let port = l.local_addr().map_or(0, |a| a.port());
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || serve(s));
        }
    });
    let base = format!("http://127.0.0.1:{port}");
    let mut tabs = new_tabs(exe.to_path_buf(), dir, Some(scratch), 800, 600 - CHROME_H);
    features(&mut tabs, &base, scratch, check);
    let s = tabs.open(&format!("{base}/stream"));
    let st = wait_title(&mut tabs, s, "s|");
    check(&format!("fetch: a slow body arrives in pieces, and an abort ends its download ({st})"), st == "s|abcd|true|true");
    let w = tabs.open(&format!("{base}/w"));
    let wt = wait_title(&mut tabs, w, "w|");
    check(&format!("storage: page writes localStorage, document.cookie, IndexedDB ({wt})"), wt == "w|v1");
    let c = tabs.open(&format!("{base}/cache-put"));
    let put = wait_title(&mut tabs, c, "c|");
    let c = tabs.open(&format!("{base}/cache-get"));
    let got = wait_title(&mut tabs, c, "c|");
    check(&format!("caches: one process stores, another reads and deletes ({put}, {got})"), put == "c|2" && got == "c|small|20971520|7|true|false");
    let r = tabs.open(&format!("{base}/r"));
    let rt = wait_title(&mut tabs, r, "r|");
    let want = |page: &str, v: &str| format!("{page}|{v}|js=1,srv=2|js=1,srv=2|i1");
    let pids = (tabs.tabs[w].proc.as_ref().map(|c| c.child.pid), tabs.tabs[r].proc.as_ref().map(|c| c.child.pid));
    check(&format!("storage: another process sees them, cookies shared with HTTP ({rt})"), rt == want("r", "v1") && pids.0 != pids.1);
    // The reader's process has the origin's localStorage cached: a write elsewhere reaches it.
    tabs.navigate(w, &format!("{base}/w2"));
    let wt = wait_title(&mut tabs, w, "w2|");
    tabs.navigate(r, &format!("{base}/r2"));
    let rt = wait_title(&mut tabs, r, "r2|");
    check(&format!("storage: a write in one process updates another's cached localStorage ({wt}; {rt})"), wt == "w2|v2" && rt == want("r2", "v2"));
    // The reader hibernates (process exits) and revives; its next page loads the area afresh.
    let _ = tabs.hibernate(r, false);
    let revived = tabs.revive(r).is_ok();
    tabs.navigate(r, &format!("{base}/r3"));
    let rt = wait_title(&mut tabs, r, "r3|");
    check(&format!("storage: next page after a revive in a new process ({rt})"), revived && rt == want("r3", "v2"));
    // Back/forward cache in a sandboxed process: the kept page goes into a file the broker
    // made (op::SNAP_FILE), and back revives it (pageshow persisted).
    let bf = tabs.open(&format!("{base}/bf1"));
    let first = wait_title(&mut tabs, bf, "bf|");
    tabs.navigate(bf, &format!("{base}/bf2"));
    let second = wait_title(&mut tabs, bf, "bf2");
    std::thread::sleep(Duration::from_millis(300)); // kept pages are written the frame after
    tabs.pump();
    tabs.send(bf, &blitz_arena::ipc::Msg::Go { delta: -1 });
    let back = wait_title(&mut tabs, bf, "bf|true");
    check(&format!("bfcache: back revives the kept page in a sandboxed process ({first}; {second}; {back})"), first == "bf|false" && back == "bf|true");
    // Decoders: probing needs COM, which the sandbox refuses; the answer comes from the broker
    // (media::installed_mask).
    #[cfg(windows)]
    {
        let m = tabs.open(&format!("{base}/media"));
        let mt = wait_title(&mut tabs, m, "m|");
        let want = format!("m|{}", blitz_arena::media::can_play("video/webm; codecs=\"vp9\""));
        check(&format!("media: canPlayType in a sandboxed process matches the broker ({mt}, want {want})"), mt == want);
        // AVIF goes through the system codec, which the sandbox refuses too: the broker decodes.
        let m = tabs.open(&format!("{base}/avif"));
        let mt = wait_title(&mut tabs, m, "i|");
        check(&format!("image: an AVIF has its size and pixels in a sandboxed process ({mt})"), mt == "i|64|48|255");
    }
    let b = tabs.open(&format!("{base}/bench"));
    let bt = wait_title(&mut tabs, b, "b|");
    let us: Vec<&str> = bt.split('|').skip(1).collect();
    println!("  localStorage in process mode: get {} us, set {} us, document.cookie {} us per call", us.first().unwrap_or(&"?"), us.get(1).unwrap_or(&"?"), us.get(2).unwrap_or(&"?"));
    drop(tabs);
    let left = std::fs::read_dir(scratch).map_or(0, |d| d.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("bf-")).count());
    check(&format!("bfcache: no snapshot files left once the processes are gone ({left})"), left == 0);
    blitz_arena::web::flush_profile();
    let file = |name: String| std::fs::read_to_string(scratch.join(name)).unwrap_or_default();
    let ls = file(format!("webstorage/http___127.0.0.1_{port}.ls.json"));
    let idb = file(format!("webstorage/http___127.0.0.1_{port}.idb.json"));
    let jar = file("cookies.txt".into());
    check("storage: persisted by the broker (webstorage, cookies.txt)", ls.contains("v2") && idb.contains("i1") && jar.contains("\tjs\t1") && jar.contains("\tsrv\t2"));
}

/// GPU presentation: the content process sends scenes, this process rasters them; the result
/// matches the content process's own CPU raster (up to GPU vs CPU anti-aliasing).
fn gpu(exe: &Path, dir: &Path, scratch: &Path, files: &blitz_arena::engine::Files, check: &mut impl FnMut(&str, bool)) {
    use blitz_arena::chrome::CHROME_H;
    use blitz_arena::render::{Renderer, Want};
    let (w, h) = (800u32, 600u32);
    let mut r = Renderer::offscreen(Want::Gpu, w, h + CHROME_H as u32);
    if r.retains_regions() {
        println!("  gpu: no GPU adapter here; scene presentation not checked");
        return;
    }
    let mut tabs = new_tabs(exe.to_path_buf(), dir, Some(scratch), w as usize, h as usize);
    tabs.pack = std::sync::Arc::new(files.iter().map(|f| f.1).collect());
    let page = |name: &str| format!("file:///{}", blitz_arena::tests_dir().join("gpu").join(name).display().to_string().replace('\\', "/"));
    let filters = page("filters.html");
    for (i, url) in ["https://example.com/", "https://en.wikipedia.org/wiki/Hibernation_(computing)", &filters].into_iter().enumerate() {
        tabs.open(url);
        tabs.active = i;
        tabs.gpu = false;
        if settle(&mut tabs, i).is_none() {
            return check(&format!("gpu: tab {i} never settled"), false);
        }
        let cpu = tabs.tabs[i].frame.clone();
        tabs.gpu = true;
        let mut times = Vec::new();
        let mut bytes = 0;
        for _ in 0..5 {
            tabs.tabs[i].dirty = true;
            tabs.tabs[i].scene = None;
            let t0 = Instant::now();
            tabs.request_frame(i);
            while tabs.tabs[i].rendering && t0.elapsed() < Duration::from_secs(20) {
                tabs.pump();
                std::thread::sleep(Duration::from_micros(200));
            }
            times.push(t0.elapsed().as_secs_f64() * 1e3);
            bytes = tabs.tabs[i].page.iter().flat_map(|p| &p.strips).map(|s| s.scene.encoding().path_data.len() * 4 + s.scene.encoding().draw_data.len() * 4).sum::<usize>();
        }
        times.sort_by(f64::total_cmp);
        let Some(scene) = tabs.tabs[i].scene.as_ref() else { return check(&format!("gpu: tab {i} sent no scene ({})", tabs.tabs[i].note), false) };
        let t0 = Instant::now();
        match &tabs.tabs[i].page {
            Some(page) => r.paint_page((0, CHROME_H as u32, w, h), page, 0),
            None => {
                r.use_filters(&tabs.tabs[i].filters);
                r.paint_scene(scene, (0, CHROME_H as u32, w, h));
            }
        }
        let px = r.present().map(|f| f[CHROME_H * w as usize..].to_vec()).unwrap_or_default();
        let raster = t0.elapsed().as_secs_f64() * 1e3;
        let far = px.iter().zip(&cpu).filter(|(a, b)| (0..3).any(|k| ((**a >> (8 * k)) & 255).abs_diff((**b >> (8 * k)) & 255) > 48)).count();
        let share = far as f64 / cpu.len().max(1) as f64;
        println!("  gpu tab {i}: scene {:.1} KB, Render -> decoded scene median {:.1} ms, broker GPU raster + readback {raster:.1} ms, {:.2}% pixels differ from the CPU raster", bytes as f64 / 1024.0, times[times.len() / 2], share * 100.0);
        check(&format!("gpu: tab {i} scene rastered by the broker matches the content process's raster"), px.len() == cpu.len() && share < 0.03);
    }
    check("gpu: the page's filters came as operations", tabs.tabs[2].page.as_ref().is_some_and(|p| p.strips.iter().any(|s| matches!(s.what, blitz_arena::ipc::scene::layers::What::Backdrop { .. })) && p.strips.iter().any(|s| s.filters.len() >= 3)));
    // An animation that only moves one element: its parts come once, then matrix and opacity, and
    // the compositor shows what a whole paint does (edges are resampled, as in `--anim`).
    let i = tabs.open(&format!("file:///{}", blitz_arena::tests_dir().join("anim-pulse.html").display().to_string().replace('\\', "/")));
    tabs.active = i;
    let (mut composited, mut worst, mut shown) = (0, 0, 0);
    let t0 = Instant::now();
    while composited < 10 && t0.elapsed() < Duration::from_secs(20) {
        tabs.pump();
        tabs.request_frame(i);
        let t = &tabs.tabs[i];
        if t.frame_id == shown {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        shown = t.frame_id;
        let Some(page) = &t.page else { continue };
        let region = (0, CHROME_H as u32, w, h);
        let alone = r.paint_page_anim(region, page);
        let moved = alone.then(|| r.present().map(|p| p.to_vec())).flatten();
        // Twice: a frame that overflows vello's first buffers is held back.
        for _ in 0..2 {
            r.paint_page(region, page, 0);
            let whole = r.present().map(|p| p.to_vec()).unwrap_or_default();
            r.take_repaint();
            if let Some(m) = moved.as_ref().filter(|m| m.len() == whole.len()) {
                let off = m.iter().zip(&whole).filter(|(a, b)| (0..3).any(|k| ((**a >> (8 * k)) & 255).abs_diff((**b >> (8 * k)) & 255) > 64)).count();
                (composited, worst) = (composited + 1, worst.max(off));
                break;
            }
        }
    }
    check(&format!("gpu: an animated element moves without the page ({composited} frames, at most {worst} pixels off; {})", tabs.tabs[i].note), composited >= 10 && worst <= 40);
    let i = tabs.open(&page("checks.html"));
    tabs.active = i;
    let t = wait_title(&mut tabs, i, "checks|");
    check(&format!("gpu: WebGL and canvas checks in a content process ({t})"), t == "checks|ok");
}

/// Clipboard, file picks, downloads and HTTP auth through the broker.
fn features(tabs: &mut Tabs, base: &str, scratch: &Path, check: &mut impl FnMut(&str, bool)) {
    use blitz_arena::ipc::Msg;
    let i = tabs.open(&format!("{base}/f"));
    tabs.active = i;
    let t = wait_title(tabs, i, "c|");
    // Hit testing needs a layout: the visible tab has been painted when the user clicks.
    settle(tabs, i);
    let clip = blitz_arena::input::clip_get().unwrap_or_default();
    check(&format!("clipboard: page writeText reaches the broker's clipboard ({t}, {clip:?})"), t == "c|written" && clip == "from-page");
    let click = |tabs: &mut Tabs, x: f32, y: f32| {
        tabs.send(i, &Msg::PointerDown { x, y, button: 0, mods: 0 });
        tabs.send(i, &Msg::PointerUp { x, y, button: 0, mods: 0 });
    };
    click(tabs, 30.0, 30.0);
    let t = wait_title(tabs, i, "f|");
    check(&format!("file pick: the broker's dialog, file read through the broker ({t})"), t == "f|pick.txt|picked-bytes");
    blitz_arena::input::clip_set("pasted");
    click(tabs, 30.0, 130.0);
    tabs.send(i, &Msg::KeyDown { key: "v".into(), code: "KeyV".into(), mods: 1 });
    tabs.send(i, &Msg::KeyUp { key: "v".into(), code: "KeyV".into(), mods: 1 });
    let t = wait_title(tabs, i, "p|");
    check(&format!("clipboard: Ctrl+V pastes the broker's clipboard ({t}, {:?})", blitz_arena::input::clip_get()), t == "p|pasted");

    tabs.navigate(i, &format!("{base}/dl"));
    let file = scratch.join("downloads").join("sarko-dl.txt");
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(15) && !(file.exists() && !tabs.tabs[i].loading && !tabs.tabs[i].note.is_empty()) {
        tabs.pump();
        std::thread::sleep(Duration::from_millis(20));
    }
    let t = &tabs.tabs[i];
    let saved = std::fs::read_to_string(&file).unwrap_or_default();
    check(&format!("download: saved by the broker, the tab keeps its page ({}; {})", t.note, t.url), saved == "download-bytes" && !t.loading && t.note.starts_with("downloaded") && t.url.ends_with("/f"));

    // The spare has set scripts up long before this tab takes it (preboot.rs): the page's clocks
    // still start with its navigation.
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(3500) {
        tabs.pump();
        std::thread::sleep(Duration::from_millis(20));
    }
    let k = tabs.open(&format!("{base}/clock"));
    let t = wait_title(tabs, k, "k|");
    check(&format!("a page in a prepared spare: its clocks start at the navigation ({t})"), t == "k|true|true|true|1");

    // The scale is told to the waiting spare, and a frame may still be asked for as pixels (the
    // GPU comes up meanwhile): the page and its scenes are at that scale all the same.
    tabs.set_dpr(1.25);
    let d = tabs.open(&format!("{base}/ratio"));
    tabs.active = d;
    let first = wait_title(tabs, d, "r|");
    settle(tabs, d);
    let wide = tabs.tabs[d].frame_w;
    check(&format!("pixel frames are drawn at the window's scale ({wide} for 800)"), wide == 1000);
    tabs.gpu = true;
    tabs.tabs[d].dirty = true;
    tabs.request_frame(d);
    let t = wait_title(tabs, d, "r|1.25");
    check(&format!("a page in a spare process has the window's scale, pixels first or not ({first}, {t})"), first == "r|1.25" && t == "r|1.25");
    tabs.gpu = false;
    tabs.set_dpr(1.0);
    tabs.close(d);

    // The sandbox has no audio device: the broker plays the page's blocks (too quiet to hear).
    let s = tabs.open(&format!("{base}/tone"));
    let t = wait_title(tabs, s, "s|");
    let owner = tabs.tabs[s].proc.as_ref().map_or(0, |c| blitz_arena::media::owner(c.child.pid));
    match blitz_arena::webstd::webaudio::output::play_for(usize::MAX - 1, 1, 48000, 2, &[]) {
        Some(_) => check(&format!("Web Audio of a content process plays in the broker ({t})"), t == "s|running|true" && blitz_arena::media::audible(owner)),
        None => println!("  [SKIP] Web Audio of a content process: no audio device here"),
    }
    tabs.close(s);

    let a = tabs.open(&format!("{base}/auth"));
    let t0 = Instant::now();
    let mut asked = None;
    while t0.elapsed() < Duration::from_secs(15) && asked.is_none() {
        tabs.pump();
        asked = tabs.auth_challenges().into_iter().find(|(j, _)| *j == a);
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some((_, ch)) = &asked {
        tabs.answer_auth(a, ch, "u", "p");
    }
    let t = wait_title(tabs, a, "a|");
    check(&format!("HTTP auth: challenge reaches the broker's prompt, answer reloads signed in ({t})"), asked.is_some() && t == "a|ok");
}

const FEATURES: &str = r#"<!doctype html><title>f</title>
<input type=file id=f style="position:fixed;left:0;top:0;width:300px;height:60px">
<textarea id=t style="position:fixed;left:0;top:100px;width:300px;height:60px"></textarea>
<script>
f.onchange = () => { const r = new FileReader(); r.onload = () => { document.title = 'f|' + f.files[0].name + '|' + r.result; }; r.readAsText(f.files[0]); };
t.oninput = () => { document.title = 'p|' + t.value; };
navigator.clipboard.writeText('from-page').then(() => { document.title = 'c|written'; }, (e) => { document.title = 'c|' + e; });
</script>"#;

const WRITE: &str = r#"<!doctype html><title>w</title><script>
localStorage.setItem('k', 'v1');
document.cookie = 'js=1; Max-Age=600; Path=/';
const q = indexedDB.open('d', 1);
const fail = () => { document.title = 'w|idberr'; };
q.onupgradeneeded = () => q.result.createObjectStore('s');
q.onerror = fail;
q.onsuccess = () => {
  const t = q.result.transaction('s', 'readwrite');
  t.objectStore('s').put('i1', 'k');
  t.oncomplete = () => { document.title = 'w|' + localStorage.getItem('k'); };
  t.onerror = fail;
};
</script>"#;

/// The big body takes two messages.
const CACHE_PUT: &str = "<!doctype html><title>cache</title><script>(async () => {
    const c = await caches.open('v1'), big = new Uint8Array(20 << 20);
    big[big.length - 1] = 7;
    await c.put('/small', new Response('small'));
    await c.put('/big', new Response(big));
    document.title = 'c|' + (await c.keys()).length;
})().catch((e) => { document.title = 'c|' + e; })</script>";
const CACHE_GET: &str = "<!doctype html><title>cache</title><script>(async () => {
    const small = await (await caches.match('/small')).text();
    const big = new Uint8Array(await (await caches.match('/big')).arrayBuffer());
    document.title = ['c', small, big.length, big[big.length - 1], await caches.delete('v1'), await caches.has('v1')].join('|');
})().catch((e) => { document.title = 'c|' + e; })</script>";

const READ: &str = r#"<!doctype html><title>r</title><script>
const c = document.cookie.split('; ').sort().join(',');
const srv = SERVER.split('; ').sort().join(',');
const q = indexedDB.open('d', 1);
const fail = () => { document.title = 'r|idberr'; };
q.onupgradeneeded = () => q.result.createObjectStore('s');
q.onerror = fail;
q.onsuccess = () => {
  const g = q.result.transaction('s').objectStore('s').get('k');
  g.onsuccess = () => { document.title = ['r', localStorage.getItem('k'), c, srv, g.result].join('|'); };
  g.onerror = fail;
};
</script>"#;

/// `/drip/<n>`: a letter every 100 ms, `n` of them (0: until the client hangs up).
fn drip(mut s: TcpStream, n: usize) {
    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n");
    for i in 0..if n == 0 { 300 } else { n } {
        if s.write_all(&[b'a' + (i % 26) as u8]).is_err() {
            HUNG_UP.store(true, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
static HUNG_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Reports `s|<text>|<came in pieces>|<the server saw the abort>`.
const STREAM: &str = "<!doctype html><title>stream</title><script>(async () => {
    const wait = (ms) => new Promise((r) => setTimeout(r, ms));
    const r = (await fetch('/drip/4')).body.getReader(), d = new TextDecoder();
    let text = '', first = 0, last = 0;
    for (;;) { const { done, value } = await r.read(); if (done) break; last = performance.now(); first ||= last; text += d.decode(value); }
    document.title = 'whole body read'; // where it stopped, if it does
    const c = new AbortController();
    const e = (await fetch('/drip/0', { signal: c.signal })).body.getReader();
    await e.read(); c.abort(); e.read().catch(() => {});
    let stopped = false;
    document.title = 'aborted';
    for (let i = 0; i < 50 && !stopped; i++) { await wait(100); stopped = await (await fetch('/hung-up')).text() === 'true'; }
    document.title = ['s', text, last - first > 150, stopped].join('|');
})().catch((e) => { document.title = 's|' + e; })</script>";

pub fn serve(mut s: TcpStream) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let path = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("/").to_string();
    let hdr = |name: &str| head.lines().skip(1).find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string()));
    let cookie = hdr("cookie").unwrap_or_default();
    let signed_in = hdr("authorization").as_deref() == Some("Basic dTpw"); // u:p
    if let Some(name) = path.strip_prefix("/m/") {
        return serve_media(s, name);
    }
    if let Some(n) = path.strip_prefix("/drip/") {
        return drip(s, n.parse().unwrap_or(1));
    }
    let (status, ct, extra, body) = match path.as_str() {
        "/cache-put" => ("200 OK", "text/html", "", CACHE_PUT.to_string()),
        "/cache-get" => ("200 OK", "text/html", "", CACHE_GET.to_string()),
        "/stream" => ("200 OK", "text/html", "", STREAM.to_string()),
        "/hung-up" => ("200 OK", "text/plain", "", HUNG_UP.load(std::sync::atomic::Ordering::Relaxed).to_string()),
        "/w" => ("200 OK", "text/html", "Set-Cookie: srv=2; Max-Age=600; Path=/\r\n", WRITE.to_string()),
        "/r" => ("200 OK", "text/html", "", READ.replace("SERVER", &format!("{cookie:?}"))),
        "/r2" | "/r3" => ("200 OK", "text/html", "", READ.replace("SERVER", &format!("{cookie:?}")).replace("['r',", &format!("['{}',", &path[1..]))),
        "/bf1" => ("200 OK", "text/html", "", "<!doctype html><title>bf1</title><script>addEventListener('pageshow', e => document.title = 'bf|' + e.persisted);</script>".to_string()),
        "/fav" => ("200 OK", "text/html", "", "<!doctype html><title>fav</title><link rel=icon href=/named.svg>".to_string()),
        "/named.svg" => ("200 OK", "image/svg+xml", "", "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'/>".to_string()),
        "/bf2" => ("200 OK", "text/html", "", "<!doctype html><title>bf2</title>".to_string()),
        "/w2" => ("200 OK", "text/html", "", "<!doctype html><title>w2</title><script>localStorage.setItem('k', 'v2'); document.title = 'w2|' + localStorage.getItem('k');</script>".to_string()),
        "/bench" => ("200 OK", "text/html", "", std::fs::read_to_string(blitz_arena::tests_dir().join("storage-bench.html")).unwrap_or_default()),
        "/f" => ("200 OK", "text/html", "", FEATURES.to_string()),
        "/spin" => ("200 OK", "text/html", "", "<!doctype html><title>spin</title><script>document.title = 'spin|'; setTimeout(function loop() { setTimeout(loop, 0); for (;;) {} }, 200);</script>".to_string()),
        "/hang" => ("200 OK", "text/html", "", "<!doctype html><title>hang</title><script>setTimeout(() => { const t = Date.now(); while (Date.now() - t < 3000) {} document.title = 'done'; }, 200);</script>".to_string()),
        "/width" => ("200 OK", "text/html", "", "<!doctype html><title>w</title><script>setInterval(() => { document.title = 'width ' + innerWidth; }, 50);</script>".to_string()),
        "/blank" => ("200 OK", "text/html", "", "<!doctype html><title>opener</title><script>document.body</script><a href='/tall' target='_blank' style='position:fixed;left:0;top:0;width:200px;height:100px'>go</a>".to_string()),
        "/open" => ("200 OK", "text/html", "", "<!doctype html><title>opener</title><button onclick=\"window.open('/tall')\" style='position:fixed;left:0;top:0;width:200px;height:100px'>go</button>".to_string()),
        "/dpr" => ("200 OK", "text/html", "", "<!doctype html><title>d</title><body style='font:20px sans-serif'><div style='width:300px;height:100px;background:#2457c5'></div><p>Text at a device scale, 0123456789</p><script>setInterval(() => { document.title = 'dpr ' + devicePixelRatio; }, 50);</script>".to_string()),
        // Over the 40 MB a content process may send: a document that size must still reach it.
        "/big" => ("200 OK", "text/html", "", format!("<!doctype html><title>big</title><!--{}-->", "x".repeat(41 << 20))),
        "/poll" => ("200 OK", "text/html", "", "<!doctype html><title>poll</title><script>fetch('/hold').catch(() => {});</script>".to_string()),
        "/hold" => {
            std::thread::sleep(Duration::from_secs(60));
            ("200 OK", "text/plain", "", String::new())
        }
        "/tall" => ("200 OK", "text/html", "", format!("<!doctype html><title>tall</title>{}", (0..400).map(|i| format!("<p>line {i}</p>")).collect::<String>())),
        "/media" => ("200 OK", "text/html", "", "<!doctype html><title>media</title><script>document.title = 'm|' + document.createElement('video').canPlayType('video/webm; codecs=\"vp9\"');</script>".to_string()),
        "/avif" => ("200 OK", "text/html", "", "<!doctype html><title>avif</title><img src=/m/sample.avif><script>const i = document.images[0];
i.onerror = () => document.title = 'i|error'; i.onload = () => { const c = document.createElement('canvas').getContext('2d'); c.drawImage(i, 0, 0);
document.title = ['i', i.naturalWidth, i.naturalHeight, c.getImageData(30, 20, 1, 1).data[3]].join('|'); };</script>".to_string()),
        "/ratio" => ("200 OK", "text/html", "", "<!doctype html><title>x</title><script>document.title = 'r|' + devicePixelRatio; setInterval(() => document.title = 'r|' + devicePixelRatio, 50);</script>".to_string()),
        "/tone" => ("200 OK", "text/html", "", "<!doctype html><title>x</title><script>const c = new AudioContext(), o = c.createOscillator(), g = c.createGain();
g.gain.value = 1e-5; o.connect(g).connect(c.destination); o.start();
setTimeout(() => document.title = ['s', c.state, c.currentTime > 0.3 && c.currentTime < 2].join('|'), 1000);</script>".to_string()),
        "/clock" => ("200 OK", "text/html", "", "<title>x</title><script>const n = performance.getEntriesByType('navigation');
document.title = ['k', Date.now() - performance.timeOrigin < 2000, document.timeline.currentTime < 2000, n[0].responseStart < 2000, n.length].join('|');</script>".to_string()),
        "/dl" => ("200 OK", "text/plain", "Content-Disposition: attachment; filename=\"sarko-dl.txt\"\r\n", "download-bytes".to_string()),
        "/auth" if signed_in => ("200 OK", "text/html", "", "<!doctype html><title>a|ok</title>".to_string()),
        "/auth" => ("401 Unauthorized", "text/html", "WWW-Authenticate: Basic realm=\"sarko\"\r\n", "<!doctype html><title>denied</title>".to_string()),
        _ => ("404 Not Found", "text/html", "", String::new()),
    };
    let out = format!("HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nCache-Control: no-store\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let _ = s.write_all(out.as_bytes());
}

/// A tests/media fixture (pages get the media reporter, proc_media.rs).
fn serve_media(mut s: TcpStream, name: &str) {
    let audio = name == "audio.html";
    let mut body = if audio {
        "<!doctype html><title>audio</title><audio src=clip.mp4 controls></audio>".as_bytes().to_vec()
    } else {
        // Plain names only: no way out of the folder.
        (!name.contains(['/', '\\', '%'])).then(|| std::fs::read(blitz_arena::tests_dir().join("media").join(name)).ok()).flatten().unwrap_or_default()
    };
    if let Some(clip) = std::env::var_os("MEDIA_BENCH") {
        match name {
            "bench.html" => body = "<!doctype html><title>bench</title><video src=bench.mp4 controls width=640></video>".into(),
            "bench.mp4" => body = std::fs::read(clip).unwrap_or_default(),
            _ => {}
        }
    }
    let ct = match name.rsplit('.').next() {
        Some("html") => {
            let report = super::proc_media::REPORT;
            // The cost page reports whole seconds: its reporter must not repaint the page.
            let report = if name == "bench.html" { report.replace("currentTime.toFixed(2)", "currentTime.toFixed(0)") } else { report.into() };
            body.extend_from_slice(report.as_bytes());
            "text/html"
        }
        Some("js") => "text/javascript",
        Some("png") => "image/png",
        Some("avif") => "image/avif",
        Some("webm") => "video/webm",
        _ => "video/mp4",
    };
    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    let _ = s.write_all(head.as_bytes()).and_then(|()| s.write_all(&body));
}

/// The tab's title once it starts with `prefix` (the test pages report through it), or what
/// it was after 30 s.
fn wait_title(tabs: &mut Tabs, i: usize, prefix: &str) -> String {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(30) {
        tabs.pump();
        if tabs.tabs[i].title.starts_with(prefix) || tabs.tabs[i].proc.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let t = &tabs.tabs[i];
    if t.proc.is_none() { format!("no process: {}", t.note) } else { t.title.clone() }
}

/// Frames until two in a row match with no loading in between (styles resolved at paint start
/// more fetches); returns the frame hash.
/// A tab hibernated by an older content build revives in that build, kept in the engine store,
/// after the broker moved to a newer one (tasks/engine-split.md phase 4). The "old" build is
/// this one with another link stamp, so its engine id differs as another release's would.
fn kept_engine(exe: &Path, dir: &Path, scratch: &Path, check: &mut impl FnMut(&str, bool)) {
    use blitz_arena::ipc::engines;
    let old_dir = scratch.join("old-engine");
    let _ = std::fs::create_dir_all(&old_dir);
    let Some(name) = exe.file_name() else { return };
    let old = old_dir.join(name);
    // The restamped copy needs a linker map for its own statics layout (its image key is new):
    // next to the exe in deps/, or in deps/ below target/release/.
    let map = [exe.with_extension("map"), exe.parent().unwrap_or(dir).join("deps").join(name).with_extension("map")].into_iter().find(|m| m.exists());
    let made = std::fs::copy(exe, &old).is_ok() && map.is_some_and(|m| std::fs::copy(m, old.with_extension("map")).is_ok()) && restamp(&old).is_ok();
    let (old_id, new_id) = (engines::file_engine_id(&old), engines::file_engine_id(exe));
    if !made || old_id.is_none() || old_id == new_id {
        return check(&format!("kept engine: an older build to hibernate with ({old_id:?} vs {new_id:?})"), false);
    }
    let tabs_dir = scratch.join("kept");
    let mut tabs = new_tabs(old.clone(), dir, Some(&tabs_dir), 1100, 800 - CHROME_H);
    tabs.open("https://example.com/");
    tabs.active = 0;
    let Some(h) = settle(&mut tabs, 0) else { return check(&format!("kept engine: tab settles in the older build ({})", tabs.tabs[0].note), false) };
    tabs.save_session();
    drop(tabs);
    let store = tabs_dir.join("engines");
    let t0 = Instant::now();
    while engines::find(&store, old_id.unwrap_or(0)).is_none() && t0.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut tabs = new_tabs(exe.to_path_buf(), dir, Some(&tabs_dir), 1100, 800 - CHROME_H);
    let restored = tabs.restore_session() && tabs.tabs.len() == 1;
    // The user switches to the tab a moment later: the kept engine's spare has started.
    std::thread::sleep(Duration::from_millis(1500));
    tabs.activate(0);
    tabs.tabs[0].dirty = true;
    let h2 = settle(&mut tabs, 0);
    let note = tabs.tabs[0].note.clone();
    println!("  kept engine: {note}");
    check("kept engine: a tab hibernated by an older build revives in that build after an update, pixel-identical", restored && note.contains("kept engine") && h2 == Some(h));
}

/// Give the PE at `path` another TimeDateStamp (its engine id; the code is unchanged).
fn restamp(path: &Path) -> std::io::Result<()> {
    let mut b = std::fs::read(path)?;
    let pe = u32::from_le_bytes(b[0x3c..0x40].try_into().unwrap_or_default()) as usize;
    let at = pe + 8;
    if b.len() < at + 4 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    b[at] ^= 1;
    std::fs::write(path, b)
}

fn settle(tabs: &mut Tabs, i: usize) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let t0 = Instant::now();
    let mut last = None;
    while t0.elapsed() < Duration::from_secs(60) {
        tabs.pump();
        let t = &tabs.tabs[i];
        t.proc.as_ref()?;
        if t.loading || t.rendering {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        if t.frame_w != 0 && !t.dirty {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            t.frame.hash(&mut h);
            let h = h.finish();
            if last == Some(h) {
                return last;
            }
            last = Some(h);
            std::thread::sleep(Duration::from_millis(300));
            tabs.tabs[i].dirty = true; // force one more frame to compare
        }
        tabs.request_frame(i);
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// The same through the normal shell (src/remote.rs): the window loop's own calls, offscreen.
/// One tab loops for ever; the chrome and the other tabs must keep answering.
pub fn shell(exe: PathBuf, app: &mut Browser) -> bool {
    let mut ok = true;
    let mut check = |name: &str, pass: bool| {
        println!("  [{}] {name}", if pass { "PASS" } else { "FAIL" });
        ok &= pass;
    };
    let Ok(l) = TcpListener::bind("127.0.0.1:0") else { return false };
    let base = format!("http://127.0.0.1:{}", l.local_addr().map_or(0, |a| a.port()));
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || serve(s));
        }
    });
    let scratch = std::env::temp_dir().join(format!("sarko-proc-shell-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let _ = std::fs::create_dir_all(&scratch);
    app.app.dir = scratch.clone();
    app.app.renderer = Some(Renderer::offscreen(Want::Gpu, app.app.w as u32, app.app.h as u32));
    // MEDIA_BENCH: only the playback cost, with MEDIA_BENCH_LOCAL for the in-process baseline.
    if std::env::var_os("MEDIA_BENCH").is_some() {
        if std::env::var_os("MEDIA_BENCH_LOCAL").is_none() {
            blitz_arena::remote::install(&mut app.app, exe.clone(), None);
        }
        super::proc_media::cost(app);
        return true;
    }
    blitz_arena::remote::install(&mut app.app, exe.clone(), None);
    let (tall, spin) = (format!("{base}/tall"), format!("{base}/spin"));
    let settled = |app: &Browser| app.app.remote_tab(app.app.active).is_some_and(|t| !t.loading && !t.rendering && !t.dirty && (t.scene.is_some() || !t.frame.is_empty()));

    app.app.new_tab(&tall);
    check("shell: a web page runs in its own process", until(app, settled) && app.app.remote_live(0));
    app.app.new_tab(&spin);
    until(app, |a| a.app.tabs[1].title.starts_with("spin|"));
    for _ in 0..100 {
        turn(app);
        std::thread::sleep(Duration::from_millis(10));
    }
    // The looping tab is in front: whole loop turns, with a chrome command each.
    let mut turns = Vec::new();
    for k in 0..100 {
        let t0 = Instant::now();
        app.command(if k % 2 == 0 { "menu" } else { "url" });
        app.app.tick_input();
        turn(app);
        turns.push(t0.elapsed().as_secs_f64() * 1e3);
    }
    app.page_pressed();
    let (median, max) = stats(&mut turns);
    check(&format!("shell: looping tab in front, loop turn with menu/address bar median {median:.1} ms, max {max:.1} ms"), max < 1000.0);
    let t0 = Instant::now();
    app.command("tab-0");
    let back = until(app, settled);
    check(&format!("shell: switched to the other tab in {:.1} ms", t0.elapsed().as_secs_f64() * 1e3), back && app.app.active == 0);
    // Wheel notch -> a new frame from the other tab's process.
    let mut times = Vec::new();
    let y = 200.0;
    for _ in 0..30 {
        app.app.content_dirty = false;
        let t0 = Instant::now();
        app.app.wheel(100.0, y, 0.0, 40.0);
        while t0.elapsed() < Duration::from_secs(5) {
            app.app.tick_js();
            app.apply_tab_events();
            if app.app.content_dirty {
                turn(app);
                times.push(t0.elapsed().as_secs_f64() * 1e3);
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let n = times.len();
    let (median, max) = stats(&mut times);
    check(&format!("shell: {n}/30 scrolls painted beside the looping tab, median {median:.1} ms, max {max:.1} ms"), n == 30 && max < 1000.0);

    // Internal pages stay in this process; history crosses both ways.
    app.command("new");
    turn(app);
    let i = app.app.active;
    check("shell: new tab page is local", app.app.remote_tab(i).is_none() && app.app.tabs[i].arena().is_some());
    app.edit = None;
    app.app.load(i, tall.clone(), true);
    check("shell: navigating it moves it to a process", app.app.remote_live(i) && until(app, settled));
    app.app.go(i, -1);
    turn(app);
    check("shell: back returns to the internal page", app.app.remote_tab(i).is_none() && app.app.tabs[i].url() == NEWTAB);
    app.app.go(i, 1);
    check("shell: forward loads the web page again", app.app.remote_live(i) && until(app, settled) && app.app.tabs[i].url() == tall);
    app.command(&format!("close-{i}"));
    app.app.activate(0);
    until(app, settled);

    // Hibernate and wake through the chrome's calls.
    app.app.activate(1); // the looping one
    let t0 = Instant::now();
    let _ = app.app.sleep(1);
    check(&format!("shell: hibernating the looping tab returns at once ({:.2} ms)", t0.elapsed().as_secs_f64() * 1e3), t0.elapsed() < Duration::from_millis(200));
    app.command("new"); // tab 0 goes to the background
    let _ = app.app.sleep(0);
    check("shell: a background tab hibernates (process gone)", until(app, |a| a.app.remote_tab(0).is_some_and(|t| t.proc.is_none() && t.snapshot.is_some())));
    app.command("close-2");
    app.app.activate(0);
    until(app, settled);
    app.command("new");
    let _ = app.app.sleep(0);
    until(app, |a| a.app.remote_tab(0).is_some_and(|t| t.proc.is_none()));
    let woke = app.app.wake(0);
    app.command("close-2");
    app.app.activate(0);
    check(&format!("shell: woken ({woke:?} ms)"), woke.is_ok() && until(app, settled));
    app.command("close-1");
    check("shell: the looping tab closes", app.app.tabs.len() == 1 && app.app.remote.as_ref().is_some_and(|r| r.tabs.len() == 1));

    // View source, save page and the context menu ask the tab's process.
    app.save_page(&scratch);
    let saved = until(app, |_| std::fs::read_to_string(scratch.join("tall.html")).is_ok_and(|s| s.contains("line 399")));
    check("shell: save page writes the other process's document", saved);
    app.command("m-source");
    let viewed = until(app, |a| a.app.tabs.len() == 2 && a.app.tabs[1].url().starts_with("sarko://source") && a.app.tabs[0].arena().is_none());
    check("shell: view source opens the source page", viewed && app.app.remote_tab(0).is_some_and(|t| t.source.as_ref().is_some_and(|s| s.contains("line 399"))));
    app.command("close-1");
    // A new, unscrolled tab: its first line is 16 px down.
    app.app.new_tab(&tall);
    let i = app.app.active;
    until(app, |a| settled(a) && a.app.tabs[i].title == "tall");
    // Pointer input is in page coordinates, so the toolbar's height must not move this.
    let y = 101.0;
    app.app.pointer_move(9.0, y, Mods::default());
    app.app.pointer_down(9.0, y, 0, Mods::default());
    app.app.pointer_move(30.0, y, Mods::default());
    app.app.pointer_move(45.0, y, Mods::default());
    app.app.pointer_up(45.0, y, 0, Mods::default());
    app.page_menu(20.0, y);
    let got = until(app, |a| a.shell.ctx_text.contains("li"));
    check(&format!("shell: the context menu gets the page's selection ({:?})", app.shell.ctx_text), got);
    app.page_pressed();
    app.command(&format!("close-{i}"));
    app.app.activate(0);
    until(app, settled);

    super::proc_parity::run(app, &base, &tall, &mut check);

    super::proc_media::run(app, &mut check);
    super::proc_gl::run(app, &mut check);
    app.app.activate(0);
    until(app, settled);

    // Exit and start again: the session brings the tab back into a process.
    app.app.save_session();
    app.app.exiting = false;
    app.app.tabs.clear();
    blitz_arena::remote::install(&mut app.app, exe, None);
    let restored = app.app.restore_session();
    check("shell: session restored into a process", restored && app.app.tabs.len() == 1 && until(app, settled) && app.app.remote_live(0) && app.app.tabs[0].url() == tall);
    app.app.remote = None;
    app.app.tabs.clear();
    let _ = std::fs::remove_dir_all(&scratch);
    ok
}

/// One turn of the window loop, as far as it goes without a window.
pub fn turn(app: &mut Browser) {
    app.app.pump_network();
    app.app.tick_js();
    app.apply_tab_events();
    app.render_chrome();
    let mut buf = vec![0u32; app.app.w * app.app.h];
    app.app.render_content(&mut buf);
    app.app.content_dirty = false;
    app.paint_chrome();
    let _ = app.app.renderer.as_mut().map(|r| r.present());
}

pub fn until(app: &mut Browser, done: impl Fn(&Browser) -> bool) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(15) {
        turn(app);
        if done(app) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// (median, max)
pub fn stats(v: &mut [f64]) -> (f64, f64) {
    v.sort_by(f64::total_cmp);
    (v.get(v.len() / 2).copied().unwrap_or(0.0), v.last().copied().unwrap_or(0.0))
}
