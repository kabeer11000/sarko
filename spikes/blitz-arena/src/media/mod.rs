//! <video>/<audio> playback. The page side (src/media.js) keeps every media element's state in
//! the tab's JS heap (src, currentTime, paused, volume, ...), so it hibernates with the tab.
//! Decoders, audio devices and frames live here, outside arenas (invariant 4): one `Player`
//! (decode thread) per element, found by a handle the page holds. Hibernation destroys the
//! players (media.js on `freeze`); revive recreates them and seeks (media.js on `resume`).
//!
//! Native ops 200-299 (dispatched from jsdom.rs's fallback arm), op numbers shared with media.js:
//! 200 open(node, url) -> handle      201 state(h) -> [ready, pos, duration, playing, ended,
//! 202 play(h)  203 pause(h)              error, width, height, seeking, serial, next_due]
//! 204 seek(h, t)  205 volume(h, v)  206 rate(h, r)  207 close(h)
//! 208 canPlayType(mime) -> ""|"maybe"|"probably"  209 stats(h) -> [frames, dropped, us, hw]
//! 210 controlsHit(w, h, x, y) -> -2 toggle, 0..1 seek fraction, -1 nothing
//! 211 poster(node, url)  212 clearPosters() (new document in this tab)
//! 220 mseOpen(node) -> handle  221 addSourceBuffer(h, mime) -> index or -1
//! 222 append(h, sb, bytes, timestampOffset)  223 buffered(h, sb) -> [s0, e0, s1, e1, ...]
//! 224 remove(h, sb, start, end)  225 endOfStream(h)  226 setDuration(h, d)
//! 227 mseData(h, sb) -> buffered media as bytes, kept by media.js across hibernation
//! 228 abort(h, sb): reset the SourceBuffer's segment parser
//!
//! The renderer composites each element's latest frame at its content box (`paint`), plus the
//! native controls when the element has a `controls` attribute.

mod fmp4;
mod mft;
mod mse;
mod webm;
mod player;
pub mod selftest;
mod vp;

/// Probe the installed decoders off the page thread: the first canPlayType otherwise blocks it
/// while Media Foundation starts (~90 ms measured on Wikipedia's load).
pub fn warm() {
    std::thread::spawn(|| {
        mft::installed();
    });
}

/// [`mft::installed`] as bits, for the content processes' command line (ipc/broker.rs).
pub fn installed_mask() -> u64 {
    mft::installed().iter().enumerate().map(|(i, &b)| (b as u64) << i).sum()
}

/// The shell's [`installed_mask`], in a content process.
pub fn preset_installed(mask: u64) {
    mft::preset(std::array::from_fn(|i| mask >> i & 1 != 0));
}

use crate::arena;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use anyrender::{PaintScene, Scene};
use blitz_dom::{local_name, BaseDocument, NodeId};
use mse::Feed;
use player::{Cmd, Player, Src};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use vello::kurbo::{Affine, BezPath, Rect};
use vello::peniko::{Blob, Color, Fill, ImageAlphaType, ImageBrushRef, ImageData, ImageFormat};

struct Entry {
    handle: f64,
    slot: usize,
    node: u64,
    player: Player,
    feeds: Vec<Arc<Feed>>,
    /// Frame serial at the last state poll (a new frame marks the page for repaint).
    seen: u64,
    /// Frame size and quarter second the page last repainted for.
    drawn: (u32, u32, u64),
}

/// Every live player. Only touched with no arena active (entries live on the system heap).
static PLAYERS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static NEXT: AtomicU32 = AtomicU32::new(1);

/// Whether a player of the tab in arena `slot` is playing (keeps the tab unthrottled and live,
/// engine.rs App::throttled / auto_sleep). ponytail: muted playback counts as audible.
pub fn audible(slot: usize) -> bool {
    arena::outside(|| PLAYERS.lock().is_ok_and(|all| all.iter().any(|e| e.slot == slot && e.player.shared.lock().is_ok_and(|s| s.playing))))
}

