//! Diagnostics panel (Shift+F12): the active tab's arena, snapshot and hibernate/revive numbers,
//! JS engine state, process memory, frame times, and a console of page log lines (`console.*`
//! and JS errors, captured by `log` from jsdom's logger) so page errors show without a terminal.

use super::html::{base_css, icon, colour};
use crate::engine::{App, State, esc, mb};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Console lines kept (all tabs).
const CONSOLE_MAX: usize = 400;

pub struct Line {
    /// Arena slot of the page that logged it (maps to a tab while that page is live).
    pub slot: Option<usize>,
    /// 0 log, 1 warn, 2 error.
    pub level: i32,
    pub msg: String,
    pub at: std::time::SystemTime,
}

/// System-heap ring buffer; const-initialised, so no lazy global.
static CONSOLE: Mutex<VecDeque<Line>> = Mutex::new(VecDeque::new());
static CHANGED: AtomicBool = AtomicBool::new(false);

/// Record a page console line. Call outside every arena (jsdom does, from `arena::outside`).
pub fn log(slot: Option<usize>, level: i32, msg: &str) {
    let mut c = CONSOLE.lock().unwrap_or_else(|e| e.into_inner());
    if c.len() == CONSOLE_MAX {
        c.pop_front();
    }
    c.push_back(Line { slot, level, msg: msg.to_string(), at: std::time::SystemTime::now() });
    CHANGED.store(true, Relaxed);
}

pub fn console_changed() -> bool {
    CHANGED.swap(false, Relaxed)
}

pub fn clear_console() {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    CHANGED.store(true, Relaxed);
}

/// Number of console lines kept.
pub fn console_len() -> usize {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// Every console line as text, oldest first ("Copy all" in the panel).
pub fn console_text() -> String {
    let c = CONSOLE.lock().unwrap_or_else(|e| e.into_inner());
    c.iter().map(|l| format!("[{}] {}", ["log", "warn", "error"][l.level.clamp(0, 2) as usize], l.msg)).collect::<Vec<_>>().join("\n")
}

/// (level, message) of the console lines logged by arena `slot` (DevTools replays them).
pub fn console_lines(slot: usize) -> Vec<(i32, String)> {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|l| l.slot == Some(slot)).map(|l| (l.level, l.msg.clone())).collect()
}

/// Messages of the console lines logged by arena `slot` (tests).
pub fn console_of(slot: usize) -> Vec<String> {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|l| l.slot == Some(slot)).map(|l| l.msg.clone()).collect()
}

/// Frame statistics, fed by the shell's loop.
#[derive(Default)]
pub struct Stats {
    /// Last presented frame: build + paint + present (ms).
    pub frame_ms: f64,
    /// Last chrome rebuild (ms).
    pub chrome_ms: f64,
    /// Frames presented in the last full second.
    pub fps: u32,
    /// Last present (swap or blit) in ms; set by the window loop.
    pub present_ms: f64,
    /// Vsync intervals missed while frames kept coming (debug HUD).
    pub dropped: u64,
    frames: u32,
    second: Option<std::time::Instant>,
    last: Option<std::time::Instant>,
}

impl Stats {
    pub fn frame(&mut self, ms: f64) {
        self.frame_ms = ms;
        self.frames += 1;
        let now = std::time::Instant::now();
        // ponytail: assumes a 60 Hz display. Gaps over 250 ms are idle, not drops.
        if let Some(dt) = self.last.map(|t| now.duration_since(t).as_secs_f64() * 1000.0) {
            if dt > 25.0 && dt < 250.0 {
                self.dropped += (dt / 16.667).round() as u64 - 1;
            }
        }
        self.last = Some(now);
        let start = *self.second.get_or_insert(now);
        if now.duration_since(start).as_secs_f64() >= 1.0 {
            self.fps = self.frames;
            self.frames = 0;
            self.second = Some(now);
        }
    }
}

