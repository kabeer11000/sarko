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
//!     (the url: web, file:, or data: and blob:, whose bytes this process hands over)
//! 211 poster(node, url)  212 clearPosters() (new document in this tab)
//! 220 mseOpen(node) -> handle  221 addSourceBuffer(h, mime) -> index or -1
//! 222 append(h, sb, bytes, timestampOffset)  223 buffered(h, sb) -> [s0, e0, s1, e1, ...]
//! 224 remove(h, sb, start, end)  225 endOfStream(h)  226 setDuration(h, d)
//! 227 mseData(h, sb) -> buffered media as bytes, kept by media.js across hibernation
//! 228 abort(h, sb): reset the SourceBuffer's segment parser
//!
//! The renderer composites each element's latest frame at its content box (`paint`), plus the
//! native controls when the element has a `controls` attribute.

mod alpha;
mod fmp4;
mod mft;
mod mse;
mod webm;
mod player;
mod proxy;
pub mod selftest;
mod vp;

pub use proxy::{audio, gone, has_broker, image, owner, remote_out, serve, set_remote, Remote, Req, OP_FETCH, OP_IMAGE, OP_IMAGE_SIZE};

/// Probe the installed decoders off the page thread: the first canPlayType otherwise blocks it
/// while Media Foundation starts (~90 ms measured on Wikipedia's load).
pub fn warm() {
    WARMING.store(true, Ordering::Relaxed);
    std::thread::spawn(probe_mask);
}

/// [`warm`] ran: [`installed_mask`] does not wait for a probe.
static WARMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// [`mft::installed`] as bits, for the content processes' command line (ipc/broker.rs).
///
/// The last run's answer, kept in the profile, while this run's probe ([`warm`]) is still
/// going: the first content process would otherwise wait ~300 ms for Media Foundation. A
/// decoder installed since shows one start later. The first run of a profile has no answer: its
/// first processes do without the optional decoders (H.264 and AAC need none of this).
pub fn installed_mask() -> u64 {
    std::fs::read_to_string(mask_file()).ok().and_then(|s| s.parse().ok()).unwrap_or_else(|| if WARMING.load(Ordering::Relaxed) { 0 } else { probe_mask() })
}

fn mask_file() -> std::path::PathBuf {
    crate::engine::data_dir().join("codecs")
}

fn probe_mask() -> u64 {
    let mask = mft::installed().iter().enumerate().map(|(i, &b)| (b as u64) << i).sum::<u64>();
    let _ = std::fs::write(mask_file(), mask.to_string());
    mask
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
use proxy::{Reply, OP_VISIBILITY};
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
    /// Frame size, quarter second and playing state the page last repainted for.
    drawn: (u32, u32, u64, bool),
    /// (hidden, out of view) last told to the broker (content process).
    told: (bool, bool),
}

/// Every live player. Only touched with no arena active (entries live on the system heap).
static PLAYERS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static NEXT: AtomicU32 = AtomicU32::new(1);

/// This is a content process with media elements: its frames are cut at the videos
/// (render/remote.rs).
pub fn cuts_videos() -> bool {
    proxy::remote().is_some() && arena::outside(|| PLAYERS.lock().is_ok_and(|all| !all.is_empty()))
}

/// Players held by this process (selftests).
pub fn player_count() -> usize {
    arena::outside(|| PLAYERS.lock().map_or(0, |all| all.len()))
}

/// The handle of the player whose frames `out` carries (0: none).
pub(crate) fn handle_of(out: &Arc<crate::render::video::Out>) -> f64 {
    arena::outside(|| PLAYERS.lock().map_or(0.0, |all| all.iter().find(|e| Arc::ptr_eq(&e.player.out, out)).map_or(0.0, |e| e.handle)))
}