/// Per tick for each live tab (engine.rs tick_js): hidden tabs' players skip converting video
/// frames for the renderer, and players whose element is out of view (no box, or its border box
/// outside the viewport at the last layout) or in a hidden tab stop decoding video while nothing
/// is audible (player.rs `update_idle`); position and audio stay exact either way.
pub fn set_visibility(slot: usize, doc: &BaseDocument, hidden: bool) {
    let vp = doc.viewport();
    let k = vp.scale_f64();
    let (w, h) = (vp.window_size.0 as f64 / k, vp.window_size.1 as f64 / k);
    arena::outside(|| {
        let Ok(all) = PLAYERS.lock() else { return };
        for e in all.iter().filter(|e| e.slot == slot) {
            let out = hidden
                || doc.get_node(NodeId::from_u64(e.node)).is_none()
                || doc.get_client_bounding_rect(NodeId::from_u64(e.node)).is_none_or(|b| (b.width <= 0.0 && b.height <= 0.0) || b.x >= w || b.y >= h || b.x + b.width <= 0.0 || b.y + b.height <= 0.0);
            if let Ok(mut s) = e.player.shared.lock() {
                (s.hidden, s.offscreen) = (hidden, out);
            }
        }
    })
}

/// A tab was closed (engine.rs close_tab): its players and posters go. Its page cannot release
/// them (no script runs at close), and a new tab reusing the arena slot would otherwise paint
/// the old video's frame on a node with the same id.
pub fn on_close(slot: usize) {
    arena::outside(|| {
        PLAYERS.lock().unwrap().retain(|e| {
            if e.slot == slot {
                e.feeds.iter().for_each(|f| f.close());
            }
            e.slot != slot
        });
        POSTERS.lock().unwrap().retain(|p| p.slot != slot);
    })
}

/// Handles embed the process id, so one a revived page still holds from another process never
/// names a player here (media.js drops its handles on freeze anyway).
fn new_handle() -> f64 {
    ((std::process::id() as u64) << 20 | NEXT.fetch_add(1, Ordering::Relaxed) as u64) as f64
}

fn with<R>(h: f64, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
    arena::outside(|| PLAYERS.lock().unwrap().iter_mut().find(|e| e.handle == h).map(f))
}

