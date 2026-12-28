//! HTML drag and drop (dnd stream, tasks/dnd.md): the native half of the processing model,
//! https://html.spec.whatwg.org/multipage/dnd.html#drag-and-drop-processing-model.
//!
//! What pages see (DataTransfer and its item list, DragEvent, the draggable attribute, the
//! drag/dragenter/dragleave/dragover/drop/dragend steps) is webstd/dnd.js. This side decides
//! when a drag starts, feeds pointer and OS drags into the page, draws the drag image and does
//! the text-control default actions:
//! - `press` (pointer down) remembers the selection under the pointer, which Blitz collapses
//!   on mousedown; a cancelled mousedown never starts a drag.
//! - A move past THRESHOLD asks the page (`__sarko_dnd(1)`), which finds the source (selection,
//!   draggable element, link, image) and fires dragstart. If that is not cancelled the press
//!   ends for Blitz (pointercancel) and, until the release, moves and the release are the
//!   drag's: no mouse events, no selection extension, no click.
//! - `__sarko_dnd(2 move, 3 drop, 4 cancel, 5 OS drag entered, 6 left the window, 7 ended
//!   outside)` return the current drag operation (0 none, 1 copy, 2 move, 3 link), shown as
//!   the cursor and told to OS sources.
//! - A page drag whose pointer leaves the window continues as an OS drag (`drag_out`).
//! - Drags from other applications (os/windows.rs, OLE IDropTarget) arrive as `OsEvent`s that
//!   `os_tick` replays through the same steps; dropped files' bytes go to the page at the drop.
//!
//! State is per thread on the system heap (invariant 4: drag images are pixels outside the
//! arenas). The page's half (drag data store, targets) lives in its JS heap inside the tab
//! arena, so nothing here needs saving with a snapshot; drags never span one.
//! Native ops 800-803 (jsdom.rs dispatcher): see `native`.

#[cfg(windows)]
#[path = "os/windows.rs"]
pub mod os;
pub mod selftest;

use crate::engine::{App, chrome_h, Root, outside_copy};
use crate::input::{CursorIcon, Mods};
use crate::js::{self, Arg, Ret};
use blitz_dom::{BaseDocument, NodeId};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use vello::peniko::ImageData;

/// Pointer travel (CSS px, either axis) before a press becomes a drag: Windows' SM_CXDRAG /
/// SM_CYDRAG default, which Chromium uses too.
const THRESHOLD: f32 = 4.0;
/// Opacity of the drag image.
const IMAGE_ALPHA: f32 = 0.65;
/// Dropped files larger than this reach the page empty.
// ponytail: whole files are read on the main thread at the drop; stream them (forms' file
// dialog reads on a thread) if dropping large videos matters.
const MAX_FILE: u64 = 256 << 20;

/// A selected text range a press landed in: text-control byte range or page selection.
struct Sel {
    text: String,
    input: Option<(NodeId, usize, usize)>,
    page: Option<(NodeId, usize, NodeId, usize)>,
}

struct Pending {
    tab: u64,
    /// Window CSS px of the press.
    at: (f32, f32),
    prevented: bool,
    sel: Option<Sel>,
}

struct Active {
    tab: u64,
    /// Window CSS px of the pointer.
    at: (f32, f32),
    op: u8,
    /// A drag from another application: its files (read at the drop).
    os: Option<Vec<PathBuf>>,
    img: Option<Img>,
    /// The dragged text-control range; a move deletes it at the end.
    input: Option<(NodeId, usize, usize)>,
}

struct Img {
    data: ImageData,
    /// Device px from the image's corner to the pointer.
    off: (f64, f64),
}

enum Phase {
    Idle,
    Pending(Pending),
    Active(Active),
}

thread_local! {
    static DRAG: RefCell<Phase> = const { RefCell::new(Phase::Idle) };
    /// The drag image the page chose during dragstart (op 800): node, pointer offset (CSS px).
    static IMAGE: Cell<Option<(u64, f64, f64)>> = const { Cell::new(None) };
}

