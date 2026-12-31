//! WebGL in process-per-tab mode: a sandboxed content process has no GPU, so the wgpu side runs
//! in the broker. Both sides run the same state machine (api.rs) on the same calls:
//! - content: the tab's `Ctx` (in the arena, hibernates with it) validates calls and answers
//!   queries; calls that change state or draw are also queued for the broker. Only what needs
//!   GPU results waits for an answer: getError, readPixels, finish, a canvas read, a freeze.
//! - broker: a mirror `Ctx` per context (system heap) replays the queue on the window's device
//!   and presents into the compositor (compose.rs); the page's scene names the canvas by node.
//!
//! Object ids come from a counter in `Ctx`, so both sides give every object the same id. The
//! first call after a start or a revive sends the whole state (`attach`), contents included.
//!
//! The content process is untrusted: decoding is bounds-checked, a panic while replaying ends
//! that process's contexts, and shaders and draws pass the validation they pass in-process.

use super::super::compose;
use super::api::{self, F};
use super::k::*;
use super::{api_tex, format, out, Ctx};
use crate::arena;
use crate::engine::Root;
use crate::ipc::os::Section;
use crate::js::{Arg, Bytes, Ret};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};

use super::super::table::lock;

/// Largest payload of one message (a pipe frame holds 40 MiB); longer ones go in `PART`s.
const CHUNK: usize = 16 << 20;
/// Largest piece of an image that goes in one call.
const BAND: usize = 8 << 20;
/// Queued calls are sent when they pass this size (and at every present, flush and question).
const QUEUE: usize = 1 << 20;
/// Largest assembled payload: an 8192 x 8192 RGBA32F image is 1 GB.
const MAX_PAYLOAD: usize = 2 << 30;
/// Contexts one content process may hold.
const MAX_CONTEXTS: usize = 32;

/// The start of the payload of the message that follows.
const PART: u16 = 0;
/// State and contents of a context (`encode_state`), replacing any with its id.
const OPEN: u16 = 1;
/// Calls: (entry point u16, argument count u8, arguments)*.
const CALLS: u16 = 2;
/// One call whose result is the answer.
const ASK: u16 = 3;
pub(crate) const PRESENT: u16 = 4;
/// The drawing buffer's pixels (canvas reads by page code).
const SNAPSHOT: u16 = 5;
/// The frame presented last.
const FRAME: u16 = 6;
/// Textures and default framebuffer, for the snapshot of the tab.
const FREEZE: u16 = 7;
/// Drop every context of the process.
pub(crate) const CLOSE: u16 = 8;
const ADAPTER: u16 = 9;
/// The rest of a long answer, from an offset.
const MORE: u16 = 10;
/// The memory for bulk payloads (`Ring`): the answer is the token of its section.
const SHARE: u16 = 11;
/// Payloads up to this many bytes, ever, are done with (after the calls that used them).
const RELEASE: u16 = 12;

/// Bytes of the shared memory; pages nothing was put in cost no memory.
const RING: usize = 64 << 20;
/// Its first bytes: what the broker is done with (u64), on a cache line of its own.
const HEAD: usize = 64;
/// Smaller payloads go in the queue with their call.
const INLINE: usize = 4096;

// ---------------------------------------------------------------------------------------
// Content side.

/// Send (op, context, payload) to the broker; with `reply`, wait for the answer.
pub type Remote = Box<dyn Fn(u16, u32, Vec<u8>, bool) -> Option<Vec<u8>> + Send + Sync>;
static REMOTE: OnceLock<Remote> = OnceLock::new();
/// Contexts of the presents the broker has not drawn yet, oldest first.
static SENT: Mutex<VecDeque<u32>> = Mutex::new(VecDeque::new());
/// A present was drawn since `frame_drawn` last asked.
static DRAWN: AtomicBool = AtomicBool::new(false);
/// Calls not sent yet, of one context.
static PENDING: Mutex<(u32, Vec<u8>)> = Mutex::new((0, Vec::new()));

/// This process's WebGL runs in its broker (ipc/services.rs, before any page).
pub fn set_remote(f: Remote) {
    let _ = REMOTE.set(f);
}

pub fn on() -> bool {
    REMOTE.get().is_some()
}

/// The broker drew the oldest present (ipc/services.rs, on the pipe reader).
pub fn presented() {
    lock(&SENT).pop_front();
    DRAWN.store(true, Relaxed);
}

/// Whether a presented frame is ready to be shown since the last call: the page repaints now, not
/// when it presents, so its scene never names a frame that is not there yet.
pub fn frame_drawn() -> bool {
    DRAWN.swap(false, Relaxed)
}

/// Two frames of a context wait to be drawn (shaders compiling, a slow GPU): animation frames
/// wait too, as they do in Chromium, while the page goes on with everything else.
pub fn behind() -> bool {
    on() && {
        let s = lock(&SENT);
        s.iter().any(|c| s.iter().filter(|x| *x == c).count() > 1)
    }
}

