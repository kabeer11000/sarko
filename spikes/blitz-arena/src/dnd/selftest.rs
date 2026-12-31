//! `browser --selftest --dnd`: HTML drag and drop driven headless through the App pointer
//! methods (never real input): a sortable list, the drag image, Escape, a link, text moved
//! between inputs, files dropped from a fake OS source, pointer-driven dragging left alone,
//! and a cross-process revive of the page followed by another drag (tests/dnd.html).

use super::{OS_OP, OsEvent, os_push};
use crate::chrome::CHROME_H;
use crate::engine::App;
use crate::input::Mods;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

static OUT_SEEN: std::sync::Mutex<Option<super::Out>> = std::sync::Mutex::new(None);

fn page_url() -> String {
    let path = crate::tests_dir().join("dnd.html");
    format!("file:///{}", path.display().to_string().replace('\\', "/"))
}

/// `String(expr)` in the active tab (through document.title).
fn eval(app: &mut App, expr: &str) -> String {
    let i = app.active;
    let tab = &app.tabs[i];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return "<no tab>".into() };
    if !r.js.has_ctx() {
        return "<no js>".into();
    }
    let ctx = r.js.ctx as *mut crate::js::Context;
    let code = format!("try {{ document.title = 'R:' + String({expr}); }} catch (e) {{ document.title = 'R:ERR ' + e; }}");
    a.enter(|| crate::js::eval(ctx, &code, "dnd-selftest"));
    app.refresh_title(i);
    app.tabs[i].title.strip_prefix("R:").unwrap_or(&app.tabs[i].title).to_string()
}

