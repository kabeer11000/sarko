//! Media in process-per-tab mode (tasks/process2.md section 7): a sandboxed content process has
//! no network and no devices, so its media ops (media/mod.rs) run in the broker. The content
//! process keeps an entry per element with no decode thread (`Player::proxy`): the state the
//! broker answered last and a sizeless stand-in frame, which the page paints so the broker's
//! compositor knows where the video goes (render_layers.rs `video_parts`). Frames and audio
//! never cross processes.

use super::player::Src;
use super::{execute, on_close, set_poster_bytes, Entry, PLAYERS};
use crate::arena;
use crate::render::video::{Out, Picture};
use std::sync::{Arc, Mutex, OnceLock};
use vello::peniko::{Blob, ImageAlphaType, ImageData, ImageFormat};

/// Ops beyond the ones media.js calls: proxy to broker only.
pub(super) const OP_VISIBILITY: u16 = 229;
pub const OP_FETCH: u16 = 230;
/// A player of the bytes sent (data: and blob: URLs): all but the last piece go ahead of it.
const OP_PART: u16 = 231;
const OP_OPEN_BYTES: u16 = 232;
/// A block of a Web Audio stream (webstd/webaudio/output.rs): stream `a`, rate `b` (0 closes),
/// `sb` channels, interleaved f32 samples.
const OP_AUDIO: u16 = 233;
/// An AVIF, HEIF or JPEG XL image (imagecodec.rs): its size, and its pixels from byte `a` on.
pub const OP_IMAGE_SIZE: u16 = 234;
pub const OP_IMAGE: u16 = 235;
/// Pieces a content process may have waiting in the broker.
const MAX_PARTS: usize = 1 << 30;
/// Broker side: the pieces that arrived, by owner.
static PARTS: Mutex<Vec<(usize, Vec<u8>)>> = Mutex::new(Vec::new());
/// Largest `data` of one message (a pipe frame holds 40 MiB).
pub(super) const CHUNK: usize = 16 << 20;
/// Players one content process may hold in the broker (threads, decoders, buffered media).
const MAX_PLAYERS: usize = 64;

/// A media op and its arguments as they cross the pipe.
pub struct Req<'a> {
    pub op: u16,
    pub h: f64,
    pub sb: u32,
    pub a: f64,
    pub b: f64,
    pub data: &'a [u8],
}

pub enum Reply {
    None,
    Nums(Vec<f64>),
    Bytes(Vec<u8>),
}

impl Reply {
    fn encode(self) -> Option<Vec<u8>> {
        match self {
            Reply::None => None,
            Reply::Nums(v) => Some(v.iter().flat_map(|n| n.to_le_bytes()).collect()),
            Reply::Bytes(b) => Some(b),
        }
    }
}

fn nums(b: &[u8]) -> Vec<f64> {
    b.chunks_exact(8).map(|c| f64::from_le_bytes(c.try_into().unwrap_or_default())).collect()
}

/// Content side: send `req` to the broker; with `reply`, wait for its answer.
pub type Remote = Box<dyn Fn(Req, bool) -> Option<Vec<u8>> + Send + Sync>;
static REMOTE: OnceLock<Remote> = OnceLock::new();

/// This process's media runs in its broker (ipc/content.rs, before any page).
pub fn set_remote(f: Remote) {
    let _ = REMOTE.set(f);
}

pub(super) fn remote() -> Option<&'static Remote> {
    REMOTE.get()
}

/// Run `req` here, or in the broker when this is a content process.
pub(super) fn run(req: Req) -> Reply {
    let Some(f) = remote() else { return execute(req) };
    let reply = !matches!(req.op, 202..=207 | 222 | 224..=226 | 228 | OP_VISIBILITY | OP_PART);
    match req.op {
        // A segment may be larger than a pipe frame; the feed parses a byte stream.
        222 if req.data.len() > CHUNK => {
            for data in req.data.chunks(CHUNK) {
                f(Req { data, ..req }, false);
            }
            Reply::None
        }
        // The buffered media (at hibernation): in pieces, from offset `a`.
        227 => {
            let mut all = Vec::new();
            loop {
                let part = f(Req { a: all.len() as f64, data: &[], ..req }, true).unwrap_or_default();
                let last = part.len() < CHUNK;
                all.extend_from_slice(&part);
                if last {
                    break Reply::Bytes(all);
                }
            }
        }
        op => {
            let answer = f(req, reply);
            match (op, answer) {
                (_, None) => Reply::None,
                (OP_FETCH, Some(b)) => Reply::Bytes(b),
                (_, Some(b)) => Reply::Nums(nums(&b)),
            }
        }
    }
}

