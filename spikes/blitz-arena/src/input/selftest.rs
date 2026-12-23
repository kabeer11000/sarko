//! Headless check: `browser --selftest --interaction`.

use super::bridge::ctx;
use super::clipboard::FAKE_CLIP;
use super::{MOVE_JS_INTERVAL, Mods, use_fake_clipboard};
use crate::engine::{App, CHROME_H};
use crate::js;
use blitz_dom::{BaseDocument, NodeId};
use cursor_icon::CursorIcon;
use std::time::{Duration, Instant};

pub fn selftest(app: &mut App) -> bool {
    use_fake_clipboard();
    let path = crate::tests_dir().join("interaction.html");
    let url = format!("file:///{}", path.display().to_string().replace('\\', "/"));
    app.new_tab(&url);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(10) && (app.tabs[0].doc_req.is_some() || app.tabs[0].root().is_none_or(|r| !r.js.has_ctx())) {
        app.pump_network();
        app.tick_js();
        std::thread::sleep(Duration::from_millis(10));
    }
    let w = app.w;
    let mut buf = vec![0u32; app.w * app.h];
    let mut render = |app: &mut App| {
        app.content_dirty = false;
        app.render_content(&mut buf);
        buf.clone()
    };
    let px = |b: &[u32], x: f32, y: f32| b[y as usize * w + x as usize] & 0xffffff;
    fn doc_of(app: &App) -> &BaseDocument {
        &app.tabs[0].root().unwrap().doc
    }
    fn id(app: &App, s: &str) -> NodeId {
        doc_of(app).get_element_by_id(s).unwrap()
    }
    // Window coordinates of an element's centre.
    fn at(app: &App, s: &str) -> (f32, f32) {
        let r = doc_of(app).get_client_bounding_rect(id(app, s)).unwrap();
        ((r.x + r.width / 2.0) as f32, (r.y + r.height / 2.0) as f32 + CHROME_H as f32)
    }
    fn log(app: &App) -> String {
        doc_of(app).get_node(id(app, "log")).unwrap().text_content()
    }
    fn value(app: &App, n: NodeId) -> String {
        let t = doc_of(app).get_node(n).and_then(|n| n.element_data()).and_then(|e| e.text_input_data());
        t.map(|t| t.editor.raw_text().to_string()).unwrap_or_default()
    }
    fn clip() -> Option<String> {
        FAKE_CLIP.lock().unwrap().clone()
    }
    fn eval(app: &App, src: &str) -> bool {
        let (a, r) = (app.tabs[0].arena().unwrap(), app.tabs[0].root().unwrap());
        a.enter(|| js::eval(ctx(r), src, "selftest"))
    }
    let mut fails = 0;
    let mut check = |name: &str, ok: bool, detail: String| {
        println!("  {} {name} {detail}", if ok { "PASS" } else { "FAIL" });
        if !ok {
            fails += 1;
        }
    };
    let none = Mods::default();

    let b = render(app);
    let (hx, hy) = at(app, "hov");
    check("initial colour", px(&b, hx, hy) == 0x0000ff, format!("{:06x}", px(&b, hx, hy)));
    app.pointer_move(hx, hy, none);
    let dirty = app.content_dirty;
    let b = render(app);
    check(":hover repaints", dirty && px(&b, hx, hy) == 0xff0000, format!("{:06x}", px(&b, hx, hy)));
    std::thread::sleep(MOVE_JS_INTERVAL);
    app.pointer_move(hx + 5.0, hy, none);
    check("no repaint while hover target unchanged", !app.content_dirty, String::new());
    check("mouseover/mouseenter to JS", log(app).contains("over,enter"), log(app));

    let (ax, ay) = at(app, "act");
    app.pointer_move(ax, ay, none);
    app.pointer_down(ax, ay, 0, none);
    let b = render(app);
    check(":active while pressed", px(&b, ax, ay) == 0xffff00, format!("{:06x}", px(&b, ax, ay)));
    app.pointer_up(ax, ay, 0, none);
    let b = render(app);
    check(":active cleared", px(&b, ax, ay) == 0x008000, format!("{:06x}", px(&b, ax, ay)));
    check("mousedown/pointerup/click (PointerEvent, which)", log(app).contains("leave,down0,pupmouse,clickP1"), log(app));
    let (sx, sy) = at(app, "sh");
    app.pointer_move(sx, sy, none);
    app.pointer_down(sx, sy, 0, none);
    app.pointer_up(sx, sy, 0, none);
    check("click on a control in a closed shadow root", log(app).contains("innersc,hostsh,changesc,") && !log(app).contains("leaked"), log(app));

    let (tx, ty) = at(app, "txt");
    app.pointer_move(tx, ty, none);
    app.pointer_down(tx, ty, 0, none);
    app.pointer_up(tx, ty, 0, none);
    let txt = id(app, "txt");
    check("click focuses input", app.focused() == Some(txt) && app.editable_focus(), format!("{:?}", app.focused()));
    let b = render(app);
    check(":focus style", px(&b, tx + 140.0, ty) == 0xffc8c8, format!("{:06x}", px(&b, tx + 140.0, ty)));
    check("cursor over input is text", app.cursor() == CursorIcon::Text, format!("{:?}", app.cursor()));
    app.text_input("hiz");
    check("typing, input events, JS preventDefault", log(app).contains("focus,input=h,input=hi,blockz"), log(app));
    app.key_down("Backspace", "Backspace", none);
    app.key_down("a", "KeyA", Mods { ctrl: true, ..none });
    app.key_down("c", "KeyC", Mods { ctrl: true, ..none });
    check("ctrl+A ctrl+C copies", clip().as_deref() == Some("h"), format!("{:?}", clip()));
    app.key_down("End", "End", none);
    app.key_down("v", "KeyV", Mods { ctrl: true, ..none });
    app.text_input("é");
    check("ctrl+V pastes, unicode typing", value(app, txt) == "hhé", value(app, txt));
    app.key_down("ArrowLeft", "ArrowLeft", Mods { shift: true, ..none });
    app.key_down("x", "KeyX", Mods { ctrl: true, ..none });
    check("shift+arrow selection, ctrl+X", value(app, txt) == "hh" && clip().as_deref() == Some("é"), value(app, txt));

    app.key_down("Tab", "Tab", none);
    let chk = id(app, "chk");
    check("Tab moves focus", app.focused() == Some(chk), format!("{:?}", app.focused()));
    check("blur + change on leaving edited input", log(app).contains("tab,blur,change"), log(app));
    app.text_input(" ");
    check("Space toggles focused checkbox", log(app).contains("chk=true"), log(app));
    app.key_down("Tab", "Tab", Mods { shift: true, ..none });
    check("Shift+Tab moves back", app.focused() == Some(txt), format!("{:?}", app.focused()));
    app.key_down("Enter", "Enter", none);
    let nav = app.take_navigation();
    check(
        "Enter submits form (GET)",
        nav.as_ref().is_some_and(|(_, u)| u == "https://example.invalid/search?q=hh&c=on"),
        format!("{nav:?}"),
    );

    let (lx, ly) = at(app, "lnk");
    app.pointer_move(lx - 80.0, ly, none);
    check("cursor: pointer on link", app.cursor() == CursorIcon::Pointer, format!("{:?}", app.cursor()));
    check("hover_link", app.hover_link().as_deref() == Some("https://example.invalid/page"), format!("{:?}", app.hover_link()));
    app.pointer_down(lx - 80.0, ly, 0, none);
    app.pointer_up(lx - 80.0, ly, 0, none);
    let nav = app.take_navigation();
    check("link click navigates", nav.as_ref().is_some_and(|(_, u)| u == "https://example.invalid/page"), format!("{nav:?}"));
    app.pointer_down(lx - 80.0, ly, 2, none);
    app.pointer_up(lx - 80.0, ly, 2, none);
    check("right click does not navigate", app.take_navigation().is_none(), String::new());

    let (bx, by) = at(app, "box");
    app.pointer_move(bx, by, none);
    app.wheel(bx, by, 0.0, 60.0);
    let boxy = doc_of(app).get_node(id(app, "box")).unwrap().scroll_offset().y;
    let page = app.tabs[0].root().unwrap().scroll;
    check("wheel scrolls overflow box, not page", boxy == 60.0 && page == 0.0, format!("box {boxy} page {page}"));
    app.pointer_move(hx, hy, none);
    app.wheel(hx, hy, 0.0, 100.0);
    let page = app.tabs[0].root().unwrap().scroll;
    check("wheel scrolls page", page == 100.0, format!("page {page}"));
    let (_, sy) = at(app, "sel");
    app.pointer_move(30.0, sy, none);
    let hovered = doc_of(app).get_hover_node_id();
    check("hit testing uses page coordinates after scroll", hovered == Some(id(app, "sel")), format!("{hovered:?}"));
    let (sx0, sy0) = (8.0, sy);
    app.pointer_move(sx0, sy0, none);
    app.pointer_down(sx0, sy0, 0, none);
    app.pointer_move(sx0 + 60.0, sy0, none);
    app.pointer_move(sx0 + 120.0, sy0, none);
    app.pointer_up(sx0 + 120.0, sy0, 0, none);
    let sel = doc_of(app).get_selected_text().unwrap_or_default();
    check("drag selects page text", !sel.trim().is_empty(), format!("{sel:?}"));
    app.key_down("c", "KeyC", Mods { ctrl: true, ..none });
    check("ctrl+C copies page selection", clip().as_deref() == Some(sel.as_str()), String::new());

    eval(app, "document.getElementById('txt').focus()");
    app.tick_input();
    let tag = |app: &App| app.focused().and_then(|n| doc_of(app).get_node(n)).and_then(|n| n.element_data()).map(|e| e.name.local.to_string());
    check("JS el.focus()", app.focused() == Some(txt), format!("{:?} {:?}", app.focused(), tag(app)));
    let active = eval(app, "if (document.activeElement.id !== 'txt' || document.getElementById('txt').value !== 'hh') throw new Error('active/value')");
    check("document.activeElement and live .value", active, String::new());
    eval(app, "document.activeElement.blur()");
    app.tick_input();
    check("JS el.blur()", app.focused().is_none(), format!("{:?} {:?}", app.focused(), tag(app)));

    // Pointer capture: after setPointerCapture on pointerdown, moves far outside the element
    // still reach it, with gotpointercapture / lostpointercapture (dragging on panes.kabeers).
    eval(app, "window.__cap = []; const ca = document.getElementById('act'); ca.addEventListener('pointerdown', (e) => { ca.setPointerCapture(e.pointerId); __cap.push('down:' + e.pointerId + ':' + ca.hasPointerCapture(e.pointerId)); }); ca.addEventListener('gotpointercapture', () => __cap.push('got')); ca.addEventListener('pointermove', () => __cap.push('move')); ca.addEventListener('lostpointercapture', () => __cap.push('lost'));");
    let (ax, ay) = at(app, "act");
    app.pointer_move(ax, ay, none);
    app.pointer_down(ax, ay, 0, none);
    app.tick_js();
    std::thread::sleep(MOVE_JS_INTERVAL);
    app.pointer_move(ax + 300.0, ay + 150.0, none);
    app.tick_js();
    app.pointer_up(ax + 300.0, ay + 150.0, 0, none);
    app.tick_js();
    app.pointer_move(ax + 310.0, ay + 150.0, none);
    app.tick_js();
    let cap = eval(app, "if (!(__cap.includes('down:1:true') && __cap.includes('got') && __cap.includes('move') && __cap.includes('lost'))) throw new Error(JSON.stringify(__cap))");
    check("pointer capture retargets moves outside the element", cap, String::new());

    // contenteditable (src/editing): a click puts the caret, keys run editing commands with
    // beforeinput/input, the caret is painted.
    eval(app, "const ce = document.createElement('div'); ce.id = 'ce'; ce.contentEditable = 'true'; ce.style.cssText = 'position:fixed;top:300px;left:10px;width:300px;font-size:20px'; ce.textContent = 'hello'; document.body.appendChild(ce); window.__ie = []; ce.addEventListener('beforeinput', (e) => __ie.push('b:' + e.inputType)); ce.addEventListener('input', (e) => __ie.push(e.inputType + ':' + e.data));");
    render(app);
    let r = doc_of(app).get_client_bounding_rect(id(app, "ce")).unwrap();
    let (cx, cy) = ((r.x + r.width - 5.0) as f32, (r.y + r.height / 2.0) as f32 + CHROME_H as f32);
    app.pointer_move(cx, cy, none);
    app.pointer_down(cx, cy, 0, none);
    app.pointer_up(cx, cy, 0, none);
    app.tick_input();
    check("click focuses the editing host", app.focused() == Some(id(app, "ce")), format!("{:?}", app.focused()));
    let caret = doc_of(app).caret;
    check("caret painted in the editing host", caret.is_some(), format!("{caret:?}"));
    app.text_input("X");
    app.key_down("Backspace", "Backspace", none);
    app.text_input("!");
    app.key_down("Enter", "Enter", none);
    app.text_input("w");
    let html = doc_of(app).get_node(id(app, "ce")).map(|n| n.outer_html()).unwrap_or_default();
    check("typing, Backspace and Enter edit the host", html.contains("hello!") && html.contains("<div>w</div>"), html.clone());
    let ev = eval(app, "if (__ie.join() !== 'b:insertText,insertText:X,b:deleteContentBackward,deleteContentBackward:null,b:insertText,insertText:!,b:insertParagraph,insertParagraph:null,b:insertText,insertText:w') throw new Error(__ie.join())");
    check("beforeinput/input with inputType", ev, String::new());
    eval(app, "document.getElementById('ce').addEventListener('beforeinput', (e) => e.preventDefault())");
    app.text_input("Z");
    let html2 = doc_of(app).get_node(id(app, "ce")).map(|n| n.outer_html()).unwrap_or_default();
    check("cancelled beforeinput leaves the host unchanged", html2 == html, html2);
    println!("interaction: {} failed", fails);
    fails == 0
}
