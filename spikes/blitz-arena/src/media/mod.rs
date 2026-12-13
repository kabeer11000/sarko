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
//! 222 append(h, sb, bytes as a latin-1 string)  223 buffered(h, sb) -> [s0, e0, s1, e1, ...]
//! 224 remove(h, sb, start, end)  225 endOfStream(h)  226 setDuration(h, d)
//!
//! Painting (paint.rs): during a paint the latest frame (or poster) is lent to the element as
//! its image, so blitz-paint draws it in paint order with its clips; native controls are drawn
//! over the scene.

mod mse;
mod paint;
mod player;
pub mod selftest;

pub use paint::{controls, lend_frames, return_frames, Lent};

use crate::arena;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use mse::Feed;
use player::{Cmd, Player, Src};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct Entry {
    handle: f64,
    slot: usize,
    node: u64,
    player: Player,
    feeds: Vec<Arc<Feed>>,
    /// Frame serial at the last state poll (a new frame marks the page for repaint).
    seen: u64,
}

/// Every live player. Only touched with no arena active (entries live on the system heap).
static PLAYERS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static NEXT: AtomicU32 = AtomicU32::new(1);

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
        PLAYERS.lock().unwrap().push(Entry { handle: h, slot, node, player: Player::spawn(src), feeds: Vec::new(), seen: 0 });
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
                let fresh = s.serial != e.seen;
                e.seen = s.serial;
                let v = [s.ready as f64, s.pos, s.duration, s.playing as u8 as f64, s.ended as u8 as f64, s.error as f64, s.w as f64, s.h as f64, s.seeking as u8 as f64, s.serial as f64, s.next_due];
                (v, fresh)
            });
            match st {
                Some((v, fresh)) => {
                    if fresh {
                        unsafe { (*p).js.dirty = true };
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
        208 => Ret::Str(can_play(arg(0).str()).into()),
        209 => with(h, |e| {
            let s = e.player.shared.lock().unwrap();
            Ret::List(vec![s.frames as f64, s.dropped as f64, s.frame_us as f64, s.hw as u8 as f64])
        })
        .unwrap_or(Ret::Null),
        210 => Ret::Num(paint::controls_hit(arg(0).num(), arg(1).num(), arg(2).num(), arg(3).num())),
        211 => {
            let r = unsafe { &*p };
            let slot = arena::slot_of(p as usize).unwrap_or(usize::MAX);
            if let Ok(url) = r.doc.url().join(arg(1).str()) {
                let url = url.to_string();
                let node = arg(0).num() as u64;
                arena::outside(move || paint::set_poster(slot, node, url.as_str().to_owned()));
            }
            Ret::Undef
        }
        212 => {
            // New document in this slot (or the tab is freezing): whatever the slot's previous
            // document left (posters, paused players it never closed) is dropped.
            let slot = arena::slot_of(p as usize).unwrap_or(usize::MAX);
            arena::outside(|| {
                paint::clear_posters(slot);
                PLAYERS.lock().unwrap().retain(|e| e.slot != slot);
            });
            Ret::Undef
        }
        220 => add(p, arg(0).num() as u64, Src::Mse),
        221 => {
            let mime = arg(1).str().to_ascii_lowercase();
            if can_play(&mime) != "probably" || !mime.contains("mp4") {
                return Ret::Num(-1.0);
            }
            let video = mime.starts_with("video/");
            with(h, |e| {
                let f = Arc::new(Feed::default());
                e.feeds.push(f.clone());
                e.player.send(Cmd::Feed(video, f));
                e.feeds.len() as f64 - 1.0
            })
            .map_or(Ret::Num(-1.0), Ret::Num)
        }
        222 => {
            // Latin-1 string from JS -> bytes, decoded straight onto the system heap.
            let s = arg(2).str();
            let sb = arg(1).num() as usize;
            arena::outside(|| {
                let bytes: Vec<u8> = s.chars().map(|c| c as u32 as u8).collect();
                with(h, |e| e.feeds.get(sb).map(|f| f.append(&bytes)));
            });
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
        _ => Ret::Throw(format!("unknown media op {op}")),
    }
}

/// HTMLMediaElement.canPlayType / MediaSource.isTypeSupported, truthful for what Media
/// Foundation decodes here: H.264 + AAC (+ MP3) in MP4, VP9 + Opus/Vorbis in WebM (progressive
/// only; MSE takes MP4 only), MP3, WAV.
// ponytail: static table checked by tests/media fixtures; probe MF decoders at startup if
// machines without the VP9/HEVC store extensions matter.
pub fn can_play(mime: &str) -> &'static str {
    let mime = mime.to_ascii_lowercase();
    let (kind, rest) = mime.split_once(';').unwrap_or((&mime, ""));
    let kind = kind.trim();
    let codecs: Vec<String> = rest
        .split_once("codecs=")
        .map(|(_, c)| c.trim_matches(|c: char| c == '"' || c == '\'' || c.is_whitespace()).split(',').map(|c| c.trim().to_string()).collect())
        .unwrap_or_default();
    let ok_codec: fn(&str) -> bool = match kind {
        "video/mp4" | "audio/mp4" | "audio/x-m4a" => |c| c.starts_with("avc1") || c.starts_with("avc3") || c.starts_with("mp4a.40") || c == "mp4a.69" || c == "mp4a.6b",
        "video/webm" | "audio/webm" => |c| c == "vp9" || c.starts_with("vp09") || c == "opus" || c == "vorbis",
        "audio/mpeg" | "audio/mp3" => |c| c == "mp3",
        "audio/wav" | "audio/wave" | "audio/x-wav" => |c| c == "1",
        _ => return "",
    };
    match codecs.len() {
        0 => "maybe",
        _ if codecs.iter().all(|c| ok_codec(c)) => "probably",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn can_play_table() {
        assert_eq!(can_play("video/mp4; codecs=\"avc1.4d401f, mp4a.40.2\""), "probably");
        assert_eq!(can_play("video/mp4"), "maybe");
        assert_eq!(can_play("video/mp4; codecs=\"av01.0.05M.08\""), "");
        assert_eq!(can_play("video/webm; codecs=\"vp9\""), "probably");
        assert_eq!(can_play("video/x-flv"), "");
    }

    #[test]
    fn controls_geometry() {
        assert_eq!(paint::controls_hit(300.0, 150.0, 10.0, 140.0), -2.0);
        assert_eq!(paint::controls_hit(300.0, 150.0, 10.0, 10.0), -1.0);
        assert_eq!(paint::controls_hit(300.0, 150.0, 44.0, 140.0), 0.0);
        assert_eq!(paint::controls_hit(300.0, 150.0, 288.0, 140.0), 1.0);
    }
}
