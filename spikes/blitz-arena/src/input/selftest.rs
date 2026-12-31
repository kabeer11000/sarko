//! Headless check: `browser --selftest --interaction`.

use super::bridge::ctx;
use super::clipboard::FAKE_CLIP;
use super::{MOVE_JS_INTERVAL, Mods, use_fake_clipboard};
use crate::chrome::CHROME_H;
use crate::engine::App;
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
    let px = |b: &[u32], x: f32, y: f32| b[(y as usize + CHROME_H) * w + x as usize] & 0xffffff;
    fn doc_of(app: &App) -> &BaseDocument {
        &app.tabs[0].root().unwrap().doc
    }
    fn id(app: &App, s: &str) -> NodeId {
        doc_of(app).get_element_by_id(s).unwrap()
    }
    // Page coordinates of an element's centre.
    fn at(app: &App, s: &str) -> (f32, f32) {
        let r = doc_of(app).get_client_bounding_rect(id(app, s)).unwrap();
        ((r.x + r.width / 2.0) as f32, (r.y + r.height / 2.0) as f32)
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
    eval(app, "globalThis.wh = []; document.addEventListener('mousewheel', (e) => wh.push(e.type, e.wheelDelta, e.which), { passive: true });");
    app.wheel(hx, hy, 0.0, 100.0);
    check("a mousewheel listener gets the turn (type, wheelDelta)", eval(app, "if (wh.join() !== 'mousewheel,-120,1') throw new Error('mousewheel: ' + wh)"), String::new());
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
    let (cx, cy) = ((r.x + r.width - 5.0) as f32, (r.y + r.height / 2.0) as f32);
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
    // Rich text editors live in iframes: keys must edit a frame's contenteditable body.
    eval(app, "const f = document.createElement('iframe'); f.id = 'fr'; f.style.cssText = 'position:fixed;top:350px;left:10px;width:300px;height:100px;border:0'; f.srcdoc = '<body contenteditable style=\\'margin:0;height:100px\\'></body>'; document.body.appendChild(f);");
    for _ in 0..20 {
        app.tick_js();
        render(app);
    }
    let r = doc_of(app).get_client_bounding_rect(id(app, "fr")).unwrap();
    app.pointer_down(r.x as f32 + 20.0, r.y as f32 + 20.0, 0, none);
    app.pointer_up(r.x as f32 + 20.0, r.y as f32 + 20.0, 0, none);
    app.tick_input();
    app.text_input("ab");
    app.key_down("Enter", "Enter", none);
    app.text_input("c");
    let got = eval(app, "const frameHtml = document.getElementById('fr').contentDocument.body.innerHTML; if (frameHtml !== 'ab<div>c</div>' && frameHtml !== '<div>ab</div><div>c</div>') { const d = document.getElementById('fr').contentDocument, s = d.getSelection(); throw new Error(JSON.stringify([frameHtml, document.activeElement.id, d.activeElement && d.activeElement.tagName, s.rangeCount, s.anchorNode && s.anchorNode.nodeName, d.body.isContentEditable])) }");
    check("typing and Enter edit a contenteditable iframe", got, String::new());
    fails += site_shortcuts(app);
    fails += javascript_links(app);
    println!("interaction: {} failed", fails);
    fails == 0
}

