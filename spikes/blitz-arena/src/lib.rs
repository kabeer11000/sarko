//! sarko on Blitz: engine library shared by the browser shell and the embedding host.

/// A boot script (path relative to this crate's src/), embedded in the binary. With
/// SARKO_BOOT_JS_DIR=<a checkout's spikes/blitz-arena/src> it is read from there instead, so
/// JS-only work (Web API bindings, WPT fixes) iterates against one built binary without
/// rebuilding (tasks/conformance.md). Must be defined before the modules that use it.
macro_rules! boot_js {
    ($rel:literal) => {
        &*$crate::boot_js_src($rel, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/", $rel)))
    };
}

/// See `boot_js!`. A file missing from the override folder falls back to the embedded copy.
pub fn boot_js_src(rel: &str, embedded: &'static str) -> std::borrow::Cow<'static, str> {
    match std::env::var_os("SARKO_BOOT_JS_DIR") {
        Some(dir) => std::fs::read_to_string(std::path::Path::new(&dir).join(rel)).map_or(std::borrow::Cow::Borrowed(embedded), std::borrow::Cow::Owned),
        None => std::borrow::Cow::Borrowed(embedded),
    }
}

/// This crate's `tests/` folder. The build-time path, or, for an exe built elsewhere (the
/// Linux VM cross-builds the Windows exe), `spikes/blitz-arena/tests` under the working folder.
pub fn tests_dir() -> std::path::PathBuf {
    let built = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    if built.is_dir() { built } else { std::env::current_dir().unwrap_or_default().join("spikes/blitz-arena/tests") }
}

#[path = "../../../src/arena.rs"]
#[allow(dead_code)]
pub mod arena;
// Lib tests that enter arenas need the router, as every engine binary does.
#[cfg(test)]
#[global_allocator]
static GLOBAL: arena::Router = arena::Router;
pub mod anim;
pub mod api;
pub mod bfcache;
pub mod boot;
pub mod cache_selftest;
pub mod sleep_selftest;
pub mod bindings;
pub mod chrome;
pub mod common;
pub mod console;
pub mod dnd;
pub mod doc_query;
pub mod downloads;
pub mod editing;
pub mod embed;
pub mod devtools;
pub mod engine;
mod sheets;
pub mod forms;
pub mod popups;
pub mod preboot;
pub mod frames;
pub mod framelog;
pub mod gpu;
pub mod html;
pub mod imagecodec;
pub mod input;
pub mod caret; // caret blink phase (blitz_paint::SARKO_CARET_HIDDEN)
// Process-model work in progress on branch agent/process; merged when it compiles.
pub mod ipc;
pub mod js;
pub mod js_sm;
pub mod jsdom;
pub mod shadow;
pub mod jsrevive;
pub mod pagestate_selftest;
pub mod fault_selftest;
pub mod revive_probe;
pub mod session;
pub mod stencil_selftest;
pub mod webstd;
pub mod loading;
pub mod slowload;
pub mod modules;
pub mod offthread;
pub mod remote;
pub mod blocked;
pub mod press;
pub mod stream;
pub mod logging;
// Media Foundation backend: Windows only until a Linux decoder exists (platform-ports.md 1.8).
#[cfg(all(feature = "media-wip", windows))]
pub mod media;
#[cfg(not(all(feature = "media-wip", windows)))]
#[path = "media/stub.rs"]
pub mod media;
#[path = "../../../src/net.rs"]
pub mod net;
pub mod prof;
pub mod render;
pub mod vsync;
pub mod wake;
pub mod render_fx;
mod render_gpu;
pub mod render_guard;
mod render_mirror;
mod render_compose;
mod render_layers;
mod render_list;
pub mod web;
pub mod sw; // service workers (SARKO_SW=1)
pub mod install; // per-user self-install (Windows)
pub mod stats;
pub mod telemetry;
pub mod update; // release tag, self-update
pub mod crash_loop; // repeated start-up crashes
