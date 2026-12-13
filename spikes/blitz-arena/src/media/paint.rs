//! Renderer side of media (runs with no arena active). A video's latest frame, or its poster,
//! is lent to the element as its raster image for the duration of one paint, so blitz-paint
//! draws it like an <img>: in paint order, with object-fit/object-position, clipped by
//! ancestors' overflow and border-radius, under later content. The element's own data is put
//! back right after painting, so the arena never keeps a pointer to the outside frame.
//! Native controls are drawn over the scene afterwards.
// ponytail: controls are an overlay (above later content); paint them through blitz-paint too
// if pages stack content over controlled videos.

use super::PLAYERS;
use anyrender::PaintScene;
use blitz_dom::node::{ImageData as NodeImage, RasterImageData, SpecialElementData};
use blitz_dom::{local_name, BaseDocument, NodeId};
use std::sync::{Arc, Mutex};
use vello::kurbo::{Affine, BezPath, Rect};
use vello::peniko::{Blob, Color, Fill, ImageAlphaType, ImageData, ImageFormat};

/// Native controls: bar height, play button width, seek bar insets (CSS px).
const BAR: f64 = 32.0;
const BUTTON: f64 = 36.0;
const TRACK: (f64, f64) = (44.0, 12.0);

pub fn controls_hit(w: f64, h: f64, x: f64, y: f64) -> f64 {
    if y < h - BAR || y > h || x < 0.0 || x > w {
        return -1.0;
    }
    if x < BUTTON {
        return -2.0;
    }
    ((x - TRACK.0) / (w - TRACK.0 - TRACK.1)).clamp(0.0, 1.0)
}

/// Element data displaced by `lend_frames`, to be handed back by `return_frames`.
pub struct Lent(Vec<(NodeId, SpecialElementData)>);

fn is_video(doc: &BaseDocument, id: NodeId) -> bool {
    doc.get_node(id).filter(|n| n.flags.is_in_document()).and_then(|n| n.element_data()).is_some_and(|e| e.name.local == local_name!("video"))
}

/// Give every <video> of the document in arena `slot` its current frame (or poster) as image.
pub fn lend_frames(slot: usize, doc: &mut BaseDocument) -> Lent {
    let mut items: Vec<(u64, ImageData)> = Vec::new();
    let mut started: Vec<u64> = Vec::new();
    for e in PLAYERS.lock().unwrap().iter().filter(|e| e.slot == slot) {
        let mut s = e.player.shared.lock().unwrap();
        let id = NodeId::from_u64(e.node);
        if is_video(doc, id) {
            let l = doc.get_node(id).map(|n| *n.final_layout());
            s.want = l.map_or((0, 0), |l| (l.content_box_width().ceil() as u32, l.content_box_height().ceil() as u32));
        }
        if s.playing || s.pos > 0.0 {
            started.push(e.node);
        }
        if let Some(f) = s.frame.clone() {
            items.push((e.node, f));
        }
    }
    // The poster stands until playback starts, and wherever there is no frame yet.
    for p in POSTERS.lock().unwrap().iter().filter(|p| p.slot == slot) {
        let Some(img) = p.img.lock().unwrap().clone() else { continue };
        match items.iter_mut().find(|i| i.0 == p.node) {
            Some(i) if !started.contains(&p.node) => i.1 = img,
            Some(_) => {}
            None => items.push((p.node, img)),
        }
    }
    let mut lent = Vec::new();
    for (n, img) in items {
        let id = NodeId::from_u64(n);
        if img.width == 0 || img.height == 0 || !is_video(doc, id) {
            continue;
        }
        let Some(el) = doc.get_node_mut(id).and_then(|n| n.element_data_mut()) else { continue };
        if !matches!(el.special_data, SpecialElementData::None) {
            continue;
        }
        let raster = RasterImageData { width: img.width, height: img.height, data: img.data };
        let old = std::mem::replace(&mut el.special_data, SpecialElementData::Image(Box::new(NodeImage::Raster(raster))));
        lent.push((id, old));
    }
    Lent(lent)
}

pub fn return_frames(doc: &mut BaseDocument, lent: Lent) {
    for (id, old) in lent.0 {
        if let Some(el) = doc.get_node_mut(id).and_then(|n| n.element_data_mut()) {
            // Dropping the lent frame here frees outside memory, which is fine with or
            // without an arena active (deallocation is routed by address).
            el.special_data = old;
        }
    }
}

