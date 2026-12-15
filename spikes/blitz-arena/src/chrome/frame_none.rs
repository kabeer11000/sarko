//! Non-Windows stand-in for frame.rs: no frameless window yet (minifb draws the title bar), so
//! the tab strip keeps its own row. ponytail: native X11/Wayland decorations are Linux Phase 3
//! (tasks/platform-ports.md).

pub const BUTTON_W: f32 = 46.0;
pub const ROW_H: f32 = 38.0;
pub const MIN_DRAG: f32 = 32.0;

pub fn active() -> bool {
    false
}
pub fn window() -> usize {
    0
}
pub fn maximized() -> bool {
    false
}
pub fn hover() -> (u8, bool) {
    (0, false)
}
pub fn take_changed() -> bool {
    false
}
pub fn publish(_scale: f32, _width_css: f32, _tabs_end: f32, _tab_top: f32, _popup: bool) {}
pub fn install(_hwnd: usize) {}