/// Memory both processes map, for the bytes of textures and buffers: the page's bytes are copied
/// into it once and the GPU upload reads them there. The pipe would copy them four more times.
/// The live bytes are the `made - done` before `at`, around the end.
struct Ring {
    sec: Section,
    /// Next free byte after `HEAD`.
    at: usize,
    /// Bytes ever taken, and how many of them a `RELEASE` was sent for.
    made: u64,
    told: u64,
    /// The last wait for room was in vain, and there was none since.
    stuck: bool,
}

/// None: not asked for yet; Some(None): the broker has none (everything goes in the pipe).
static SHARED: Mutex<Option<Option<Ring>>> = Mutex::new(None);

impl Ring {
    fn done(&self) -> u64 {
        // SAFETY: the section is at least HEAD bytes and page aligned; only atomics touch these.
        unsafe { &*(self.sec.ptr as *const AtomicU64) }.load(Acquire)
    }

    /// Room for `len` bytes in one piece: its offset in the section.
    fn take(&mut self, len: usize) -> Option<usize> {
        let (size, len) = (self.sec.len - HEAD, len.next_multiple_of(HEAD));
        let live = (self.made - self.done().min(self.made)) as usize;
        if live == 0 {
            self.at = 0; // the pages already in use
        }
        let skip = if self.at + len > size { size - self.at } else { 0 };
        if live + skip + len > size {
            return None;
        }
        let at = if skip > 0 { 0 } else { self.at };
        self.at = at + len;
        self.made += (skip + len) as u64;
        Some(HEAD + at)
    }
}

/// `b` in shared memory: its offset there. None if it has to go with the call.
/// ponytail: one such payload per call, as every GL call has: making room for a second could
/// release the first before its call is sent.
fn share(b: &[u8]) -> Option<usize> {
    if b.len() < INLINE || b.len() > RING - HEAD * 2 {
        return None;
    }
    let mut s = lock(&SHARED);
    let ring = s.get_or_insert_with(|| {
        let token = send(SHARE, 0, Vec::new(), true)?;
        let sec = Section::take(u64::from_le_bytes(token.try_into().ok()?), RING).ok()?;
        Some(Ring { sec, at: 0, made: 0, told: 0, stuck: false })
    }).as_mut()?;
    let at = match ring.take(b.len()) {
        Some(at) => at,
        None => {
            // Full of uploads the broker is still at: send what is queued and wait a little. A
            // broker compiling shaders would hold the page for seconds: then the pipe has to do,
            // but not for images: a loading game would queue gigabytes there.
            let bulk = b.len() >= QUEUE;
            flush_with(ring);
            let t = std::time::Instant::now();
            loop {
                if let Some(at) = ring.take(b.len()) {
                    break at;
                }
                if !bulk && ring.stuck || t.elapsed().as_millis() > if bulk { 5000 } else { 20 } {
                    ring.stuck = true;
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        }
    };
    ring.stuck = false;
    // SAFETY: `take` gave len bytes inside the section that the broker is done with.
    unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), ring.sec.ptr.add(at), b.len()) };
    Some(at)
}

/// Outside arenas: payloads go in pieces, long answers come back in pieces.
fn send(op: u16, ctx: u32, mut data: Vec<u8>, reply: bool) -> Option<Vec<u8>> {
    let f = REMOTE.get()?;
    if data.len() > CHUNK {
        let last = (data.len() - 1) / CHUNK * CHUNK;
        for part in data[..last].chunks(CHUNK) {
            f(PART, ctx, part.to_vec(), false);
        }
        data = data[last..].to_vec();
    }
    let mut answer = f(op, ctx, data, reply)?;
    let long = answer.pop()? != 0; // the last byte tells (`serve`)
    if !long {
        return Some(answer);
    }
    let len = u64::from_le_bytes(answer.get(..8)?.try_into().ok()?) as usize;
    let mut all = Vec::new();
    all.try_reserve_exact(len).ok()?;
    while all.len() < len {
        let mut part = f(MORE, ctx, (all.len() as u64).to_le_bytes().to_vec(), true)?;
        part.pop();
        if part.is_empty() {
            return None;
        }
        all.extend_from_slice(&part);
    }
    Some(all)
}

/// Outside arenas: the queued calls, in order before anything else.
fn flush() {
    match lock(&SHARED).as_mut() {
        Some(Some(ring)) => flush_with(ring),
        _ => send_calls(),
    }
}

fn send_calls() {
    let (ctx, calls) = std::mem::take(&mut *lock(&PENDING));
    if !calls.is_empty() {
        send(CALLS, ctx, calls, false);
    }
}

fn flush_with(ring: &mut Ring) {
    send_calls();
    if ring.told < ring.made {
        ring.told = ring.made;
        send(RELEASE, 0, ring.made.to_le_bytes().to_vec(), false);
    }
}

/// Ask the broker after everything queued; `f` reads the answer in the current arena.
fn ask<R>(op: u16, ctx: u32, data: &[u8], f: impl FnOnce(&[u8]) -> Option<R>) -> Option<R> {
    let answer = arena::outside(|| {
        flush();
        send(op, ctx, data.to_vec(), true)
    })?;
    let r = f(&answer);
    arena::outside(|| drop(answer));
    r
}