/// Content side: an image op for the broker (imagecodec.rs reads the answer).
pub fn image(op: u16, bytes: &[u8], from: usize) -> Option<Vec<u8>> {
    if bytes.len() > CHUNK {
        return None; // no real image in these formats is this large
    }
    remote()?(Req { op, h: 0.0, sb: 0, a: from as f64, b: 0.0, data: bytes }, true)
}

/// This is a content process: the broker holds its devices.
pub fn has_broker() -> bool {
    remote().is_some()
}

/// Content side: a Web Audio block for the broker's device; with `ask`, the frames queued there.
pub fn audio(stream: u64, rate: u32, channels: u16, block: &[f32], ask: bool) -> Option<f64> {
    let data: Vec<u8> = block.iter().flat_map(|v| v.to_le_bytes()).collect();
    let answer = remote()?(Req { op: OP_AUDIO, h: 0.0, sb: channels as u32, a: stream as f64, b: rate as f64, data: &data }, ask)?;
    nums(&answer).first().copied()
}

/// Broker side of `audio`. ponytail: opening a device (tens of ms, once per stream) holds up
/// this process's other messages, as it holds up the page without processes.
fn serve_audio(slot: usize, req: &Req) -> Option<Vec<u8>> {
    use crate::webstd::webaudio::output::play_for;
    let stream = req.a as u64;
    if req.b == 0.0 {
        play_for(slot, stream, 0, 0, &[]);
        return None;
    }
    if !(1..=32).contains(&req.sb) || !(3000.0..=768_000.0).contains(&req.b) || req.data.len() % (4 * req.sb as usize) != 0 {
        return None;
    }
    let block: Vec<f32> = req.data.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).map(|v| if v.is_finite() { v } else { 0.0 }).collect();
    let queued = arena::outside(|| play_for(slot, stream, req.b as u32, req.sb as u16, &block))?;
    Reply::Nums(vec![queued as f64]).encode()
}

/// Content side: a player in the broker for media this process holds.
pub(super) fn open_bytes(node: u64, bytes: &[u8]) -> Reply {
    let mut parts = bytes.chunks(CHUNK);
    let last = parts.next_back().unwrap_or(&[]);
    for data in parts {
        run(Req { op: OP_PART, h: 0.0, sb: 0, a: 0.0, b: 0.0, data });
    }
    run(Req { op: OP_OPEN_BYTES, h: 0.0, sb: 0, a: node as f64, b: 0.0, data: last })
}

/// Content side, op 201: the broker's state into the proxy's `Shared`, and the stand-in frame
/// once the broker has one (or its size changed). True if the stand-in changed (repaint).
pub(super) fn mirror(e: &mut Entry, v: &[f64]) -> bool {
    let [ready, pos, duration, playing, ended, error, w, h, seeking, serial, next_due, framed] = *v else { return false };
    let mut s = e.player.shared.lock().unwrap();
    (s.ready, s.pos, s.duration, s.playing, s.ended) = (ready as u8, pos, duration, playing != 0.0, ended != 0.0);
    (s.error, s.w, s.h, s.seeking, s.serial, s.next_due) = (error as u32, w as u32, h as u32, seeking != 0.0, serial as u64, next_due);
    let size = (s.w, s.h);
    if framed == 0.0 || size.0 == 0 || size.1 == 0 || s.frame.as_ref().is_some_and(|f| (f.width, f.height) == size) {
        return false;
    }
    // Never drawn: only its size is read (mod.rs `paint_element`).
    let img = ImageData { data: Blob::from(Vec::new()), format: ImageFormat::Bgra8, alpha_type: ImageAlphaType::Alpha, width: size.0, height: size.1 };
    e.player.out.publish(Picture::Pixels(img.clone()), 0.0);
    s.frame = Some(img);
    true
}

/// The owner key of content process `pid` in the player table (arena slots are small).
pub fn owner(pid: u32) -> usize {
    1 << 40 | pid as usize
}

