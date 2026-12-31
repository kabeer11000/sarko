//! `browser --selftest --process`, WebGL (gpu/gl/remote.rs): a sandboxed tab process, which has
//! no GPU, runs tests/gpu/webgl.html; the broker draws, its compositor shows the canvas, and the
//! context survives hibernation (another process afterwards).

use super::proc_selftest::{turn, until};
use blitz_arena::chrome::{Browser, CHROME_H};
use blitz_arena::input::Mods;
use std::io::{Read, Write};
use std::net::TcpListener;

/// Appended to the fixture: its results in the title; `r` redraws after a revive.
const REPORT: &str = "<script>
document.title = 'gl|' + [__gl.px, 'err ' + __gl.err, __shaders, __features].join('|');
addEventListener('keydown', (e) => { if (e.key === 'r') { __glAfterRevive(); document.title = 'rev|' + [__glRev.before, __glRev.after, 'err ' + __glRev.err].join('|'); } });
</script>";

/// Quadrants of the first canvas: bottom row red, green; top row blue, white.
const PX: &str = "255,0,0,255 0,255,0,255 0,0,255,255 255,255,255,255";
const TINTED: &str = "0,0,0,255 0,255,0,255 0,0,255,255 0,255,255,255";

fn title(app: &Browser, i: usize) -> String {
    app.app.tabs.get(i).map_or(String::new(), |t| t.title.clone())
}

/// The canvas (16 x 16 at the page's origin) as the window shows it: its quadrants, top row first.
fn shown(app: &mut Browser) -> [u32; 4] {
    app.app.content_dirty = true;
    let (w, h) = (app.app.w, app.app.h);
    let mut buf = vec![0u32; w * h];
    app.app.render_content(&mut buf);
    app.paint_chrome();
    if let Some(px) = app.app.renderer.as_mut().and_then(|r| r.present()) {
        buf.copy_from_slice(&px[..w * h]);
    }
    [(4, 4), (12, 4), (4, 12), (12, 12)].map(|(x, y)| buf[(y + CHROME_H) * w + x] & 0xff_ffff)
}

pub fn run(app: &mut Browser, check: &mut impl FnMut(&str, bool)) {
    let page = std::fs::read_to_string(blitz_arena::tests_dir().join("gpu").join("webgl.html"));
    let (Ok(page), Ok(l)) = (page, TcpListener::bind("127.0.0.1:0")) else { return check("webgl: fixture and server", false) };
    let url = format!("http://127.0.0.1:{}/webgl.html", l.local_addr().map_or(0, |a| a.port()));
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let _ = s.read(&mut [0u8; 4096]);
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}{REPORT}", page.len() + REPORT.len());
        }
    });
    app.app.new_tab(&url);
    let i = app.app.active;
    let done = until(app, |a| title(a, i).starts_with("gl|"));
    let t = title(app, i);
    let part = |k: usize| t.split('|').nth(k).unwrap_or("").to_string();
    check(&format!("webgl: runs in a content process ({t})"), done && app.app.remote_live(i));
    check("webgl: textured quad, readPixels across the pipe", part(1) == PX && part(2) == "err 0");
    check("webgl: GLSL features, drawImage of a WebGL canvas", part(3) == "255,255,255,255 255,255,255,255 err 0");
    check(&format!("webgl: antialiasing, attributes, mipmaps, blits ({})", part(4)), part(4) == "ok");
    let want = [0x0000ff, 0xffffff, 0xff0000, 0x00ff00];
    let on_screen = until(app, |a| a.app.remote_tab(i).is_some_and(|t| !t.dirty && !t.rendering)) && {
        for _ in 0..20 {
            turn(app);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        true
    };
    let got = shown(app);
    check(&format!("webgl: the broker composites the canvas ({got:06x?})"), on_screen && got == want);

    // Hibernate: the process ends; textures and framebuffer come back from the broker first.
    app.command("new");
    let _ = app.app.sleep(i);
    let asleep = until(app, |a| a.app.remote_tab(i).is_some_and(|t| t.proc.is_none() && t.snapshot.is_some()));
    let woke = app.app.wake(i);
    app.app.activate(i);
    until(app, |a| a.app.remote_tab(i).is_some_and(|t| !t.dirty && !t.rendering && t.scene.is_some()));
    let got = shown(app);
    check(&format!("webgl: the canvas shows after hibernate and revive ({woke:?} ms, {got:06x?})"), asleep && got == want);
    app.app.key_down("r", "", Mods::default());
    app.app.key_up("r", "", Mods::default());
    until(app, |a| title(a, i).starts_with("rev|"));
    let t = title(app, i);
    check(&format!("webgl: framebuffer, texture, buffer and program survive into another process ({t})"), t == format!("rev|{PX}|{TINTED}|err 0"));
    while app.app.tabs.len() > 1 {
        app.command(&format!("close-{}", app.app.tabs.len() - 1));
    }
}
