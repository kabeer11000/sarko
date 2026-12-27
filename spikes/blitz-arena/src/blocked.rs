//! The shell while the engine is blocked (tasks/todo.md, "UI thread", C2): the render thread
//! shows a clicked tab's last frame, text typed in the address bar, the hovered button and a
//! moving loading bar, drawn over the shown frame (render/press_mark.rs) from a plain snapshot.
//!
//! - The engine publishes a `Shell` with each built chrome and marks its loop turns
//!   (`busy`/`idle`). A turn longer than `BLOCKED` counts as blocked.
//! - The window thread records input under the numbers of src/press.rs; what the engine has not
//!   put into a frame yet (`n > acked`) is replayed over the snapshot (`view`).
//! - The input itself still goes to the engine, which executes it when it is free: nothing here
//!   is a second state to reconcile.
//!
//! System heap only: no arena is entered and no Stylo runs on these threads (invariant 5).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use crate::press::Rect;

/// An engine turn older than this (ms) is a block.
const BLOCKED_MS: u64 = 30;

#[derive(Clone, Default)]
pub struct Tab {
    pub id: u64,
    pub rect: Rect,
    pub url: String,
}

/// What the built chrome shows, window device px.
#[derive(Clone, Default)]
pub struct Shell {
    pub tabs: Vec<Tab>,
    pub active: u64,
    /// First row of the page.
    pub page_top: u32,
    /// The address bar, and the part of it its text is drawn in.
    pub url: Rect,
    pub field: Rect,
    pub font: f32,
    pub ink: u32,
    pub paper: u32,
    pub accent: u32,
    /// The text being edited and the caret (chars); None: the bar has no focus.
    pub edit: Option<(String, usize, bool)>,
    /// Loading bar: its row (full window width) and how far it is (0..1).
    pub bar: Option<(Rect, f32)>,
    /// Pressable boxes (hover).
    pub hits: Vec<Rect>,
}

pub enum Input {
    Press(f32, f32),
    Char(char),
    Backspace,
    /// Ctrl+L.
    Focus,
}

/// What to draw over the shown frame.
#[derive(Default, PartialEq, Debug)]
pub struct View {
    /// Tab whose last frame replaces the page.
    pub tab: Option<u64>,
    /// Address bar text, and the caret (chars).
    pub field: Option<(String, usize)>,
    pub hover: Option<Rect>,
    /// The loading bar, filled this far in px.
    pub bar: Option<(Rect, u32)>,
}

#[derive(Default)]
struct State {
    shell: Shell,
    since: Option<Instant>,
    input: Vec<(u64, Input, Instant)>,
    pointer: (f32, f32),
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// ms since `epoch` at which the engine's turn began, plus 1; 0: it is waiting for input.
static TURN: AtomicU64 = AtomicU64::new(0);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// The engine begins a turn. Never called: nothing here is ever drawn.
pub fn busy() {
    TURN.store(now_ms() + 1, Relaxed);
}

/// The engine waits for input (not blocked, however long).
pub fn idle() {
    TURN.store(0, Relaxed);
    // What the engine has taken is done, whether or not it made a frame: never replay it.
    let taken = crate::press::taken();
    if let Some(s) = state().as_mut() {
        s.input.retain(|i| i.0 > taken);
    }
}

/// The engine is in a turn (it may turn out long).
pub fn in_turn() -> bool {
    TURN.load(Relaxed) != 0
}

pub fn blocked() -> bool {
    turn_ms() >= BLOCKED_MS
}

fn turn_ms() -> u64 {
    let t = TURN.load(Relaxed);
    if t == 0 { 0 } else { (now_ms() + 1).saturating_sub(t) }
}

/// The font pack as the engine mapped it (mapping it twice is an error).
static FONTS: std::sync::OnceLock<crate::engine::Files> = std::sync::OnceLock::new();

pub(crate) fn set_fonts(files: &crate::engine::Files) {
    FONTS.get_or_init(|| crate::arena::outside(|| files.clone()));
}

pub(crate) fn fonts() -> Option<&'static crate::engine::Files> {
    FONTS.get()
}

