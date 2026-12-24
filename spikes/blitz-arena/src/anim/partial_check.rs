//! `--anim` check: frames due only to CSS animations, repainted partially (anim/damage.rs,
//! render.rs `paint_document_partial`), show the same pixels as whole-frame paints at the same
//! animation time; composited animation frames (render/anim_layer.rs) resample the element, so
//! only there may edge pixels differ slightly. Read back from the GPU renderer; skipped without a GPU.
//! `SARKO_PARTIAL_DEBUG=1` prints the pixels that differ.

use crate::engine::App;
use crate::render::{Renderer, Want};

fn pixels(app: &mut App) -> Vec<u32> {
    app.renderer.as_mut().and_then(|r| r.present()).map(|p| p.to_vec()).unwrap_or_default()
}

/// (ok, detail). Loads `url` (tests/anim-partial.html, anim-steps.html) in a new tab (left open)
/// and compares every `every`th frame with a whole paint; a whole paint between two partial ones
/// would keep a repeated frame from being skipped (render_list.rs `Held::repeats`).
pub fn run(app: &mut App, load: impl Fn(&mut App, &str) -> bool, url: &str, every: usize) -> (bool, String) {
    let saved = app.renderer.replace(Renderer::offscreen(Want::Gpu, app.w as u32, app.h as u32).without_layers());
    let split = std::mem::replace(&mut app.anim_frames.split, true);
    let out = check(app, load, url, every);
    app.renderer = saved;
    app.anim_frames.split = split;
    out
}

fn check(app: &mut App, load: impl Fn(&mut App, &str) -> bool, url: &str, every: usize) -> (bool, String) {
    if !load(app, url) {
        return (false, "fixture did not load".into());
    }
    if app.renderer.as_ref().is_some_and(|r| r.backend().contains("cpu")) {
        return (true, "skipped: no GPU".into());
    }
    app.chrome_dirty = false; // the browser repaints partially only while the chrome is unchanged
    let mut buf = vec![0u32; app.w * app.h];
    // Twice: a first frame that overflows vello's buffers is held back.
    for _ in 0..2 {
        app.render_content(&mut buf);
        pixels(app);
    }
    let before = app.renderer.as_ref().map_or(0, |r| r.partial_frames);
    let count = |app: &App| app.renderer.as_ref().map_or(0, |r| r.composited_frames);
    let composited_before = count(app);
    let (mut worst, mut worst_near) = (0usize, 0usize);
    for step in 0..12 {
        super::advance(37);
        if !std::mem::take(&mut app.anim_frames.due) {
            return (false, format!("step {step}: no animation frame due"));
        }
        if !app.animation_frame_visible() {
            return (false, format!("step {step}: visible animations reported out of view"));
        }
        let c0 = count(app);
        app.render_content(&mut buf); // partial (after the first, measuring frame)
        let composited = count(app) != c0;
        let partial = pixels(app);
        if (step + 1) % every != 0 {
            continue;
        }
        app.render_content(&mut buf); // whole frame, same animation time (manual clock)
        let mut whole = pixels(app);
        if whole.is_empty() {
            app.render_content(&mut buf); // held back while vello's buffers grew
            whole = pixels(app);
        }
        if partial.is_empty() || partial.len() != whole.len() {
            return (false, format!("step {step}: no GPU readback (animated {}, whole {} px)", partial.len(), whole.len()));
        }
        // Up to 1 per channel: two whole paints of the same frame differ that much here too
        // (shadow edges), so only larger differences count.
        // Composited: what a resampled edge can differ by; a misplaced element differs more.
        let max = if composited { 64 } else { 1 };
        let off = |a: u32, b: u32| (0..3).any(|k| ((a >> (8 * k)) & 255).abs_diff((b >> (8 * k)) & 255) > max);
        let diff: Vec<usize> = (0..whole.len()).filter(|&i| off(partial[i], whole[i])).collect();
        if !diff.is_empty() && std::env::var_os("SARKO_PARTIAL_DEBUG").is_some() {
            let w = app.w; // offscreen at scale 1: device px = CSS px
            let d: Vec<String> = diff.iter().take(8).map(|&i| format!("({},{}) {:06x} vs {:06x}", i % w, i / w, partial[i], whole[i])).collect();
            println!("  step {step}: {} px differ: {}", diff.len(), d.join(" "));
        }
        if composited {
            worst_near = worst_near.max(diff.len());
        } else {
            worst = worst.max(diff.len());
        }
    }
    let partials = app.renderer.as_ref().map_or(0, |r| r.partial_frames) - before;
    let composited = count(app) - composited_before;
    // Edges of a rotated 40 px box: a few dozen pixels at most.
    (worst == 0 && worst_near <= 40 && partials >= 10, format!("({partials} partial frames, {composited} composited; at most {worst} pixels differ by more than 1, {worst_near} by more than 64 when composited)"))
}