fn add(p: *mut Root, node: u64, src: Src) -> Ret {
    // SAFETY: the dispatcher passes the live tab root.
    let slot = arena::slot_of(p as usize).unwrap_or(usize::MAX);
    let h = arena::outside(|| {
        let h = new_handle();
        PLAYERS.lock().unwrap().push(Entry { handle: h, slot, node, player: Player::spawn(src), feeds: Vec::new(), seen: 0, drawn: (0, 0, 0) });
        h
    });
    Ret::Num(h)
}

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let h = arg(0).num();
    let send = |c: Cmd| {
        with(h, |e| e.player.send(c));
        Ret::Undef
    };
    let _ = blitz_paint::EXTERNAL_CONTENT.set(paint_element); // no-op once set
    match op {
        200 => {
            let r = unsafe { &*p };
            let Ok(url) = r.doc.url().join(arg(1).str()) else { return Ret::Num(0.0) };
            let target = match url.scheme() {
                "file" => url.to_file_path().map(|p| p.display().to_string()).unwrap_or_default(),
                "http" | "https" => url.to_string(),
                _ => return Ret::Num(0.0),
            };
            let target = arena::outside(|| target.clone());
            add(p, arg(0).num() as u64, Src::Url(target))
        }
        201 => {
            let st = with(h, |e| {
                let mut s = e.player.shared.lock().unwrap();
                s.last_poll = Some(Instant::now());
                let mut fresh = s.serial != e.seen;
                e.seen = s.serial;
                // The render thread shows new frames itself (render/video.rs): the page repaints
                // only for what is its own, the geometry and the controls' progress bar.
                let drawn = (s.w, s.h, (s.pos * 4.0) as u64);
                if fresh {
                    fresh = !e.player.out.live() || e.drawn != drawn;
                    e.drawn = drawn;
                }
                let v = [s.ready as f64, s.pos, s.duration, s.playing as u8 as f64, s.ended as u8 as f64, s.error as f64, s.w as f64, s.h as f64, s.seeking as u8 as f64, s.serial as f64, s.next_due];
                (v, fresh)
            });
            match st {
                Some((v, fresh)) => {
                    if fresh {
                        unsafe { (*p).js.repaint = true };
                    }
                    Ret::List(v.to_vec())
                }
                None => Ret::Null,
            }
        }
        202 => send(Cmd::Play),
        203 => send(Cmd::Pause),
        204 => {
            // Flag synchronously so the page's next poll cannot see the pre-seek position.
            with(h, |e| e.player.shared.lock().unwrap().seeking = true);
            send(Cmd::Seek(arg(1).num()))
        }
        205 => send(Cmd::Volume(arg(1).num().clamp(0.0, 1.0) as f32)),
        206 => send(Cmd::Rate(arg(1).num())),
        207 => {
            arena::outside(|| {
                let mut all = PLAYERS.lock().unwrap();
                if let Some(i) = all.iter().position(|e| e.handle == h) {
                    let e = all.swap_remove(i);
                    e.feeds.iter().for_each(|f| f.close());
                    // Dropping the sender ends the thread; it is not joined (keeps freeze fast).
                }
            });
            Ret::Undef
        }
        208 => Ret::Str(if arg(1).num() == 1.0 { can_play_mse(arg(0).str()) } else { can_play(arg(0).str()) }.into()),
        209 => with(h, |e| {
            let s = e.player.shared.lock().unwrap();
            Ret::List(vec![s.frames as f64, s.dropped as f64, s.frame_us as f64, s.hw as u8 as f64])
        })
        .unwrap_or(Ret::Null),
        210 => Ret::Num(controls_hit(arg(0).num(), arg(1).num(), arg(2).num(), arg(3).num())),
        211 => {
            let r = unsafe { &*p };
            let slot = arena::slot_of(p as usize).unwrap_or(usize::MAX);
            if let Ok(url) = r.doc.url().join(arg(1).str()) {
                let url = url.to_string();
                let node = arg(0).num() as u64;
                arena::outside(move || set_poster(slot, node, url.as_str().to_owned()));
            }
            Ret::Undef
        }
        212 => {
            // A new document in this slot: drop the previous document's posters.
            let slot = arena::slot_of(p as usize).unwrap_or(usize::MAX);
            arena::outside(|| POSTERS.lock().unwrap().retain(|p| p.slot != slot));
            Ret::Undef
        }
        220 => add(p, arg(0).num() as u64, Src::Mse),
        221 => {
            let mime = arg(1).str().to_ascii_lowercase();
            if can_play_mse(&mime) != "probably" {
                return Ret::Num(-1.0);
            }
            let video = mime.starts_with("video/");
            let webm = mime.contains("webm");
            with(h, |e| {
                let f = Arc::new(if webm { Feed::webm(video) } else { Feed::mp4(video) });
                e.feeds.push(f.clone());
                e.player.send(Cmd::Feed(video, f));
                e.feeds.len() as f64 - 1.0
            })
            .map_or(Ret::Num(-1.0), Ret::Num)
        }
        222 => {
            // The bytes are copied into the feed on the system heap (`with` runs outside arenas).
            let (sb, offset) = (arg(1).num() as usize, arg(3).num());
            with(h, |e| e.feeds.get(sb).map(|f| f.append(arg(2).bytes(), offset)));
            Ret::Undef
        }
        223 => {
            let sb = arg(1).num() as usize;
            let r = with(h, |e| e.feeds.get(sb).map(|f| f.ranges())).flatten().unwrap_or_default();
            Ret::List(r.iter().flat_map(|&(s, e)| [s, e]).collect())
        }
        224 => {
            with(h, |e| e.feeds.get(arg(1).num() as usize).map(|f| f.remove(arg(2).num(), arg(3).num())));
            Ret::Undef
        }
        225 => {
            with(h, |e| e.feeds.iter().for_each(|f| f.end()));
            Ret::Undef
        }
        226 => {
            with(h, |e| e.player.shared.lock().unwrap().duration = arg(1).num());
            Ret::Undef
        }
        227 => {
            // mseData(h, sb): every byte appended to SourceBuffer `sb`, as a Latin-1 string, so
            // media.js can keep it in the tab arena across hibernation (the native feed dies).
            let sb = arg(1).num() as usize;
            let bytes = with(h, |e| e.feeds.get(sb).map(|f| f.bytes())).flatten().unwrap_or_default();
            Ret::Bytes(bytes.to_vec()) // copied into the tab arena (`bytes` is system heap)
        }
        228 => {
            with(h, |e| e.feeds.get(arg(1).num() as usize).map(|f| f.abort()));
            Ret::Undef
        }
        _ => Ret::Throw(format!("unknown media op {op}")),
    }
}

