//! Generated WebIDL bindings (tasks/bindings.md, master-plan 2.3). `tools/webidl-gen` reads
//! `webidl/*.webidl` and writes `generated/<file>.rs` (an `<Iface>Impl` trait per interface plus
//! one engine-neutral native per member) and `generated/<file>.js` (brand checks, WebIDL argument
//! conversions, wrapper mapping, installation on the existing prototypes). `dom.rs`
//! implements the traits once, for the natives and for the matching jsdom.rs ops.
//!
//! Engine: `js::define_bindings` gives the page a `__sarko_b` object with one native function
//! per table entry; each function holds only its table index (SpiderMonkey function reserved
//! slot 0) and calls `js::bind_call`, which looks the index up in the table
//! registered once per process (`register`, also on revive). The functions and the wrapper
//! cache (prelude.js `wrappers`) live in the JS heap in the tab arena, so hibernation and
//! cross-process revive need nothing new.
//!
//! Pilot: off unless `SARKO_BINDINGS=gen` (master-plan 2.3 migration step 1). SpiderMonkey only
//! (QuickJS is being dropped; there `define_bindings` is false and the op path stays).

pub mod dom;
mod generated {
    pub mod dom;
}

pub use generated::dom::{ElementImpl, NodeImpl};

use crate::js::{self, Arg, Ret};

/// A node as JS sees it: its id (0 = the document; prelude.js convention).
pub type Id = f64;

/// `this` of a binding call: the receiver's node id (the JS glue passes `this.__id`).
fn this_id(a: &Arg) -> Option<Id> {
    match a {
        Arg::Num(n) => Some(*n),
        _ => None,
    }
}

fn illegal() -> Ret {
    Ret::Throw("Illegal invocation".into())
}

/// Register the generated natives for this process (jsdom::install_host; idempotent).
pub fn register() {
    js::set_bindings(&generated::dom::TABLE);
}

/// jsdom::ensure_ctx: phase 1 right after prelude.js (defines the natives and installs every
/// member, before platform.js and the other boot scripts wrap methods such as setAttribute),
/// phase 2 after platform.js (re-applies the accessors it redefines). No-op unless
/// SARKO_BINDINGS=gen.
pub fn install(ctx: *mut js::Context, phase: u8) {
    if !crate::arena::outside(|| std::env::var_os("SARKO_BINDINGS").is_some_and(|v| v == "gen")) {
        return;
    }
    if phase == 1 {
        if !js::define_bindings(ctx, c"__sarko_b") {
            return;
        }
        js::eval(ctx, boot_js!("bindings/generated/dom.js"), "sarko:bindings");
    }
    js::eval(ctx, &format!("globalThis.__sarko_bind && __sarko_bind({phase});"), "sarko:bindings");
}