/// A drag from another application over the window, in client device pixels.
pub enum OsEvent {
    Enter { files: Vec<PathBuf>, text: Option<String>, x: f32, y: f32, mods: Mods },
    Over { x: f32, y: f32, mods: Mods },
    Leave,
    Drop { x: f32, y: f32, mods: Mods },
}

/// What a page drag that left the window offers other applications (op 803). `allowed` uses
/// the DROPEFFECT bits: 1 copy, 2 move, 4 link.
#[derive(Clone, Debug, Default)]
pub struct Out {
    pub text: Option<String>,
    pub url: Option<String>,
    pub allowed: u8,
}

thread_local! {
    static OUT: RefCell<Option<Out>> = const { RefCell::new(None) };
    /// Tests: stands in for the OS drag (os::drag_out), returning the operation performed.
    static OUT_HOOK: Cell<Option<fn(&Out) -> u8>> = const { Cell::new(None) };
}

static OS_QUEUE: Mutex<Vec<OsEvent>> = Mutex::new(Vec::new());
/// The current drag operation of an OS drag, for the OLE callbacks to report to the source.
pub static OS_OP: AtomicU8 = AtomicU8::new(0);

/// Queue an OS drag event for `os_tick` (the OLE target; tests push fake ones).
pub fn os_push(e: OsEvent) {
    OS_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push(e);
    crate::chrome::win::wake_window(); // the OLE target runs on the window's thread
}

fn rt<'a>(p: *mut Root) -> &'a mut Root {
    // SAFETY: with_page and the native dispatcher pass the live root of the active tab.
    unsafe { &mut *p }
}

fn tab_id(app: &App) -> u64 {
    app.tabs[app.active].id
}

/// Page-area CSS px to the document's client CSS px (zoom).
fn client(app: &App, (x, y): (f32, f32)) -> (f32, f32) {
    app.page_xy(x, y)
}