/// HTMLMediaElement.canPlayType (`mse` false) and MediaSource.isTypeSupported (`mse` true),
/// truthful for what plays here: H.264 + AAC in MP4, VP9 / AV1 / Opus where their Media
/// Foundation decoders are installed (`installed`: VP9, AV1, Opus; mft::installed), Vorbis,
/// MP3 and WAV for files only (the MSE parsers are fMP4 and WebM, mse.rs).
pub fn can_play_with(mime: &str, mse: bool, installed: [bool; 3]) -> &'static str {
    let mime = mime.to_ascii_lowercase();
    let (kind, rest) = mime.split_once(';').unwrap_or((&mime, ""));
    let kind = kind.trim();
    let codecs: Vec<String> = rest
        .split_once("codecs=")
        .map(|(_, c)| c.trim_matches(|c: char| c == '"' || c == '\'' || c.is_whitespace()).split(',').map(|c| c.trim().to_string()).collect())
        .unwrap_or_default();
    let [vp9, av1, opus] = installed;
    let ok_codec = |c: &str| -> bool {
        match kind {
            "video/mp4" | "audio/mp4" | "audio/x-m4a" => {
                c.starts_with("avc1") || c.starts_with("avc3") || c.starts_with("mp4a.40") || c == "mp4a.69" || c == "mp4a.6b"
                    || (vp9 && c.starts_with("vp09")) || (av1 && c.starts_with("av01")) || (opus && mse && c == "opus")
            }
            "video/webm" | "audio/webm" => (vp9 && (c == "vp9" || c.starts_with("vp09"))) || (av1 && mse && c.starts_with("av01")) || (opus && c == "opus") || (!mse && c == "vorbis"),
            "audio/mpeg" | "audio/mp3" => !mse && c == "mp3",
            "audio/wav" | "audio/wave" | "audio/x-wav" => !mse && c == "1",
            _ => false,
        }
    };
    let known = matches!(kind, "video/mp4" | "audio/mp4" | "audio/x-m4a" | "video/webm" | "audio/webm") || (!mse && matches!(kind, "audio/mpeg" | "audio/mp3" | "audio/wav" | "audio/wave" | "audio/x-wav"));
    match codecs.len() {
        _ if !known => "",
        0 => "maybe",
        _ if codecs.iter().all(|c| ok_codec(c)) => "probably",
        _ => "",
    }
}

pub fn can_play(mime: &str) -> &'static str {
    can_play_with(mime, false, mft::installed())
}
pub fn can_play_mse(mime: &str) -> &'static str {
    can_play_with(mime, true, mft::installed())
}

// ---------------------------------------------------------------------------------------
// Painting (renderer side, no arena active)

/// Native controls: bar height, play button width, seek bar insets (CSS px).
const BAR: f64 = 32.0;
const BUTTON: f64 = 36.0;
const TRACK: (f64, f64) = (44.0, 12.0);

fn controls_hit(w: f64, h: f64, x: f64, y: f64) -> f64 {
    if y < h - BAR || y > h || x < 0.0 || x > w {
        return -1.0;
    }
    if x < BUTTON {
        return -2.0;
    }
    ((x - TRACK.0) / (w - TRACK.0 - TRACK.1)).clamp(0.0, 1.0)
}

