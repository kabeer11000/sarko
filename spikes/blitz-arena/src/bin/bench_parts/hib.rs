//! Hibernation suite (suite 1) and its child mode `--child-revive`; cold revive in cold.rs.

use super::*;

/// --child-revive <profile> <snapdir> <slot>: revive a snapshot written by the parent in this
/// fresh process, paint, compare with the parent's pixels (<snapdir>/expect.px).
pub fn child_revive(args: &[String], t_start: Instant) {
    let (profile, dir, slot): (PathBuf, PathBuf, usize) = (args[0].clone().into(), args[1].clone().into(), args[2].parse().unwrap());
    let want = read_pixels(&dir.join("expect.px"));
    let (br, _statics) = boot(&profile);
    let mut app = br.app;
    app.renderer = Some(Renderer::offscreen(Want::Cpu, W as u32, H as u32));
    app.dir = dir;
    let boot_ms = ms(t_start);
    let t_open = Instant::now();
    let h = Hibernated::open(&app.snap_path(slot)).expect("open snapshot");
    let open_ms = ms(t_open);
    app.tabs.push(Tab {
        id: 1,
        state: State::Asleep(h),
        history: vec!["about:blank".into()],
        hist: 0,
        title: String::new(),
        doc_req: None,
        pending: 0,
        note: String::new(),
        last_active: Instant::now(),
        load: Default::default(),
    });
    app.next_tab = 2;
    let t_wake = Instant::now();
    let revive_ms = app.wake(0).expect("revive");
    let wake_ms = ms(t_wake); // revive plus the engine's revive hooks (JS world, frames, web)
    let mut buf = Vec::new();
    let (fp_ms, _) = frame(&mut app, &mut buf);
    let to_pixels = ms(t_start);
    let js_ms = cold::js_turn(&app);
    let interactive_ms = ms(t_open);
    let (diff, max) = pixel_diff(&content_pixels(&mut app), &want);
    let (warm_ms, _) = frame(&mut app, &mut buf);
    let out = json!({ "boot_ms": r2(boot_ms), "open_ms": r2(open_ms), "revive_ms": r2(revive_ms), "wake_ms": r2(wake_ms), "js_turn_ms": js_ms.map(r2), "interactive_ms": r2(interactive_ms), "first_paint_ms": r2(fp_ms), "warm_paint_ms": r2(warm_ms),
        "pixels_equal": diff == 0, "pixels_differing": diff, "max_channel_diff": max, "to_pixels_ms": r2(to_pixels) });
    println!("CHILD {out}");
    // Leave the slot file to the parent; drop the tab without touching disk.
    std::mem::forget(app);
}