fn encode_call(out: &mut Vec<u8>, f: usize, args: &[Arg]) {
    let args = &args[..args.len().min(255)];
    out.extend_from_slice(&(f as u16).to_le_bytes());
    out.push(args.len() as u8);
    for a in args {
        let (tag, bytes) = match a {
            Arg::None => {
                out.push(0);
                continue;
            }
            Arg::Num(n) => {
                out.push(1);
                out.extend_from_slice(&n.to_le_bytes());
                continue;
            }
            Arg::Str(s) => (2, s.as_bytes()),
            Arg::Bytes(b) => match share(b) {
                Some(at) => {
                    out.push(4);
                    out.extend_from_slice(&(at as u64).to_le_bytes());
                    out.extend_from_slice(&(b.len() as u64).to_le_bytes());
                    continue;
                }
                None => (3, &b[..]),
            },
        };
        out.push(tag);
        out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(bytes);
    }
}

fn queue(ctx: u32, f: usize, args: &[Arg]) {
    arena::outside(|| {
        if lock(&PENDING).0 != ctx {
            flush();
        }
        // Encoded first: making room for its bytes may flush.
        let mut call = Vec::new();
        encode_call(&mut call, f, args);
        let full = {
            let mut p = lock(&PENDING);
            p.0 = ctx;
            if p.1.is_empty() {
                p.1 = call;
            } else {
                p.1.extend_from_slice(&call);
            }
            p.1.len() > QUEUE
        };
        // The broker uploads while the page goes on.
        if full || matches!(&*lock(&SHARED), Some(Some(r)) if r.made - r.told >= QUEUE as u64) {
            flush();
        }
    });
}

/// Give the broker this context's state if it does not have it (new, or thawed after a freeze).
fn attach(ctx: u32, c: &mut Ctx) {
    if c.epoch != 0 {
        return;
    }
    arena::outside(|| {
        flush();
        send(OPEN, ctx, encode_state(c), false);
    });
    c.epoch = 1;
    // The broker has them now; the next freeze brings them back.
    c.saved_default = Vec::new();
    c.texs.values_mut().for_each(|t| t.saved = Vec::new());
    c.bufs.values_mut().for_each(|b| b.data = Vec::new());
}

/// Answered from the state alone, changing nothing but the error flag.
fn is_query(f: F) -> bool {
    let n = api::NAMES[f as usize];
    match f {
        F::getError | F::getExtension | F::getBufferSubData => false,
        F::checkFramebufferStatus | F::clientWaitSync => true,
        _ => n.starts_with("get") || n.starts_with("is"),
    }
}

/// A GL call in a content process.
pub fn call(p: *mut Root, slot: usize, ctx: u32, c: &mut Ctx, f: usize, args: &[Arg]) -> Ret {
    let Some(&e) = api::ALL.get(f) else { return Ret::Undef };
    if c.lost || is_query(e) {
        return api::call(p, slot, ctx, c, f, args);
    }
    attach(ctx, c);
    let answer = |args: &[Arg]| {
        let data = arena::outside(|| {
            let mut d = Vec::new();
            encode_call(&mut d, f, args);
            d
        });
        let r = ask(ASK, ctx, &data, decode_ret).unwrap_or(Ret::Null);
        arena::outside(|| drop(data));
        r
    };
    match e {
        F::getError => {
            // The broker's flag also has the errors only the GPU side finds.
            let local = std::mem::replace(&mut c.err, NO_ERROR);
            match answer(args) {
                Ret::Num(n) if local == NO_ERROR => Ret::Num(n),
                _ => Ret::Num(local as f64),
            }
        }
        F::readPixels => {
            // The broker writes into the shared copy of the destination, or sends it back.
            let (Some(dst), at) = (args.get(6), std::cell::Cell::new(None)) else { return Ret::Undef };
            let dst = dst.bytes_mut();
            let r = arena::outside(|| {
                flush();
                let mut d = Vec::new();
                encode_call(&mut d, f, args);
                at.set(shared_arg(&d, 6));
                send(ASK, ctx, d, true)
            });
            let r = arena::outside(move || {
                match (r.as_deref().and_then(decode_ret), at.get()) {
                    (Some(Ret::Bytes(b)), _) if b.len() == dst.len() => dst.copy_from_slice(&b),
                    (Some(Ret::Bool(true)), Some(at)) => {
                        if let Some(Some(ring)) = lock(&SHARED).as_ref() {
                            // SAFETY: the dst.len() bytes `share` took at `at`, released below.
                            dst.copy_from_slice(unsafe { std::slice::from_raw_parts(ring.sec.ptr.add(at), dst.len()) });
                        }
                    }
                    _ => return false,
                }
                true
            });
            arena::outside(flush);
            Ret::Bool(r)
        }
        F::finish | F::getBufferSubData => answer(args),
        // Nothing changes but pixels and the error flag, which the broker keeps.
        F::clear | F::drawArrays | F::drawElements | F::clearBuffer | F::blitFramebuffer => {
            queue(ctx, f, args);
            Ret::Undef
        }
        F::flush | F::fenceSync => {
            queue(ctx, f, args);
            arena::outside(flush);
            api::call(p, slot, ctx, c, f, args)
        }
        // An element's pixels are in this process: they go as client RGBA bytes.
        F::texImage if args.get(9).is_some_and(|a| a.num() == 3.0) => {
            let node = args.get(11).map_or(0.0, Arg::num) as u64;
            if super::super::refused(p, node) {
                return Ret::Bool(false); // webgl.js: SecurityError
            }
            let Some((_, _, px)) = super::super::image_of(p, node) else { return Ret::Undef };
            // Up to argument 8 all are numbers, as is everything after the node.
            let mut args: Vec<Arg> = args.iter().map(|a| Arg::Num(a.num())).collect();
            args[9] = Arg::Num(2.0);
            // `px` outlives the call.
            args[10] = Arg::Bytes(Bytes::Raw(px.data().as_ptr(), px.data().len()));
            tex_image(p, slot, ctx, c, f, &args)
        }
        F::texImage => tex_image(p, slot, ctx, c, f, args),
        _ => {
            queue(ctx, f, args);
            api::call(p, slot, ctx, c, f, args)
        }
    }
}

