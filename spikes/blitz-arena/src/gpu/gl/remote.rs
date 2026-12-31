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

use super::super::{compose, readback};
use super::api::{self, F};
use super::k::*;
use super::{out, Ctx};
use crate::arena;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use super::super::table::lock;

/// Largest payload of one message (a pipe frame holds 40 MiB); longer ones go in `PART`s.
const CHUNK: usize = 16 << 20;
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
const PRESENT: u16 = 4;
/// The drawing buffer's pixels (canvas reads by page code).
const SNAPSHOT: u16 = 5;
/// The frame presented last.
const FRAME: u16 = 6;
/// Textures and default framebuffer, for the snapshot of the tab.
const FREEZE: u16 = 7;
/// Drop every context of the process.
const CLOSE: u16 = 8;
const ADAPTER: u16 = 9;
/// The rest of a long answer, from an offset.
const MORE: u16 = 10;

// ---------------------------------------------------------------------------------------
// Content side.

/// Send (op, context, payload) to the broker; with `reply`, wait for the answer.
pub type Remote = Box<dyn Fn(u16, u32, Vec<u8>, bool) -> Option<Vec<u8>> + Send + Sync>;
static REMOTE: OnceLock<Remote> = OnceLock::new();
/// Calls not sent yet, of one context.
static PENDING: Mutex<(u32, Vec<u8>)> = Mutex::new((0, Vec::new()));

/// This process's WebGL runs in its broker (ipc/services.rs, before any page).
pub fn set_remote(f: Remote) {
    let _ = REMOTE.set(f);
}

pub fn on() -> bool {
    REMOTE.get().is_some()
}