/// The tab the chrome shows as active, and the first row of the page.
pub(crate) fn active() -> (u64, u32) {
    state().as_ref().map_or((0, 0), |s| (s.shell.active, s.shell.page_top))
}

/// Set `into` to tab `id`'s URL as the chrome shows it.
pub(crate) fn url(id: u64, into: &mut String) {
    let s = state();
    let url = s.as_ref().and_then(|s| s.shell.tabs.iter().find(|t| t.id == id)).map_or("", |t| t.url.as_str());
    if into != url {
        url.clone_into(into);
    }
}

/// The engine: `shell` must be on the system heap.
pub fn publish(shell: Shell) {
    let mut s = state();
    let s = s.get_or_insert_with(State::default);
    (s.shell, s.since) = (shell, Some(Instant::now()));
}

/// The window thread: input number `n` (src/press.rs `next`).
pub fn input(n: u64, input: Input) {
    if let Some(s) = state().as_mut() {
        if s.input.len() < 256 {
            s.input.push((n, input, Instant::now()));
        }
    }
    crate::offthread::wake();
}

/// The window thread: where the pointer is (window device px).
pub fn pointer(x: f32, y: f32) {
    let moved = state().as_mut().is_some_and(|s| std::mem::replace(&mut s.pointer, (x, y)) != (x, y));
    if moved && in_turn() {
        crate::offthread::wake();
    }
}

fn inside(r: Rect, x: f32, y: f32) -> bool {
    x >= r.0 as f32 && x < (r.0 + r.2) as f32 && y >= r.1 as f32 && y < (r.1 + r.3) as f32
}

/// The snapshot and what to draw over the shown frame, which holds input up to `acked` and tab
/// `shown` (0: none yet), with (`marked`) or without something of ours over it. Something while
/// the engine is blocked, and until its answer is on screen: a new turn begins before the
/// waiting click runs, and the chrome says "active" before that tab's frame is shown. Taking
/// the clicked tab away in between flashed the tab left behind.
pub fn view(acked: u64, shown: u64, marked: bool) -> (Shell, View) {
    state().as_mut().map_or_else(Default::default, |s| s.view(turn_ms(), acked, shown, marked))
}

impl State {
    /// `turn`: how long the engine's turn has lasted, ms.
    fn view(&mut self, turn: u64, acked: u64, shown: u64, marked: bool) -> (Shell, View) {
        let s = self;
        s.input.retain(|i| i.0 > acked);
        let late = |t: Instant| t.elapsed().as_millis() as u64 >= BLOCKED_MS;
        let waiting = s.input.first().is_some_and(|i| late(i.2));
        let switching = shown != 0 && s.shell.active != shown && (marked || s.since.is_some_and(late));
        if turn < BLOCKED_MS && !waiting && !switching {
            return (s.shell.clone(), View::default());
        }
        let mut v = replay(&s.shell, shown, s.input.iter().map(|i| &i.1), s.pointer, s.since.map_or(0.0, |t| t.elapsed().as_secs_f32()));
        // Not at once: a heavy animating page has long turns too.
        if turn < 200 {
            v.hover = None;
        }
        (s.shell.clone(), v)
    }
}

/// Milliseconds since the oldest input not in a frame yet.
pub(crate) fn oldest_ms() -> f64 {
    state().as_ref().and_then(|s| s.input.first()).map_or(0.0, |i| i.2.elapsed().as_secs_f64() * 1e3)
}