/// texImage*/texSubImage* with client bytes (api_tex.rs `tex_image` does them): a large one goes in bands,
/// each through the shared memory. Whole, an 8192 x 8192 image took several copies of 256 MB.
fn tex_image(p: *mut Root, slot: usize, ctx: u32, c: &mut Ctx, f: usize, args: &[Arg]) -> Ret {
    let n = |i: usize| args.get(i).map_or(0.0, Arg::num);
    let bytes = match args.get(10) {
        Some(Arg::Bytes(b)) if b.len() > BAND => &b[..],
        _ => &[],
    };
    let (u, bpp) = match n(9) as u32 {
        1 => (c.unpack, format::pixel_bytes(n(7) as u32, n(8) as u32)),
        _ => (format::Unpack { alignment: 1, flip_y: c.unpack.flip_y, ..Default::default() }, Some(4)),
    };
    let (w, h, d) = (n(3) as u32, n(4) as u32, n(5) as u32);
    let bands = arena::outside(|| bpp.map_or(Vec::new(), |b| if bytes.is_empty() { Vec::new() } else { format::bands(&u, b, w, h, d, BAND) }));
    if bands.is_empty() {
        queue(ctx, f, args);
        return api::call(p, slot, ctx, c, f, args);
    }
    // The whole call is checked here; one that fails changes nothing, so it is not sent.
    let had = api_tex::shape(c, n(0) as u32, n(1) as u32);
    let before = std::mem::replace(&mut c.err, NO_ERROR);
    let r = api::call(p, slot, ctx, c, f, args);
    let failed = c.err != NO_ERROR;
    if before != NO_ERROR {
        c.err = before;
    }
    if !failed {
        let call = |set: &[(usize, f64)], px: Option<&[u8]>| {
            let args: [Arg; 16] = std::array::from_fn(|i| match (px, set.iter().find(|s| s.0 == i)) {
                (Some(b), _) if i == 10 => Arg::Bytes(Bytes::Raw(b.as_ptr(), b.len())),
                (_, Some(s)) => Arg::Num(s.1),
                _ => Arg::Num(n(i)),
            });
            queue(ctx, f, &args);
        };
        if had != api_tex::shape(c, n(0) as u32, n(1) as u32) {
            call(&[(9, 0.0)], None); // the new shape, all zeros
        }
        for b in &bands {
            // Checked by tex_image: the client bytes hold every band.
            let Some(px) = bytes.get(b.start..b.start + b.len) else { break };
            call(&[(4, b.h as f64), (5, b.d as f64), (12, 1.0), (14, n(14) + b.y as f64), (15, n(15) + b.z as f64)], Some(px));
        }
    }
    arena::outside(|| drop(bands));
    r
}

/// Present: the broker composites its texture where the page's scene names the canvas. The page
/// goes on; it repaints when the broker says the frame is drawn (`presented`). After a resize it
/// waits for that here: a repaint in between would name a size the broker has no frame of.
pub fn present(p: *mut Root, slot: usize, ctx: u32, c: &mut Ctx, px: &mut HashMap<u64, Arc<Vec<u8>>>) {
    attach(ctx, c);
    let (w, h) = (c.size.0.max(1), c.size.1.max(1));
    arena::outside(|| {
        flush();
        if compose::resized(slot, c.node, w, h) {
            send(PRESENT, ctx, Vec::new(), true);
            DRAWN.store(true, Relaxed);
        } else {
            lock(&SENT).push_back(ctx);
            send(PRESENT, ctx, Vec::new(), false);
        }
    });
    let blob = out::canvas_blob(px, c.node, w, h);
    let (node, id) = (c.node, blob.id());
    arena::outside(|| compose::stand_in(slot, node, w, h, id));
    super::super::replace_image(p, node, w, h, blob);
}

