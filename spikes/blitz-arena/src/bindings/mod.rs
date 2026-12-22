//! Generated WebIDL bindings (tasks/bindings.md, master-plan 7.3). `tools/webidl-gen` reads
//! `webidl/*.webidl` and writes `generated/<file>.rs`: an `<Iface>Impl` trait per interface and,
//! per member, a SpiderMonkey JIT op with its `JSJitInfo` and the property/function spec
//! tables. `dom.rs` implements the traits once (also used by the remaining jsdom.rs ops);
//! `sm.rs` is the engine runtime: native reflector classes, the per-realm reflector table,
//! argument/result conversions and the generic natives.
//!
//! Boot: `install` defines `__sarko_b` before prelude.js; prelude.js creates every reflector
//! through it (`reflect`), registers its `wrap` as the factory for reflectors natives need,
//! and calls `install()` to put the generated members on Node.prototype/Element.prototype.

mod convert;
pub mod dom;
mod hooks;
pub mod sm;
pub mod tokens;
mod generated {
    pub mod dom;
}

pub use generated::dom::{ElementImpl, NodeImpl};

/// A node as JS sees it: its id (0 = the document; prelude.js convention).
pub type Id = f64;

/// jsdom::ensure_ctx, before prelude.js: the `__sarko_b` natives boot JS builds the DOM with.
pub fn install(ctx: *mut crate::js::Context) {
    crate::js::define_bindings(ctx, c"__sarko_b");
}
