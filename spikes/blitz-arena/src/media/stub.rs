//! Temporary stand-in for media/mod.rs while it is brought to compile (keeps the tree building).
use crate::engine::Root;
use crate::js::{Arg, Ret};

pub fn native(_: *mut Root, op: i32, _: &[Arg]) -> Ret {
    Ret::Throw(format!("media op {op} unavailable"))
}
pub mod selftest {
    pub fn run(_: &mut crate::engine::App, _: bool) -> bool {
        false
    }
}