/// (width, height, straight RGBA, top row first) of `op` SNAPSHOT or FRAME.
fn pixels(op: u16, ctx: u32) -> Option<(u32, u32, Vec<u8>)> {
    let mut b = arena::outside(|| {
        flush();
        send(op, ctx, Vec::new(), true)
    })?;
    let mut i = In(&b);
    let (w, h) = (i.u32()?, i.u32()?);
    if b.len() as u64 != 8 + w as u64 * h as u64 * 4 {
        arena::outside(|| drop(b));
        return None;
    }
    arena::outside(|| b.drain(..8));
    Some((w, h, b))
}

/// out::snapshot in a content process (the pixels are on the system heap, as there).
pub fn snapshot(ctx: u32, c: &Ctx) -> Option<(u32, u32, Vec<u8>)> {
    if c.epoch == 0 {
        return None;
    }
    pixels(SNAPSHOT, ctx)
}

/// The frame a context presented last, for a page painted as pixels (no GPU in the broker).
pub fn frame(ctx: u32, c: &Ctx) -> Option<(u32, u32, Vec<u8>)> {
    if c.epoch == 0 {
        return None;
    }
    pixels(FRAME, ctx)
}

/// Bring buffers, textures and default framebuffer back into the arena; the broker forgets them.
pub fn freeze(ctx: u32, c: &mut Ctx) {
    ask(FREEZE, ctx, &[], |b| {
        let mut i = In(b);
        c.saved_default = i.bytes()?.to_vec();
        while !i.0.is_empty() {
            let (id, data) = (i.u32()?, i.bytes()?);
            if let Some(t) = c.texs.get_mut(&id) {
                t.saved = data.to_vec();
            } else if let Some(b) = c.bufs.get_mut(&id) {
                b.data = data.to_vec();
            }
        }
        Some(())
    });
    c.epoch = 0;
}

/// The tab's document is gone (outside arenas).
pub fn close() {
    lock(&PENDING).1.clear();
    send(CLOSE, 0, Vec::new(), false);
}

/// device::adapter_desc of the broker.
pub fn adapter() -> Option<(String, String)> {
    let b = send(ADAPTER, 0, Vec::new(), true)?;
    let s = String::from_utf8(b).ok()?;
    s.split_once('\0').map(|(v, r)| (v.to_string(), r.to_string()))
}

// ---------------------------------------------------------------------------------------
// Wire.

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes)
    }
    fn f64(&mut self) -> Option<f64> {
        self.u64().map(f64::from_bits)
    }
    /// Bytes with their length (u64) in front.
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.u64()?).ok()?;
        self.take(n)
    }
}

fn put(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u64).to_le_bytes());
    out.extend_from_slice(b);
}

/// Where argument `n` of the one encoded call `d` is in shared memory (all before it numbers).
fn shared_arg(d: &[u8], n: usize) -> Option<usize> {
    let mut i = In(d.get(3 + n * 9..)?);
    (i.u8()? == 4).then(|| i.u64())?.map(|v| v as usize)
}

/// `ring`: the shared memory of the process the call is from.
fn decode_call(i: &mut In, ring: Option<&Section>) -> Option<(usize, Vec<Arg>)> {
    let f = i.u16()? as usize;
    let n = i.u8()?;
    let args = (0..n)
        .map(|_| {
            Some(match i.u8()? {
                0 => Arg::None,
                1 => Arg::Num(i.f64()?),
                2 => Arg::Str(std::str::from_utf8(i.bytes()?).ok()?.to_string()),
                3 => Arg::Bytes(i.bytes()?.to_vec().into()),
                4 => {
                    let (at, n, s) = (usize::try_from(i.u64()?).ok()?, usize::try_from(i.u64()?).ok()?, ring?);
                    if at < HEAD || at.checked_add(n)? > s.len {
                        return None;
                    }
                    // SAFETY: inside the section, which outlives the call. The process may write
                    // to it meanwhile: calls copy these bytes and never trust a second look.
                    Arg::Bytes(Bytes::Raw(unsafe { s.ptr.add(at) }, n))
                }
                _ => return None,
            })
        })
        .collect::<Option<Vec<Arg>>>()?;
    Some((f, args))
}

fn encode_ret(r: Ret) -> Vec<u8> {
    let mut o = Vec::new();
    match r {
        Ret::Num(n) => {
            o.push(1);
            o.extend_from_slice(&n.to_le_bytes());
        }
        Ret::Bool(b) => o.extend_from_slice(&[2, b as u8]),
        Ret::Bytes(b) => {
            o.push(3);
            o.extend_from_slice(&b);
        }
        Ret::Null => o.push(4),
        // The calls asked for (getError, readPixels, finish, getBufferSubData) return nothing else.
        _ => o.push(0),
    }
    o
}

fn decode_ret(b: &[u8]) -> Option<Ret> {
    let mut i = In(b);
    Some(match i.u8()? {
        1 => Ret::Num(i.f64()?),
        2 => Ret::Bool(i.u8()? != 0),
        3 => Ret::Bytes(i.0.to_vec()),
        4 => Ret::Null,
        _ => Ret::Undef,
    })
}

