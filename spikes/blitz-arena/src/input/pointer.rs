//! Pointer input: moves (throttled to JS), buttons, wheel, the CSS cursor and links under the
//! pointer. HTML drag and drop takes the pointer over first (src/dnd).

use super::bridge::ctx;
use super::{BUTTONS, LAST_MOVE, LAST_PTR, MOVE_JS_INTERVAL, MOVE_TO_JS, Mods, rt};
use crate::js;
use crate::engine::{App, outside_copy};
use crate::ipc::{mods_to_bits, Msg};
use blitz_dom::{BaseDocument, NodeId, local_name};
use blitz_traits::events::{
    BlitzPointerEvent, BlitzPointerId, BlitzWheelDelta, BlitzWheelEvent, BlitzWheelPhase, BlitzWheelSource, MouseEventButton, MouseEventButtons, PointerCoords, UiEventData,
};
use cursor_icon::CursorIcon;
use std::time::Instant;

pub(super) fn pointer(x: f32, y: f32, scroll: f32, button: MouseEventButton, buttons: u8, mods: Mods) -> BlitzPointerEvent {
    BlitzPointerEvent {
        id: BlitzPointerId::MOUSE,
        is_primary: true,
        // screen_y keeps the browser window's toolbar offset, which pages can read.
        coords: PointerCoords { page_x: x, page_y: y + scroll, screen_x: x, screen_y: y + super::SCREEN_TOP.load(std::sync::atomic::Ordering::Relaxed) as f32, client_x: x, client_y: y },
        button,
        buttons: MouseEventButtons::from_bits_truncate(buttons),
        mods: mods.kt(),
        details: Default::default(),
        element: Default::default(),
        active_pointers: Default::default(),
    }
}

fn button_of(b: u8) -> (MouseEventButton, u8) {
    match b {
        1 => (MouseEventButton::Auxiliary, 4),
        2 => (MouseEventButton::Secondary, 2),
        _ => (MouseEventButton::Main, 1),
    }
}

fn link_of(doc: &BaseDocument, mut n: NodeId) -> Option<String> {
    loop {
        let node = doc.get_node(n)?;
        if node.element_data().is_some_and(|el| el.name.local == local_name!("a") || el.name.local == local_name!("area")) {
            if let Some(href) = node.attr(local_name!("href")) {
                let href = href.trim();
                if href.starts_with('#') || href.to_ascii_lowercase().starts_with("javascript:") {
                    return None;
                }
                return Some(outside_copy(doc.url().join(href).ok()?.as_str()));
            }
        }
        n = node.parent?;
    }
}

impl App {

    pub fn pointer_move(&mut self, x: f32, y: f32, mods: Mods) {
        if self.remote_input(|| Msg::PointerMove { x, y, mods: mods_to_bits(mods) }) {
            return;
        }
        if crate::dnd::moved(self, x, y, mods) {
            return; // an HTML drag runs (src/dnd)
        }
        let (x, y) = self.page_xy(x, y); // zoom/DPI (src/chrome)
        let ok = LAST_MOVE.get().is_none_or(|t| t.elapsed() >= MOVE_JS_INTERVAL);
        if ok {
            LAST_MOVE.set(Some(Instant::now()));
        }
        MOVE_TO_JS.set(ok);
        LAST_PTR.set(Some((x, y, mods)));
        let b = BUTTONS.get();
        self.ui(|s| UiEventData::PointerMove(pointer(x, y, s, MouseEventButton::Main, b, mods)));
        MOVE_TO_JS.set(true);
        if b & 1 != 0 {
            self.sel_from_blitz();
        }
    }

    pub fn pointer_down(&mut self, x: f32, y: f32, button: u8, mods: Mods) {
        if self.remote_input(|| Msg::PointerDown { x, y, button, mods: mods_to_bits(mods) }) {
            return;
        }
        crate::caret::reset();
        crate::dnd::press(self, x, y, button); // a press may start an HTML drag (src/dnd)
        let (x, y) = self.page_xy(x, y);
        let (btn, bit) = button_of(button);
        LAST_PTR.set(Some((x, y, mods)));
        BUTTONS.set(BUTTONS.get() | bit);
        let b = BUTTONS.get();
        self.ui(|s| UiEventData::PointerDown(pointer(x, y, s, btn, b, mods)));
        self.sel_from_blitz();
        crate::dnd::pressed(self);
    }

    /// The last right-click wants the browser's context menu (the page did not cancel it).
    pub fn take_context_menu(&mut self) -> bool {
        super::CONTEXT_MENU.replace(false)
    }