/// Suite 1: snapshot size, hibernate / revive time, first paint after revive, pixel equality,
/// in this process and in a fresh child process, on E: and C:.
pub fn suite_hibernation(app: &mut App, cfg: &Cfg) -> Value {
    let iters = if cfg.quick { 3 } else { 5 };
    let mut disks = vec![("E", cfg.profile.join("snaps")), ("C", std::env::temp_dir().join("sarko-bench"))];
    disks.truncate(if cfg.no_c { 1 } else { 2 });
    let disk_info: Vec<Value> = disks.iter().map(|(n, p)| json!({ "name": n, "path": p.display().to_string(), "fs": fs_name(p) })).collect();
    let mut pages: Vec<(String, String)> = FIXTURES.iter().map(|f| (f.trim_end_matches(".html").to_string(), fixture(f))).collect();
    pages.extend(cfg.sites.iter().take(cfg.hib_sites).cloned());
    app.renderer = Some(Renderer::offscreen(Want::Cpu, W as u32, H as u32));
    let mut buf = Vec::new();
    warm_up(app, &mut buf);
    let mut rows = Vec::new();
    for (name, url) in &pages {
        eprintln!("bench: hibernation {name}");
        app.new_tab(url);
        app.active = 0;
        let loaded = wait_idle(app, Duration::from_secs(20));
        let (cold_ms, h0) = frame(app, &mut buf);
        let px0 = content_pixels(app);
        let (warm_ms, _) = frame(app, &mut buf);
        let warm_diff = pixel_diff(&px0, &content_pixels(app)).0;
        let used = app.tabs[0].arena().map_or(0, |a| a.used());
        let mut row = json!({ "name": name, "url": url, "loaded": loaded, "arena_used_mb": r2(used as f64 / MIB), "first_paint_ms": r2(cold_ms), "warm_paint_ms": r2(warm_ms), "cold_vs_warm_px_diff": warm_diff });
        if app.tabs[0].title == "Problem loading page" || h0.is_none() {
            row["error"] = json!("load failed");
            rows.push(row);
            close_all(app);
            continue;
        }
        let mut per_disk = Vec::new();
        for (dname, droot) in &disks {
            let mut d = json!({ "name": dname });
            let res = (|| -> Result<(), String> {
                let (mut hib, mut rev, mut fp, mut eq, mut size, mut wrote) = (Vec::new(), Vec::new(), Vec::new(), true, 0u64, Vec::new());
                // One folder, as in the browser: re-hibernating a revived tab to its own snapshot
                // takes the incremental in-place path (arena_snapshot.rs).
                for _ in 0..iters {
                    app.dir = droot.join("a");
                    std::fs::create_dir_all(&app.dir).map_err(|e| e.to_string())?;
                    let (h_ms, _, w_ms) = sleep_tab(app, 0, Duration::from_secs(10))?;
                    wrote.push(w_ms);
                    let slot = asleep_slot(app, 0).ok_or("not asleep")?;
                    size = std::fs::metadata(app.snap_path(slot)).map_or(0, |m| m.len());
                    hib.push(h_ms);
                    rev.push(app.wake(0)?);
                    let (f_ms, h1) = frame(app, &mut buf);
                    fp.push(f_ms);
                    eq &= h1 == h0;
                }
                d["snapshot_mb"] = r2(size as f64 / MIB);
                d["hibernate_ms"] = r2(hib[0]);
                d["rehibernate_ms"] = r2(median(&hib[1..]));
                // Until the snapshot is on file (written on a thread after the first, full one).
                d["hibernate_written_ms"] = r2(wrote[0]);
                d["revive_ms"] = r2(median(&rev));
                d["first_paint_after_revive_ms"] = r2(median(&fp));
                d["pixels_equal"] = json!(eq);
                // `revive` follows its hibernate at once, so it can include the end of the
                // arena-release thread's unmapping; a tab revived later never waits for it.
                sleep_tab(app, 0, Duration::from_secs(10))?;
                std::thread::sleep(Duration::from_millis(200));
                d["revive_idle_ms"] = r2(app.wake(0)?);
                // Cross-process: hibernate, revive + paint in a fresh child, then revive here again.
                app.dir = droot.join("c");
                std::fs::create_dir_all(&app.dir).map_err(|e| e.to_string())?;
                sleep_tab(app, 0, Duration::from_secs(10))?;
                let slot = asleep_slot(app, 0).ok_or("not asleep")?;
                let args = ["--child-revive".to_string(), cfg.profile.display().to_string(), app.dir.display().to_string(), slot.to_string()];
                write_pixels(&app.dir.join("expect.px"), &px0);
                let (mut child, wall) = spawn_child(&args);
                child["wall_ms"] = r2(wall);
                d["child"] = child;
                app.wake(0)?;
                if cfg.cold {
                    d["cold"] = cold::measure(app, &cfg.profile, &droot.join("k"), &px0, iters)?;
                }
                Ok(())
            })();
            if let Err(e) = res {
                d["error"] = json!(e);
            }
            per_disk.push(d);
        }
        row["disks"] = json!(per_disk);
        rows.push(row);
        close_all(app);
        for (_, droot) in &disks {
            for sub in ["a", "b", "c", "k"] {
                rm_snaps(&droot.join(sub));
            }
        }
    }
    if let Some((_, c)) = disks.get(1) {
        let _ = std::fs::remove_dir_all(c);
    }
    app.dir = cfg.profile.clone();
    json!({ "iterations": iters, "disks": disk_info, "pages": rows })
}