/// Draw native controls for elements with a `controls` attribute (viewport origin at dx, dy).
pub fn controls(scene: &mut impl PaintScene, slot: usize, doc: &BaseDocument, dx: f64, dy: f64) {
    for e in PLAYERS.lock().unwrap().iter().filter(|e| e.slot == slot) {
        let id = NodeId::from_u64(e.node);
        let Some(node) = doc.get_node(id).filter(|n| n.flags.is_in_document() && n.attr(local_name!("controls")).is_some()) else { continue };
        let Some(r) = doc.get_client_bounding_rect(id) else { continue };
        let l = node.final_layout();
        let (x, y) = (dx + r.x + (l.border.left + l.padding.left) as f64, dy + r.y + (l.border.top + l.padding.top) as f64);
        let (w, h) = (l.content_box_width() as f64, l.content_box_height() as f64);
        if w <= 0.0 || h < BAR {
            continue;
        }
        let (playing, pos, dur) = {
            let s = e.player.shared.lock().unwrap();
            (s.playing, s.pos, s.duration)
        };
        bar(scene, x, y + h - BAR, w, playing, if dur > 0.0 { pos / dur } else { 0.0 });
    }
}

fn bar(scene: &mut impl PaintScene, x: f64, y: f64, w: f64, playing: bool, frac: f64) {
    let aa = anyrender::AntiAliasing::Enabled;
    let white = Color::from_rgb8(255, 255, 255);
    let mut rect = |c: Color, r: Rect| scene.fill(Fill::NonZero, Affine::IDENTITY, c, None, &r, aa);
    rect(Color::from_rgba8(0, 0, 0, 150), Rect::new(x, y, x + w, y + BAR));
    let (cx, cy) = (x + BUTTON / 2.0, y + BAR / 2.0);
    if playing {
        for ox in [-5.0, 2.0] {
            rect(white, Rect::new(cx + ox, cy - 7.0, cx + ox + 3.5, cy + 7.0));
        }
    }
    let (t0, t1) = (x + TRACK.0, x + w - TRACK.1);
    if t1 > t0 {
        let px = t0 + (t1 - t0) * frac.clamp(0.0, 1.0);
        rect(Color::from_rgba8(255, 255, 255, 90), Rect::new(t0, cy - 2.0, t1, cy + 2.0));
        rect(white, Rect::new(t0, cy - 2.0, px, cy + 2.0));
        rect(white, Rect::new(px - 4.0, cy - 6.0, px + 4.0, cy + 6.0));
    }
    if !playing {
        let mut tri = BezPath::new();
        tri.move_to((cx - 5.0, cy - 8.0));
        tri.line_to((cx + 8.0, cy));
        tri.line_to((cx - 5.0, cy + 8.0));
        tri.close_path();
        scene.fill(Fill::NonZero, Affine::IDENTITY, white, None, &tri, aa);
    }
}

// ---------------------------------------------------------------------------------------
// Posters: fetched and decoded off-thread, outside arenas.

struct Poster {
    slot: usize,
    node: u64,
    url: String,
    img: Arc<Mutex<Option<ImageData>>>,
}

static POSTERS: Mutex<Vec<Poster>> = Mutex::new(Vec::new());

/// Load `url` as the poster of `node` in arena `slot` (no-op if already loaded). No arena active.
pub fn set_poster(slot: usize, node: u64, url: String) {
    let mut all = POSTERS.lock().unwrap();
    if all.iter().any(|p| p.slot == slot && p.node == node && p.url == url) {
        return;
    }
    all.retain(|p| !(p.slot == slot && p.node == node));
    let img = Arc::new(Mutex::new(None));
    all.push(Poster { slot, node, url: url.clone(), img: img.clone() });
    std::thread::spawn(move || {
        let Ok(res) = crate::net::fetch(&url) else { return };
        let Ok(d) = image::load_from_memory(&res.body) else { return };
        let d = d.to_rgba8();
        let (w, h) = d.dimensions();
        *img.lock().unwrap() = Some(ImageData { data: Blob::from(d.into_raw()), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: w, height: h });
    });
}

pub fn clear_posters(slot: usize) {
    POSTERS.lock().unwrap().retain(|p| p.slot != slot);
}
