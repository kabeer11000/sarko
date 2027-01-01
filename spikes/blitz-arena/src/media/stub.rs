//! Temporary stand-in for media/mod.rs while it is brought to compile (keeps the tree building).
use crate::engine::Root;
use crate::js::{Arg, Ret};

pub fn native(_: *mut Root, op: i32, _: &[Arg]) -> Ret {
    Ret::Throw(format!("media op {op} unavailable"))
}
pub fn audible(_slot: usize) -> bool {
    false
}
pub fn set_visibility(_slot: usize, _doc: &blitz_dom::BaseDocument, _hidden: bool) {}
pub mod selftest {
    pub fn run(_: &mut crate::engine::App, _: bool) -> bool {
        false
    }
}
pub fn on_close(_slot: usize) {}

/// No decoders to probe here (media/mod.rs `warm`).
pub fn warm() {}
pub fn installed_mask() -> u64 {
    0
}
pub fn preset_installed(_: u64) {}
pub struct Req<'a> {
    pub op: u16,
    pub h: f64,
    pub sb: u32,
    pub a: f64,
    pub b: f64,
    pub data: &'a [u8],
}
pub type Remote = Box<dyn Fn(Req, bool) -> Option<Vec<u8>> + Send + Sync>;
pub fn set_remote(_: Remote) {}
pub fn serve(_: u32, _: Req) -> Option<Vec<u8>> {
    None
}
pub fn gone(_: u32) {}
pub fn has_broker() -> bool {
    false
}
pub fn audio(_: u64, _: u32, _: u16, _: &[f32], _: bool) -> Option<f64> {
    None
}
pub fn owner(pid: u32) -> usize {
    1 << 40 | pid as usize
}
pub fn remote_out(_: u32, _: f64, _: (u32, u32)) -> Option<std::sync::Arc<crate::render::video::Out>> {
    None
}
pub const OP_FETCH: u16 = 230;
pub const OP_IMAGE_SIZE: u16 = 234;
pub const OP_IMAGE: u16 = 235;
pub fn image(_: u16, _: &[u8], _: usize) -> Option<Vec<u8>> {
    None
}
pub fn cuts_videos() -> bool {
    false
}
pub(crate) fn handle_of(_: &std::sync::Arc<crate::render::video::Out>) -> f64 {
    0.0
}
pub fn player_count() -> usize {
    0
}