/// (private bytes, working set) of this process.
#[cfg(not(windows))]
pub fn process_memory() -> (usize, usize) {
    // statm: size resident shared text lib data dt, in pages; private = resident - shared.
    let s = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    let v: Vec<usize> = s.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    match v[..] {
        [_, resident, shared, ..] => ((resident - shared.min(resident)) * 4096, resident * 4096),
        _ => (0, 0),
    }
}

/// (private bytes, working set) of this process.
#[cfg(windows)]
pub fn process_memory() -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: plain FFI call with a correctly sized out struct.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb) };
    if ok == 0 { (0, 0) } else { (c.PrivateUsage, c.WorkingSetSize) }
}

fn row(k: &str, v: &str) -> String {
    format!("<div class='r'><span class='k'>{k}</span><span class='v'>{}</span></div>", esc(v))
}

pub fn html(app: &App, _wc: f32) -> String {
    let sh = &app.shell;
    let hov = |id: &str| if sh.hover.as_deref() == Some(id) { " hov" } else { "" };
    let tab = &app.tabs[app.active];
    let mut diag = String::new();
    let (state, slot) = match &tab.state {
        State::Live(a) => (format!("live, arena {} (slot {})", mb(a.used()), a.slot()), Some(a.slot())),
        State::Asleep(h) => (format!("hibernated (slot {})", h.slot()), Some(h.slot())),
        State::Blank => ("not loaded".into(), None),
        State::Remote(_) => ("in its own process".into(), None),
    };
    let note = if tab.note.is_empty() { String::new() } else { format!(", {}", tab.note) };
    diag += &row("Tab", &format!("{state}{note}"));
    diag += &row("Resources loading", &tab.pending.to_string());
    let snap = slot.and_then(|s| std::fs::metadata(app.snap_path(s)).ok()).map_or("-".into(), |m| mb(m.len() as usize));
    diag += &row("Snapshot file", &snap);
    let h = sh.hib.get(&tab.id);
    diag += &row("Last hibernate", &h.map_or("-".into(), |h| format!("{:.1} ms, {}", h.sleep_ms, mb(h.bytes))));
    diag += &row("Last revive", &h.and_then(|h| h.wake_ms).map_or("-".into(), |ms| format!("{ms:.2} ms")));
    let engine = crate::js::engine_name();
    let js = match tab.root() {
        Some(r) if r.js.has_ctx() => format!(
            "{engine}, heap {}, {} scripts, {} errors",
            mb(crate::js::heap_size(r.js.ctx as *mut _)),
            r.js.scripts.len(),
            r.js.errors
        ),
        Some(_) => format!("{engine} (no context: page has no scripts)"),
        None => engine.into(),
    };
    diag += &row("JS", &js);
    let t = &tab.load.t;
    diag += &row("Load", &format!("response {:.0} ms, first paint {}", t.response_ms, t.first_paint_ms.map_or("-".into(), |v| format!("{v:.0} ms"))));
    let (private, ws) = process_memory();
    let live: usize = app.tabs.iter().filter_map(|t| t.arena()).map(|a| a.used()).sum();
    let asleep = app.tabs.iter().filter(|t| matches!(t.state, State::Asleep(_))).count();
    diag += &row("Process", &format!("pid {}, private {}, working set {}", std::process::id(), mb(private), mb(ws)));
    diag += &row("Tabs", &format!("{} ({} hibernated), live arenas {}", app.tabs.len(), asleep, mb(live)));
    let backend = app.renderer.as_ref().map_or("legacy (in-arena raster)", |r| r.backend());
    diag += &row("Frame", &format!("{:.1} ms, {} fps, chrome build {:.0} ms", sh.stats.frame_ms, sh.stats.fps, sh.stats.chrome_ms));
    diag += &row("Renderer", backend);

    // Console: newest last, the active tab's lines first in colour, others marked.
    let c = CONSOLE.lock().unwrap_or_else(|e| e.into_inner());
    let mut lines = String::new();
    let mut shown = 0;
    let skip = sh.console_scroll.min(c.len().saturating_sub(1));
    for l in c.iter().rev().skip(skip) {
        // The panel is PANEL_H tall: about 13 lines show; more only costs layout and paint.
        if shown == 14 {
            break;
        }
        let mine = slot.is_some() && l.slot == slot;
        let class = ["log", "warn", "error"][l.level.clamp(0, 2) as usize];
        let src = if mine {
            String::new()
        } else {
            let other = app.tabs.iter().find(|t| t.arena().map(|a| a.slot()) == l.slot).map(|t| t.title.chars().take(24).collect::<String>());
            format!("<span class='src'>[{}]</span> ", esc(&other.unwrap_or_else(|| "closed page".into())))
        };
        let ago = l.at.elapsed().map_or(0, |d| d.as_secs());
        let time = match ago {
            0..60 => format!("{ago}s"),
            60..3600 => format!("{}m", ago / 60),
            _ => format!("{}h", ago / 3600),
        };
        let msg: String = l.msg.chars().take(400).collect();
        lines = format!("<div class='c {class}'><span class='tm'>{time}</span>{src}{}</div>", esc(&msg)) + &lines;
        shown += 1;
    }
    if skip > 0 {
        lines += &format!("<div class='c more'>{skip} newer lines below (scroll down)</div>");
    }
    if lines.is_empty() {
        lines = "<div class='c empty'>No console output yet. console.log/warn/error and uncaught JS errors of every tab appear here.</div>".into();
    }
    let text = colour(sh, "text");
    let live_tab = matches!(tab.state, State::Live(_));
    format!(
        r#"<html><head><style>{base}
html, body {{ background: var(--bar); height: 100% }}
body {{ border-top: 1px solid var(--line); box-sizing: border-box; display: flex; flex-direction: column }}
.head {{ height: 30px; display: flex; align-items: center; padding: 0 8px 0 12px; border-bottom: 1px solid var(--line); flex-shrink: 0 }}
.title {{ font-weight: 600; flex: 1 }}
.act {{ padding: 3px 10px; border-radius: 5px; margin-left: 6px; color: var(--accent) }}
.act.hov {{ background: var(--btn-hover) }}
.act.off {{ color: var(--faint) }}
.main {{ display: flex; flex: 1; overflow: hidden }}
.diag {{ width: 46%; padding: 6px 12px; border-right: 1px solid var(--line); overflow: hidden }}
.r {{ display: flex; height: 19px; white-space: nowrap; overflow: hidden }}
.k {{ width: 104px; color: var(--muted); flex-shrink: 0 }}
.cons {{ flex: 1; padding: 4px 10px; overflow: hidden; font-family: Consolas, monospace; font-size: 11.5px;
  display: flex; flex-direction: column; justify-content: flex-end }}
.c {{ white-space: pre-wrap; word-break: break-all; max-height: 5.6em; overflow: hidden; padding: 1px 0; border-bottom: 1px solid var(--info); flex-shrink: 0 }}
.c.more {{ color: var(--accent); font-family: "Segoe UI", sans-serif }}
.c.warn {{ color: #a66a00 }}
.c.error {{ color: var(--warn) }}
.c.empty {{ color: var(--muted); font-family: "Segoe UI", sans-serif }}
.tm {{ color: var(--faint); margin-right: 8px }}
.src {{ color: var(--muted) }}
.btn {{ width: 26px; height: 26px }}
</style></head><body>
<div class="head"><span class="title">Diagnostics</span>
<span class="act{h1}{off1}" id="p-roundtrip">Hibernate + revive</span><span class="act{h2}" id="m-sleep-bg">Hibernate background tabs</span><span class="act{h5}" id="p-copy">Copy all</span><span class="act{h3}" id="p-clear">Clear console</span>
<span class="btn{h4}" id="panel-close">{close}</span></div>
<div class="main"><div class="diag">{diag}</div><div class="cons">{lines}</div></div>
</body></html>"#,
        base = base_css(sh),
        h1 = hov("p-roundtrip"),
        off1 = if live_tab { "" } else { " off" },
        h2 = hov("m-sleep-bg"),
        h3 = hov("p-clear"),
        h5 = hov("p-copy"),
        h4 = hov("panel-close"),
        close = icon("close", text, 16),
    )
}
