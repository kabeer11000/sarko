//! sarko on Blitz: engine library shared by the browser shell and the embedding host.

#[path = "../../../src/arena.rs"]
#[allow(dead_code)]
pub mod arena;
pub mod anim;
pub mod chrome;
pub mod common;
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
#[cfg(feature = "media-wip")]
pub mod media;
#[cfg(not(feature = "media-wip"))]
#[path = "media/stub.rs"]
pub mod media;
#[path = "../../../src/net.rs"]
pub mod net;
pub mod render;
pub mod render_fx;
mod render_gpu;
pub mod render_guard;
mod render_mirror;
mod render_segments;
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
