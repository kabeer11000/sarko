//! `browser --selftest --iframes`: frame realms (tests/iframes.html): same-origin access,
//! window relations, a sandboxed (opaque origin) frame, postMessage in both directions with the
//! right source and origin, and a cross-process revive after which the frames still work.

use crate::engine::App;
use std::time::{Duration, Instant};

fn page(name: &str) -> String {
    let path = crate::tests_dir().join(name);
    format!("file:///{}", path.display().to_string().replace('\\', "/"))
}

/// `String(expr)` evaluated in the active tab's top document (through document.title).
fn eval(app: &mut App, expr: &str) -> String {
    let i = app.active;
    let tab = &app.tabs[i];
    let (Some(a), Some(r)) = (tab.arena(), tab.root()) else { return "<no tab>".into() };
    if !r.js.has_ctx() {
        return "<no js>".into();
    }
    let ctx = r.js.ctx as *mut crate::js::Context;
    let code = format!("try {{ document.title = 'R:' + String({expr}); }} catch (e) {{ document.title = 'R:ERR ' + e; }}");
    a.enter(|| crate::js::eval(ctx, &code, "iframes-selftest"));
    app.refresh_title(i);
    app.tabs[i].title.strip_prefix("R:").unwrap_or(&app.tabs[i].title).to_string()
}

/// Run the engine (network, JS of every frame, paint) until `done` or the timeout.
fn settle(app: &mut App, secs: u64, mut done: impl FnMut(&mut App) -> bool) -> bool {
    let t0 = Instant::now();
    let mut buf = vec![0u32; app.w * app.h];
    while t0.elapsed() < Duration::from_secs(secs) {
        app.pump_network();
        app.tick_js();
        app.content_dirty = false;
        app.render_content(&mut buf);
        if done(app) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

struct Checks(u32, u32);
impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: impl std::fmt::Display) {
        println!("  {} {name} {detail}", if ok { "PASS" } else { "FAIL" });
        if ok { self.0 += 1 } else { self.1 += 1 }
    }
}

const S: &str = "document.getElementById('same')";
const B: &str = "document.getElementById('boxed')";