/// `shown`: the tab of the shown frame (0: the active one).
fn replay<'a>(sh: &Shell, shown: u64, input: impl Iterator<Item = &'a Input>, pointer: (f32, f32), age: f32) -> View {
    // (text, caret, all selected)
    let mut edit = sh.edit.clone();
    let mut tab = sh.active;
    let mut url = sh.tabs.iter().find(|t| t.id == sh.active).map_or(String::new(), |t| t.url.clone());
    let mut changed = false;
    for i in input {
        match *i {
            Input::Press(x, y) => {
                if inside(sh.url, x, y) {
                    if edit.is_none() {
                        edit = Some((url.clone(), url.chars().count(), true));
                        changed = true;
                    }
                } else {
                    changed |= edit.take().is_some();
                    if let Some(t) = sh.tabs.iter().find(|t| inside(t.rect, x, y)) {
                        (tab, url) = (t.id, t.url.clone());
                        changed = true;
                    }
                }
            }
            Input::Focus => {
                edit = Some((url.clone(), url.chars().count(), true));
                changed = true;
            }
            Input::Char(c) => {
                if let Some((text, caret, all)) = &mut edit {
                    if std::mem::take(all) {
                        text.clear();
                        *caret = 0;
                    }
                    let at = text.char_indices().nth(*caret).map_or(text.len(), |c| c.0);
                    text.insert(at, c);
                    *caret += 1;
                    changed = true;
                }
            }
            Input::Backspace => {
                if let Some((text, caret, all)) = &mut edit {
                    if std::mem::take(all) {
                        text.clear();
                        *caret = 0;
                    } else if *caret > 0
                        && let Some((at, _)) = text.char_indices().nth(*caret - 1)
                    {
                        text.remove(at);
                        *caret -= 1;
                    }
                    changed = true;
                }
            }
        }
    }
    let field = changed.then(|| edit.map_or_else(|| (url, usize::MAX), |e| (e.0, e.1)));
    let hover = sh.hits.iter().rev().find(|r| inside(**r, pointer.0, pointer.1)).copied();
    // Creeps towards 90% like the engine's own bar (chrome/progress.rs).
    let bar = sh.bar.map(|(r, v)| (r, ((v + (0.9 - v).max(0.0) * (1.0 - (-age / 4.0).exp())) * r.2 as f32) as u32));
    let shown = if shown == 0 { sh.active } else { shown };
    View { tab: (tab != shown).then_some(tab), field, hover, bar }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_replays_over_the_snapshot() {
        let tab = |id, x, url: &str| Tab { id, rect: (x, 0, 100, 30), url: url.into() };
        let sh = Shell { tabs: vec![tab(1, 0, "a.com"), tab(2, 100, "b.com")], active: 1, url: (0, 40, 500, 30), ..Default::default() };
        let run = |i: &[Input]| replay(&sh, 1, i.iter(), (-1.0, -1.0), 0.0);
        assert_eq!(run(&[]), View::default());
        assert_eq!(run(&[Input::Char('x')]).field, None); // the page's text
        let v = run(&[Input::Press(150.0, 5.0)]);
        assert_eq!((v.tab, v.field), (Some(2), Some(("b.com".into(), usize::MAX))));
        let v = run(&[Input::Press(10.0, 50.0), Input::Char('h'), Input::Char('i'), Input::Char('!'), Input::Backspace]);
        assert_eq!(v.field, Some(("hi".into(), 2)));
    }

    #[test]
    fn a_clicked_tab_stays_until_its_frame_is_shown() {
        let tab = |id, x| Tab { id, rect: (x, 0, 100, 30), url: "a.com".into() };
        let shell = |active| Shell { tabs: vec![tab(1, 0), tab(2, 100)], active, ..Default::default() };
        let mut s = State { shell: shell(1), since: Some(Instant::now()), ..Default::default() };
        s.input.push((1, Input::Press(150.0, 5.0), Instant::now()));
        assert_eq!(s.view(0, 0, 1, false).1.tab, None); // an engine that is not blocked gets a moment
        std::thread::sleep(std::time::Duration::from_millis(BLOCKED_MS + 5));
        assert_eq!(s.view(0, 0, 1, true).1.tab, Some(2)); // a new turn, the click still waits
        (s.shell, s.since) = (shell(2), Some(Instant::now()));
        s.input.clear(); // done (`idle`), its frame not shown yet
        assert_eq!(s.view(0, 0, 1, true).1.tab, Some(2));
        assert_eq!(s.view(0, 1, 2, true).1.tab, None);
    }
}