fn mods_json(m: Mods) -> String {
    format!(r#""ctrl":{},"shift":{},"alt":{}"#, m.ctrl, m.shift, m.alt)
}

fn active() -> bool {
    DRAG.with(|d| matches!(*d.borrow(), Phase::Active(_)))
}

/// Run a step of webstd/dnd.js; -1 when the page has no drag (navigated, no JS).
fn page(app: &mut App, code: u8, json: &str) -> f64 {
    let v = app
        .with_page(|p| {
            let r = rt(p);
            if !r.js.has_ctx() {
                return -1.0;
            }
            js::call(r.js.ctx as *mut js::Context, "__sarko_dnd", code as f64, Some(json))
        })
        .unwrap_or(-1.0);
    app.content_dirty = true;
    v
}

fn end(app: &mut App) {
    DRAG.with(|d| *d.borrow_mut() = Phase::Idle);
    app.content_dirty = true;
}

// ---------------------------------------------------------------------------------------
// Pointer drags (hooks in input.rs).

/// input.rs `pointer_down`, before dispatch: a main-button press may start a drag.
pub(crate) fn press(app: &mut App, wx: f32, wy: f32, button: u8) {
    if button != 0 || active() {
        return;
    }
    let (x, y) = client(app, (wx, wy));
    let sel = app.with_page(|p| selection_at(rt(p), x, y)).flatten();
    let tab = tab_id(app);
    DRAG.with(|d| *d.borrow_mut() = Phase::Pending(Pending { tab, at: (wx, wy), prevented: false, sel }));
}

/// The selection a press at client (x, y) landed in. Read before Blitz collapses it.
fn selection_at(r: &Root, x: f32, y: f32) -> Option<Sel> {
    let doc = &r.doc;
    let (px, py) = (x, y + r.scroll as f32);
    let hit = doc.hit(px, py)?;
    if let Some(t) = doc.get_node(hit.node_id).and_then(|n| n.element_data()).and_then(|e| e.text_input_data()) {
        let s = t.editor.raw_selection();
        if s.is_collapsed() {
            return None;
        }
        let range = s.text_range();
        return Some(Sel { text: outside_copy(t.editor.selected_text()?), input: Some((hit.node_id, range.start, range.end)), page: None });
    }
    let ranges = doc.get_text_selection_ranges();
    let (node, off) = doc.find_text_position(px, py)?;
    if !ranges.iter().any(|&(n, s, e)| n == node && s <= off && off < e) {
        return None;
    }
    let (first, last) = (ranges.first()?, ranges.last()?);
    Some(Sel { text: outside_copy(&doc.get_selected_text()?), input: None, page: Some((first.0, first.1, last.0, last.2)) })
}

/// input.rs `pointer_down`, after dispatch: in a text control only a press inside the
/// selected range drags it (Blitz has put the caret where the press landed).
pub(crate) fn pressed(app: &mut App) {
    let input = DRAG.with(|d| match &*d.borrow() {
        Phase::Pending(Pending { sel: Some(Sel { input: Some(i), .. }), .. }) => Some(*i),
        _ => None,
    });
    let Some((id, s, e)) = input else { return };
    let inside = app.tabs[app.active].root().is_some_and(|r| caret(&r.doc, id).is_some_and(|c| s <= c && c < e));
    if !inside {
        DRAG.with(|d| {
            if let Phase::Pending(p) = &mut *d.borrow_mut() {
                p.sel = None;
            }
        });
    }
}

/// input.rs Bridge: page JS cancelled the mousedown, so it cannot start a drag.
pub(crate) fn mousedown_prevented() {
    DRAG.with(|d| {
        if let Phase::Pending(p) = &mut *d.borrow_mut() {
            p.prevented = true;
        }
    });
}

/// input.rs `pointer_move` (page-area CSS px): true if a drag took the move.
pub(crate) fn moved(app: &mut App, wx: f32, wy: f32, mods: Mods) -> bool {
    let tab = tab_id(app);
    let step = DRAG.with(|d| match &mut *d.borrow_mut() {
        Phase::Active(a) if a.os.is_none() => {
            a.at = (wx, wy);
            Some(false)
        }
        Phase::Pending(p) if p.tab == tab && !p.prevented => ((wx - p.at.0).abs() > THRESHOLD || (wy - p.at.1).abs() > THRESHOLD).then_some(true),
        _ => None,
    });
    match step {
        Some(true) => {
            start(app, wx, wy, mods);
            active()
        }
        Some(false) => {
            over(app, mods);
            true
        }
        None => false,
    }
}

fn start(app: &mut App, wx: f32, wy: f32, mods: Mods) {
    let Phase::Pending(p) = DRAG.with(|d| std::mem::replace(&mut *d.borrow_mut(), Phase::Idle)) else { return };
    let ((x, y), (cx, cy)) = (client(app, p.at), client(app, (wx, wy)));
    let sel = p.sel.as_ref();
    let text = sel.map_or_else(|| "null".to_string(), |s| serde_json::to_string(&s.text).unwrap_or_else(|_| "null".into()));
    let input = sel.and_then(|s| s.input);
    let json = format!(r#"{{"x":{x},"y":{y},"cx":{cx},"cy":{cy},"sel":{text},"input":{},{}}}"#, input.map_or(0, |i| i.0.as_u64()), mods_json(mods));
    IMAGE.set(None);
    if page(app, 1, &json) != 1.0 {
        return;
    }
    // The press is over for Blitz (pointercancel, :active, capture). The dragged selection
    // shows selected again; dragging an element selects nothing.
    app.pointer_cancel(wx, wy);
    app.with_page(|ptr| {
        let doc = &mut rt(ptr).doc;
        doc.clear_text_selection();
        match sel {
            Some(Sel { input: Some((id, s, e)), .. }) => doc.with_text_input(*id, |mut d| d.select_byte_range(*s, *e)),
            Some(Sel { page: Some((a, ao, b, bo)), .. }) => doc.set_text_selection(*a, *ao, *b, *bo),
            _ => {}
        }
    });
    let img = IMAGE.take().and_then(|(n, ox, oy)| snapshot(app, n, ox, oy));
    let tab = tab_id(app);
    DRAG.with(|d| *d.borrow_mut() = Phase::Active(Active { tab, at: (wx, wy), op: 0, os: None, img, input }));
    over(app, mods);
}

/// The pointer moved during a drag: drag, then dragenter/dragleave/dragover.
fn over(app: &mut App, mods: Mods) {
    let Some((tab, at)) = DRAG.with(|d| match &*d.borrow() {
        Phase::Active(a) => Some((a.tab, a.at)),
        _ => None,
    }) else {
        return;
    };
    if tab != tab_id(app) {
        return cancel_page(app);
    }
    let (x, y) = client(app, at);
    let op = page(app, 2, &format!(r#"{{"x":{x},"y":{y},{}}}"#, mods_json(mods)));
    if op < 0.0 {
        return end(app);
    }
    OS_OP.store(op as u8, Relaxed);
    DRAG.with(|d| {
        if let Phase::Active(a) = &mut *d.borrow_mut() {
            a.op = op as u8;
        }
    });
}

/// input.rs `pointer_up`: true if the release ended a drag (Blitz does not see it).
pub(crate) fn released(app: &mut App, wx: f32, wy: f32, button: u8, mods: Mods) -> bool {
    let was = DRAG.with(|d| {
        let mut d = d.borrow_mut();
        if let Phase::Active(a) = &mut *d
            && a.os.is_none()
        {
            a.at = (wx, wy);
            return true;
        }
        if button == 0 && matches!(*d, Phase::Pending(_)) {
            *d = Phase::Idle;
        }
        false
    });
    if was && button == 0 {
        let (x, y) = client(app, (wx, wy));
        page(app, 3, &format!(r#"{{"x":{x},"y":{y},{}}}"#, mods_json(mods)));
        end(app);
    }
    was
}

/// Escape, or the pointer leaving the page: a drag ends without a drop. True if one ran.
pub(crate) fn cancel(app: &mut App) -> bool {
    let (was, os) = DRAG.with(|d| match &*d.borrow() {
        Phase::Active(a) => (true, a.os.is_some()),
        _ => (false, false),
    });
    if os {
        return false; // the source application ends it
    }
    if !was {
        DRAG.with(|d| *d.borrow_mut() = Phase::Idle);
        return false;
    }
    if !drag_out(app) {
        cancel_page(app);
    }
    true
}

/// The pointer left the window during a page drag: it continues as an OS drag to other
/// applications (os/windows.rs), then ends with the operation they performed. False if it
/// left into the browser's own chrome or the page has nothing to offer.
fn drag_out(app: &mut App) -> bool {
    let hook = OUT_HOOK.get();
    #[cfg(windows)]
    let outside = hook.is_some() || os::cursor_outside();
    #[cfg(not(windows))]
    let outside = hook.is_some();
    if !outside {
        return false;
    }
    OUT.with(|o| *o.borrow_mut() = None);
    // The page leaves its current target and hands over its data (op 803).
    if page(app, 6, "{}") != 1.0 {
        return false;
    }
    let Some(out) = OUT.with(|o| o.borrow_mut().take()) else { return false };
    let op = match hook {
        Some(h) => h(&out),
        #[cfg(windows)]
        None => os::drag_out(&out),
        #[cfg(not(windows))]
        None => 0,
    };
    page(app, 7, &format!(r#"{{"op":{op}}}"#));
    end(app);
    true
}

/// Tests: replace the OS drag of `drag_out`.
pub fn set_drag_out_hook(h: Option<fn(&Out) -> u8>) {
    OUT_HOOK.set(h);
}

fn cancel_page(app: &mut App) {
    page(app, 4, "{}");
    end(app);
}

/// input.rs `cursor`: the drag feedback while a page drag runs.
// ponytail: minifb's cursor set has no copy / link / no-drop shapes (browser.rs maps these to
// the arrow); a Win32 SetCursor path would show them.
pub(crate) fn cursor() -> Option<CursorIcon> {
    DRAG.with(|d| match &*d.borrow() {
        Phase::Active(a) if a.os.is_none() => Some(match a.op {
            1 => CursorIcon::Copy,
            2 => CursorIcon::Default,
            3 => CursorIcon::Alias,
            _ => CursorIcon::NoDrop,
        }),
        _ => None,
    })
}

// ---------------------------------------------------------------------------------------
// Drag image.

/// Snapshot of `node` (style and layout brought up to date first), held `(ox, oy)` CSS px
/// from its corner. Needs a Renderer (the legacy in-arena path shows no image).
fn snapshot(app: &mut App, node: u64, ox: f64, oy: f64) -> Option<Img> {
    let id = NodeId::from_u64(node);
    let rect = app
        .with_page(|p| {
            let doc = &mut rt(p).doc;
            crate::webstd::fresh(doc);
            let b = doc.get_client_bounding_rect(id)?;
            let s = doc.viewport_scroll();
            Some((b.x + s.x, b.y + s.y, b.width, b.height))
        })
        .flatten()?;
    let root = app.tabs[app.active].root()?;
    let scale = root.doc.viewport().scale_f64();
    let data = app.renderer.as_mut()?.snapshot(&root.doc, rect, IMAGE_ALPHA)?;
    Some(Img { data, off: (ox * scale, oy * scale) })
}

/// engine.rs `render_content`, after the page: the drag image under the pointer.
pub(crate) fn paint_overlay(app: &mut App) {
    let tab = tab_id(app);
    DRAG.with(|d| {
        if let Phase::Active(Active { tab: t, at, img: Some(img), .. }) = &*d.borrow()
            && *t == tab
            && let Some(r) = app.renderer.as_mut()
        {
            let s = r.scale();
            let top = chrome_h() as f32; // the frame is the window's; the page starts below it
            r.draw_image(&img.data, at.0 as f64 * s - img.off.0, (at.1 + top) as f64 * s - img.off.1);
        }
    });
}

// ---------------------------------------------------------------------------------------
// Native ops for webstd/dnd.js (inside the tab arena).

fn caret(doc: &BaseDocument, id: NodeId) -> Option<usize> {
    let t = doc.get_node(id)?.element_data()?.text_input_data()?;
    Some(t.editor.raw_selection().focus().index())
}

fn dragged_input() -> Option<(NodeId, usize, usize)> {
    DRAG.with(|d| match &*d.borrow() {
        Phase::Active(a) => a.input,
        _ => None,
    })
}

/// 800 dragImage(node, x, y): the drag image is `node` (0: none), held at (x, y).
/// 801 dropText(node, clientX, clientY, text): drop's default action on a text control, see
/// `drop_text`. 802 deleteDragged(): dragend's default action after a move out of a text
/// control: the dragged text leaves it. 803 dragOut: see `Out`.
pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    match op {
        800 => {
            IMAGE.set((arg(0).num() > 0.0).then(|| (arg(0).num() as u64, arg(1).num(), arg(2).num())));
            Ret::Undef
        }
        801 => Ret::Bool(drop_text(rt(p), NodeId::from_u64(arg(0).num().max(0.0) as u64), arg(1).num() as f32, arg(2).num() as f32, arg(3).str())),
        802 => {
            let Some((id, s, e)) = dragged_input() else { return Ret::Bool(false) };
            let doc = &mut rt(p).doc;
            let len = doc.get_node(id).and_then(|n| n.element_data()?.text_input_data().map(|t| t.editor.raw_text().len())).unwrap_or(0);
            if e > len {
                return Ret::Bool(false);
            }
            doc.with_text_input(id, |mut d| {
                d.select_byte_range(s, e);
                d.delete_selection();
            });
            mark_dirty(doc, id);
            Ret::Bool(true)
        }
        // 803 dragOut(text, url, allowed): what the drag offers other applications ('' none).
        803 => {
            let some = |s: &str| (!s.is_empty()).then(|| s.to_owned());
            let out = crate::arena::outside(|| Out { text: some(arg(0).str()), url: some(arg(1).str()), allowed: arg(2).num().clamp(0.0, 7.0) as u8 });
            crate::arena::outside(|| OUT.with(|o| *o.borrow_mut() = Some(out)));
            Ret::Undef
        }
        _ => Ret::Throw(format!("unknown native op {op}")),
    }
}

/// A drag edit is a user edit: it sets the control's dirty value flag (HTML).
fn mark_dirty(doc: &mut BaseDocument, id: NodeId) {
    if let Some(t) = doc.get_node_mut(id).and_then(|n| n.element_data_mut()).and_then(|e| e.text_input_data_mut()) {
        t.dirty = true;
        t.user_edited = true;
    }
}

/// Insert `text` into the text control `id` at client point (x, y) (its end if the point is
/// elsewhere) and focus it. False, and nothing inserted, for a drop back into the range
/// being moved.
fn drop_text(r: &mut Root, id: NodeId, x: f32, y: f32, text: &str) -> bool {
    let (px, py) = (x, y + r.scroll as f32);
    let doc = &mut r.doc;
    let Some(n) = doc.get_node(id) else { return false };
    let Some(t) = n.element_data().and_then(|e| e.text_input_data()) else { return false };
    // Hit point to the editor's coordinates, as Blitz's pointerdown does.
    let point = doc.hit(px, py).filter(|h| h.node_id == id).map(|h| {
        let l = n.final_layout();
        let (sx, sy) = if t.is_multiline { (0.0, t.scroll_offset) } else { (t.scroll_offset, 0.0) };
        (h.x - l.padding.left - l.border.left + sx, h.y - l.padding.top - l.border.top - n.text_input_v_centering_offset() as f32 + sy)
    });
    doc.with_text_input(id, |mut d| match point {
        Some((x, y)) => d.move_to_point(x, y),
        None => d.move_to_text_end(),
    });
    let at = caret(doc, id).unwrap_or(0);
    let moving = dragged_input().filter(|m| m.0 == id);
    if moving.is_some_and(|(_, s, e)| s < at && at < e) {
        return false;
    }
    doc.with_text_input(id, |mut d| d.insert_or_replace_selection(text));
    mark_dirty(doc, id);
    // Moving within one control: text inserted before the dragged range shifts it.
    if moving.is_some_and(|(_, s, _)| at <= s) {
        DRAG.with(|d| {
            if let Phase::Active(Active { input: Some(i), .. }) = &mut *d.borrow_mut() {
                i.1 += text.len();
                i.2 += text.len();
            }
        });
    }
    doc.set_focus_to(id);
    true
}

// ---------------------------------------------------------------------------------------
// Drags from other applications.

fn os_take() -> Vec<OsEvent> {
    std::mem::take(&mut *OS_QUEUE.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Process mode: the broker's OLE target queues as usual; the broker loop forwards the
/// events to the active tab's content process as `Msg::OsDrag` (answered by `Msg::DragOp`).
// ponytail: the content process reads dropped files itself by path; a sandboxed content
// process needs the broker to send the bytes instead.
pub fn os_take_msgs() -> Vec<crate::ipc::Msg> {
    use crate::ipc::{Msg, mods_to_bits};
    let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
    os_take()
        .into_iter()
        .map(|e| match e {
            OsEvent::Enter { files, text, x, y, mods } => Msg::OsDrag { kind: 0, x, y, mods: mods_to_bits(mods), files: files.iter().map(|f| s(f)).collect(), text: text.unwrap_or_default() },
            OsEvent::Over { x, y, mods } => Msg::OsDrag { kind: 1, x, y, mods: mods_to_bits(mods), files: Vec::new(), text: String::new() },
            OsEvent::Leave => Msg::OsDrag { kind: 2, x: 0.0, y: 0.0, mods: 0, files: Vec::new(), text: String::new() },
            OsEvent::Drop { x, y, mods } => Msg::OsDrag { kind: 3, x, y, mods: mods_to_bits(mods), files: Vec::new(), text: String::new() },
        })
        .collect()
}

/// Content process: a forwarded `Msg::OsDrag` back into an event.
pub(crate) fn os_event(kind: u8, x: f32, y: f32, mods: Mods, files: Vec<String>, text: String) -> OsEvent {
    match kind {
        0 => OsEvent::Enter { files: files.into_iter().map(PathBuf::from).collect(), text: (!text.is_empty()).then_some(text), x, y, mods },
        1 => OsEvent::Over { x, y, mods },
        3 => OsEvent::Drop { x, y, mods },
        _ => OsEvent::Leave,
    }
}

/// input.rs `tick_input`: replay the OS drag events queued since the last frame.
pub(crate) fn os_tick(app: &mut App) {
    if app.remote_tab(app.active).is_some() {
        for m in os_take_msgs() {
            app.remote_input(|| m); // the page's process handles the drag
        }
        return;
    }
    let events = os_take();
    for e in events {
        // OS events are window device px.
        let (s, top) = (app.scale() as f32, chrome_h() as f32);
        let os_drag = DRAG.with(|d| matches!(&*d.borrow(), Phase::Active(a) if a.os.is_some()));
        match e {
            OsEvent::Enter { files, text, x, y, mods } => {
                if active() {
                    continue;
                }
                let meta: Vec<String> = files.iter().map(|f| file_json(f)).collect();
                let text = text.map_or_else(|| "null".to_string(), |t| serde_json::to_string(&t).unwrap_or_else(|_| "null".into()));
                if page(app, 5, &format!(r#"{{"files":[{}],"text":{text}}}"#, meta.join(","))) < 0.0 {
                    continue;
                }
                let tab = tab_id(app);
                DRAG.with(|d| *d.borrow_mut() = Phase::Active(Active { tab, at: (x / s, y / s - top), op: 0, os: Some(files), img: None, input: None }));
                over(app, mods);
            }
            OsEvent::Over { x, y, mods } if os_drag => {
                set_at((x / s, y / s - top));
                over(app, mods);
            }
            OsEvent::Leave if os_drag => cancel_page(app),
            OsEvent::Drop { x, y, mods } if os_drag => {
                set_at((x / s, y / s - top));
                over(app, mods);
                let files = DRAG.with(|d| match &mut *d.borrow_mut() {
                    Phase::Active(a) => a.os.take().unwrap_or_default(),
                    _ => Vec::new(),
                });
                for (i, f) in files.iter().enumerate() {
                    let bytes = match std::fs::metadata(f) {
                        Ok(m) if m.len() <= MAX_FILE => std::fs::read(f).unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    app.with_page(|p| {
                        let r = rt(p);
                        if r.js.has_ctx() {
                            js::call_bytes(r.js.ctx as *mut js::Context, "__sarko_dnd_file", i as f64, &bytes);
                        }
                    });
                }
                let at = DRAG.with(|d| match &*d.borrow() {
                    Phase::Active(a) => a.at,
                    _ => (0.0, 0.0),
                });
                let (x, y) = client(app, at);
                let op = page(app, 3, &format!(r#"{{"x":{x},"y":{y},{}}}"#, mods_json(mods)));
                OS_OP.store(op.max(0.0) as u8, Relaxed);
                end(app);
            }
            _ => {}
        }
    }
}

fn set_at(at: (f32, f32)) {
    DRAG.with(|d| {
        if let Phase::Active(a) = &mut *d.borrow_mut() {
            a.at = at;
        }
    });
}

/// {"name", "type", "size", "mtime"} of a dropped file (type from the extension).
fn file_json(f: &std::path::Path) -> String {
    let name = f.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let m = std::fs::metadata(f).ok();
    let mtime = m.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_millis() as f64);
    format!(
        r#"{{"name":{},"type":"{}","size":{},"mtime":{mtime}}}"#,
        serde_json::to_string(&name).unwrap_or_else(|_| "\"\"".into()),
        crate::forms::mime_of(&name),
        m.map_or(0, |m| m.len().min(MAX_FILE + 1)),
    )
}
