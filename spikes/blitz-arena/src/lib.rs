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
pub mod anim;
pub mod bfcache;
pub mod cache_selftest;
pub mod bindings;
pub mod chrome;
pub mod common;
pub mod dnd;
pub mod embed;
pub mod engine;
pub mod forms;
pub mod frames;
pub mod imagecodec;
pub mod input;
// Process-model work in progress on branch agent/process; merged when it compiles.
pub mod ipc;
#[path = "../../../src/js.rs"]
pub mod js;
#[cfg(feature = "spidermonkey")]
pub mod js_sm;
pub mod jsdom;
pub mod jsrevive;
pub mod webstd;
pub mod loading;
// Media Foundation backend: Windows only until a Linux decoder exists (platform-ports.md 1.8).
#[cfg(all(feature = "media-wip", windows))]
pub mod media;
#[cfg(not(all(feature = "media-wip", windows)))]
#[path = "media/stub.rs"]
pub mod media;
#[path = "../../../src/net.rs"]
pub mod net;
pub mod render;
pub mod render_fx;
mod render_gpu;
pub mod render_guard;
mod render_mirror;
mod render_compose;
mod render_layers;
pub mod web;

/// Choose the process's JS engine (once): SpiderMonkey when built in (feature `spidermonkey`)
/// unless SARKO_JS=quickjs; otherwise QuickJS.
pub fn select_js_engine() {
    #[cfg(feature = "spidermonkey")]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            if std::env::var("SARKO_JS").map_or(true, |v| v != "quickjs") {
                js::set_backend(&js_sm::BACKEND);
            }
        });
    }
}
