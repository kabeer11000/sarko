//! Temporary no-op stand-in for the web module while it is being brought up (feature
//! `web-wip` selects the real one). Keeps the shared tree compiling.
use crate::engine::{App, Root};
use crate::js::{self, Arg, Ret};

pub fn capture(_: *mut js::Context) {}
pub fn install(_: *mut js::Context) {}
pub fn frame(_: &App) {}
pub fn flush_profile() {}
pub fn tick(_: *mut Root) {}
pub fn on_freeze(_: *mut Root) {}
pub fn on_revive(_: *mut Root) {}
pub fn ws_accept_key(_: &str) -> String {
    String::new()
}
pub fn native(_: *mut Root, op: i32, _: &[Arg]) -> Ret {
    Ret::Throw(format!("web op {op} not available"))
}