/// Whether a player of the tab in arena `slot` is playing (keeps the tab unthrottled and live,
/// engine.rs App::throttled / auto_sleep). ponytail: muted playback counts as audible.
pub fn audible(slot: usize) -> bool {
    crate::webstd::webaudio::output::audible(slot) || arena::outside(|| PLAYERS.lock().is_ok_and(|all| all.iter().any(|e| e.slot == slot && e.player.shared.lock().is_ok_and(|s| s.playing))))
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
    });
    if proxy::remote().is_some() {
        arena::outside(|| {
            let changed: Vec<(f64, bool, bool)> = PLAYERS.lock().map(|mut all| {
                all.iter_mut().filter(|e| e.slot == slot).filter_map(|e| {
                    let now = e.player.shared.lock().ok().map(|s| (s.hidden, s.offscreen))?;
                    (now != e.told).then(|| {
                        e.told = now;
                        (e.handle, now.0, now.1)
                    })
                }).collect()
            }).unwrap_or_default();
            for (h, hidden, out) in changed {
                proxy::run(Req { op: OP_VISIBILITY, h, sb: 0, a: hidden as u8 as f64, b: out as u8 as f64, data: &[] });
            }
        })
    }
}

/// A tab was closed (engine.rs close_tab): its players and posters go. Its page cannot release
/// them (no script runs at close), and a new tab reusing the arena slot would otherwise paint
/// the old video's frame on a node with the same id.
pub fn on_close(slot: usize) {
    crate::webstd::webaudio::output::on_close(slot);
    arena::outside(|| {
        // A content process's players are in its broker.
        if proxy::remote().is_some() {
            let gone: Vec<f64> = PLAYERS.lock().unwrap().iter().filter(|e| e.slot == slot).map(|e| e.handle).collect();
            for h in gone {
                proxy::run(Req { op: 207, h, sb: 0, a: 0.0, b: 0.0, data: &[] });
            }
        }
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

fn add(slot: usize, handle: f64, node: u64, player: Player) {
    PLAYERS.lock().unwrap().push(Entry { handle, slot, node, player, feeds: Vec::new(), seen: 0, drawn: (0, 0, 0, false), told: (false, false) });
}

/// The source behind a file: or web `url`; without one, MSE.
fn source(url: Option<&url::Url>) -> Src {
    match url {
        None => Src::Mse,
        Some(u) if u.scheme() == "file" => Src::Url(u.to_file_path().map(|p| p.display().to_string()).unwrap_or_default()),
        Some(u) => Src::Url(u.to_string()),
    }
}

/// A new player of the tab `slot` for `node`.
fn open(slot: usize, node: u64, src: Src) -> Reply {
    let h = new_handle();
    add(slot, h, node, Player::spawn(src));
    Reply::Nums(vec![h])
}

/// Every op on an existing player: in this process, or in the broker for a content process's
/// (proxy.rs `serve`). No arena active (all of it system heap).
fn execute(req: Req) -> Reply {
    let Req { op, h, sb, a, b, data } = req;
    let sb = sb as usize;
    let send = |c: Cmd| {
        with(h, |e| e.player.send(c));
        Reply::None
    };
    let nums = |r: Option<Vec<f64>>| r.map_or(Reply::None, Reply::Nums);
    match op {
        201 => nums(with(h, |e| {
            let mut s = e.player.shared.lock().unwrap();
            s.last_poll = Some(Instant::now());
            vec![s.ready as f64, s.pos, s.duration, s.playing as u8 as f64, s.ended as u8 as f64, s.error as f64, s.w as f64, s.h as f64, s.seeking as u8 as f64, s.serial as f64, s.next_due, s.frame.is_some() as u8 as f64]
        })),
        202 => send(Cmd::Play),
        203 => send(Cmd::Pause),
        204 => {
            // Flag synchronously so the page's next poll cannot see the pre-seek position.
            with(h, |e| e.player.shared.lock().unwrap().seeking = true);
            send(Cmd::Seek(a))
        }
        205 => send(Cmd::Volume(a.clamp(0.0, 1.0) as f32)),
        206 => send(Cmd::Rate(a)),
        207 => {
            let mut all = PLAYERS.lock().unwrap();
            if let Some(i) = all.iter().position(|e| e.handle == h) {
                let e = all.swap_remove(i);
                e.feeds.iter().for_each(|f| f.close());
                // Dropping the sender ends the thread; it is not joined (keeps freeze fast).
            }
            Reply::None
        }
        209 => nums(with(h, |e| {
            let s = e.player.shared.lock().unwrap();
            vec![s.frames as f64, s.dropped as f64, s.frame_us as f64, s.hw as u8 as f64]
        })),
        221 => {
            let mime = String::from_utf8_lossy(data).to_ascii_lowercase();
            if can_play_mse(&mime) != "probably" {
                return Reply::Nums(vec![-1.0]);
            }
            let video = mime.starts_with("video/");
            let webm = mime.contains("webm");
            nums(with(h, |e| {
                let f = Arc::new(if webm { Feed::webm(video) } else { Feed::mp4(video) });
                e.feeds.push(f.clone());
                e.player.send(Cmd::Feed(video, f));
                vec![e.feeds.len() as f64 - 1.0]
            }))
        }
        222 => {
            // The bytes are copied into the feed on the system heap.
            with(h, |e| e.feeds.get(sb).map(|f| f.append(data, a)));
            Reply::None
        }
        223 => Reply::Nums(with(h, |e| e.feeds.get(sb).map(|f| f.ranges())).flatten().unwrap_or_default().iter().flat_map(|&(s, e)| [s, e]).collect()),
        224 => {
            with(h, |e| e.feeds.get(sb).map(|f| f.remove(a, b)));
            Reply::None
        }
        225 => {
            with(h, |e| e.feeds.iter().for_each(|f| f.end()));
            Reply::None
        }
        226 => {
            with(h, |e| e.player.shared.lock().unwrap().duration = a);
            Reply::None
        }
        227 => {
            let mut bytes = with(h, |e| e.feeds.get(sb).map(|f| f.bytes())).flatten().unwrap_or_default();
            // For the broker's caller: one chunk from offset `a`.
            if a >= 0.0 {
                bytes.drain(..(a as usize).min(bytes.len()));
                bytes.truncate(proxy::CHUNK);
            }
            Reply::Bytes(bytes)
        }
        228 => {
            with(h, |e| e.feeds.get(sb).map(|f| f.abort()));
            Reply::None
        }
        _ => Reply::None,
    }
}

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let h = arg(0).num();
    let run = |sb: f64, a: f64, b: f64, data: &[u8]| arena::outside(|| proxy::run(Req { op: op as u16, h, sb: sb as u32, a, b, data }));
    let _ = blitz_paint::EXTERNAL_CONTENT.set(paint_element); // no-op once set
    match op {
        200 | 220 => {
            let r = unsafe { &*p };
            let slot = arena::slot_of(p as usize).unwrap_or(usize::MAX);
            let url = (op == 200).then(|| r.doc.url().join(arg(1).str()).ok()).flatten();
            // The bytes behind a data: or blob: URL, on the system heap.
            let held = url.as_ref().and_then(|u| match u.scheme() {
                "blob" => crate::web::blob(p, u.as_str()).map(|b| b.1),
                "data" => arena::outside(|| crate::net::fetch(&u.as_str().to_string()).ok().map(|r| r.body)),
                _ => None,
            });
            if op == 200 && held.is_none() && !url.as_ref().is_some_and(|u| matches!(u.scheme(), "file" | "http" | "https")) {
                return Ret::Num(0.0);
            }
            let node = arg(0).num() as u64;
            Ret::Num(arena::outside(|| {
                let url = url.as_ref().map(|u| u.as_str().to_string());
                let here = proxy::remote().is_none();
                let reply = match held {
                    Some(bytes) if here => open(slot, node, Src::Bytes(bytes)),
                    Some(bytes) => proxy::open_bytes(node, &bytes),
                    None if here => open(slot, node, source(url.and_then(|u| url::Url::parse(&u).ok()).as_ref())),
                    None => proxy::run(Req { op: op as u16, h: 0.0, sb: 0, a: node as f64, b: 0.0, data: url.as_deref().unwrap_or("").as_bytes() }),
                };
                let h = match reply {
                    Reply::Nums(v) => v.first().copied().unwrap_or(0.0),
                    _ => 0.0,
                };
                if h != 0.0 && !here {
                    add(slot, h, node, Player::proxy());
                }
                h
            }))
        }
        201 => {
            let Reply::Nums(v) = run(0.0, 0.0, 0.0, &[]) else { return Ret::Null };
            let fresh = with(h, |e| {
                if proxy::remote().is_some() && proxy::mirror(e, &v) {
                    e.drawn = Default::default();
                }
                // The render thread shows new frames itself (render/video.rs): the page repaints
                // only for what is its own, the geometry and the controls.
                let drawn = (v[6] as u32, v[7] as u32, (v[1] * 4.0) as u64, v[3] != 0.0);
                let serial = v[9] as u64;
                let fresh = e.drawn != drawn || serial != e.seen && !e.player.out.live();
                (e.seen, e.drawn) = (serial, drawn);
                fresh
            });
            if fresh == Some(true) {
                unsafe { (*p).js.repaint = true };
            }
            // The page's eleven values (the frame flag is the proxy's).
            Ret::List(v[..11].to_vec())
        }
        202 | 203 => {
            run(0.0, 0.0, 0.0, &[]);
            Ret::Undef
        }
        204..=206 | 226 => {
            run(0.0, arg(1).num(), 0.0, &[]);
            Ret::Undef
        }
        207 => {
            run(0.0, 0.0, 0.0, &[]);
            if proxy::remote().is_some() {
                // The proxy entry too.
                arena::outside(|| PLAYERS.lock().unwrap().retain(|e| e.handle != h));
            }
            Ret::Undef
        }
        208 => Ret::Str(if arg(1).num() == 1.0 { can_play_mse(arg(0).str()) } else { can_play(arg(0).str()) }.into()),
        209 => match run(0.0, 0.0, 0.0, &[]) {
            Reply::Nums(v) => Ret::List(v),
            _ => Ret::Null,
        },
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
        221 => match run(0.0, 0.0, 0.0, arg(1).str().as_bytes()) {
            Reply::Nums(v) => Ret::Num(v.first().copied().unwrap_or(-1.0)),
            _ => Ret::Num(-1.0),
        },
        222 => {
            run(arg(1).num(), arg(3).num(), 0.0, arg(2).bytes());
            Ret::Undef
        }
        223 => match run(arg(1).num(), 0.0, 0.0, &[]) {
            Reply::Nums(v) => Ret::List(v),
            _ => Ret::List(Vec::new()),
        },
        224 => {
            run(arg(1).num(), arg(2).num(), arg(3).num(), &[]);
            Ret::Undef
        }
        225 | 228 => {
            run(arg(1).num(), 0.0, 0.0, &[]);
            Ret::Undef
        }
        227 => {
            // mseData(h, sb): every byte appended to SourceBuffer `sb`, as a Latin-1 string, so
            // media.js can keep it in the tab arena across hibernation (the native feed dies).
            let bytes = match run(arg(1).num(), -1.0, 0.0, &[]) {
                Reply::Bytes(b) => b,
                _ => Vec::new(),
            };
            let ret = Ret::Bytes(bytes.to_vec()); // copied into the tab arena
            arena::outside(|| drop(bytes)); // `bytes` is system heap
            ret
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
        // A content process's frame has no pixels here: the stand-in or nothing.
        let empty = !poster && img.data.data().is_empty();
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
            None if empty => {}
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
        let body = if proxy::remote().is_some() { proxy::fetch_poster(&url) } else { set_poster_bytes(&url) };
        let Some(Ok(d)) = body.map(|b| image::load_from_memory(&b)) else { return };
        let d = d.to_rgba8();
        let (w, h) = d.dimensions();
        *img.lock().unwrap() = Some(ImageData { data: Blob::from(d.into_raw()), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: w, height: h });
    });
}

fn set_poster_bytes(url: &str) -> Option<Vec<u8>> {
    crate::net::fetch(url).ok().map(|r| r.body)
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
