//! Stand-in for media/mod.rs when the `media-wip` feature is off (media.js then does nothing).
use crate::engine::Root;
use crate::js::{Arg, Ret};

pub fn native(_: *mut Root, op: i32, _: &[Arg]) -> Ret {
    Ret::Throw(format!("media op {op} unavailable"))
}
pub struct Lent;
pub fn lend_frames(_: usize, _: &mut blitz_dom::BaseDocument) -> Lent {
    Lent
}
pub fn return_frames(_: &mut blitz_dom::BaseDocument, _: Lent) {}
pub fn controls(_: &mut impl anyrender::PaintScene, _: usize, _: &blitz_dom::BaseDocument, _: f64, _: f64) {}
pub mod selftest {
    pub fn run(_: &mut crate::engine::App, _: bool) -> bool {
        false
    }
}
