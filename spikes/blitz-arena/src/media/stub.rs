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
