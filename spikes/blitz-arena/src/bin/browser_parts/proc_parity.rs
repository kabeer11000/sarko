//! `--selftest --process`, shell part: page-declared favicons, the context menu's Paste and
//! the live-tab limit on tabs in their own processes. Ends with one tab, settled.

use super::proc_selftest::{turn, until};
use blitz_arena::chrome::Browser;
use blitz_arena::chrome::CHROME_H;
use blitz_arena::engine::App;
use blitz_arena::input::Mods;
use std::time::{Duration, Instant};

pub fn run(app: &mut Browser, base: &str, tall: &str, check: &mut impl FnMut(&str, bool)) {
    let settled = |app: &Browser| app.app.remote_tab(app.app.active).is_some_and(|t| !t.loading && !t.rendering && !t.dirty && (t.scene.is_some() || !t.frame.is_empty()));
    // A host of its own: the other pages' host has already answered for /favicon.ico.
    let fav = format!("{}/fav", base.replace("127.0.0.1", "localhost"));
    app.app.new_tab(&fav);
    let got = until_with(app, |a| {
        a.chrome_tick(); // the window loop's: icons are taken there
        blitz_arena::chrome::favicon::data_url(&a.shell.icons, &fav).is_some_and(|u| u.starts_with("data:image/svg"))
    });
    let t = app.app.remote_tab(app.app.active);
    check(&format!("shell: a process tab gets the icon its page names ({:?})", t.map(|t| (&t.url, &t.icon))), got && app.app.remote_live(app.app.active));

    app.navigate_user(&format!("{base}/big"), false);
    let got = until(app, |a| settled(a) && a.app.tabs[a.app.active].title == "big");
    check(&format!("shell: a 41 MB page loads in a content process ({})", app.app.tabs[app.app.active].title), got);

    // A fetch() that never ends is not a load, and does not keep a hidden tab awake.
    let back = app.app.active;
    app.app.new_tab(&format!("{base}/poll"));
    let poll = app.app.active;
    let loaded = until(app, |a| settled(a) && a.app.tabs[poll].title == "poll");
    app.app.activate(0);
    app.app.set_idle_after(Duration::ZERO);
    let slept = until_with(app, |a| {
        a.app.auto_sleep();
        !a.app.remote_live(poll)
    });
    app.app.set_idle_after(Duration::from_secs(3600));
    check(&format!("shell: a page with an open fetch() loads, and sleeps when hidden (loaded {loaded}, slept {slept})"), loaded && slept);
    app.command(&format!("close-{poll}"));
    app.app.activate(back);
    until(app, settled);

    // Right click in a text field, then Paste in the menu.
    app.navigate_user(&format!("{base}/f"), false);
    until(app, |a| settled(a) && a.app.tabs[a.app.active].title == "c|written");
    blitz_arena::input::clip_set("from-menu");
    let y = 130.0;
    app.app.pointer_move(30.0, y, Mods::default());
    app.app.pointer_down(30.0, y, 2, Mods::default());
    app.app.pointer_up(30.0, y, 2, Mods::default());
    app.page_menu(30.0, CHROME_H as f32 + y);
    let editable = until(app, |a| a.shell.ctx_editable);
    app.command("m-paste");
    let pasted = until(app, |a| a.app.tabs[a.app.active].title == "p|from-menu");
    check(&format!("shell: context menu Paste in a text field (editable {editable}; {})", app.app.tabs[app.app.active].title), editable && pasted);
    app.page_pressed();
    app.command(&format!("close-{}", app.app.active));
    app.app.activate(0);
    until(app, settled);

    // A page that changes all the time makes one frame per painted one, not as many as it can.
    app.navigate_user("data:text/html,<title>busy</title><body><script>setInterval(() => { document.body.textContent = performance.now() }, 1)</script>", false);
    until(app, |a| settled(a) && a.app.tabs[a.app.active].title == "busy");
    let frame = |a: &Browser| a.app.remote_tab(a.app.active).map_or(0, |t| t.frame_id);
    let turns = |a: &mut Browser, paint: bool| {
        let (mut frames, mut paints, mut last) = (0, 0, frame(a));
        for _ in 0..100 {
            a.app.pump_network();
            a.app.tick_js();
            frames += (std::mem::replace(&mut last, frame(a)) != last) as u32;
            if paint && a.app.content_dirty {
                paints += 1;
                turn(a);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        (frames, paints)
    };
    let (idle, (shown, paints)) = (turns(app, false).0, turns(app, true));
    check(&format!("shell: a changing page makes a frame per painted one ({idle} unpainted, then {shown} for {paints} paints)"), idle <= 1 && shown > 5 && shown <= paints + 1);
    app.navigate_user(tall, false);
    until(app, settled);

    // "Tabs kept in memory at most" counts process tabs.
    for _ in 0..3 {
        app.app.new_tab(tall);
        until(app, settled);
    }
    app.shell.settings.max_live = 2;
    let live = |a: &Browser| (0..a.app.tabs.len()).filter(|&i| a.app.remote_live(i)).count();
    let got = until_with(app, |a| {
        a.enforce_live_limit();
        live(a) == 2
    });
    check(&format!("shell: at most 2 of {} process tabs stay in memory ({} live)", app.app.tabs.len(), live(app)), got && app.app.remote_live(app.app.active));
    app.shell.settings.max_live = 0;
    while app.app.tabs.len() > 1 {
        app.command(&format!("close-{}", app.app.tabs.len() - 1));
    }
    app.app.activate(0);
    until(app, settled);
}

/// `until` for a step that acts on the app each turn.
fn until_with(app: &mut Browser, mut step: impl FnMut(&mut Browser) -> bool) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(15) {
        turn(app);
        if step(app) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}