/// Site keyboard shortcuts (tasks/typing.md): a window keydown handler with Instagram's
/// editable-target test (Comet's createKeyCommandWrapper: instanceof checks, isContentEditable)
/// must leave typing in fields alone and still see keys typed at the page. Also the KeyboardEvent
/// fields shortcut matchers read (code, shiftKey, keyCode/which/charCode, keypress), against
/// Chromium/Edge, and document.activeElement following the real focus.
fn site_shortcuts(app: &mut App) -> i32 {
    let ctx_eval = |app: &App, src: &str| {
        let (a, r) = (app.tabs[0].arena().unwrap(), app.tabs[0].root().unwrap());
        a.enter(|| js::eval(ctx(r), src, "selftest"))
    };
    let text = |app: &App, s: &str| {
        let doc = &app.tabs[0].root().unwrap().doc;
        doc.get_element_by_id(s).and_then(|n| doc.get_node(n)).map(|n| n.text_content()).unwrap_or_default()
    };
    let click = |app: &mut App, s: &str| {
        let doc = &app.tabs[0].root().unwrap().doc;
        let r = doc.get_client_bounding_rect(doc.get_element_by_id(s).unwrap()).unwrap();
        let (x, y) = ((r.x + 20.0) as f32, (r.y + r.height / 2.0) as f32);
        app.pointer_move(x, y, Mods::default());
        app.pointer_down(x, y, 0, Mods::default());
        app.pointer_up(x, y, 0, Mods::default());
        app.tick_input();
    };
    let mut fails = 0;
    let mut check = |name: &str, ok: bool, detail: String| {
        println!("  {} {name} {detail}", if ok { "PASS" } else { "FAIL" });
        fails += !ok as i32;
    };
    ctx_eval(app, r#"{ document.activeElement.blur(); window.__sc = []; window.__kf = []; window.__sct = '';
const editable = (e) => e instanceof HTMLInputElement ? e.type !== 'hidden' && e.type !== 'file' && !e.disabled : e instanceof HTMLSelectElement || e instanceof HTMLTextAreaElement ? !e.disabled : e instanceof HTMLElement && e.isContentEditable;
window.addEventListener('keydown', (e) => { if (e.key.length === 1 && !e.ctrlKey && !editable(e.target)) { e.preventDefault(); __sc.push(e.key); __sct = e.target.localName + '#' + e.target.id; } __kf.push([e.type, e.key, e.code, e.shiftKey, e.keyCode, e.which, e.charCode, e.target === document.activeElement].join('/')); });
window.addEventListener('keypress', (e) => __kf.push([e.type, e.key, e.code, e.keyCode, e.which, e.charCode].join('/')));
const dm = document.createElement('div'); dm.id = 'dm'; dm.setAttribute('contenteditable', 'true'); dm.setAttribute('role', 'textbox'); dm.style.cssText = 'position:fixed;top:360px;left:10px;width:300px;height:30px;font-size:20px'; dm.innerHTML = '<p><span id=dms>x</span></p>'; document.body.appendChild(dm);
const q = document.createElement('input'); q.id = 'q'; q.style.cssText = 'position:fixed;top:400px;left:10px;width:300px;height:30px'; document.body.appendChild(q); }"#);
    let mut buf = vec![0u32; app.w * app.h];
    app.render_content(&mut buf); // lay out the new elements for hit testing
    click(app, "dm");
    app.text_input("jk");
    let ok = ctx_eval(app, "if (__sc.length) throw new Error(__sc.join() + ' at ' + __sct + ', active ' + document.activeElement.id); __sc.length = 0");
    check("site shortcut handler ignores typing in contenteditable", ok && text(app, "dm").contains("jk"), text(app, "dm"));
    let ok = ctx_eval(app, "const s = document.getElementById('dms'); if (!(s.isContentEditable && document.getElementById('dm').contentEditable === 'true' && s.contentEditable === 'inherit' && !document.body.isContentEditable)) throw new Error()");
    check("isContentEditable / contentEditable", ok, String::new());
    click(app, "q");
    ctx_eval(app, "__kf.length = 0");
    app.text_input("aA!");
    let ok = ctx_eval(app, "if (__sc.length || document.getElementById('q').value !== 'aA!') throw new Error(__sc.join()); __sc.length = 0");
    check("site shortcut handler ignores typing in an input", ok, String::new());
    // Chromium/Edge on a US layout, typing "aA!" (tasks/typing.md).
    let want = "keydown/a/KeyA/false/65/65/0/true,keypress/a/KeyA/97/97/97,keydown/A/KeyA/true/65/65/0/true,keypress/A/KeyA/65/65/65,keydown/!/Digit1/true/49/49/0/true,keypress/!/Digit1/33/33/33";
    let ok = ctx_eval(app, &format!("if (__kf.join() !== '{want}') throw new Error(__kf.join())"));
    check("KeyboardEvent code/shiftKey/keyCode/charCode, keypress", ok, String::new());
    let ok = ctx_eval(app, "{ const q = document.getElementById('q'); if (document.activeElement !== q) throw new Error('focus'); q.remove(); if (document.activeElement !== document.body) throw new Error('fixup') }");
    check("activeElement follows the focus (removed focused node -> body)", ok, String::new());
    app.text_input("j");
    let ok = ctx_eval(app, "if (__sc.join() !== 'j') throw new Error(__sc.join())");
    check("site shortcut still sees keys typed at the page", ok, String::new());
    fails
}

/// HTML: following a javascript: link runs its script in the page and does not navigate;
/// target=_blank javascript:void(0) opens no tab.
fn javascript_links(app: &mut App) -> i32 {
    let ctx_eval = |app: &App, src: &str| {
        let (a, r) = (app.tabs[0].arena().unwrap(), app.tabs[0].root().unwrap());
        a.enter(|| js::eval(ctx(r), src, "selftest"))
    };
    ctx_eval(app, r#"{ window.__jsl = 0; for (const [id, href, top, blank] of [['jl1', "javascript:window.__jsl%20+=%201;void(0)", 440, false], ['jl2', 'JavaScript:void(0)', 480, true]]) {
const a = document.createElement('a'); a.id = id; a.href = href; if (blank) a.target = '_blank'; a.textContent = id; a.style.cssText = 'position:fixed;left:10px;width:200px;height:30px;display:block;top:' + top + 'px'; document.body.appendChild(a); } }"#);
    let mut buf = vec![0u32; app.w * app.h];
    app.render_content(&mut buf);
    let url = app.tabs[0].url().to_string();
    let tabs = app.tabs.len();
    for id in ["jl1", "jl2"] {
        let doc = &app.tabs[0].root().unwrap().doc;
        let r = doc.get_client_bounding_rect(doc.get_element_by_id(id).unwrap()).unwrap();
        let (x, y) = ((r.x + 20.0) as f32, (r.y + r.height / 2.0) as f32);
        app.pointer_move(x, y, Mods::default());
        app.pointer_down(x, y, 0, Mods::default());
        app.pointer_up(x, y, 0, Mods::default());
        app.tick_input();
        app.tick_js();
    }
    let ran = ctx_eval(app, "if (window.__jsl !== 1) throw new Error(String(window.__jsl))");
    let ok = ran && app.tabs.len() == tabs && app.tabs[0].url() == url && app.tabs[0].doc_req.is_none();
    println!("  {} javascript: links run in the page, no navigation or new tab (tabs {} -> {}, url kept {})", if ok { "PASS" } else { "FAIL" }, tabs, app.tabs.len(), app.tabs[0].url() == url);
    !ok as i32
}