/// The checks that must hold both before hibernating and after a revive.
fn relations(app: &mut App, c: &mut Checks, when: &str) {
    let n = eval(app, "frames.length");
    c.check(&format!("{when}: two frames"), n == "2", n);
    let t = eval(app, &format!("{S}.contentDocument.getElementById('inner').textContent"));
    c.check(&format!("{when}: same-origin contentDocument"), t == "inner text", t);
    let r = eval(app, &format!("[{S}.contentWindow.parent === window, {S}.contentWindow.top === window, frames[0] === {S}.contentWindow, {S}.contentWindow.frameElement === {S}, {S}.contentWindow.name, window.parent === window, String(window.frameElement)]"));
    c.check(&format!("{when}: parent / top / frames / frameElement / name"), r == "true,true,true,true,kid,true,null", r);
    let x = eval(app, &format!("[{B}.contentDocument, (() => {{ try {{ {B}.contentWindow.document; return 'readable'; }} catch (e) {{ return e.name; }} }})(), {B}.contentWindow.parent === window]"));
    c.check(&format!("{when}: sandboxed frame is cross-origin"), x == ",SecurityError,true", x);
    // postMessage both ways: each frame answers through e.source.
    eval(app, &format!("(__msgs = [], {S}.contentWindow.postMessage('hi', '*'), {B}.contentWindow.postMessage('yo', '*'), 1)"));
    let got = settle(app, 5, |app| eval(app, "__msgs.length") == "2");
    let m = eval(app, "JSON.stringify(__msgs.sort())");
    c.check(&format!("{when}: postMessage round trips (data, origin, source)"), got && m == r#"[[{"echo":"hi","name":"kid"},"null","same"],["boxed:yo:null","null","boxed"]]"#, m);
    // A MessageChannel end transferred into the cross-origin frame: a message queued on it
    // before the transfer follows it, replies come back through the entangled port, and a port
    // transferred over the cross-realm port arrives too.
    eval(app, &format!("(__ch = new MessageChannel(), __pm = [], __ch.port1.onmessage = (e) => __pm.push(e.data), __ch.port1.postMessage('early'), {B}.contentWindow.postMessage('ch', '*', [__ch.port2]), __ch.port1.postMessage('a', [new MessageChannel().port1]), 1)"));
    let got = settle(app, 5, |app| eval(app, "__pm.length") == "2");
    let m = eval(app, "__pm.join()");
    c.check(&format!("{when}: MessagePort transferred to a cross-origin frame"), got && m == "port:early:0:,port:a:1:", m);
    // A worker started by a frame runs and answers (frames tick their own web state).
    eval(app, &format!("(__msgs = [], {B}.contentWindow.postMessage('worker', '*'), 1)"));
    let got = settle(app, 5, |app| eval(app, "__msgs.length") == "1");
    let m = eval(app, "__msgs[0] && __msgs[0][0]");
    c.check(&format!("{when}: a frame's worker answers with trusted messages"), got && m == r#"worker:[2,true,""]:true"#, m);
}

/// A frame that tries every small id gets nowhere: ids are the engine's, checked per realm.
fn foreign_ids(app: &mut App, c: &mut Checks) {
    eval(app, &format!("(__msgs = [], __got = [], __w = new Worker(URL.createObjectURL(new Blob(['onmessage = (e) => postMessage(e.data)']))), __w.onmessage = (e) => __got.push(e.data), {B}.contentWindow.postMessage({{ hijack: 1 }}, '*'), 1)"));
    let tried = settle(app, 5, |app| eval(app, "__msgs.length") == "1");
    eval(app, "(__w.postMessage('mine'), 1)");
    settle(app, 5, |app| eval(app, "__got.length") != "0");
    let got = eval(app, "__got.join()");
    c.check("a frame can neither post to nor terminate the page's worker by any id", tried && got == "mine", got);
}

/// close() outside a message or timer (here: a fetch callback) ends the worker, its last message
/// arrives, and the tab then has nothing due (it kept a core busy for good).
fn self_close(app: &mut App, c: &mut Checks) {
    eval(app, "(__w.terminate(), __got = [], __w = new Worker(URL.createObjectURL(new Blob(['onmessage = (e) => fetch(e.data).then((r) => r.text()).then((t) => { postMessage(t); close(); })']))), __w.onmessage = (e) => __got.push(e.data), __w.postMessage(URL.createObjectURL(new Blob(['bye']))), 1)");
    let got = settle(app, 5, |app| eval(app, "__got.join()") == "bye");
    let idle = settle(app, 3, |app| app.next_js_due().is_none_or(|t| t > crate::jsdom::now_ms()));
    c.check("a worker that closes itself in a fetch callback ends", got && idle, format!("message {got}, tab idle {idle}"));
}

/// A frame's fetch of an object URL from the answer to another one.
fn blob_chain(app: &mut App, c: &mut Checks) {
    eval(app, &format!("(__got = [], {S}.contentWindow.eval(\"{{ const u = (t) => URL.createObjectURL(new Blob([t])); fetch(u('a')).then((r) => r.text()).then((a) => fetch(u(a + 'b'))).then((r) => r.text()).then((t) => parent.__got.push(t), (e) => parent.__got.push(String(e))); }}\"), 1)"));
    settle(app, 5, |app| eval(app, "__got.length") == "1");
    let got = eval(app, "__got.join()");
    c.check("a frame fetches one object URL after another", got == "ab", got);
}

/// After a cross-process revive: the channel entangled across realms before hibernating.
fn old_channel(app: &mut App, c: &mut Checks) {
    eval(app, "(__pm = [], __ch.port1.postMessage('again'), 1)");
    let got = settle(app, 5, |app| eval(app, "__pm.length") == "1");
    let m = eval(app, "__pm.join()");
    c.check("after cross-process revive: cross-realm MessagePort still entangled", got && m == "port:again:0:", m);
}

/// A page of tests/workers/probe in a visible tab (headless tabs are hidden: no frames, so no
/// LCP): each check it lists in `__R` must be "ok"; numbers are measurements.
fn probe(app: &mut App, c: &mut Checks, name: &str) {
    app.new_tab(&page(&format!("workers/probe/{name}")));
    app.active = app.tabs.len() - 1;
    let done = settle(app, 60, |app| eval(app, "__R.done") == "true");
    let all = eval(app, "Object.entries(__R).filter((e) => e[0] !== 'done').map((e) => e.join(': ')).join(' | ')");
    c.check(&format!("{name} runs to its end"), done, "");
    for line in all.split(" | ") {
        let (what, got) = line.split_once(": ").unwrap_or((line, ""));
        c.check(&format!("{name}: {what}"), got == "ok" || got.parse::<f64>().is_ok(), got);
    }
}

/// BroadcastChannel between two tabs of one origin, page and worker: each other channel hears a
/// message once, its sender never; the process-wide registry holds no arena memory.
fn cross_tab_channel(app: &mut App, c: &mut Checks) {
    let open = "(__bc = new BroadcastChannel('tabs'), __got = [], __bc.onmessage = (e) => __got.push(e.data.t + e.data.b.length), 1)";
    let first = app.active;
    eval(app, open);
    app.new_tab(&page("workers/probe/perf.html"));
    let second = app.tabs.len() - 1;
    app.active = second;
    settle(app, 15, |app| eval(app, "__R.done") == "true");
    eval(app, open);
    eval(app, "(__w = new Worker(URL.createObjectURL(new Blob(['const b = new BroadcastChannel(\\'tabs\\'); b.onmessage = (e) => b.postMessage({ t: \\'worker\\', b: e.data.b }); postMessage(1)']))), __w.onmessage = () => __up = 1, 1)");
    settle(app, 5, |app| eval(app, "typeof __up") == "number");
    c.check("BroadcastChannel registry is outside every arena", crate::web::channels_outside(), "");
    app.active = first;
    eval(app, "(__bc.postMessage({ t: 'page', b: new Uint8Array(70000) }), 1)");
    let here = settle(app, 5, |app| eval(app, "__got.join()") == "worker70000");
    let a = eval(app, "__got.join()");
    app.active = second;
    let there = settle(app, 5, |app| eval(app, "__got.join()") == "page70000,worker70000");
    let b = eval(app, "__got.join()");
    c.check("BroadcastChannel reaches the pages and workers of another tab", here && there, format!("first {a}, second {b}"));
}

/// Workers that ended give their memory back: the arena stops growing.
fn ended_workers(app: &mut App, c: &mut Checks) {
    let used = |app: &App| app.tabs[app.active].arena().map_or(0, |a| a.used());
    let batch = |app: &mut App, n: u32| {
        eval(app, &format!("(__n = 0, (function next(i) {{ if (i === {n}) return; const w = new Worker(URL.createObjectURL(new Blob(['self.big = new Array(1e5).fill(1.5); postMessage(1)']))); w.onmessage = () => {{ w.terminate(); __n++; next(i + 1); }}; }})(0), 1)"));
        settle(app, 60, |app| eval(app, "__n") == n.to_string());
    };
    let start = used(app);
    batch(app, 20);
    let warm = used(app);
    batch(app, 60);
    let end = used(app);
    let mb = |n: usize| n as f64 / 1048576.0;
    c.check("60 more ended workers do not grow the arena by more than 10 MB", end < warm + (10 << 20), format!("{:.1} MB, after 20: {:.1}, after 80: {:.1}", mb(start), mb(warm), mb(end)));
}

/// A frame's form reaches another frame, or sends a POST, only if its origin may: a sandboxed
/// one is nobody's. Each case adds a victim and a submitting frame and removes both again.
fn form_guards(app: &mut App, c: &mut Checks) {
    for (method, sandbox, reaches) in [("get", "", true), ("post", "", true), ("get", "allow-scripts allow-forms", false), ("post", "allow-scripts allow-forms", false)] {
        let boxed = if sandbox.is_empty() { String::new() } else { format!("b.setAttribute('sandbox', '{sandbox}');") };
        eval(app, &format!("(() => {{ const v = document.createElement('iframe'); v.id = 'victim'; v.name = 'victim'; v.srcdoc = '<p>shop</p>'; document.body.appendChild(v); }})()"));
        settle(app, 5, |app| eval(app, "document.getElementById('victim').contentDocument.body.textContent") == "shop");
        eval(app, &format!("(() => {{ const b = document.createElement('iframe'); b.id = 'sender'; {boxed} b.srcdoc = '<form action=\\'iframes.html\\' method={method} target=victim></form><script>document.forms[0].submit()</' + 'script>'; document.body.appendChild(b); }})()"));
        let changed = settle(app, if reaches { 5 } else { 2 }, |app| eval(app, "document.getElementById('victim').contentDocument.body.textContent") != "shop");
        let who = if sandbox.is_empty() { "a same-origin" } else { "a sandboxed" };
        c.check(&format!("{who} frame's {method} form {} another frame", if reaches { "reaches" } else { "cannot take over" }), changed == reaches, "");
        eval(app, "(document.getElementById('victim').remove(), document.getElementById('sender').remove())");
        settle(app, 5, |app| eval(app, "frames.length") == "2");
    }
}

pub fn run(app: &mut App, child: bool) -> bool {
    let mut c = Checks(0, 0);
    if child {
        println!("child: restoring session in a new process");
        assert!(app.restore_session(), "no session");
        app.active = 0;
        app.ensure_live();
        settle(app, 5, |app| eval(app, "frames.length") == "2");
        old_channel(app, &mut c);
        relations(app, &mut c, "after cross-process revive");
        println!("child: {} passed, {} failed", c.0, c.1);
        return c.1 == 0;
    }
    let _ = std::fs::remove_file(app.dir.join("session.txt"));
    app.new_tab(&page("iframes.html"));
    let up = settle(app, 10, |app| eval(app, &format!("{S}.contentWindow && {S}.contentWindow.name")) == "kid");
    c.check("fixture and frame scripts run", up, "");
    relations(app, &mut c, "live");
    foreign_ids(app, &mut c);
    self_close(app, &mut c);
    blob_chain(app, &mut c);
    form_guards(app, &mut c);

    app.save_session();
    let out = std::process::Command::new(crate::common::child_exe()).args(["--selftest-child", "--iframes"]).output().unwrap();
    print!("{}", String::from_utf8_lossy(&out.stdout));
    if !out.status.success() {
        println!("--- child stderr ---\n{}", String::from_utf8_lossy(&out.stderr).lines().take(20).collect::<Vec<_>>().join("\n"));
    }
    c.check("cross-process revive with frames", out.status.success(), format!("exit {:?}", out.status.code()));
    probe(app, &mut c, "perf.html");
    probe(app, &mut c, "limits.html");
    cross_tab_channel(app, &mut c);
    ended_workers(app, &mut c);
    println!("iframes selftest: {} passed, {} failed", c.0, c.1);
    c.1 == 0
}
