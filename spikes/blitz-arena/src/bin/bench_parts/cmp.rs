//! sarko vs Edge suite (bench `--only cmp`; Edge side: scripts/perf/edge.mjs, same sites from
//! tests/bench/cmp-sites.txt, same column definitions). One fresh child process per site, GPU
//! renderer without readback (the browser's path), driven like browser.rs.
//! Columns: fcp (first paint, engine timeline), settled (last style/layout pass during load),
//! scroll frame main-thread ms (40 px per frame: wheel + hover + JS + style/layout + paint +
//! submit) median / p90 / share of frames over 16.7 ms, hover (pointer move to a new spot +
//! the frame it causes, main thread), idle CPU ms/s (3 s after load, loop at 60 Hz),
//! private MB of the process after load and arena MB. Results: tasks/perf2.md.

use blitz_arena::chrome::Browser;
use super::render::scroll_frame;
use super::*;
use blitz_arena::input::Mods;

pub(super) fn sites() -> Vec<(String, String)> {
    let only: Option<Vec<String>> = std::env::var("SARKO_CMP_SITES").ok().map(|s| s.split(',').map(String::from).collect());
    std::fs::read_to_string(blitz_arena::tests_dir().join("bench/cmp-sites.txt"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once(' ').map(|(n, u)| (n.to_string(), u.trim().to_string())))
        .filter(|(n, _)| only.as_ref().is_none_or(|o| o.contains(n)))
        .map(|(n, u)| match u.strip_prefix("fixture:") {
            Some(f) => (n, fixture(f)),
            None => (n, u),
        })
        .collect()
}

/// One browser-shaped loop turn; paints when dirty. Returns what made it paint: 0 nothing,
/// 1 network, 2 input, 3 JS (timers, animation frames), 4 the previous frame asked for
/// another one (CSS animations / transitions).
pub fn turn(app: &mut Browser, buf: &mut Vec<u32>) -> usize {
    let mut why = if app.app.content_dirty { 4 } else { 0 };
    app.app.pump_network();
    if why == 0 && app.app.content_dirty {
        why = 1;
    }
    app.app.tick_input();
    if why == 0 && app.app.content_dirty {
        why = 2;
    }
    app.app.tick_js();
    if why == 0 && app.app.content_dirty {
        why = 3;
    }
    if why == 0 {
        return 0;
    }
    app.app.content_dirty = false;
    app.app.render_content(buf);
    let _ = app.app.renderer.as_mut().expect("renderer").present();
    why
}

/// Animations and transitions that keep tab 0 painting: "tag#id.class name [hidden]" (hidden =
/// the element or an ancestor has no style or `display: none`). Read without entering the
/// arena: only reads arena memory, the strings are system heap.
fn running_animations(app: &Browser) -> Vec<String> {
    use style::animation::AnimationState;
    let Some(root) = app.app.tabs[0].root() else { return Vec::new() };
    let doc = &root.doc;
    let sets = doc.sarko_animations().sets.read();
    let mut out = Vec::new();
    for (key, set) in sets.iter().filter(|(_, s)| s.needs_animation_ticks()) {
        let id = blitz_dom::NodeId::from_u64(key.node.id() as u64);
        let Some(node) = doc.get_node(id) else { continue };
        let mut hidden = false;
        let mut n = Some(node);
        while let Some(x) = n {
            if x.is_element() && x.primary_styles().is_none_or(|s| s.get_box().display == style::values::computed::Display::None) {
                hidden = true;
            }
            n = x.parent.and_then(|p| doc.get_node(p));
        }
        let el = node.element_data();
        let tag = el.map_or("?".to_string(), |e| e.name.local.to_string());
        let idattr = node.attr(blitz_dom::local_name!("id")).map_or(String::new(), |s| format!("#{s}"));
        let class = node.attr(blitz_dom::local_name!("class")).map_or(String::new(), |s| format!(".{}", s.split_whitespace().next().unwrap_or("")));
        let names: Vec<String> = set.animations.iter().filter(|a| a.state == AnimationState::Running).map(|a| a.name.to_string())
            .chain(set.transitions.iter().filter(|t| t.state == AnimationState::Running).map(|t| format!("transition {}", t.property_animation.property_id().name())))
            .collect();
        out.push(format!("{tag}{idattr}{class} {}{}", names.join(","), if hidden { " [hidden]" } else { "" }));
    }
    out.sort();
    out.dedup();
    out.truncate(8);
    out
}

/// --child-cmp <profile> <url> <cap secs>
pub fn child(args: &[String]) {
    let (profile, url, cap) = (PathBuf::from(&args[0]), args[1].clone(), args[2].parse::<u64>().unwrap_or(20));
    let name = args.get(3).cloned().unwrap_or_default();
    // SARKO_PROF=<dir>: sample each phase into <dir>/<site>-<phase>.txt (src/prof.rs).
    let prof_dir = std::env::var_os("SARKO_PROF").map(PathBuf::from);
    let prof = |phase: &str| prof_dir.as_ref().and_then(|d| blitz_arena::prof::Prof::start().map(|p| (p, d.join(format!("{name}-{phase}.txt")))));
    let done = |p: Option<(blitz_arena::prof::Prof, PathBuf)>| {
        if let Some((p, path)) = p {
            let _ = p.finish(&path);
        }
    };
    if std::env::var_os("SARKO_ARENA_STATS").is_some() {
        arena::stats::enable();
    }
    let (mut app, _statics) = boot(&profile);
    app.app.renderer = Some(Renderer::offscreen(Want::GpuNoReadback, W as u32, H as u32));
    let mut buf = vec![0u32; W * H];
    let mem0 = self_mem().0;
    let t0 = Instant::now();
    app.app.new_tab(&url);
    app.app.active = 0;
    let pr = prof("load");
    let d = firstload::drive(&mut app.app, 0, &mut buf, t0, Duration::from_secs(cap));
    done(pr);
    let t = &app.app.tabs[0].load.t;
    let (fcp, settled) = (t.first_paint_ms, t.last_resolve_ms);
    let mut v = json!({ "url": url, "loaded": d.loaded, "fcp_ms": fcp.map_or(Value::Null, r2), "settled_ms": r2(settled), "title": app.app.tabs[0].title.clone() });

    // Idle: the loop at 60 Hz with nothing happening but the page's own timers.
    let secs = 3.0;
    let pr = prof("idle");
    let (c0, ti) = (self_cpu(), Instant::now());
    let mut why = [0u32; 5];
    while ti.elapsed().as_secs_f64() < secs {
        let tick = Instant::now();
        why[turn(&mut app, &mut buf)] += 1;
        if let Some(rest) = Duration::from_millis(16).checked_sub(tick.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    v["idle_cpu_ms_per_s"] = r2((self_cpu() - c0) / ti.elapsed().as_secs_f64());
    done(pr);
    v["idle_frames_per_s"] = r2(why[1..].iter().sum::<u32>() as f64 / secs);
    v["idle_frames_why"] = json!({ "net": why[1], "input": why[2], "js": why[3], "anim": why[4] });
    v["animating"] = json!(running_animations(&app));
    let (private, _) = self_mem();
    v["private_mb"] = r2(private as f64 / MIB);
    v["private_delta_mb"] = r2((private as f64 - mem0 as f64) / MIB);
    v["arena_mb"] = r2(app.app.tabs[0].arena().map_or(0, |a| a.used()) as f64 / MIB);
    if std::env::var_os("SARKO_ARENA_STATS").is_some() {
        v["arena_stats"] = arena_stats(&app);
        v["heaps"] = heaps();
    }

    // Hover: the pointer jumps across a grid of spots; each move plus the frame it causes.
    let (vw, vh) = app.app.view();
    let (mut hov, mut ev, mut res, mut scene, mut pre) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let pr = prof("hover");
    for k in 0..40u32 {
        let (x, y) = ((k % 8) as f32 * vw as f32 / 8.0 + 37.0, (k / 8) as f32 * vh as f32 / 5.0 + 41.0);
        let t = Instant::now();
        // The animation clock step pointer_move starts with (restyle/relayout at frame time),
        // timed on its own.
        if let (Some(a), Some(r)) = (app.app.tabs[0].arena(), app.app.tabs[0].root()) {
            let id = app.app.tabs[0].id;
            a.enter(|| blitz_arena::anim::resolve(id, &mut r.doc));
        }
        pre.push(ms(t));
        app.app.pointer_move(x, y, Mods::default());
        ev.push(ms(t));
        if turn(&mut app, &mut buf) != 0 {
            let s = app.app.renderer.as_ref().expect("renderer").last;
            res.push(s.resolve);
            scene.push(s.scene);
        }
        hov.push(ms(t));
        std::thread::sleep(Duration::from_millis(8));
    }
    done(pr);
    v["hover_ms"] = r2(median(&hov));
    v["hover_p90_ms"] = r2(p90(&hov));
    // Where a hover goes: pointer_move (hit test, JS mouse events), then style + layout, paint walk.
    v["hover_split"] = json!({ "anim_resolve": r2(median(&pre)), "event": r2(median(&ev)), "resolve": r2(median(&res)), "scene": r2(median(&scene)), "painted": res.len() });

    // Scroll: 120 frames of 40 px (a fast wheel as browser.rs spreads it), bouncing at the ends.
    if let Some(root) = app.app.tabs[0].root() {
        root.scroll = 0.0;
    }
    scroll_frame(&mut app, &mut buf, 0.0);
    let mut dy = 40.0;
    let mut ts = Vec::new();
    let pr = prof("scroll");
    for _ in 0..120 {
        let before = app.app.tabs[0].root().map_or(0.0, |r| r.scroll);
        ts.push(scroll_frame(&mut app, &mut buf, dy).3);
        if app.app.tabs[0].root().is_some_and(|r| r.scroll == before) {
            dy = -dy;
        }
    }
    done(pr);
    v["scroll_ms"] = r2(median(&ts));
    v["scroll_p90_ms"] = r2(p90(&ts));
    v["scroll_jank_pct"] = r2(ts.iter().filter(|&&t| t > 16.7).count() as f64 * 100.0 / ts.len() as f64);
    println!("CHILD {v}");
    std::process::exit(0); // skip teardown of in-flight fetch threads
}

pub fn suite(cfg: &Cfg) -> Value {
    let runs = if cfg.quick { 1 } else { 3 };
    let mut rows = Vec::new();
    for (name, url) in sites() {
        eprintln!("bench: cmp {name}");
        let rs: Vec<Value> = (0..runs).map(|_| spawn_child(&["--child-cmp".into(), cfg.profile.display().to_string(), url.clone(), "20".into(), name.clone()]).0).collect();
        let mut row = firstload::merge(&rs);
        row["name"] = json!(name);
        rows.push(row);
    }
    json!({ "runs": runs, "viewport": [W, H - CHROME_H], "pages": rows })
}

pub fn markdown(s: &mut String, r: &Value) {
    let _ = writeln!(s, "## sarko vs Edge: sarko side (median of {} runs, fresh process each, GPU; Edge: scripts/perf/edge.mjs)\n", f(&r["runs"]));
    let _ = writeln!(s, "| site | fcp | settled | scroll med | p90 | jank % | hover med | p90 | idle CPU ms/s | idle frames/s | private MB (delta) | arena MB |\n|---|---|---|---|---|---|---|---|---|---|---|---|");
    for p in r["pages"].as_array().into_iter().flatten() {
        if let Some(e) = p.get("error") {
            let _ = writeln!(s, "| {} | {} |||||||||||", f(&p["name"]), f(e));
            continue;
        }
        let g = |k: &str| f(&p[k]);
        let _ = writeln!(
            s,
            "| {} | {} | {}{} | {} | {} | {} | {} | {} | {} | {} | {} ({}) | {} |",
            g("name"), g("fcp_ms"), g("settled_ms"), if p["loaded"] == false { " (cap)" } else { "" }, g("scroll_ms"), g("scroll_p90_ms"), g("scroll_jank_pct"),
            g("hover_ms"), g("hover_p90_ms"), g("idle_cpu_ms_per_s"), g("idle_frames_per_s"), g("private_mb"), g("private_delta_mb"), g("arena_mb")
        );
    }
    let _ = writeln!(s);
}

/// SARKO_ARENA_STATS=1 (tasks/caches.md, item 3): what the tab's arena holds after load. DOM
/// counts and struct sizes, attribute values (all / distinct bytes: what interning could
/// save), text bytes, the JS heap; arena used minus these is style, layout and the rest.
/// Committed bytes of the slot at `base` (slots are aligned to their size), all of it: [JIT code, data, all-zero data pages].
#[cfg(windows)]
fn committed_in(base: usize, len: usize) -> [usize; 3] {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery};
    let (mut at, mut out) = (base, [0usize; 3]);
    // The whole slot: the 2 GiB JIT reservation sits in the middle of it.
    while at < base + len {
        // SAFETY: VirtualQuery only reads the address-space layout.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(at as _, &mut m, std::mem::size_of_val(&m)) } == 0 {
            break;
        }
        let end = (m.BaseAddress as usize + m.RegionSize).min(base + len);
        if m.State == MEM_COMMIT {
            if m.Protect & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE) != 0 {
                out[0] += end - at;
            } else if m.Protect & (PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY) != 0 {
                out[1] += end - at;
                for page in (at..end).step_by(4096) {
                    // SAFETY: a committed readable page of this process.
                    out[2] += 4096 * unsafe { std::slice::from_raw_parts(page as *const u64, 512) }.iter().all(|&w| w == 0) as usize;
                }
            }
        }
        at = end;
    }
    out
}