/// The state as JSON (serde skips the contents), then every content: (kind, id, bytes).
// ponytail: JSON turns a non-finite float (clearColor(NaN)) into null, which `decode_state`
// refuses: that context is lost after a revive. A binary format if a page does that.
fn encode_state(c: &Ctx) -> Vec<u8> {
    let mut o = Vec::new();
    put(&mut o, &serde_json::to_vec(c).unwrap_or_default());
    let mut blob = |kind: u8, id: u32, b: &[u8]| {
        if !b.is_empty() {
            o.push(kind);
            o.extend_from_slice(&id.to_le_bytes());
            put(&mut o, b);
        }
    };
    c.bufs.iter().for_each(|(id, b)| blob(0, *id, &b.data));
    c.texs.iter().for_each(|(id, t)| blob(1, *id, &t.saved));
    blob(2, 0, &c.saved_default);
    o
}

fn decode_state(b: &[u8]) -> Option<Ctx> {
    let mut i = In(b);
    let mut c: Ctx = serde_json::from_slice(i.bytes()?).map_err(|e| log::warn!(target: "gpu", "webgl state: {e}")).ok()?;
    while !i.0.is_empty() {
        let (kind, id, data) = (i.u8()?, i.u32()?, i.bytes()?.to_vec());
        match kind {
            0 => c.bufs.get_mut(&id)?.data = data,
            1 => c.texs.get_mut(&id)?.saved = data,
            2 => c.saved_default = data,
            _ => return None,
        }
    }
    for b in c.bufs.values_mut().filter(|b| b.data.len() != b.size) {
        b.data = api::zeros(b.size)?;
    }
    c.epoch = 0;
    Some(c)
}

// ---------------------------------------------------------------------------------------
// Broker side.

#[derive(Default)]
struct Owner {
    ctxs: HashMap<u32, Ctx>,
    /// `PART`s received for the next message.
    partial: Vec<u8>,
    /// The long answer being fetched (`MORE`).
    long: Vec<u8>,
}

static OWNERS: Mutex<Option<HashMap<u32, Arc<Mutex<Owner>>>>> = Mutex::new(None);

/// The slot key of content process `pid` in out.rs and compose.rs (arena slots are small).
pub fn owner(pid: u32) -> usize {
    1 << 40 | pid as usize
}

/// Whether a slot key is a content process's.
pub fn is_owner(slot: usize) -> bool {
    slot >= 1 << 40
}

/// Payload bytes a content process may have waiting; its pipe is not read past that.
const MAX_WAITING: usize = 512 << 20;

/// The thread that runs one content process's WebGL. Compiling a shader takes 100-300 ms: the
/// pipe reader has the page's other calls to answer meanwhile (storage, media, scenes).
pub struct Worker {
    tx: Sender<(u16, u32, Vec<u8>, Reply)>,
    waiting: Arc<AtomicUsize>,
    /// `CLOSE`s queued: what is before them is for a page that is gone.
    closing: Arc<AtomicUsize>,
    ring: Arc<OnceLock<Section>>,
}

/// Sends the answer; not called when none was asked for.
type Reply = Option<Box<dyn FnOnce(Option<Vec<u8>>) + Send>>;

impl Worker {
    pub fn new(pid: u32) -> Worker {
        let (tx, rx) = std::sync::mpsc::channel::<(u16, u32, Vec<u8>, Reply)>();
        let (waiting, closing) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let ring: Arc<OnceLock<Section>> = Arc::default();
        let (w, c, mem) = (waiting.clone(), closing.clone(), ring.clone());
        std::thread::spawn(move || {
            for (op, ctx, data, reply) in rx {
                let n = data.len();
                if op == CLOSE {
                    c.fetch_sub(1, Relaxed);
                }
                let answer = match (op, mem.get()) {
                    (RELEASE, Some(s)) => {
                        // SAFETY: as in `Ring::done`.
                        In(&data).u64().inspect(|n| unsafe { &*(s.ptr as *const AtomicU64) }.store(*n, Release));
                        None
                    }
                    _ if op != CLOSE && c.load(Relaxed) > 0 => None,
                    (_, s) => serve(pid, s, op, ctx, data),
                };
                w.fetch_sub(n, Relaxed);
                if let Some(reply) = reply {
                    reply(answer);
                }
            }
            gone(pid);
        });
        Worker { tx, waiting, closing, ring }
    }

