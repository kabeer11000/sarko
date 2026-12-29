//! Boot suite (bench `--only boot`): a new document's JS setup (jsdom::ensure_ctx: world,
//! realm, boot scripts, bindings), step by step from boot.rs. Per page one child process
//! loads the page and reloads it; every load is a new document (new arena, new JS world).
//! The first load also pays process warm-up (lazy statics, page faults of the exe), so it
//! is reported apart from the median of the reloads. Methodology: tasks/boot-fast.md.

use super::firstload::drive;
use super::*;

/// --child-boot <profile> <url> <loads> <cap secs>
pub fn child(args: &[String]) {
    let (profile, url, loads, cap) = (PathBuf::from(&args[0]), args[1].clone(), args[2].parse::<usize>().unwrap_or(5), Duration::from_secs(args[3].parse().unwrap_or(15)));
    let (br, _statics) = boot(&profile);
    let mut app = br.app;
    app.renderer = Some(Renderer::offscreen(Want::Cpu, W as u32, H as u32));
    app.tick_js();
    let mut buf = vec![0u32; W * H];
    let mut out = Vec::new();
    blitz_arena::boot::take();
    for k in 0..loads {
        let t0 = Instant::now();
        if k == 0 { app.new_tab(&url) } else { app.reload(0) }
        app.active = 0;
        let d = drive(&mut app, 0, &mut buf, t0, cap);
        let (steps, docs) = blitz_arena::boot::take();
        let total: f64 = steps.iter().map(|s| s.1).sum();
        let steps: serde_json::Map<String, Value> = steps.into_iter().map(|(n, v)| (n.to_string(), r2(v))).collect();
        out.push(json!({
            "boot_ms": r2(total), "docs": docs, "steps": steps,
            "paint_ms": d.paint_ms.map_or(Value::Null, r2), "js_ms": r2(app.tabs[0].load.t.js_ms),
            "arena_mb": app.tabs[0].arena().map_or(Value::Null, |a| r2(a.used() as f64 / MIB)),
        }));
    }
    println!("CHILD {}", json!({ "loads": out }));
    std::process::exit(0); // skip teardown of in-flight fetch threads
}

fn med(v: &[Value], key: impl Fn(&Value) -> Option<f64>) -> Value {
    let mut xs: Vec<f64> = v.iter().filter_map(key).collect();
    if xs.is_empty() {
        return Value::Null;
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    r2(xs[xs.len() / 2])
}

pub fn suite(cfg: &Cfg) -> Value {
    let loads = if cfg.quick { 4 } else { 8 };
    let cap = if cfg.quick { 10 } else { 15 };
    let profile = bench_dir().join("boot-data");
    // frames: 24 scripted iframes (12 at load, 12 once the boot script cache is warm), the
    // per-document boot an embed-heavy page pays per frame.
    let mut pages = vec![("simple".to_string(), fixture("simple.html")), ("frames".to_string(), fixture("frames.html"))];
    pages.extend(["example", "wikipedia"].iter().filter_map(|n| cfg.sites.iter().find(|(s, _)| s == n)).cloned());
    let mut rows = Vec::new();
    for (name, url) in &pages {
        eprintln!("bench: boot {name}");
        let (v, _) = spawn_child(&["--child-boot".to_string(), profile.display().to_string(), url.clone(), loads.to_string(), cap.to_string()]);
        let Some(all) = v["loads"].as_array() else {
            rows.push(json!({ "name": name, "error": v.get("error").cloned().unwrap_or(json!("missing")) }));
            continue;
        };
        let rest = &all[1.min(all.len())..];
        let names: Vec<String> = all.iter().flat_map(|l| l["steps"].as_object().into_iter().flatten().map(|(k, _)| k.clone())).fold(Vec::new(), |mut acc, k| {
            if !acc.contains(&k) {
                acc.push(k);
            }
            acc
        });
        let steps: serde_json::Map<String, Value> = names.iter().map(|n| (n.clone(), med(rest, |l| l["steps"][n].as_f64()))).collect();
        rows.push(json!({
            "name": name, "first_boot_ms": all.first().map_or(Value::Null, |l| l["boot_ms"].clone()),
            "boot_ms": med(rest, |l| l["boot_ms"].as_f64()), "docs": med(rest, |l| l["docs"].as_f64()),
            "paint_ms": med(rest, |l| l["paint_ms"].as_f64()), "js_ms": med(rest, |l| l["js_ms"].as_f64()),
            "arena_mb": med(rest, |l| l["arena_mb"].as_f64()), "steps": steps,
        }));
    }
    json!({ "loads": loads, "pages": rows })
}

pub fn markdown(s: &mut String, r: &Value) {
    let _ = writeln!(s, "## 8. New-document JS setup (ms; median of {} reloads, first load apart)\n", f(&r["loads"]));
    let _ = writeln!(s, "| page | **boot** | first load boot | docs booted | JS (all) | paint | arena MB |\n|---|---|---|---|---|---|---|");
    for p in r["pages"].as_array().into_iter().flatten() {
        if let Some(e) = p.get("error") {
            let _ = writeln!(s, "| {} | {} ||||||", f(&p["name"]), f(e));
            continue;
        }
        let _ = writeln!(s, "| {} | **{}** | {} | {} | {} | {} | {} |", f(&p["name"]), f(&p["boot_ms"]), f(&p["first_boot_ms"]), f(&p["docs"]), f(&p["js_ms"]), f(&p["paint_ms"]), f(&p["arena_mb"]));
    }
    let _ = writeln!(s, "\nSteps (median ms per reload):\n");
    for p in r["pages"].as_array().into_iter().flatten() {
        let parts: Vec<String> = p["steps"].as_object().into_iter().flatten().map(|(k, v)| format!("{k} {}", f(v))).collect();
        let _ = writeln!(s, "- {}: {}", f(&p["name"]), parts.join(", "));
    }
    let _ = writeln!(s);
}