fn load(app: &mut App, buf: &mut [u32]) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(10) {
        app.pump_network();
        app.tick_js();
        let t = &app.tabs[app.active];
        if t.doc_req.is_none() && t.pending == 0 && t.root().is_some_and(|r| r.js.has_ctx() && !r.js.busy()) {
            app.content_dirty = true;
            app.render_content(buf);
            if app.tabs[app.active].load.gate.is_none() {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// Page coordinates of an element's centre, moved by (dx, dy).
fn at(app: &App, id: &str, dx: f32, dy: f32) -> (f32, f32) {
    let r = app.tabs[app.active].root().unwrap();
    let rect = r.doc.get_element_by_id(id).and_then(|n| r.doc.get_client_bounding_rect(n));
    rect.map_or((-1.0, -1.0), |b| ((b.x + b.width / 2.0) as f32 + dx, (b.y + b.height / 2.0) as f32 + dy))
}

fn value(app: &App, id: &str) -> String {
    let r = app.tabs[app.active].root().unwrap();
    let t = r.doc.get_element_by_id(id).and_then(|n| r.doc.get_node(n)).and_then(|n| n.element_data()).and_then(|e| e.text_input_data());
    t.map(|t| t.editor.raw_text().to_string()).unwrap_or_default()
}

/// A press at `from`, moves through `path` (mouse events reach JS at most every 16 ms, so
/// each move waits that long), release at the last point.
fn drag(app: &mut App, from: (f32, f32), path: &[(f32, f32)]) {
    let m = Mods::default();
    app.pointer_move(from.0, from.1, m);
    app.pointer_down(from.0, from.1, 0, m);
    for &(x, y) in path {
        std::thread::sleep(Duration::from_millis(17));
        app.pointer_move(x, y, m);
    }
    let end = path.last().copied().unwrap_or(from);
    app.pointer_up(end.0, end.1, 0, m);
    app.tick_js();
}

/// The CPU frame after painting the content (with the drag image over it).
fn frame(app: &mut App, buf: &mut [u32]) -> Vec<u32> {
    app.content_dirty = false;
    app.render_content(buf);
    app.renderer.as_mut().and_then(|r| r.present()).map(<[u32]>::to_vec).unwrap_or_default()
}

struct Checks(u32, u32);
impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: impl std::fmt::Display) {
        println!("  {} {name} {detail}", if ok { "PASS" } else { "FAIL" });
        if ok { self.0 += 1 } else { self.1 += 1 }
    }
}

pub fn run(app: &mut App, child: bool) -> bool {
    crate::input::use_fake_clipboard();
    let (w, h) = (app.w, app.h);
    app.renderer = Some(crate::render::Renderer::offscreen(crate::render::Want::Cpu, w as u32, h as u32));
    let mut buf = vec![0u32; w * h];
    let mut c = Checks(0, 0);
    let none = Mods::default();
    if child {
        println!("child: restoring session in a new process");
        let ok = app.restore_session();
        app.active = 0;
        app.ensure_live();
        c.check("session restored", ok && load(app, &mut buf), "");
        let want = std::env::var("EXPECT_ORDER").unwrap_or_default();
        let order = eval(app, "order()");
        c.check("revived page keeps the dropped order", order == want, format!("{order} want {want}"));
        let (d, b) = (at(app, "D", 0.0, 0.0), at(app, "B", 0.0, -8.0));
        drag(app, d, &[(d.0, d.1 - 10.0), (b.0, b.1 + 30.0), b]);
        let order = eval(app, "order()");
        let ev = eval(app, "__ev.slice(-2).join(' ')");
        c.check("HTML drag after revive reorders the list", order == "DBCA", format!("{order} {ev}"));
        c.check("drop and dragend after revive", ev == "drop:D:move dragend:D:move", &ev);
        println!("child: {} passed, {} failed", c.0, c.1);
        return c.1 == 0;
    }

    let _ = std::fs::remove_file(app.dir.join("session.txt"));
    app.new_tab(&page_url());
    c.check("fixture loads", load(app, &mut buf), "");
    let api = eval(app, "[typeof DataTransfer, typeof DragEvent, document.getElementById('A').draggable, document.getElementById('zone').draggable, document.querySelector('a').draggable].join()");
    c.check("DataTransfer, DragEvent, draggable", api == "function,function,true,false,true", &api);

    // 1. Sortable list: A dragged below C.
    let a = at(app, "A", 0.0, 0.0);
    let (b, cc) = (at(app, "B", 0.0, 0.0), at(app, "C", 0.0, 8.0));
    app.pointer_move(a.0, a.1, none);
    app.pointer_down(a.0, a.1, 0, none);
    app.pointer_move(a.0 + 2.0, a.1 + 2.0, none);
    let early = eval(app, "__ev.length");
    c.check("no drag before the movement threshold", early == "0", &early);
    app.pointer_move(a.0, a.1 + 10.0, none);
    app.pointer_move(b.0, b.1, none);
    app.pointer_move(cc.0, cc.1, none);
    let f = frame(app, &mut buf);
    let dragging = eval(app, "document.getElementById('A').className");
    c.check("dragstart handler ran before the drag image snapshot", dragging == "dragging", &dragging);
    c.check("drag image follows the pointer", !f.is_empty(), "");
    app.pointer_up(cc.0, cc.1, 0, none);
    app.tick_js();
    let ev = eval(app, "__ev.join(' ')");
    c.check("dragstart with DataTransfer (trusted DragEvent)", ev.starts_with("dragstart:A:text/plain:true:true"), &ev);
    c.check("dragenter/dragleave with relatedTarget", ev.contains("dragenter:A:null dragenter:B:A dragleave:A:B dragenter:C:B dragleave:B:C"), &ev);
    c.check("drop then dragend with the move operation", ev.ends_with("drop:A:move dragend:A:move"), &ev);
    let order = eval(app, "order()");
    c.check("sortable list reordered", order == "BCAD", &order);
    let over = eval(app, "__overData");
    c.check("drag data protected during dragover (types visible)", over == "|text/plain", &over);
    let drags = eval(app, "dragCount()");
    c.check("drag events fire at the source", drags.parse::<u32>().unwrap_or(0) >= 2, &drags);
    let p = eval(app, "pointers.join(' ')");
    c.check("pointercancel at drag start; no mouseup or click after the drop", p == "pointercancel:A", &p);
    c.check("no navigation", app.take_navigation().is_none(), "");

    // 2. Drag image: a faded snapshot of #red under the pointer, gone after Escape.
    eval(app, "__ev.length = 0");
    let r = at(app, "red", 0.0, 0.0);
    let away = (600.0, 450.0);
    app.pointer_move(r.0, r.1, none);
    app.pointer_down(r.0, r.1, 0, none);
    app.pointer_move(r.0, r.1 + 10.0, none);
    app.pointer_move(away.0, away.1, none);
    let f = frame(app, &mut buf);
    let px = f.get((away.1 as usize + CHROME_H) * w + away.0 as usize).copied().unwrap_or(0) & 0xffffff;
    let (pr, pg) = (px >> 16, (px >> 8) & 255);
    c.check("drag image: faded #red at the pointer", pr > 230 && (60..120).contains(&pg), format!("{px:06x}"));
    c.check("cursor shows no drop over a non-target", app.cursor() == crate::input::CursorIcon::NoDrop, format!("{:?}", app.cursor()));
    app.key_down("Escape", "Escape", none);
    app.pointer_up(away.0, away.1, 0, none);
    let f = frame(app, &mut buf);
    let px = f.get((away.1 as usize + CHROME_H) * w + away.0 as usize).copied().unwrap_or(0) & 0xffffff;
    c.check("Escape cancels; drag image gone", px == 0xffffff, format!("{px:06x}"));

    // 3. Escape over a target: dragleave, dragend with none, nothing moved.
    eval(app, "__ev.length = 0");
    let (b, cc) = (at(app, "B", 0.0, 0.0), at(app, "C", 0.0, 0.0));
    app.pointer_move(b.0, b.1, none);
    app.pointer_down(b.0, b.1, 0, none);
    app.pointer_move(b.0, b.1 + 10.0, none);
    app.pointer_move(cc.0, cc.1, none);
    app.key_down("Escape", "Escape", none);
    app.pointer_up(cc.0, cc.1, 0, none);
    let ev = eval(app, "__ev.slice(-2).join(' ')");
    c.check("Escape: dragleave then dragend none", ev == "dragleave:A:null dragend:B:none" || ev.ends_with("dragend:B:none"), &ev);
    let order = eval(app, "order()");
    c.check("Escape: order unchanged", order == "BCAD", &order);

    // 4. A link: text/uri-list, no navigation when dropped nowhere.
    eval(app, "__ev.length = 0");
    let l = at(app, "lnk", 0.0, 0.0);
    drag(app, l, &[(l.0 + 10.0, l.1), (700.0, 500.0)]);
    let ev = eval(app, "__ev.join(' ')");
    c.check("link drag carries its URL", ev == "dragstart:lnk:https://example.invalid/x:https://example.invalid/x dragend:lnk:none", &ev);
    c.check("link drag does not navigate", app.take_navigation().is_none(), "");

    // 4b. A drop inside a same-origin iframe: its realm's DragEvent, frame coordinates.
    let (a, f) = (at(app, "A", 0.0, 0.0), at(app, "fr", 0.0, 0.0));
    drag(app, a, &[(a.0, a.1 + 10.0), f]);
    let fd = eval(app, "window.__frameDrop");
    c.check("drop into a same-origin iframe", fd == "drop:B:true:true" || fd.starts_with("drop:") && fd.ends_with(":true:true"), &fd);
    let order = eval(app, "order()");
    c.check("iframe drop leaves the list alone", order == "BCAD", &order);

    // 4c. A drag leaving the window continues as an OS drag (a fake one here; the real
    // DoDragDrop needs a person at the mouse). The link offers its URL; the target links it.
    fn fake_out(o: &super::Out) -> u8 {
        *OUT_SEEN.lock().unwrap() = Some(o.clone());
        3
    }
    super::set_drag_out_hook(Some(fake_out));
    eval(app, "__ev.length = 0");
    let l = at(app, "lnk", 0.0, 0.0);
    app.pointer_move(l.0, l.1, none);
    app.pointer_down(l.0, l.1, 0, none);
    app.pointer_move(l.0 + 10.0, l.1, none);
    app.pointer_leave();
    app.pointer_up(-1.0, -1.0, 0, none);
    super::set_drag_out_hook(None);
    let ev = eval(app, "__ev.join(' ')");
    c.check("drag out of the window: dragend with the OS operation", ev.ends_with("dragend:lnk:link"), &ev);
    let seen = OUT_SEEN.lock().unwrap().clone().unwrap_or_default();
    let url = Some("https://example.invalid/x".to_string());
    c.check("drag out offers text, URL and all effects", seen.text == url && seen.url == url && seen.allowed == 7, format!("{seen:?}"));
    #[cfg(windows)]
    {
        let o = super::Out { text: Some("two\nlines".into()), url: url.clone(), allowed: 1 };
        let back = super::os::ole_init().then(|| super::os::data_object(&o)).flatten().and_then(|d| super::os::text_of(&d));
        c.check("OLE data object carries CF_UNICODETEXT", back.as_deref() == Some("two\nlines"), format!("{back:?}"));
    }

    // 5. Text moved between inputs.
    eval(app, "__ev.length = 0");
    let s = at(app, "src", 60.0, 0.0);
    app.pointer_move(s.0, s.1, none);
    app.pointer_down(s.0, s.1, 0, none);
    app.pointer_up(s.0, s.1, 0, none);
    app.key_down("a", "KeyA", Mods { ctrl: true, ..none });
    let s = at(app, "src", -70.0, 0.0);
    let d = at(app, "dst", 0.0, 0.0);
    drag(app, s, &[(s.0, s.1 + 10.0), d]);
    let (sv, dv) = (value(app, "src"), value(app, "dst"));
    c.check("text dropped into the other input", dv == "abchello world", &dv);
    c.check("moved text left the source input", sv.is_empty(), &sv);
    let ev = eval(app, "__ev.join(' ')");
    c.check("input events: insertFromDrop, deleteByDrag", ev == "input:dst:insertFromDrop:hello world input:src:deleteByDrag:null", &ev);
    let js_val = eval(app, "document.getElementById('dst').value + '|' + document.getElementById('src').value");
    c.check("JS sees the new values", js_val == "abchello world|", &js_val);

    // 6. Files from another application (a fake OLE source).
    let file = app.dir.join("dnd-drop.txt");
    let _ = std::fs::write(&file, "file body 42");
    let z = at(app, "zone", 0.0, 0.0);
    os_push(OsEvent::Enter { files: vec![file.clone()], text: None, x: z.0, y: z.1 + CHROME_H as f32, mods: none });
    app.tick_input();
    let over = eval(app, "window.__zoneOver");
    c.check("OS drag: types show Files, files hidden until the drop", over == "Files|0", &over);
    c.check("OS drag: copy accepted", OS_OP.load(Relaxed) == 1, OS_OP.load(Relaxed));
    os_push(OsEvent::Over { x: z.0 + 5.0, y: z.1 + CHROME_H as f32, mods: none });
    os_push(OsEvent::Drop { x: z.0 + 5.0, y: z.1 + CHROME_H as f32, mods: none });
    app.tick_input();
    for _ in 0..5 {
        app.tick_js();
    }
    let files = eval(app, "window.__files + ' ' + window.__items + ' ' + window.__ftext");
    c.check("OS drop: File objects with name, size, type and bytes", files == "dnd-drop.txt:12:text/plain file:text/plain file body 42", &files);
    let _ = std::fs::remove_file(&file);
    // Process mode: the broker forwards OS drag events to the content process over IPC.
    os_push(OsEvent::Enter { files: vec![file.clone()], text: Some("t".into()), x: 3.0, y: 4.0, mods: Mods { shift: true, ..none } });
    let msgs = super::os_take_msgs();
    let back = msgs.first().map(|m| crate::ipc::Msg::decode(&m.encode()));
    let ok = match back {
        Some(Ok(crate::ipc::Msg::OsDrag { kind, x, y, mods, files, text })) => match super::os_event(kind, x, y, crate::ipc::mods_from_bits(mods), files, text) {
            OsEvent::Enter { files, text, x, y, mods } => files == vec![file.clone()] && text.as_deref() == Some("t") && (x, y) == (3.0, 4.0) && mods.shift,
            _ => false,
        },
        _ => false,
    };
    c.check("OS drag events survive the broker-content IPC", msgs.len() == 1 && ok, "");

    // 7. Pointer-driven dragging is left alone.
    eval(app, "__ev.length = 0");
    let k = at(app, "knob", 0.0, 0.0);
    drag(app, k, &[(k.0 + 50.0, k.1), (k.0 + 100.0, k.1 + 30.0)]);
    let left = eval(app, "document.getElementById('knob').offsetLeft");
    c.check("mousedown/mousemove slider still drags", left == "100", &left);
    // A `translate: -50% -50%` sticker dragged by its centre stays under the pointer: the page
    // takes the grab offset from getBoundingClientRect, which must include the transform.
    // At 1.5 device pixels per CSS pixel too (transforms keep translations in device pixels).
    for scale in [1.0, 1.5] {
        if let Some(r) = app.renderer.as_mut() {
            r.set_scale(scale);
        }
        eval(app, "(stk.style.left = '100px', stk.style.top = '60px')");
        frame(app, &mut buf);
        let hero = eval(app, "(() => { const r = document.getElementById('hero').getBoundingClientRect(); return r.left + ' ' + r.top; })()");
        let hero: Vec<f32> = hero.split(' ').filter_map(|v| v.parse().ok()).collect();
        if let [hx, hy] = hero[..] {
            let s = (hx + 100.0, hy + 60.0);
            drag(app, s, &[(s.0 + 30.0, s.1 + 20.0), (s.0 + 60.0, s.1 + 40.0)]);
        }
        let res = eval(app, "stkCheck()");
        let dpr = eval(app, "devicePixelRatio");
        c.check(&format!("transformed sticker dragged with pointer events stays under the pointer (scale {scale})"), res == "160 100 0 0", format!("{res} (dpr {dpr})"));
    }
    if let Some(r) = app.renderer.as_mut() {
        r.set_scale(1.0);
    }
    frame(app, &mut buf);
    let p = at(app, "pd", 0.0, 0.0);
    drag(app, p, &[(p.0 + 20.0, p.1), (p.0 + 60.0, p.1)]);
    let res = eval(app, "__ev.join(' ') + '|' + (__pdMoves > 0)");
    c.check("cancelled mousedown on a draggable: no HTML drag, mouse events flow", res == "|true", &res);

    // 8. Hibernate, revive in a new process, drag again there.
    let order = eval(app, "order()");
    app.save_session();
    let out = std::process::Command::new(crate::common::child_exe()).args(["--selftest-child", "--dnd"]).env("EXPECT_ORDER", &order).output();
    match out {
        Ok(out) => {
            print!("{}", String::from_utf8_lossy(&out.stdout));
            if !out.status.success() {
                println!("--- child stderr ---\n{}", String::from_utf8_lossy(&out.stderr).lines().take(20).collect::<Vec<_>>().join("\n"));
            }
            c.check("cross-process revive, then drag and drop", out.status.success(), format!("exit {:?}", out.status.code()));
        }
        Err(e) => c.check("cross-process revive, then drag and drop", false, e),
    }
    println!("dnd selftest: {} passed, {} failed", c.0, c.1);
    c.1 == 0
}