    /// Queue one message; blocks while the process has too much waiting. `share` gives the
    /// process a section: its token there.
    pub fn send(&self, share: impl Fn(&Section) -> Option<u64>, op: u16, ctx: u32, data: Vec<u8>, reply: Reply) {
        if op == SHARE {
            // Once per process: what is mapped stays mapped while calls may name it.
            let token = self.ring.get().is_none().then(|| Section::create(RING).ok()).flatten().and_then(|s| {
                let t = share(&s)?;
                self.ring.set(s).ok().map(|_| t)
            });
            let mut answer = token.unwrap_or(0).to_le_bytes().to_vec();
            answer.push(0); // `send`: not a long answer
            if let Some(reply) = reply {
                reply(Some(answer));
            }
            return;
        }
        while self.waiting.load(Relaxed) > MAX_WAITING {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.waiting.fetch_add(data.len(), Relaxed);
        if op == CLOSE {
            self.closing.fetch_add(1, Relaxed);
        }
        let _ = self.tx.send((op, ctx, data, reply));
    }
}

impl Drop for Worker {
    /// The process ended: nothing queued matters; the thread frees its contexts.
    fn drop(&mut self) {
        self.closing.fetch_add(1, Relaxed);
    }
}

/// One message of content process `pid`, on its worker. Some for the ops that answer.
fn serve(pid: u32, ring: Option<&Section>, op: u16, ctx: u32, data: Vec<u8>) -> Option<Vec<u8>> {
    let o = lock(&OWNERS).get_or_insert_with(Default::default).entry(pid).or_default().clone();
    let mut o = lock(&o);
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(pid, ring, &mut o, op, ctx, data)));
    let mut answer = done.unwrap_or_else(|_| {
        log::error!(target: "gpu", "webgl call of content process {pid} panicked; its contexts are dropped");
        *o = Owner::default();
        out::drop_slot(owner(pid));
        None
    });
    if op != MORE && answer.as_ref().is_some_and(|a| a.len() > CHUNK) {
        o.long = answer.take().unwrap_or_default();
        let mut head = (o.long.len() as u64).to_le_bytes().to_vec();
        head.push(1);
        return Some(head);
    }
    if let Some(a) = &mut answer {
        a.push(0);
    }
    answer
}

fn run(pid: u32, ring: Option<&Section>, o: &mut Owner, op: u16, ctx: u32, mut data: Vec<u8>) -> Option<Vec<u8>> {
    let slot = owner(pid);
    if op == PART {
        if o.partial.len() + data.len() <= MAX_PAYLOAD {
            o.partial.append(&mut data);
        }
        return None;
    }
    if !o.partial.is_empty() {
        o.partial.append(&mut data);
        data = std::mem::take(&mut o.partial);
    }
    match op {
        MORE => {
            let at = usize::try_from(In(&data).u64()?).ok()?;
            let end = o.long.len().min(at.checked_add(CHUNK)?);
            let part = o.long.get(at..end)?.to_vec();
            if end == o.long.len() {
                o.long = Vec::new();
            }
            return Some(part);
        }
        ADAPTER => {
            // Nothing in it: no adapter.
            return Some(super::super::device::adapter_desc().map_or(Vec::new(), |(v, r)| format!("{v}\0{r}").into_bytes()));
        }
        CLOSE => {
            o.ctxs.clear();
            out::drop_slot(slot);
            compose::drop_slot(slot);
            return None;
        }
        OPEN => {
            if o.ctxs.len() < MAX_CONTEXTS || o.ctxs.contains_key(&ctx) {
                o.ctxs.insert(ctx, decode_state(&data)?);
            }
            return None;
        }
        _ => {}
    }
    let c = o.ctxs.get_mut(&ctx)?;
    match op {
        CALLS => {
            let mut i = In(&data);
            while !i.0.is_empty() {
                let (f, args) = decode_call(&mut i, ring)?;
                // No element of the page is reachable here (api_tex.rs refuses a null root).
                api::call(std::ptr::null_mut(), slot, ctx, c, f, &args);
            }
            None
        }
        ASK => {
            let (f, mut args) = decode_call(&mut In(&data), ring)?;
            // readPixels writes into its argument: one that came by pipe goes back.
            let mut own = Vec::new();
            if let Some(Arg::Bytes(b)) = args.get_mut(6) {
                if let Bytes::Own(v) = b {
                    own = std::mem::take(v);
                    *b = Bytes::Raw(own.as_mut_ptr(), own.len());
                }
            }
            Some(encode_ret(match api::call(std::ptr::null_mut(), slot, ctx, c, f, &args) {
                Ret::Bool(true) if !own.is_empty() => Ret::Bytes(own),
                r => r,
            }))
        }
        PRESENT => {
            if let Some((w, h, px)) = out::present_gpu(slot, ctx, c, 0) {
                compose::present_pixels(slot, c.node, w, h, px); // no GPU renderer
            }
            None
        }
        SNAPSHOT => out::snapshot(slot, ctx, c).map(image),
        FRAME => out::presented(slot, ctx, c).map(image),
        FREEZE => {
            out::read_back(slot, ctx, c);
            let mut b = Vec::new();
            put(&mut b, &c.saved_default);
            for (id, t) in c.texs.iter().filter(|t| !t.1.saved.is_empty()) {
                b.extend_from_slice(&id.to_le_bytes());
                put(&mut b, &t.saved);
            }
            for (id, x) in c.bufs.iter().filter(|x| x.1.size > 0) {
                b.extend_from_slice(&id.to_le_bytes());
                put(&mut b, &x.data);
            }
            o.ctxs.remove(&ctx);
            Some(b)
        }
        _ => None,
    }
}

fn image((w, h, px): (u32, u32, Vec<u8>)) -> Vec<u8> {
    [&w.to_le_bytes()[..], &h.to_le_bytes(), &px].concat()
}

/// Content process `pid` is gone.
fn gone(pid: u32) {
    if let Some(all) = lock(&OWNERS).as_mut() {
        all.remove(&pid);
    }
    out::drop_slot(owner(pid));
    compose::drop_slot(owner(pid));
    compose::retire(owner(pid), true);
}