#[cfg(not(windows))]
fn committed_in(_base: usize, _len: usize) -> [usize; 3] {
    [0; 3]
}

/// Every Windows heap of the process: MB in use, MB of free blocks, and the busy bytes by
/// block size (tasks/render-memory.md).
#[cfg(windows)]
fn heaps() -> Value {
    use windows_sys::Win32::System::Memory::{GetProcessHeaps, HeapLock, HeapUnlock, HeapWalk, PROCESS_HEAP_ENTRY};
    let mut handles = [std::ptr::null_mut(); 128];
    // SAFETY: at most `handles.len()` handles are written.
    let n = unsafe { GetProcessHeaps(handles.len() as u32, handles.as_mut_ptr()) } as usize;
    let mut out = Vec::new();
    for &h in &handles[..n.min(handles.len())] {
        // Fixed arrays: nothing may allocate while a heap is locked.
        let (mut busy, mut free, mut by) = (0usize, 0usize, [0usize; 6]);
        // SAFETY: the heap is locked for the walk; a zeroed entry starts it.
        unsafe {
            if HeapLock(h) == 0 {
                continue;
            }
            let mut e: PROCESS_HEAP_ENTRY = std::mem::zeroed();
            while HeapWalk(h, &mut e) != 0 {
                let size = e.cbData as usize;
                if e.wFlags & 4 != 0 {
                    busy += size; // PROCESS_HEAP_ENTRY_BUSY
                    by[[256, 4 << 10, 64 << 10, 1 << 20, 16 << 20].iter().position(|&l| size <= l).unwrap_or(5)] += size;
                } else if e.wFlags & 3 == 0 {
                    free += size; // neither a region nor an uncommitted range
                }
            }
            HeapUnlock(h);
        }
        let mb = |b: usize| (b as f64 / MIB * 10.0).round() / 10.0;
        if busy + free > 2 << 20 {
            out.push(json!({ "busy_mb": mb(busy), "free_mb": mb(free), "busy_by_256_4k_64k_1m_16m_more": by.map(mb) }));
        }
    }
    json!(out)
}

