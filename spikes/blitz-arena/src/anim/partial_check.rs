//! `--anim` check: frames due only to CSS animations, repainted partially (anim/damage.rs,
//! render.rs `paint_document_partial`), show the same pixels as whole-frame paints at the same
//! animation time. Read back from the GPU renderer; skipped without a GPU.
//! `SARKO_PARTIAL_DEBUG=1` prints the pixels that differ.

use crate::engine::App;
use crate::render::{Renderer, Want};

fn pixels(app: &mut App) -> Vec<u32> {
    app.renderer.as_mut().and_then(|r| r.present()).map(|p| p.to_vec()).unwrap_or_default()
}

/// (ok, detail). Loads tests/anim-partial.html in a new tab (left open).
pub fn run(app: &mut App, load: impl Fn(&mut App, &str) -> bool, url: &str) -> (bool, String) {
    let saved = app.renderer.replace(Renderer::offscreen(Want::Gpu, app.w as u32, app.h as u32));
    let split = std::mem::replace(&mut app.anim_frames.split, true);
    let out = check(app, load, url);
    app.renderer = saved;
    app.anim_frames.split = split;
    out
}

fn check(app: &mut App, load: impl Fn(&mut App, &str) -> bool, url: &str) -> (bool, String) {
    if !load(app, url) {
        return (false, "fixture did not load".into());
    }
    if app.renderer.as_ref().is_some_and(|r| r.backend().contains("cpu")) {
        return (true, "skipped: no GPU".into());
    }
    app.chrome_dirty = false; // the browser repaints partially only while the chrome is unchanged
    let mut buf = vec![0u32; app.w * app.h];
    app.render_content(&mut buf);
    pixels(app);
    let before = app.renderer.as_ref().map_or(0, |r| r.partial_frames);
    let mut worst = 0usize;
    for step in 0..12 {
        super::advance(37);
        if !std::mem::take(&mut app.anim_frames.due) {
            return (false, format!("step {step}: no animation frame due"));
        }
        if !app.animation_frame_visible() {
            return (false, format!("step {step}: visible animations reported out of view"));
        }
        app.render_content(&mut buf); // partial (after the first, measuring frame)
        let partial = pixels(app);
        app.render_content(&mut buf); // whole frame, same animation time (manual clock)
        let whole = pixels(app);
        if partial.is_empty() || partial.len() != whole.len() {
            return (true, "skipped: no GPU readback".into());
        }
        // Up to 1 per channel: two whole paints of the same frame differ that much here too
        // (shadow edges), so only larger differences count.
        let off = |a: u32, b: u32| (0..3).any(|k| ((a >> (8 * k)) & 255).abs_diff((b >> (8 * k)) & 255) > 1);
        let diff: Vec<usize> = (0..whole.len()).filter(|&i| off(partial[i], whole[i])).collect();
        if !diff.is_empty() && std::env::var_os("SARKO_PARTIAL_DEBUG").is_some() {
            let w = app.w; // offscreen at scale 1: device px = CSS px
            let d: Vec<String> = diff.iter().take(8).map(|&i| format!("({},{}) {:06x} vs {:06x}", i % w, i / w, partial[i], whole[i])).collect();
            println!("  step {step}: {} px differ: {}", diff.len(), d.join(" "));
        }
        worst = worst.max(diff.len());
    }
    let partials = app.renderer.as_ref().map_or(0, |r| r.partial_frames) - before;
    (worst == 0 && partials >= 10, format!("({partials} partial frames, at most {worst} pixels differ by more than 1)"))
}