/// serde for maps with tuple keys (JSON has only string keys): a list of pairs.
pub mod pairs {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::HashMap;
    use std::hash::Hash;

    pub fn serialize<K: Serialize, V: Serialize, S: Serializer>(m: &HashMap<K, V>, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(m.iter())
    }

    pub fn deserialize<'de, K: Deserialize<'de> + Eq + Hash, V: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<HashMap<K, V>, D::Error> {
        Ok(Vec::<(K, V)>::deserialize(d)?.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Ctx {
        let attrs = super::super::Attrs { alpha: true, depth: true, stencil: false, antialias: true, premultiplied: true, preserve: false };
        Ctx::new(true, 7, attrs, (4, 4))
    }

    fn f(name: &str) -> usize {
        api::NAMES.iter().position(|n| *n == name).unwrap()
    }

    /// Calls queued on one side build the same objects on the other; the state survives the wire.
    #[test]
    fn replay_and_state() {
        let calls = [
            (f("createBuffer"), vec![]),
            (f("bindBuffer"), vec![Arg::Num(ARRAY_BUFFER as f64), Arg::Num(1.0)]),
            (f("bufferData"), vec![Arg::Num(ARRAY_BUFFER as f64), Arg::Bytes(vec![1, 2, 3, 4].into()), Arg::Num(4.0), Arg::Num(STATIC_DRAW as f64)]),
            (f("createTexture"), vec![]),
            (f("bindTexture"), vec![Arg::Num(TEXTURE_2D as f64), Arg::Num(2.0)]),
            (f("enable"), vec![Arg::Num(BLEND as f64)]),
        ];
        let mut wire = Vec::new();
        calls.iter().for_each(|(f, a)| encode_call(&mut wire, *f, a));
        let mut c = ctx();
        let mut i = In(&wire);
        while !i.0.is_empty() {
            let (f, a) = decode_call(&mut i, None).unwrap();
            api::call(std::ptr::null_mut(), 0, 1, &mut c, f, &a);
        }
        assert_eq!((c.err, c.bufs[&1].data.as_slice(), c.units[0][0]), (NO_ERROR, &[1u8, 2, 3, 4][..], 2));
        c.texs.get_mut(&2).unwrap().images.insert((0, 1), super::super::Image { w: 2, h: 2, d: 1, internal: RGBA8 });
        c.texs.get_mut(&2).unwrap().saved = vec![9; 5];
        let b = encode_state(&c);
        let d = decode_state(&b).unwrap();
        assert_eq!((d.bufs[&1].data.clone(), d.texs[&2].saved.clone(), d.texs[&2].images[&(0, 1)].w), (vec![1, 2, 3, 4], vec![9; 5], 2));
        assert_eq!((d.raster.caps, d.array_buffer, d.node), (c.raster.caps, 1, 7));
        // Truncations and garbage are refused, never a panic.
        for k in 0..b.len() {
            decode_state(&b[..k]);
        }
        for k in 0..wire.len() {
            let mut i = In(&wire[..k]);
            while !i.0.is_empty() && decode_call(&mut i, None).is_some() {}
        }
        assert!(decode_state(&[0xff; 64]).is_none());
    }

    /// Payloads in shared memory: never over live ones, back at the start once all are done
    /// with, and a call that names bytes outside the section is refused.
    #[test]
    fn ring() {
        let mut r = Ring { sec: Section::create(HEAD + 1024).unwrap(), at: 0, made: 0, told: 0, stuck: false };
        let release = |r: &Ring, n: u64| unsafe { &*(r.sec.ptr as *const AtomicU64) }.store(n, Release);
        assert_eq!((r.take(500), r.take(300)), (Some(HEAD), Some(HEAD + 512)));
        assert_eq!(r.take(400), None); // 192 left at the end, 832 live
        release(&r, 512);
        assert_eq!(r.take(400), Some(HEAD)); // around the end: 0..448, live 512..832
        assert_eq!(r.take(100), None); // 448..512 is all there is
        assert_eq!(r.take(64), Some(HEAD + 448));
        release(&r, r.made);
        assert_eq!(r.take(1024), Some(HEAD));
        let call = |at: u64, n: u64| [&[1u8, 0, 1, 4][..], &at.to_le_bytes(), &n.to_le_bytes()].concat();
        let ok = |at, n| decode_call(&mut In(&call(at, n)), Some(&r.sec)).is_some();
        assert!(ok(64, 1024) && !ok(64, 1025) && !ok(0, 8) && !ok(u64::MAX, 8) && !ok(64, u64::MAX));
        assert!(decode_call(&mut In(&call(64, 8)), None).is_none());
    }

    #[test]
    fn answers() {
        assert!(matches!(decode_ret(&encode_ret(Ret::Num(5.0))), Some(Ret::Num(5.0))));
        assert!(matches!(decode_ret(&encode_ret(Ret::Bytes(vec![1, 2]))), Some(Ret::Bytes(b)) if b == [1, 2]));
        assert!(decode_ret(&[]).is_none());
    }
}