/// Outside arenas: payloads go in pieces, long answers come back in pieces.
fn send(op: u16, ctx: u32, mut data: Vec<u8>, reply: bool) -> Option<Vec<u8>> {
    let f = REMOTE.get()?;
    while data.len() > CHUNK {
        let rest = data.split_off(CHUNK);
        f(PART, ctx, std::mem::replace(&mut data, rest), false);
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
    let (ctx, calls) = std::mem::take(&mut *lock(&PENDING));
    if !calls.is_empty() {
        send(CALLS, ctx, calls, false);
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
            Arg::Bytes(b) => (3, b.as_slice()),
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
        let full = {
            let mut p = lock(&PENDING);
            p.0 = ctx;
            encode_call(&mut p.1, f, args);
            p.1.len() > QUEUE
        };
        if full {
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
}

/// Answered from the state alone, changing nothing but the error flag.
fn is_query(f: F) -> bool {
    let n = api::NAMES[f as usize];
    match f {
        F::getError | F::getExtension => false,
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
        F::readPixels | F::finish => answer(args),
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
            args[10] = Arg::Bytes(px.data().to_vec());
            queue(ctx, f, &args);
            api::call(p, slot, ctx, c, f, &args)
        }
        _ => {
            queue(ctx, f, args);
            api::call(p, slot, ctx, c, f, args)
        }
    }
}

/// Present: the broker composites its texture where the page's scene names the canvas.
pub fn present(p: *mut Root, slot: usize, ctx: u32, c: &mut Ctx, px: &mut HashMap<u64, Arc<Vec<u8>>>) {
    attach(ctx, c);
    arena::outside(|| {
        flush();
        send(PRESENT, ctx, Vec::new(), false);
    });
    let (w, h) = (c.size.0.max(1), c.size.1.max(1));
    let blob = out::canvas_blob(px, c.node, w, h);
    let (node, id) = (c.node, blob.id());
    arena::outside(|| compose::stand_in(slot, node, w, h, id));
    super::super::set_image(p, node, w, h, blob);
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

/// Bring textures and default framebuffer back into the arena; the broker forgets them.
pub fn freeze(ctx: u32, c: &mut Ctx) {
    ask(FREEZE, ctx, &[], |b| {
        let mut i = In(b);
        c.saved_default = i.bytes()?.to_vec();
        while !i.0.is_empty() {
            let (id, data) = (i.u32()?, i.bytes()?);
            if let Some(t) = c.texs.get_mut(&id) {
                t.saved = data.to_vec();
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

fn decode_call(i: &mut In) -> Option<(usize, Vec<Arg>)> {
    let f = i.u16()? as usize;
    let n = i.u8()?;
    let args = (0..n)
        .map(|_| {
            Some(match i.u8()? {
                0 => Arg::None,
                1 => Arg::Num(i.f64()?),
                2 => Arg::Str(std::str::from_utf8(i.bytes()?).ok()?.to_string()),
                3 => Arg::Bytes(i.bytes()?.to_vec()),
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
        // The calls asked for (getError, readPixels, finish) return nothing else.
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

/// One message of content process `pid`, on its pipe reader. Some for the ops that answer.
pub fn serve(pid: u32, op: u16, ctx: u32, data: Vec<u8>) -> Option<Vec<u8>> {
    let o = lock(&OWNERS).get_or_insert_with(Default::default).entry(pid).or_default().clone();
    let mut o = lock(&o);
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(pid, &mut o, op, ctx, data)));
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

fn run(pid: u32, o: &mut Owner, op: u16, ctx: u32, mut data: Vec<u8>) -> Option<Vec<u8>> {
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
                let (f, args) = decode_call(&mut i)?;
                // No element of the page is reachable here (api_tex.rs refuses a null root).
                api::call(std::ptr::null_mut(), slot, ctx, c, f, &args);
            }
            None
        }
        ASK => {
            let (f, args) = decode_call(&mut In(&data))?;
            Some(encode_ret(api::call(std::ptr::null_mut(), slot, ctx, c, f, &args)))
        }
        PRESENT => {
            if let Some((w, h, px)) = out::present_gpu(slot, ctx, c, 0) {
                compose::present_pixels(slot, c.node, w, h, px); // no GPU renderer
            }
            None
        }
        SNAPSHOT => out::snapshot(slot, ctx, c).map(image),
        FRAME => {
            let node = c.node;
            out::with(slot, ctx, c, |o, _| compose::frame(slot, node, |t| readback::read_texture_rgba(&o.dev, t)))?.map(image)
        }
        FREEZE => {
            out::read_back(slot, ctx, c);
            let mut b = Vec::new();
            put(&mut b, &c.saved_default);
            for (id, t) in c.texs.iter().filter(|t| !t.1.saved.is_empty()) {
                b.extend_from_slice(&id.to_le_bytes());
                put(&mut b, &t.saved);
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
pub fn gone(pid: u32) {
    if let Some(all) = lock(&OWNERS).as_mut() {
        all.remove(&pid);
    }
    out::drop_slot(owner(pid));
    compose::drop_slot(owner(pid));
    compose::retire(owner(pid));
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
            (f("bufferData"), vec![Arg::Num(ARRAY_BUFFER as f64), Arg::Bytes(vec![1, 2, 3, 4]), Arg::Num(4.0), Arg::Num(STATIC_DRAW as f64)]),
            (f("createTexture"), vec![]),
            (f("bindTexture"), vec![Arg::Num(TEXTURE_2D as f64), Arg::Num(2.0)]),
            (f("enable"), vec![Arg::Num(BLEND as f64)]),
        ];
        let mut wire = Vec::new();
        calls.iter().for_each(|(f, a)| encode_call(&mut wire, *f, a));
        let mut c = ctx();
        let mut i = In(&wire);
        while !i.0.is_empty() {
            let (f, a) = decode_call(&mut i).unwrap();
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
            while !i.0.is_empty() && decode_call(&mut i).is_some() {}
        }
        assert!(decode_state(&[0xff; 64]).is_none());
    }

    #[test]
    fn answers() {
        assert!(matches!(decode_ret(&encode_ret(Ret::Num(5.0))), Some(Ret::Num(5.0))));
        assert!(matches!(decode_ret(&encode_ret(Ret::Bytes(vec![1, 2]))), Some(Ret::Bytes(b)) if b == [1, 2]));
        assert!(decode_ret(&[]).is_none());
    }
}
