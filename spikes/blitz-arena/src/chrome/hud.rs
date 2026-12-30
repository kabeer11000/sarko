//! Debug HUD (Ctrl+Shift+F or Settings): frame rate and phase times, memory, tabs, last
//! hibernate/revive, network. A chrome popup layer in the top-right corner of the page,
//! refreshed twice a second while shown. Hidden, it costs nothing: no layer, no refresh, no
//! extra frames (chrome_tick checks one bool).

use super::Browser;
use super::html::base_css;
use crate::console::process_memory;
use crate::api::Life;
use crate::engine::{esc, mb};

/// HUD size (CSS px).
pub const SIZE: (f32, f32) = (292.0, 176.0);

fn row(k: &str, v: String) -> String {
    format!("<div class='r'><span class='k'>{k}</span><span>{}</span></div>", esc(&v))
}

pub fn html(app: &Browser) -> String {
    let st = &app.shell.stats;
    let mut b = String::new();
    b += &row("FPS", format!("{} ({:.1} ms frame), dropped {}", st.fps, st.frame_ms, st.dropped));
    let (last, gpu) = app.app.renderer.as_ref().map_or((Default::default(), 0.0), |r| (r.last, r.gpu_ms()));
    b += &row("Phases", format!("layout {:.1}  paint {:.1}  raster {:.1}", last.resolve, last.scene + last.effects, last.raster));
    b += &row("Present", format!("{:.1} ms, GPU {:.1} ms, chrome {:.1} ms", st.present_ms, gpu, st.chrome_ms));
    let tab = app.app.active_tab();
    let arena = if tab.life == Life::Live { mb(app.app.arena_bytes(app.app.active)) } else { "-".into() };
    let heap = app.app.js_stats(app.app.active).map_or("-".into(), |s| mb(s.heap));
    b += &row("Tab", format!("arena {arena}, JS heap {heap}"));
    let (private, ws) = process_memory();
    b += &row("Process", format!("RSS {}, private {}", mb(ws), mb(private)));
    let asleep = app.app.tab_infos().filter(|t| t.life == Life::Asleep).count();
    let live = app.app.tab_infos().filter(|t| t.life == Life::Live).count();
    b += &row("Tabs", format!("{live} live, {asleep} hibernated, {} total", app.app.tab_count()));
    let h = app.shell.hib.get(&tab.id);
    let sleep = h.map_or("-".into(), |h| format!("{:.1} ms", h.sleep_ms));
    let wake = h.and_then(|h| h.wake_ms).map_or("-".into(), |ms| format!("{ms:.2} ms"));
    b += &row("Hibernate", format!("{sleep}, revive {wake}"));
    let net = app.app.doc_reqs.len() + app.app.handlers.len() + app.app.script_reqs.len() + app.app.js_fetch_reqs.len();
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