/// Paint hook registered with blitz-paint (`EXTERNAL_CONTENT`, layout stream): the latest frame
/// (or poster) and native controls of media element `id`, in content-box coordinates of size
/// (w, h). blitz-paint draws it in the element's place in paint order, so fixed headers, clips and
/// transforms apply. Runs while painting, outside arenas.
fn paint_element(doc: &BaseDocument, id: NodeId, w: f64, h: f64) -> Option<Scene> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let slot = arena::slot_of(doc as *const BaseDocument as usize)?;
    let n = id.as_u64();
    // The element's size in device pixels: hardware frames are converted at most this large.
    let k = doc.viewport().scale_f64();
    let want = ((w * k).round() as u32, (h * k).round() as u32);
    let mut item = PLAYERS.lock().unwrap().iter().find(|e| e.slot == slot && e.node == n).map(|e| {
        let mut s = e.player.shared.lock().unwrap();
        s.want = want;
        ((s.frame.clone(), (s.playing, s.pos, s.duration)), e.player.out.clone())
    });
    let (mut item, out) = match item.take() {
        Some((i, out)) => (Some(i), Some(out)),
        None => (None, None),
    };
    let mut poster = false;
    if let Some(p) = POSTERS.lock().unwrap().iter().find(|p| p.slot == slot && p.node == n) {
        let img = p.img.lock().unwrap().clone();
        match &mut item {
            // The poster stands until playback starts (or while there is no frame).
            Some(i) if i.0.is_none() || (!i.1 .0 && i.1 .1 == 0.0 && img.is_some()) => (i.0, poster) = (img, true),
            Some(_) => {}
            None => (item, poster) = (Some((img, (false, 0.0, f64::NAN))), true),
        }
    }
    let (img, (playing, pos, dur)) = item?;
    let node = doc.get_node(id)?;
    let mut scene = Scene::new();
    scene.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &Rect::new(0.0, 0.0, w, h));
    if let Some(mut img) = img.filter(|i| i.width > 0 && i.height > 0) {
        // The player's frame: taken by the layer recorder as it is (on the GPU if it can be),
        // else its pixels (`img`, the last copy the player made, may be older).
        let out = out.filter(|_| !poster);
        let offered = out.as_ref().and_then(crate::render::video::offer);
        if offered.is_none()
            && let Some(latest) = out.and_then(|o| o.latest()).and_then(|l| l.1.pixels())
        {
            img = latest;
        }
        let (iw, ih) = offered.as_ref().map_or((img.width, img.height), |o| o.1);
        let (iw, ih) = (iw as f64, ih as f64);
        let (sx, sy) = fit(node, w, h, iw, ih);
        let t = Affine::translate(((w - iw * sx) / 2.0, (h - ih * sy) / 2.0)) * Affine::scale_non_uniform(sx, sy);
        match offered {
            Some((stand_in, _)) => {
                let sampler = vello::peniko::ImageSampler { quality: vello::peniko::ImageQuality::Low, ..Default::default() };
                scene.draw_image(ImageBrushRef { image: &stand_in, sampler }, t * Affine::scale_non_uniform(iw, ih));
            }
            None => scene.draw_image(ImageBrushRef { image: &img, sampler: Default::default() }, t),
        }
    }
    if node.attr(local_name!("controls")).is_some() {
        controls(&mut scene, 0.0, h - BAR, w, playing, if dur > 0.0 { pos / dur } else { 0.0 });
    }
    scene.pop_layer();
    Some(scene)
}

// ---------------------------------------------------------------------------------------
// Posters: decoded off-thread, outside arenas, shown until the element has a frame.

struct Poster {
    slot: usize,
    node: u64,
    url: String,
    img: Arc<Mutex<Option<ImageData>>>,
}

static POSTERS: Mutex<Vec<Poster>> = Mutex::new(Vec::new());

