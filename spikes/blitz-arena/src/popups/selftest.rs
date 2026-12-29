//! `browser --selftest --popups`: an OAuth-style popup round trip against a loopback server, the
//! opener's page on 127.0.0.1 and the provider on localhost (another origin): window.open of
//! about:blank then location, postMessage both ways (also into a hibernated tab), a redirect back
//! and window.close(); named windows, noopener, target=_blank, about:blank / srcdoc frame URLs,
//! and the same handle after a restart in a new process.

use crate::engine::{App, State};
use crate::ipc::{page_op, Msg};
use crate::forms::selftest::{Checks, eval, pump, read_req, until};
use std::io::Write;
use std::net::TcpListener;

const APP: &str = r#"<!doctype html><title>app</title><a id=blank target=_blank href="/plain">blank</a>
<form id=post method=post action=/echo target=_blank><input name=k value=v></form><iframe id=f></iframe><iframe id=s srcdoc="<p>x</p>"></iframe><script>
window.msgs = [];
addEventListener('message', (e) => msgs.push([e.data, e.origin, e.source === window.pop]));
window.marker = 'kept';
window.login = (auth) => { window.pop = window.open('', 'oauth', 'width=400'); const first = pop.location.href; pop.location.href = auth; return first + ' ' + pop.closed; };
</script>"#;

const AUTH: &str = r#"<!doctype html><title>provider</title><script>
window.got = [];
addEventListener('message', (e) => got.push([e.data, e.origin, e.source === window.opener]));
let denied = 'read'; try { opener.location.href; } catch (e) { denied = e.name; }
opener.postMessage({ hello: denied, bytes: new Uint8Array([1, 2, 255]) }, '*');
opener.postMessage('wrong target', 'http://elsewhere.invalid');
</script>"#;

const CALLBACK: &str = r#"<!doctype html><title>callback</title><script>
opener.postMessage({ code: location.search, path: opener.location.pathname }, location.origin);
window.close();
</script>"#;