/// Broker side: one `Msg::Media` of content process `pid`. The sender is untrusted: it may
/// only name its own players, and only open web URLs and local files.
pub fn serve(pid: u32, req: Req) -> Option<Vec<u8>> {
    let slot = owner(pid);
    if req.op == OP_AUDIO {
        return serve_audio(slot, &req);
    }
    if matches!(req.op, OP_IMAGE_SIZE | OP_IMAGE) {
        return arena::outside(|| crate::imagecodec::serve(req.data, (req.op == OP_IMAGE).then_some(req.a as usize)));
    }
    let (mine, count) = arena::outside(|| {
        let mut all = PLAYERS.lock().unwrap();
        if matches!(req.op, 200 | 220 | OP_OPEN_BYTES) {
            // A document left without releasing its players (their threads have ended).
            all.retain(|e| e.slot != slot || e.player.shared.lock().is_ok_and(|s| s.last_poll.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(20))));
        }
        (all.iter().any(|e| e.slot == slot && e.handle == req.h), all.iter().filter(|e| e.slot == slot).count())
    });
    let parts = |take: bool| {
        let mut all = PARTS.lock().unwrap();
        let i = all.iter().position(|p| p.0 == slot);
        match i {
            Some(i) if take => all.swap_remove(i).1,
            Some(i) => {
                if all[i].1.len() + req.data.len() <= MAX_PARTS {
                    all[i].1.extend_from_slice(req.data);
                }
                Vec::new()
            }
            None if take => Vec::new(),
            None => {
                all.push((slot, req.data.to_vec()));
                Vec::new()
            }
        }
    };
    match req.op {
        OP_PART => {
            parts(false);
            None
        }
        OP_OPEN_BYTES => {
            let mut bytes = parts(true);
            if count >= MAX_PLAYERS {
                return Some(0f64.to_le_bytes().to_vec());
            }
            bytes.extend_from_slice(req.data);
            super::open(slot, req.a as u64, Src::Bytes(bytes)).encode()
        }
        200 | 220 if count >= MAX_PLAYERS => Some(0f64.to_le_bytes().to_vec()),
        200 => {
            let url = url::Url::parse(std::str::from_utf8(req.data).ok()?).ok()?;
            // A file: URL with a host is a share: opening it would sign in to that server.
            let ok = matches!(url.scheme(), "http" | "https") || url.scheme() == "file" && url.host_str().is_none_or(str::is_empty);
            if !ok {
                return Some(0f64.to_le_bytes().to_vec());
            }
            super::open(slot, req.a as u64, super::source(Some(&url))).encode()
        }
        220 => super::open(slot, req.a as u64, Src::Mse).encode(),
        OP_FETCH => {
            let url = std::str::from_utf8(req.data).ok().filter(|u| u.starts_with("http://") || u.starts_with("https://"))?;
            crate::net::fetch(url).ok().map(|r| r.body).filter(|b| b.len() <= CHUNK)
        }
        OP_VISIBILITY => {
            arena::outside(|| {
                for e in PLAYERS.lock().unwrap().iter().filter(|e| e.slot == slot && e.handle == req.h) {
                    let mut s = e.player.shared.lock().unwrap();
                    (s.hidden, s.offscreen) = (req.a != 0.0, req.b != 0.0);
                }
            });
            None
        }
        201..=207 | 209 | 221..=228 if mine => execute(req).encode(),
        _ => None,
    }
}

/// Broker side: content process `pid` is gone.
pub fn gone(pid: u32) {
    PARTS.lock().unwrap().retain(|p| p.0 != owner(pid));
    on_close(owner(pid));
}

/// Broker side: the frames of a content process's player, and the size (device px) its element
/// is shown at, for the decoder's GPU scaling.
pub fn remote_out(pid: u32, h: f64, want: (u32, u32)) -> Option<Arc<Out>> {
    let slot = owner(pid);
    arena::outside(|| {
        let all = PLAYERS.lock().unwrap();
        let e = all.iter().find(|e| e.slot == slot && e.handle == h)?;
        e.player.shared.lock().unwrap().want = want;
        Some(e.player.out.clone())
    })
}

/// Content side: a poster's bytes (the sandbox has no network of its own).
pub(super) fn fetch_poster(url: &str) -> Option<Vec<u8>> {
    match run(Req { op: OP_FETCH, h: 0.0, sb: 0, a: 0.0, b: 0.0, data: url.as_bytes() }) {
        Reply::Bytes(b) => Some(b),
        _ => set_poster_bytes(url),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A content process may send anything as audio; only whole frames of a sane format reach
    /// a device.
    #[test]
    fn bad_audio_blocks_are_refused() {
        let bytes = [0u8; 16];
        let send = |sb, b, data| serve(u32::MAX, Req { op: OP_AUDIO, h: 0.0, sb, a: 1.0, b, data });
        for (channels, rate, data) in [(0, 48000.0, &bytes[..]), (33, 48000.0, &bytes[..]), (2, 1.0, &bytes[..]), (2, f64::NAN, &bytes[..]), (2, 1e12, &bytes[..]), (2, 48000.0, &bytes[..6])] {
            assert!(send(channels, rate, data).is_none(), "{channels} channels at {rate}");
        }
        assert!(send(0, 0.0, &[]).is_none()); // closing what is not open
    }
}