#[cfg(not(windows))]
fn heaps() -> Value {
    Value::Null
}

fn arena_stats(app: &Browser) -> Value {
    use blitz_dom::node::NodeData;
    let tab = &app.app.tabs[0];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return Value::Null };
    let [js_heap, chunks, unused_chunks, nursery] = if r.js.has_ctx() { a.enter(|| blitz_arena::js::gc_stats(r.js.ctx as *mut blitz_arena::js::Context)) } else { [0; 4] };
    let (live, free_small, free_large) = a.alloc_stats();
    // Stacks of the live large blocks, for scripts/perf/prof.py (weighted by 16 KiB).
    if let Some(d) = std::env::var_os("SARKO_PROF") {
        let _ = std::fs::write(std::path::Path::new(&d).join("large-blocks.txt"), a.large_samples());
    }
    let doc = &r.doc;
    let (mut nodes, mut elements, mut texts, mut attrs, mut attr_bytes, mut text_bytes, mut layout_data, mut inline_layouts) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut distinct: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut distinct_classes: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let (mut class_bytes, mut short_attr_bytes) = (0usize, 0usize);
    let mut stack = vec![doc.root_node().id];
    while let Some(id) = stack.pop() {
        let Some(n) = doc.get_node(id) else { continue };
        nodes += 1;
        stack.extend(n.children.iter().copied());
        match &n.data {
            NodeData::Element(e) | NodeData::AnonymousBlock(e) => {
                elements += 1;
                layout_data += e.layout_data.is_some() as usize;
                inline_layouts += e.inline_layout_data.is_some() as usize;
                for at in e.attrs() {
                    attrs += 1;
                    attr_bytes += at.value.len();
                    short_attr_bytes += if at.value.len() <= 64 { at.value.len() } else { 0 };
                    if &*at.name.local == "class" {
                        class_bytes += at.value.len();
                        distinct_classes.insert(&at.value);
                    }
                    distinct.insert(&at.value);
                }
            }
            NodeData::Text(t) => {
                texts += 1;
                text_bytes += t.content.len();
            }
            _ => {}
        }
    }
    let distinct_bytes: usize = distinct.iter().map(|s| s.len()).sum();
    let [committed_exec, committed_data, zero_data] = committed_in(a.root() as usize & !(blitz_arena::arena::SLOT_SIZE - 1), blitz_arena::arena::SLOT_SIZE);
    // Page spans SpiderMonkey reserved (GC chunks, nursery, ...): committed MB by span size.
    let mut spans = std::collections::BTreeMap::<usize, (usize, usize)>::new();
    for (at, size) in blitz_arena::js_sm::page_spans(a.slot()) {
        let c = committed_in(at, size);
        let e = spans.entry(size >> 10).or_default();
        *e = (e.0 + 1, e.1 + c[0] + c[1]);
    }
    json!({
        "spans": spans.iter().map(|(k, (n, b))| format!("{k}K x{n}: {} MB", b >> 20)).collect::<Vec<_>>().join(", "),
        "committed_exec_mb": r2(committed_exec as f64 / MIB), "committed_data_mb": r2(committed_data as f64 / MIB),
        "zero_pages_mb": r2(zero_data as f64 / MIB),
        "arena_mb": r2(a.used() as f64 / MIB), "js_heap_mb": r2(js_heap as f64 / MIB),
        "gc_chunks": chunks, "gc_unused_chunks": unused_chunks, "nursery_mb": r2(nursery as f64 / MIB),
        "allocs": a.class_counts().iter().map(|c| c.1).sum::<usize>(),
        "alloc_hdr_mb": r2(a.class_counts().iter().filter(|c| c.0 > 0).map(|c| c.1 * 16).sum::<usize>() as f64 / MIB),
        "alloc_classes": a.class_counts().iter().filter(|c| c.1 > 0).map(|c| format!("{}:{}", c.0, c.1)).collect::<Vec<_>>().join(" "),
        "live_mb": r2(live as f64 / MIB), "free_small_mb": r2(free_small as f64 / MIB), "free_large_mb": r2(free_large as f64 / MIB),
        "pages_mb": r2(a.used().saturating_sub(live + free_small + free_large) as f64 / MIB),
        "nodes": nodes, "elements": elements, "texts": texts,
        "size_node": std::mem::size_of::<blitz_dom::Node>(), "size_element_data": std::mem::size_of::<blitz_dom::node::ElementData>(),
        "size_layout_data": std::mem::size_of::<blitz_dom::node::LayoutData>(),
        "layout_data": layout_data, "inline_layouts": inline_layouts,
        "attrs": attrs, "attr_value_kb": r2(attr_bytes as f64 / 1024.0), "attr_value_distinct_kb": r2(distinct_bytes as f64 / 1024.0),
        "attr_value_short_kb": r2(short_attr_bytes as f64 / 1024.0), "class_kb": r2(class_bytes as f64 / 1024.0),
        "class_distinct": distinct_classes.len(), "text_kb": r2(text_bytes as f64 / 1024.0),
    })
}