/// Load `url` as the poster of `node` in arena `slot` (no-op if already loaded). No arena active.
fn set_poster(slot: usize, node: u64, url: String) {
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

/// Scale factors for object-fit (`fill`, the initial value, is treated as `contain`: browsers'
/// UA sheets give video `object-fit: contain`, Blitz's does not).
fn fit(node: &blitz_dom::Node, w: f64, h: f64, iw: f64, ih: f64) -> (f64, f64) {
    use style::properties::generated::longhands::object_fit::computed_value::T as F;
    let mode = node.primary_styles().map(|s| s.get_position().object_fit).unwrap_or(F::Contain);
    let (cx, cy) = (w / iw, h / ih);
    let s = match mode {
        F::Cover => cx.max(cy),
        F::None => 1.0,
        F::ScaleDown => cx.min(cy).min(1.0),
        F::Fill | F::Contain => cx.min(cy),
    };
    (s, s)
}

fn controls(scene: &mut impl PaintScene, x: f64, y: f64, w: f64, playing: bool, frac: f64) {
    let white = Color::from_rgb8(255, 255, 255);
    scene.fill(Fill::NonZero, Affine::IDENTITY, Color::from_rgba8(0, 0, 0, 150), None, &Rect::new(x, y, x + w, y + BAR), anyrender::AntiAliasing::Enabled);
    let (cx, cy) = (x + BUTTON / 2.0, y + BAR / 2.0);
    if playing {
        for ox in [-5.0, 2.0] {
            scene.fill(Fill::NonZero, Affine::IDENTITY, white, None, &Rect::new(cx + ox, cy - 7.0, cx + ox + 3.5, cy + 7.0), anyrender::AntiAliasing::Enabled);
        }
    } else {
        let mut tri = BezPath::new();
        tri.move_to((cx - 5.0, cy - 8.0));
        tri.line_to((cx + 8.0, cy));
        tri.line_to((cx - 5.0, cy + 8.0));
        tri.close_path();
        scene.fill(Fill::NonZero, Affine::IDENTITY, white, None, &tri, anyrender::AntiAliasing::Enabled);
    }
    let (t0, t1) = (x + TRACK.0, x + w - TRACK.1);
    if t1 > t0 {
        scene.fill(Fill::NonZero, Affine::IDENTITY, Color::from_rgba8(255, 255, 255, 90), None, &Rect::new(t0, cy - 2.0, t1, cy + 2.0), anyrender::AntiAliasing::Enabled);
        let px = t0 + (t1 - t0) * frac.clamp(0.0, 1.0);
        scene.fill(Fill::NonZero, Affine::IDENTITY, white, None, &Rect::new(t0, cy - 2.0, px, cy + 2.0), anyrender::AntiAliasing::Enabled);
        scene.fill(Fill::NonZero, Affine::IDENTITY, white, None, &Rect::new(px - 4.0, cy - 6.0, px + 4.0, cy + 6.0), anyrender::AntiAliasing::Enabled);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn can_play_table() {
        assert_eq!(can_play_with("video/mp4; codecs=\"avc1.4d401f, mp4a.40.2\"", true, [false; 3]), "probably");
        assert_eq!(can_play_with("video/mp4", false, [false; 3]), "maybe");
        let all = [true; 3];
        assert_eq!(can_play_with("video/mp4; codecs=\"av01.0.05M.08\"", true, [false; 3]), "");
        assert_eq!(can_play_with("video/mp4; codecs=\"av01.0.05M.08\"", true, all), "probably");
        assert_eq!(can_play_with("video/webm; codecs=\"vp9\"", false, all), "probably");
        assert_eq!(can_play_with("video/webm; codecs=\"vp9\"", true, [false, true, true]), "");
        assert_eq!(can_play_with("audio/webm; codecs=\"opus\"", true, all), "probably");
        assert_eq!(can_play_with("audio/webm; codecs=\"vorbis\"", true, all), "");
        assert_eq!(can_play_with("audio/webm; codecs=\"vorbis\"", false, all), "probably");
        assert_eq!(can_play_with("audio/mpeg", true, all), "");
        assert_eq!(can_play_with("video/x-flv", false, all), "");
    }

    #[test]
    fn controls_geometry() {
        assert_eq!(controls_hit(300.0, 150.0, 10.0, 140.0), -2.0);
        assert_eq!(controls_hit(300.0, 150.0, 10.0, 10.0), -1.0);
        assert_eq!(controls_hit(300.0, 150.0, 44.0, 140.0), 0.0);
        assert_eq!(controls_hit(300.0, 150.0, 288.0, 140.0), 1.0);
    }
}