    pub fn pointer_up(&mut self, x: f32, y: f32, button: u8, mods: Mods) {
        super::CONTEXT_MENU.set(false);
        if self.remote_input(|| Msg::PointerUp { x, y, button, mods: mods_to_bits(mods) }) {
            // ponytail: the process does not report a cancelled contextmenu; always ours.
            super::CONTEXT_MENU.set(button == 2);
            return;
        }
        let (_, bit) = button_of(button);
        BUTTONS.set(BUTTONS.get() & !bit);
        if crate::dnd::released(self, x, y, button, mods) {
            return; // the drop of an HTML drag (src/dnd)
        }
        let (x, y) = self.page_xy(x, y);
        let (btn, _) = button_of(button);
        let b = BUTTONS.get();
        self.ui(|s| UiEventData::PointerUp(pointer(x, y, s, btn, b, mods)));
        self.sel_from_blitz();
    }

    /// The DOM Selection follows Blitz's text selection after a press or drag (src/editing).
    fn sel_from_blitz(&mut self) {
        self.with_page(|p| {
            // A press inside a frame selects in the frame's document.
            let focused = crate::frames::focused_document(p);
            if focused != p {
                crate::jsdom::ensure_ctx(focused);
                super::ensure_shim(rt(focused));
                crate::editing::caret::focus_editable_body(rt(focused));
            }
            let r = rt(focused);
            if crate::editing::caret::from_blitz(r) && r.js.has_ctx() {
                js::call(ctx(r), "__sarko_sel_bump", 0.0, None);
            }
        });
    }

    /// An HTML drag took the pointer over (src/dnd): pointercancel; :active and capture end.
    pub(crate) fn pointer_cancel(&mut self, x: f32, y: f32) {
        let (x, y) = self.page_xy(x, y);
        let b = BUTTONS.get();
        self.ui(|s| UiEventData::PointerCancel(pointer(x, y, s, MouseEventButton::Main, b, Mods::default())));
    }

    /// The pointer left the page area (into the chrome or out of the window).
    pub fn pointer_leave(&mut self) {
        if self.remote_input(|| Msg::PointerLeave) {
            return;
        }
        crate::dnd::cancel(self);
        BUTTONS.set(0);
        LAST_PTR.set(None);
        self.ui(|s| UiEventData::PointerLeave(pointer(-1.0, -1.0, s, MouseEventButton::Main, 0, Mods::default())));
    }

    /// Wheel at (x, y) by (dx, dy) pixels; positive dy scrolls down (DOM deltaY). Scrolls the
    /// innermost scrollable box under the pointer, chaining to the viewport.
    pub fn wheel(&mut self, x: f32, y: f32, dx: f64, dy: f64) {
        if self.remote_input(|| Msg::Wheel { x, y, dy: dy as f32 }) {
            return;
        }
        let (x, y) = self.page_xy(x, y);
        let b = BUTTONS.get();
        self.ui(|s| {
            let ptr = pointer(x, y, s, MouseEventButton::Main, b, Mods::default());
            UiEventData::Wheel(BlitzWheelEvent {
                delta: BlitzWheelDelta::Pixels(-dx, -dy),
                phase: BlitzWheelPhase::Moved,
                source: BlitzWheelSource::Wheel,
                coords: ptr.coords,
                buttons: ptr.buttons,
                mods: ptr.mods,
                element: Default::default(),
            })
        });
    }

    /// CSS cursor over the hovered element.
    pub fn cursor(&self) -> CursorIcon {
        if let Some(c) = crate::dnd::cursor() {
            return c;
        }
        if let Some(t) = self.remote_tab(self.active) {
            return t.cursor.parse().unwrap_or(CursorIcon::Default);
        }
        let tab = &self.tabs[self.active];
        match (tab.arena(), tab.root()) {
            (Some(a), Some(r)) => a.enter(|| r.doc.get_cursor()).unwrap_or(CursorIcon::Default),
            _ => CursorIcon::Default,
        }
    }

    /// URL of the link under the pointer (status bar).
    pub fn hover_link(&self) -> Option<String> {
        if let Some(t) = self.remote_tab(self.active) {
            return (!t.hover.is_empty()).then(|| t.hover.clone());
        }
        let tab = &self.tabs[self.active];
        let (a, r) = (tab.arena()?, tab.root()?);
        a.enter(|| link_of(&r.doc, r.doc.get_hover_node_id()?))
    }

    /// URL of the link at page coordinates (middle-click, ctrl+click).
    pub fn link_at(&self, x: f32, y: f32) -> Option<String> {
        let (x, y) = self.page_xy(x, y);
        let tab = &self.tabs[self.active];
        let (a, r) = (tab.arena()?, tab.root()?);
        a.enter(|| {
            let hit = r.doc.hit(x, y + r.scroll as f32)?;
            link_of(&r.doc, hit.node_id)
        })
    }

}
