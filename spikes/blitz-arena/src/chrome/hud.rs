//! Debug HUD (Ctrl+Shift+F or Settings): frame rate and phase times, memory, tabs, last
//! hibernate/revive, network. A chrome popup layer in the top-right corner of the page,
//! refreshed twice a second while shown. Hidden, it costs nothing: no layer, no refresh, no
//! extra frames (chrome_tick checks one bool).

use super::html::base_css;
use crate::console::process_memory;
use crate::engine::{App, State, esc, mb};

/// HUD size (CSS px).
pub const SIZE: (f32, f32) = (292.0, 176.0);

fn row(k: &str, v: String) -> String {
    format!("<div class='r'><span class='k'>{k}</span><span>{}</span></div>", esc(&v))
}

pub fn html(app: &App) -> String {
    let st = &app.shell.stats;
    let mut b = String::new();
    b += &row("FPS", format!("{} ({:.1} ms frame), dropped {}", st.fps, st.frame_ms, st.dropped));
    let (last, gpu) = app.renderer.as_ref().map_or((Default::default(), 0.0), |r| (r.last, r.gpu_ms()));
    b += &row("Phases", format!("layout {:.1}  paint {:.1}  raster {:.1}", last.resolve, last.scene + last.effects, last.raster));
    b += &row("Present", format!("{:.1} ms, GPU {:.1} ms, chrome {:.1} ms", st.present_ms, gpu, st.chrome_ms));
    let tab = &app.tabs[app.active];
    let arena = tab.arena().map_or("-".into(), |a| mb(a.used()));
    let heap = tab.root().filter(|r| r.js.has_ctx()).map_or("-".into(), |r| mb(crate::js::heap_size(r.js.ctx as *mut _)));
    b += &row("Tab", format!("arena {arena}, JS heap {heap}"));
    let (private, ws) = process_memory();
    b += &row("Process", format!("RSS {}, private {}", mb(ws), mb(private)));
    let asleep = app.tabs.iter().filter(|t| matches!(t.state, State::Asleep(_))).count();
    let live = app.tabs.iter().filter(|t| matches!(t.state, State::Live(_))).count();
    b += &row("Tabs", format!("{live} live, {asleep} hibernated, {} total", app.tabs.len()));
    let h = app.shell.hib.get(&tab.id);
    let sleep = h.map_or("-".into(), |h| format!("{:.1} ms", h.sleep_ms));
    let wake = h.and_then(|h| h.wake_ms).map_or("-".into(), |ms| format!("{ms:.2} ms"));
    b += &row("Hibernate", format!("{sleep}, revive {wake}"));
    let net = app.doc_reqs.len() + app.handlers.len() + app.script_reqs.len() + app.js_fetch_reqs.len();
    b += &row("Network", format!("{net} requests open"));
    format!(
        r#"<html><head><style>{base}
html, body {{ background: rgba(20, 22, 26, 0.86); height: 100%; color: #e8eaed }}
body {{ border-radius: 6px; padding: 6px 10px; box-sizing: border-box; font-family: Consolas, monospace; font-size: 11px }}
.r {{ display: flex; height: 20px; align-items: center; white-space: nowrap; overflow: hidden }}
.k {{ width: 74px; color: #9aa3ad; flex-shrink: 0 }}
</style></head><body id="hud">{b}</body></html>"#,
        base = base_css(&app.shell)
    )
}