fn serve(l: TcpListener) {
    for s in l.incoming() {
        let Ok(mut s) = s else { continue };
        std::thread::spawn(move || {
            let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let Some(r) = read_req(&mut s) else { return };
            let echo;
            let body = match r.path.split('?').next().unwrap_or("") {
                "/echo" => {
                    echo = format!("<!doctype html><title>echo</title><script>window.got = '{} {}'</script>", r.method, String::from_utf8_lossy(&r.body));
                    &echo
                }
                "/app" => APP,
                "/auth" => AUTH,
                "/callback" => CALLBACK,
                _ => "<!doctype html><title>plain</title><script>window.x = 1</script>",
            };
            let _ = write!(s, "HTTP/1.1 200 X\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
    }
}

/// `expr` in tab `i`, made the active one (in its content process if it has one).
fn at(app: &mut App, i: usize, expr: &str) -> String {
    if i >= app.tabs.len() {
        return "<no tab>".into();
    }
    app.active = i;
    app.ensure_live();
    if !matches!(app.tabs[i].state, State::Remote(_)) {
        return eval(app, expr);
    }
    let send = |app: &mut App| {
        app.remote_with(i, |tabs, j| {
            tabs.tabs[j].evaled = None;
            tabs.send(j, &Msg::Page { op: page_op::EVAL, n: 0.0, text: expr.to_string() });
        });
    };
    send(app);
    for _ in 0..400 {
        pump(app, 10);
        match app.remote_tab(i).map(|t| t.evaled.clone()) {
            Some(Some(v)) => return v,
            Some(None) => {}
            None => break, // the tab closed or moved under us
        }
    }
    "<no answer>".into()
}

/// Tab `i` has a loaded document, here or in its process.
fn loaded(app: &App, i: usize) -> bool {
    match app.tabs.get(i).map(|t| &t.state) {
        Some(State::Remote(_)) => app.remote_tab(i).is_some_and(|t| t.proc.is_some() && !t.loading && !t.url.is_empty()),
        Some(_) => app.tabs[i].root().is_some_and(|r| r.js.loaded()),
        None => false,
    }
}

/// Tab `i` is a snapshot on disk.
fn asleep(app: &App, i: usize) -> bool {
    matches!(app.tabs[i].state, State::Asleep(_)) || app.remote_tab(i).is_some_and(|t| t.proc.is_none() && t.snapshot.is_some())
}

/// Hibernate tab `i`; a content process writes its snapshot on its own time.
fn hibernate(app: &mut App, i: usize) -> Result<(), String> {
    let mut res = app.sleep(i).map(|_| ());
    for _ in 0..400 {
        if asleep(app, i) {
            return Ok(());
        }
        pump(app, 10);
        if app.remote_tab(i).is_some_and(|t| t.hibernating.is_none() && t.proc.is_some()) {
            res = app.sleep(i).map(|_| ()); // refused while it was loading
        }
    }
    res.and(Err("never fell asleep".into()))
}

/// Pump until `expr` in tab `i` is `want`; the tab may be asleep until a message wakes it.
fn expect(app: &mut App, c: &mut Checks, name: &str, i: usize, expr: &str, want: &str) {
    let mut got = String::new();
    for _ in 0..600 {
        pump(app, 15);
        if i < app.tabs.len() && (asleep(app, i) || app.tabs[i].doc_req.is_some()) {
            continue;
        }
        got = at(app, i, expr);
        if got == want {
            break;
        }
    }
    c.check(name, got == want, &got);
}

pub fn run(app: &mut App, child: bool) -> bool {
    let mut c = Checks(0, 0);
    if child {
        return run_child(app, &mut c);
    }
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = l.local_addr().expect("addr").port();
    std::thread::spawn(move || serve(l));
    let (base, other) = (format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}"));
    let _ = std::fs::remove_file(app.dir.join("session.txt"));
    println!("popups selftest: {}", if app.shell.remote.is_some() { "process per tab" } else { "one process" });
    app.new_tab(&format!("{base}/app"));
    until(app, 30, |a| loaded(a, 0));

    // about:blank and srcdoc frames: their own URL, the parent's base and origin.
    let frames = at(app, 0, "['f', 's'].map((i) => { const w = document.getElementById(i).contentWindow, d = w.document; return [w.location.href, d.URL, d.baseURI.endsWith('/app'), w.location.origin === location.origin].join(); }).join(' ')");
    c.check("about:blank and srcdoc frame URLs", frames == "about:blank,about:blank,true,true about:srcdoc,about:srcdoc,true,true", &frames);

    // The round trip.
    let r = at(app, 0, &format!("login('{other}/auth?state=1')"));
    c.check("window.open('') returns a same-origin about:blank window", r == "about:blank false", &r);
    pump(app, 100);
    c.check("the popup is a new tab in front", app.tabs.len() == 2 && app.active == 1, format!("{} tabs", app.tabs.len()));
    let hello = r#"[[{"hello":"SecurityError","bytes":{"0":1,"1":2,"2":255}},"OTHER",true]]"#.replace("OTHER", &other);
    expect(app, &mut c, "popup -> opener: data, origin, source; cross-origin location blocked; wrong target origin dropped", 0, "JSON.stringify(msgs)", &hello);
    let r = at(app, 0, "(() => { try { return pop.location.href; } catch (e) { return e.name; } })() + ' ' + (window.open('', 'oauth') === pop) + ' ' + pop.closed");
    c.check("cross-origin popup.location throws; the name finds the same window", r == "SecurityError true false", &r);
    at(app, 0, &format!("pop.postMessage('go', '{other}')"));
    expect(app, &mut c, "opener -> popup, e.source === window.opener", 1, "JSON.stringify(got)", &format!(r#"[["go","{base}",true]]"#));

    // A hibernated opener is woken by the popup's message, with its state.
    app.active = 1;
    let slept = hibernate(app, 0);
    c.check("opener hibernates with a popup open", slept.is_ok() && asleep(app, 0), format!("{:?}", slept.err()));
    at(app, 1, "(msgs = 0, opener.postMessage('while asleep', '*'))");
    pump(app, 200);
    c.check("the message wakes the opener", !asleep(app, 0) && app.active == 1, "");
    expect(app, &mut c, "and reaches it", 0, "msgs.at(-1).join() + ' ' + marker", &format!("while asleep,{other},true kept"));

    // Redirect back to the opener's origin, post the code, close.
    app.active = 1;
    let _ = hibernate(app, 0);
    at(app, 1, &format!("location.href = '{base}/callback?code=abc'"));
    pump(app, 500);
    until(app, 15, |a| a.tabs.len() == 1);
    c.check("window.close() closed the popup", app.tabs.len() == 1, format!("{} tabs", app.tabs.len()));
    expect(app, &mut c, "the code arrives and popup.closed is true", 0, "JSON.stringify(msgs.at(-1)) + pop.closed", &format!(r#"[{{"code":"?code=abc","path":"/app"}},"{base}",true]true"#));

    // noopener, target=_blank, close() from the opener, a tab the user closed.
    let r = at(app, 0, "String(window.open('/plain', '_blank', 'noopener'))");
    pump(app, 200);
    until(app, 15, |a| a.tabs.len() == 2 && loaded(a, 1));
    c.check("noopener: null handle", r == "null", &r);
    expect(app, &mut c, "noopener: null opener", 1, "String(window.opener)", "null");
    app.close_tab(1);
    at(app, 0, "document.getElementById('blank').click()");
    pump(app, 200);
    expect(app, &mut c, "target=_blank has no opener", 1, "String(window.opener)", "null");
    app.close_tab(1);
    at(app, 0, "document.getElementById('post').submit()");
    pump(app, 200);
    expect(app, &mut c, "a POST form into a new window keeps its body", 1, "window.got", "POST k=v");
    app.close_tab(1);
    at(app, 0, "window.pop = window.open('/plain')");
    pump(app, 200);
    expect(app, &mut c, "same-origin popup.location is readable", 0, "pop.location.pathname", "/plain");
    at(app, 0, "pop.close()");
    pump(app, 200);
    c.check("popup.close() closes the tab", app.tabs.len() == 1, format!("{} tabs", app.tabs.len()));
    at(app, 0, "window.pop = window.open('/plain')");
    pump(app, 200);
    if app.tabs.len() == 2 {
        app.close_tab(1);
    }
    expect(app, &mut c, "a popup the user closed reads closed", 0, "pop.closed", "true");

    // A new process: both tabs hibernated, the handles the pages keep still work.
    app.active = 0;
    at(app, 0, &format!("(msgs = [], login('{other}/auth?state=2'))"));
    pump(app, 100);
    expect(app, &mut c, "second popup connected", 0, "msgs.length", "1");
    app.active = 1;
    until(app, 15, |a| loaded(a, 1));
    app.save_session();
    let asleep = (0..app.tabs.len()).filter(|&i| asleep(app, i)).count();
    let notes: Vec<_> = app.tabs.iter().enumerate().map(|(i, t)| (t.url().to_string(), t.note.clone())).collect();
    c.check("both tabs saved as snapshots", asleep == 2, format!("{asleep} {notes:?}"));
    let out = std::process::Command::new(crate::common::child_exe()).args(["--selftest-child", "--popups"]).env("POPUPS_BASE", &base).output();
    match out {
        Ok(out) => {
            print!("{}", String::from_utf8_lossy(&out.stdout));
            if !out.status.success() {
                println!("--- child stderr ---\n{}", String::from_utf8_lossy(&out.stderr).lines().take(20).collect::<Vec<_>>().join("\n"));
            }
            c.check("cross-process revive (child)", out.status.success(), format!("exit {:?}", out.status.code()));
        }
        Err(e) => c.check("cross-process revive (child)", false, e.to_string()),
    }
    println!("popups selftest: {} passed, {} failed", c.0, c.1);
    c.1 == 0
}

fn run_child(app: &mut App, c: &mut Checks) -> bool {
    println!("child: restoring session in a new process");
    if !app.restore_session() || app.tabs.len() != 2 {
        c.check("child: both tabs restored", false, format!("{}", app.tabs.len()));
        return false;
    }
    let base = std::env::var("POPUPS_BASE").unwrap_or_default();
    let other = base.replace("127.0.0.1", "localhost");
    // Wake the opener (nothing has sent it a message yet).
    at(app, 0, "1");
    expect(app, c, "child: popup.closed is still false", 0, "pop.closed + ' ' + marker", "false kept");
    let _ = hibernate(app, 1);
    app.active = 0;
    at(app, 0, "(msgs = [], pop.postMessage('after restart', '*'))");
    pump(app, 200);
    expect(app, c, "child: opener -> popup", 1, "JSON.stringify(got.at(-1))", &format!(r#"["after restart","{base}",true]"#));
    at(app, 1, "opener.postMessage('pong', '*')");
    expect(app, c, "child: popup -> opener", 0, "JSON.stringify(msgs)", &format!(r#"[["pong","{other}",true]]"#));
    at(app, 0, "pop.close()");
    pump(app, 200);
    c.check("child: popup.close()", app.tabs.len() == 1, format!("{} tabs", app.tabs.len()));
    println!("child: {} passed, {} failed", c.0, c.1);
    c.1 == 0
}
