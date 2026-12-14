//! sarko root crate: the tab arena (fixed-address memory that is hibernated to disk and
//! revived by mapping it back, see arena.rs) and the network stack. spikes/blitz-arena, the
//! engine, includes both by path; this crate exists so their tests (cross-process revive
//! included) run without building the engine: `cargo test -p sarko`.

#[allow(dead_code)]
pub mod arena;
#[allow(dead_code)]
pub mod net;

// The arena routes allocations by the thread's current slot; the test exe needs the router
// like every engine binary does.
#[cfg(test)]
#[global_allocator]
static GLOBAL: arena::Router = arena::Router;
