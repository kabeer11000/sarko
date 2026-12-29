//! `--selftest --process`, shell part: page-declared favicons, the context menu's Paste and
//! the live-tab limit on tabs in their own processes. Ends with one tab, settled.

use super::proc_selftest::{turn, until};
use blitz_arena::engine::{App, CHROME_H};
use blitz_arena::input::Mods;
use std::time::{Duration, Instant};

pub fn run(app: &mut App, base: &str, tall: &str, check: &mut impl FnMut(&str, bool)) {
    let settled = |app: &App| app.remote_tab(app.active).is_some_and(|t| !t.loading && !t.rendering && !t.dirty && (t.scene.is_some() || !t.frame.is_empty()));
    // A host of its own: the other pages' host has already answered for /favicon.ico.
    let fav = format!("{}/fav", base.replace("127.0.0.1", "localhost"));
    app.new_tab(&fav);
    let got = until_with(app, |a| {
        a.chrome_tick(); // the window loop's: icons are taken there
        blitz_arena::chrome::favicon::data_url(&a.shell.icons, &fav).is_some_and(|u| u.starts_with("data:image/svg"))
    });
    let t = app.remote_tab(app.active);
    check(&format!("shell: a process tab gets the icon its page names ({:?})", t.map(|t| (&t.url, &t.icon))), got && app.remote_live(app.active));

    // Right click in a text field, then Paste in the menu.
    app.navigate_user(&format!("{base}/f"), false);
    until(app, |a| settled(a) && a.tabs[a.active].title == "c|written");
    blitz_arena::input::clip_set("from-menu");
    let y = 130.0;
    app.pointer_move(30.0, y, Mods::default());
    app.pointer_down(30.0, y, 2, Mods::default());
    app.pointer_up(30.0, y, 2, Mods::default());
    app.page_menu(30.0, CHROME_H as f32 + y);
    let editable = until(app, |a| a.shell.ctx_editable);
    app.command("m-paste");
    let pasted = until(app, |a| a.tabs[a.active].title == "p|from-menu");
    check(&format!("shell: context menu Paste in a text field (editable {editable}; {})", app.tabs[app.active].title), editable && pasted);
    app.page_pressed();
    app.command(&format!("close-{}", app.active));
    app.activate(0);
    until(app, settled);

    // "Tabs kept in memory at most" counts process tabs.
    for _ in 0..3 {
        app.new_tab(tall);
        until(app, settled);
    }
    app.shell.settings.max_live = 2;
    let live = |a: &App| (0..a.tabs.len()).filter(|&i| a.remote_live(i)).count();
    let got = until_with(app, |a| {
        a.enforce_live_limit();
        live(a) == 2
    });
    check(&format!("shell: at most 2 of {} process tabs stay in memory ({} live)", app.tabs.len(), live(app)), got && app.remote_live(app.active));
    app.shell.settings.max_live = 0;
    while app.tabs.len() > 1 {
        app.command(&format!("close-{}", app.tabs.len() - 1));
    }
    app.activate(0);
    until(app, settled);
}

/// `until` for a step that acts on the app each turn.
fn until_with(app: &mut App, mut step: impl FnMut(&mut App) -> bool) -> bool {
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
