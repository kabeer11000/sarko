//! Native image decoding (Windows Imaging Component; off Windows dav1d and jxl-oxide, see
//! `wic` below) for formats the `image` crate's pure-Rust set lacks: AVIF and HEIF (ISO-BMFF `ftyp` boxes; AVIF needs the AV1 Video Extension that
//! Windows 11 ships) and JPEG XL. vendor/blitz-dom calls `decode` (SARKO_IMAGE_DECODER) when its
//! own decoders fail; common formats (JPEG, PNG, GIF, WebP) stay on the pure-Rust path.
//!
//! Hibernation: COM objects are created and released within one call, outside every arena; the
//! pixels are copied into the caller's allocation context (the tab arena while Blitz handles a
//! response) so nothing in the arena points at system memory.
//! ponytail: a WIC factory per decode (well under the decode cost of an AVIF image); cache one
//! per thread outside arenas if image-heavy pages show it in profiles.

use crate::arena;
#[cfg(windows)]
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICImagingFactory, IWICPalette, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
#[cfg(windows)]
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

/// Register the decoder and the decoded-image cache with blitz-dom (once, at start-up,
/// outside arenas).
pub fn install() {
    let _ = blitz_dom::SARKO_IMAGE_DECODER.set(decode);
    let _ = blitz_dom::SARKO_IMAGE_CACHE.set((cache_get, cache_put));
    if std::env::var("SARKO_LAZY_IMAGES").as_deref() != Ok("0") {
        let _ = blitz_dom::SARKO_IMAGE_PIXELS.set(pixels); // SARKO_LAZY_IMAGES=0: decode at arrival (A/B)
        let _ = blitz_dom::SARKO_IMAGE_PRIME.set(prime);
        if std::env::var("SARKO_IMAGE_SIZE").as_deref() != Ok("0") {
            let _ = blitz_dom::SARKO_IMAGE_SIZE.set(size); // SARKO_IMAGE_SIZE=0: native formats decode at arrival (A/B)
        }
        set_sync(std::env::var("SARKO_SYNC_DECODE").as_deref() == Ok("1"));
        arena::outside(start_workers);
    }
}

/// Pixels of images documents keep encoded (blitz_dom::SARKO_IMAGE_PIXELS), by (content key,
/// mip level), decoded when painted, at the mip level the draw needs. Outside every arena: a
/// document holds only the encoded bytes, so snapshots carry no pixels and a revived tab
/// decodes again on first paint. Entries not asked for in PIXELS_IDLE go (`sweep`: images
/// scrolled far away, hidden tabs; retained layers keep their rendered textures), and the
/// total stays under PIXELS_MAX, least recently drawn first.
const PIXELS_MAX: usize = 256 << 20;
const PIXELS_IDLE: std::time::Duration = std::time::Duration::from_secs(5);

type Px = (vello::peniko::Blob<u8>, u32, u32, bool);

struct Pixels {
    map: std::collections::BTreeMap<(u64, u32), (Px, std::time::Instant)>,
    bytes: usize,
    decodes: u64,
    decode_us: u64,
}

static PIXELS: std::sync::Mutex<Pixels> = std::sync::Mutex::new(Pixels { map: std::collections::BTreeMap::new(), bytes: 0, decodes: 0, decode_us: 0 });

fn pixels(bytes: &[u8], key: u64, w: u32, h: u32, level: u32) -> Option<Px> {
    arena::outside(|| {
        if let Some((px, used)) = PIXELS.lock().ok()?.map.get_mut(&(key, level)) {
            *used = std::time::Instant::now();
            return Some(px.clone());
        }
        // Small images in a common format decode right here while the frame's budget lasts
        // (no pop-in); the rest is queued for the workers (paint order: visible images
        // first), draws nothing this frame, and `take_landed` repaints when it is ready.
        let est = (w as u64 * h as u64) / EST_PX_PER_US;
        if SYNC.load(Relaxed) || (fast_format(bytes) && SPENT_US.load(Relaxed) + est <= FRAME_BUDGET_US) {
            let t = std::time::Instant::now();
            let px = fill(bytes, key, w, h, level);
            SPENT_US.fetch_add(t.elapsed().as_micros() as u64, Relaxed);
            return px;
        }
        queue(bytes, key, w, h, level, true);
        None
    })
}

/// Decode time a frame may spend in paint calls (`pixels`); the rest goes to the workers.
const FRAME_BUDGET_US: u64 = 4000;
/// Conservative decode rate for the budget estimate (PNG/JPEG/WebP through the image crate).
const EST_PX_PER_US: u64 = 50;
static SPENT_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A new frame starts: its paint calls get the full decode budget again.
pub fn begin_frame() {
    SPENT_US.store(0, Relaxed);
}

/// PNG, JPEG, GIF or WebP: the image crate's fast decoders (AVIF/HEIF/JXL go through the
/// native decoder: 10-300 ms per image through WIC, never in a paint call).
fn fast_format(b: &[u8]) -> bool {
    b.starts_with(&[0x89, b'P', b'N', b'G']) || b.starts_with(&[0xff, 0xd8]) || b.starts_with(b"GIF8") || (b.len() > 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP")
}

/// Queue a decode for the workers; `now`: needed by a paint (ahead of prefetches).
fn queue(bytes: &[u8], key: u64, w: u32, h: u32, level: u32, now: bool) {
    let Ok(mut q) = QUEUE.lock() else { return };
    if q.queued.insert((key, level)) {
        let job = Job { bytes: bytes.to_vec(), key, w, h, level };
        if now { q.jobs.push_back(job) } else { q.ahead.push_back(job) }
        WORK.notify_one();
    }
}

/// Prefetch band: queue decodes of the <img> and CSS background pixels that lie within one viewport above or
/// below the visible part (`top`..`bottom`, CSS px of the document), at the level a draw at
/// their laid-out size would ask for, so scrolling normally finds them ready. Walks the
/// document, so the caller throttles it (`prefetch_due`). Reads the document only, outside
/// every arena (the job copies go to the system heap).
pub fn prefetch(doc: &blitz_dom::BaseDocument, top: f32, bottom: f32, scale: f64) {
    if SYNC.load(Relaxed) {
        return;
    }
    arena::outside(|| {
        let band = bottom - top;
        let (lo, hi) = (top - band, bottom + band);
        let mut stack = vec![doc.root_node().id];
        while let Some(n) = stack.pop() {
            let Some(node) = doc.get_node(n) else { continue };
            stack.extend(node.children.iter().copied());
            let Some(el) = node.element_data() else { continue };
            let img = el.raster_image_data();
            let bgs = el.background_images.iter().flatten().filter_map(|b| match &b.image {
                blitz_dom::node::ImageData::Raster(r) => r.encoded.as_ref().map(|e| (e, r.width, r.height)),
                _ => None,
            });
            if img.is_none_or(|i| i.encoded.is_none()) && el.background_images.is_empty() {
                continue;
            }
            let size = node.final_layout().size;
            let y = node.absolute_position(0.0, 0.0).y;
            if size.height <= 0.0 || y + size.height < lo || y > hi {
                continue;
            }
            // CSS backgrounds are painted from natural-size pixels (blitz-paint background.rs).
            for ((bytes, key), w, h) in bgs {
                if !PIXELS.lock().is_ok_and(|c| c.map.contains_key(&(*key, 0))) {
                    queue(bytes.data(), *key, w, h, 0, false);
                }
            }
            let Some(img) = img else { continue };
            let Some((bytes, key)) = &img.encoded else { continue };
            let s = ((size.width / img.width.max(1) as f32).max(size.height / img.height.max(1) as f32)) as f64 * scale;
            let level = if s > 0.0 && s <= 0.5 && img.width >= 2 && img.height >= 2 { ((1.0 / s).log2().floor() as u32).min(12) } else { 0 };
            if PIXELS.lock().is_ok_and(|c| c.map.contains_key(&(*key, level))) {
                continue;
            }
            queue(bytes.data(), *key, img.width, img.height, level, false);
        }
    })
}

/// Throttle for `prefetch`: true when document `doc` (an address, compared only) is new, the
/// view scrolled a quarter viewport since the last walk, or 250 ms passed. `quiet`: this frame
/// only moved an animation, so time alone is no reason once a walk has followed the last other
/// frame (Wikipedia's pulsating dot walked the page four times a second).
pub fn prefetch_due(doc: usize, scroll: f32, view: f32, quiet: bool) -> bool {
    static LAST: std::sync::Mutex<(usize, f32, Option<std::time::Instant>)> = std::sync::Mutex::new((0, 0.0, None));
    static OWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !quiet {
        OWED.store(true, Relaxed);
    }
    let Ok(mut l) = LAST.lock() else { return false };
    let due = l.0 != doc || (scroll - l.1).abs() >= view / 4.0 || (OWED.load(Relaxed) && l.2.is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(250)));
    if due {
        OWED.store(false, Relaxed);
        *l = (doc, scroll, Some(std::time::Instant::now()));
    }
    due
}

/// Decode (or halve, or reuse) the pixels of (key, level) into PIXELS. Outside every arena.
fn fill(bytes: &[u8], key: u64, w: u32, h: u32, level: u32) -> Option<Px> {
    {
        let now = std::time::Instant::now();
        // A smaller level halves the full-size pixels if they are here; else decode (without
        // the lock held: another thread may paint meanwhile), with the image crate or, for
        // formats it lacks, the native decoder (`decode`).
        let mut reused = false;
        let full = (level > 0).then(|| PIXELS.lock().ok().and_then(|c| c.map.get(&(key, 0)).map(|e| e.0.clone()))).flatten();
        let (blob, nw, nh) = match full {
            Some((b, nw, nh, _)) => (b, nw, nh),
            // Natively decoded pixels the process-wide `DECODED` cache still holds (no idle
            // sweep, shared without a copy): AVIF through WIC costs 10-300 ms per image, so a
            // tab woken after a few seconds would decode its thumbnails again in its first
            // frame (YouTube: 534 of 578 ms, tasks/revive-quality.md).
            None => match decoded_get(bytes) {
                Some((nw, nh, px)) => {
                    reused = true;
                    (vello::peniko::Blob::new(px), nw, nh)
                }
                None => {
                    let (nw, nh, raw) = match blitz_dom::sarko_decode_oriented(bytes) {
                        Ok(img) => {
                            let img = img.into_rgba8();
                            let (nw, nh) = img.dimensions();
                            (nw, nh, img.into_raw())
                        }
                        Err(_) => decode_put(bytes)?,
                    };
                    (vello::peniko::Blob::from(raw), nw, nh)
                }
            },
        };
        if (nw, nh) != (w, h) {
            return None; // the header lied: draw nothing rather than at the wrong size
        }
        let mut data = vello::peniko::ImageData { data: blob, format: vello::peniko::ImageFormat::Rgba8, alpha_type: vello::peniko::ImageAlphaType::Alpha, width: nw, height: nh };
        // The renderer's own mip chain (render_mirror.rs): the same pixels it would sample.
        for _ in 0..level {
            if data.width < 2 && data.height < 2 {
                break;
            }
            data = crate::render_mirror::half(&data);
        }
        let px: Px = (data.data, data.width, data.height, data.alpha_type == vello::peniko::ImageAlphaType::AlphaPremultiplied);
        let mut c = PIXELS.lock().ok()?;
        if !reused {
            c.decodes += 1;
            c.decode_us += now.elapsed().as_micros() as u64;
        }
        let len = px.0.data().len();
        if let Some(((old, ..), _)) = c.map.insert((key, level), (px.clone(), now)) {
            c.bytes -= old.data().len();
        }
        c.bytes += len;
        while c.bytes > PIXELS_MAX {
            // ponytail: O(n) scan for the least recently drawn; a few hundred entries at most.
            let Some(k) = c.map.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| *k) else { break };
            if let Some(((b, ..), _)) = c.map.remove(&k) {
                c.bytes -= b.data().len();
            }
        }
        Some(px)
    }
}

// --- Decode workers -------------------------------------------------------------------------
// Decodes run on a few worker threads started by `install` (outside every arena: their
// allocations are system heap, invariant 4) so a frame never waits for one: on a tab woken in
// a fresh process every visible image is a miss (YouTube 135-240 ms of AVIF decodes,
// tasks/revive-quality.md). Test and benchmark modes (SARKO_SYNC_DECODE=1, set by the browser
// for --selftest / --probe) decode in the paint call instead, so pixel comparisons stay exact.

struct Job {
    bytes: Vec<u8>,
    key: u64,
    w: u32,
    h: u32,
    level: u32,
}

struct Queue {
    /// Decodes a paint is waiting for.
    jobs: std::collections::VecDeque<Job>,
    /// Prefetches (`prefetch`), run when no paint waits.
    ahead: std::collections::VecDeque<Job>,
    /// Queued, running, or failed (a file that does not decode is not retried every frame).
    queued: std::collections::BTreeSet<(u64, u32)>,
    running: usize,
}

static QUEUE: std::sync::Mutex<Queue> = std::sync::Mutex::new(Queue { jobs: std::collections::VecDeque::new(), ahead: std::collections::VecDeque::new(), queued: std::collections::BTreeSet::new(), running: 0 });
static WORK: std::sync::Condvar = std::sync::Condvar::new();
static LANDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SYNC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
use std::sync::atomic::Ordering::Relaxed;

/// Decode in the paint call (true) or on the workers (false, the default for windows).
pub fn set_sync(on: bool) {
    SYNC.store(on, Relaxed);
}

/// Run `read` with images decoded where they are asked for, for callers with no later repaint
/// to pick up what the workers land: a screenshot, `drawImage`, a texture upload.
pub fn decoding_now<T>(read: impl FnOnce() -> T) -> T {
    let was = SYNC.swap(true, Relaxed);
    let out = read();
    SYNC.store(was, Relaxed);
    out
}

/// True once since decodes finished: the caller repaints (engine tick).
pub fn take_landed() -> bool {
    LANDED.swap(false, Relaxed)
}

/// Drop every cached pixel (tests: the next paint misses).
pub fn clear_pixels() {
    if let Ok(mut c) = PIXELS.lock() {
        arena::outside(|| c.map.clear());
        c.bytes = 0;
    }
}

/// Decodes queued or running.
pub fn pending() -> usize {
    QUEUE.lock().map_or(0, |q| q.jobs.len() + q.ahead.len() + q.running)
}

fn worker() {
    loop {
        let job = {
            let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(j) = q.jobs.pop_front().or_else(|| q.ahead.pop_front()) {
                    q.running += 1;
                    break j;
                }
                q = WORK.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let ok = fill(&job.bytes, job.key, job.w, job.h, job.level).is_some();
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        q.running -= 1;
        if ok {
            q.queued.remove(&(job.key, job.level));
            LANDED.store(true, Relaxed);
        }
    }
}

fn start_workers() {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, Relaxed) {
        return;
    }
    let n = std::thread::available_parallelism().map_or(2, |n| (n.get() / 4).clamp(1, 4));
    for i in 0..n {
        let _ = std::thread::Builder::new().name(format!("image-decode-{i}")).spawn(worker);
    }
}

/// Pixels decoded at arrival (blitz_dom::SARKO_IMAGE_PRIME), as level 0.
fn prime(key: u64, w: u32, h: u32, rgba: &[u8]) {
    arena::outside(|| {
        let px: Px = (vello::peniko::Blob::from(rgba.to_vec()), w, h, false);
        let Ok(mut c) = PIXELS.lock() else { return };
        if let Some(((old, ..), _)) = c.map.insert((key, 0), (px, std::time::Instant::now())) {
            c.bytes -= old.data().len();
        }
        c.bytes += rgba.len();
    })
}

/// Drop pixels not drawn for PIXELS_IDLE (called every engine tick).
pub fn sweep() {
    arena::outside(|| {
        let Ok(mut c) = PIXELS.lock() else { return };
        let now = std::time::Instant::now();
        let mut freed = 0;
        c.map.retain(|_, ((b, ..), t)| {
            let keep = now.duration_since(*t) < PIXELS_IDLE;
            if !keep {
                freed += b.data().len();
            }
            keep
        });
        c.bytes -= freed;
    })
}

/// (decodes so far, their total ms, live entries, live bytes) of the lazy pixel cache.
pub fn pixel_stats() -> (u64, f64, usize, usize) {
    PIXELS.lock().map_or((0, 0.0, 0, 0), |c| (c.decodes, c.decode_us as f64 / 1000.0, c.map.len(), c.bytes))
}

/// Decoded images by (length, hash) of their encoded bytes, shared by all tabs and kept across
/// reloads, least recently used out past `DECODED_MAX` bytes of pixels. Process memory outside
/// every arena; arenas only ever hold copies (invariant 4: nothing to rebuild after a revive).
const DECODED_MAX: usize = 32 << 20;
const DECODED_ENTRY: usize = 8 << 20;

struct Decoded {
    map: std::collections::BTreeMap<(usize, u64), (u32, u32, std::sync::Arc<Vec<u8>>, u64)>,
    bytes: usize,
    tick: u64,
}

static DECODED: std::sync::Mutex<Decoded> = std::sync::Mutex::new(Decoded { map: std::collections::BTreeMap::new(), bytes: 0, tick: 0 });

/// Bytes of decoded pixels in the cache (diagnostics).
pub fn cache_bytes() -> usize {
    DECODED.lock().map_or(0, |c| c.bytes)
}

fn image_key(bytes: &[u8]) -> (usize, u64) {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new(); // fixed keys
    bytes.hash(&mut h);
    (bytes.len(), h.finish())
}

/// A `DECODED` entry for `bytes` (marked used), outside every arena.
fn decoded_get(bytes: &[u8]) -> Option<(u32, u32, std::sync::Arc<Vec<u8>>)> {
    let key = image_key(bytes);
    arena::outside(|| {
        let mut c = DECODED.lock().ok()?;
        c.tick += 1;
        let tick = c.tick;
        c.map.get_mut(&key).map(|e| {
            e.3 = tick;
            (e.0, e.1, e.2.clone())
        })
    })
}

/// `decode` (native decoder) whose result also goes into `DECODED`, so it is not decoded
/// again while it stays there.
fn decode_put(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h, px) = decode(bytes)?;
    cache_put(bytes, w, h, &px);
    Some((w, h, px))
}

fn cache_get(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h, px) = decoded_get(bytes)?;
    let copy = px.to_vec(); // in the caller's context (the tab arena)
    arena::outside(|| drop(px));
    Some((w, h, copy))
}

fn cache_put(bytes: &[u8], w: u32, h: u32, px: &[u8]) {
    if px.len() > DECODED_ENTRY {
        return;
    }
    let key = image_key(bytes);
    arena::outside(|| {
        let Ok(mut c) = DECODED.lock() else { return };
        c.tick += 1;
        let tick = c.tick;
        if let Some(old) = c.map.insert(key, (w, h, std::sync::Arc::new(px.to_vec()), tick)) {
            c.bytes -= old.2.len();
        }
        c.bytes += px.len();
        while c.bytes > DECODED_MAX {
            // ponytail: O(n) scan for the oldest; a few hundred images at most.
            let Some(old) = c.map.iter().min_by_key(|(_, e)| e.3).map(|(k, _)| *k) else { break };
            if let Some(e) = c.map.remove(&old) {
                c.bytes -= e.2.len();
            }
        }
    });
}

/// Formats routed to WIC: ISO-BMFF images (AVIF, HEIF) and JPEG XL (codestream or container).
fn sniff(b: &[u8]) -> bool {
    (b.len() >= 12 && &b[4..8] == b"ftyp")
        || b.starts_with(&[0xFF, 0x0A])
        || b.starts_with(&[0, 0, 0, 0x0C, b'J', b'X', b'L', b' '])
}

/// Decode to (width, height, RGBA8, straight alpha), or None (unknown format, missing codec).
pub fn decode(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if !sniff(bytes) {
        return None;
    }
    let (w, h, px) = arena::outside(|| wic(bytes))?;
    let copy = px.to_vec(); // in the caller's context (the tab arena)
    arena::outside(|| drop(px));
    Some((w, h, copy))
}

/// Natural size of a native-format image without decoding it: the `DECODED` cache, else the
/// WIC frame header (the decode at paint time checks it against the pixels it gets).
/// ponytail: off Windows None (decoded at arrival as before); parse the AVIF `ispe` box if
/// Linux/macOS profiles show it.
fn size(bytes: &[u8]) -> Option<(u32, u32)> {
    if !sniff(bytes) {
        return None;
    }
    if let Some((w, h, px)) = decoded_get(bytes) {
        arena::outside(|| drop(px));
        return Some((w, h));
    }
    #[cfg(windows)]
    return arena::outside(|| wic_size(bytes));
    #[cfg(not(windows))]
    None
}

/// Off Windows: AVIF through the `image` crate's dav1d decoder (system libdav1d; a decoder's
/// worker threads live and die within the call, outside arenas), JPEG XL through jxl-oxide
/// (pure Rust, built without its rayon pool). HEIF (HEVC) has no decoder here, as in Firefox
/// and Chrome.
#[cfg(not(windows))]
fn wic(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let log = |what: &str, e: &dyn std::fmt::Display| {
        if std::env::var_os("SARKO_LOG_IMAGES").is_some() {
            log::info!(target: "image", "{what}: {e}");
        }
    };
    if &bytes[4..8] == b"ftyp" {
        let mut r = image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Avif);
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(256 << 20); // 64 Mpx of RGBA, as the WIC path
        r.limits(limits);
        let img = r.decode().map_err(|e| log("avif", &e)).ok()?.into_rgba8();
        return Some((img.width(), img.height(), img.into_raw()));
    }
    let img = jxl_oxide::JxlImage::builder().read(bytes).map_err(|e| log("jxl", &e)).ok()?;
    if img.width() == 0 || img.height() == 0 || (img.width() as u64) * (img.height() as u64) > 64 << 20 {
        return None;
    }
    let render = img.render_frame(0).map_err(|e| log("jxl render", &e)).ok()?;
    let mut stream = render.stream();
    let (w, h, ch) = (stream.width(), stream.height(), stream.channels() as usize);
    let mut buf = vec![0u8; w as usize * h as usize * ch];
    stream.write_to_buffer(&mut buf);
    let rgba = match ch {
        1 => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        2 => buf.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        3 => buf.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        4 => buf,
        _ => return None, // CMYK needs a colour management system (not built)
    };
    Some((w, h, rgba))
}

/// A WIC call's result; failures are logged under SARKO_LOG_IMAGES=1.
#[cfg(windows)]
fn step<T>(r: windows::core::Result<T>, what: &str) -> Option<T> {
    r.map_err(|e| {
        if std::env::var_os("SARKO_LOG_IMAGES").is_some() {
            log::info!(target: "image", "WIC {what}: {e}");
        }
    })
    .ok()
}

/// A WIC decoder over `bytes` and its first frame.
#[cfg(windows)]
unsafe fn wic_frame(bytes: &[u8]) -> Option<(IWICImagingFactory, windows::Win32::Graphics::Imaging::IWICBitmapFrameDecode)> {
    // Safety: plain COM calls on this thread; the caller drops every interface before `bytes`.
    unsafe {
        // S_FALSE / RPC_E_CHANGED_MODE (already initialised, maybe as STA) are fine: WIC works
        // in either apartment.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory = step(CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER), "factory")?;
        let stream = step(factory.CreateStream(), "stream")?;
        step(stream.InitializeFromMemory(bytes), "stream init")?;
        let decoder = step(factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand), "decoder")?;
        let frame = step(decoder.GetFrame(0), "frame")?;
        Some((factory, frame))
    }
}

/// Guard against absurd sizes from a hostile file (64 Mpx cap).
#[cfg(windows)]
fn sane(w: u32, h: u32) -> bool {
    w != 0 && h != 0 && (w as u64) * (h as u64) <= 64 << 20
}

/// Pixel bytes in one answer of the broker (a pipe frame holds 40 MiB).
const ANSWER: usize = 32 << 20;

/// Broker side of a content process's image: width and height, then with `from` the pixels from
/// that byte on, up to `ANSWER`. COM does not load under the win32k lockdown, so a content
/// process cannot decode these formats itself.
/// ponytail: the broker runs the system codec on untrusted bytes, as it does for media; the
/// upgrade is an AV1 decoder of our own inside the sandbox. An image over 8 Mpx is decoded once
/// per answer.
pub fn serve(bytes: &[u8], from: Option<usize>) -> Option<Vec<u8>> {
    if !sniff(bytes) {
        return None;
    }
    let head = |w: u32, h: u32| [w.to_le_bytes(), h.to_le_bytes()].concat();
    let Some(from) = from else { return size(bytes).map(|(w, h)| head(w, h)) };
    let (w, h, px) = wic(bytes)?;
    let mut out = head(w, h);
    out.extend_from_slice(px.get(from..px.len().min(from.saturating_add(ANSWER)))?);
    Some(out)
}

/// Content side of `serve`.
#[cfg(windows)]
fn brokered(bytes: &[u8], pixels: bool) -> Option<(u32, u32, Vec<u8>)> {
    use crate::media::{image, OP_IMAGE, OP_IMAGE_SIZE};
    let mut px = Vec::new();
    loop {
        let part = image(if pixels { OP_IMAGE } else { OP_IMAGE_SIZE }, bytes, px.len())?;
        let (head, data) = part.split_at_checked(8)?;
        let (w, h) = (u32::from_le_bytes(head[..4].try_into().ok()?), u32::from_le_bytes(head[4..].try_into().ok()?));
        px.extend_from_slice(data);
        if !pixels || px.len() >= w as usize * h as usize * 4 {
            return Some((w, h, px));
        }
        if data.is_empty() {
            return None;
        }
    }
}

#[cfg(windows)]
fn wic_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if crate::ipc::os::com_blocked() {
        return brokered(bytes, false).map(|(w, h, _)| (w, h));
    }
    // Safety: as `wic_frame`; the frame is released before returning.
    unsafe {
        let (_, frame) = wic_frame(bytes)?;
        let (mut w, mut h) = (0u32, 0u32);
        step(frame.GetSize(&mut w, &mut h), "size")?;
        sane(w, h).then_some((w, h))
    }
}

#[cfg(windows)]
fn wic(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if crate::ipc::os::com_blocked() {
        return brokered(bytes, true);
    }
    let (w, h, mut px) = wic_primary(bytes)?;
    // WIC leaves out the alpha of an AVIF: it is an image item of its own, which the same codec
    // decodes (as grey) once the file names it the primary one.
    if let Some((_, _, alpha)) = alpha_as_primary(bytes).and_then(|b| wic_primary(&b)).filter(|a| (a.0, a.1) == (w, h)) {
        for (p, a) in px.chunks_exact_mut(4).zip(alpha.chunks_exact(4)) {
            p[3] = a[0];
        }
    }
    Some((w, h, px))
}

/// The boxes of an ISO-BMFF payload: type, content, and where the content starts in `b`.
/// Stops at the first malformed one.
#[cfg(any(windows, test))]
fn boxes(b: &[u8]) -> impl Iterator<Item = (&[u8], &[u8], usize)> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let h = b.get(at..at.checked_add(8)?)?;
        let (mut len, mut head) = (u32::from_be_bytes(h[..4].try_into().ok()?) as usize, 8);
        match len {
            0 => len = b.len() - at,
            1 => (len, head) = (u64::from_be_bytes(b.get(at + 8..at + 16)?.try_into().ok()?).try_into().ok()?, 16),
            _ => {}
        }
        let (start, end) = (at + head, at.checked_add(len)?);
        let content = b.get(start..end)?;
        at = end;
        Some((&h[4..], content, start))
    })
}

/// `bytes` with the alpha image of its primary item as the primary item; None without one.
/// ponytail: `prem` (colours already multiplied by alpha) is not undone; encoders rarely write it.
#[cfg(any(windows, test))]
fn alpha_as_primary(bytes: &[u8]) -> Option<Vec<u8>> {
    const URNS: [&[u8]; 2] = [b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0", b"urn:mpeg:hevc:2015:auxid:1\0"];
    let (_, meta, meta_at) = boxes(bytes).find(|b| b.0 == b"meta")?;
    let children = meta.get(4..)?; // a full box: version and flags first
    let child = |t: &[u8]| boxes(children).find(|b| b.0 == t);
    let (_, iprp, _) = child(b"iprp")?;
    let (_, ipco, _) = boxes(iprp).find(|b| b.0 == b"ipco")?;
    if !boxes(ipco).any(|b| b.0 == b"auxC" && b.1.get(4..).is_some_and(|u| URNS.iter().any(|n| u.starts_with(n)))) {
        return None; // a depth or gain map, or nothing
    }
    // Item ids are 16 bits in version 0 of these boxes, else 32.
    let id = |b: &[u8], at: usize, wide: bool| -> Option<u32> {
        Some(if wide { u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) } else { u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?) as u32 })
    };
    let (_, pitm, pitm_at) = child(b"pitm")?;
    let pitm_wide = *pitm.first()? != 0;
    let primary = id(pitm, 4, pitm_wide)?;
    let (_, iref, _) = child(b"iref")?;
    let wide = *iref.first()? != 0;
    let size = if wide { 4 } else { 2 };
    // An `auxl` reference: from item, count, to items.
    let alpha = boxes(iref.get(4..)?).filter(|b| b.0 == b"auxl").find_map(|(_, r, _)| {
        let n = u16::from_be_bytes(r.get(size..size + 2)?.try_into().ok()?) as usize;
        (0..n).any(|i| id(r, size + 2 + i * size, wide) == Some(primary)).then(|| id(r, 0, wide)).flatten()
    })?;
    let mut out = bytes.to_vec();
    let at = meta_at + 4 + pitm_at + 4;
    match pitm_wide {
        true => out.get_mut(at..at + 4)?.copy_from_slice(&alpha.to_be_bytes()),
        false => out.get_mut(at..at + 2)?.copy_from_slice(&u16::try_from(alpha).ok()?.to_be_bytes()),
    }
    Some(out)
}

/// The primary image, without its alpha.
#[cfg(windows)]
fn wic_primary(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    // Safety: as `wic_frame`; every interface is released before returning.
    unsafe {
        let (factory, frame) = wic_frame(bytes)?;
        let conv = step(factory.CreateFormatConverter(), "converter")?;
        step(conv.Initialize(&frame, &GUID_WICPixelFormat32bppRGBA, WICBitmapDitherTypeNone, None::<&IWICPalette>, 0.0, WICBitmapPaletteTypeCustom), "convert")?;
        let (mut w, mut h) = (0u32, 0u32);
        step(conv.GetSize(&mut w, &mut h), "size")?;
        if !sane(w, h) {
            return None;
        }
        let stride = w * 4;
        let mut px = vec![0u8; (stride as usize) * (h as usize)];
        step(conv.CopyPixels(std::ptr::null(), stride, &mut px), "pixels")?;
        Some((w, h, px))
    }
}

#[cfg(test)]
mod tests {
    /// Transparent at the left, opaque at the right; cut short anywhere it must not panic.
    #[test]
    fn avif_alpha() {
        let avif = std::fs::read(crate::tests_dir().join("media/alpha.avif")).unwrap();
        let (w, h, px) = super::decode(&avif).expect("avif");
        let a = |x: u32| px[((h / 2 * w + x) * 4 + 3) as usize];
        assert!(a(4) < 8 && a(w - 5) > 247, "alpha {} {}", a(4), a(w - 5));
        for n in 0..avif.len() {
            let _ = super::alpha_as_primary(&avif[..n]);
        }
        let opaque = std::fs::read(crate::tests_dir().join("media/sample.avif")).unwrap();
        assert!(super::alpha_as_primary(&opaque).is_none());
    }

    /// The native decoders (WIC, or dav1d + jxl-oxide): the jstest AVIF fixture and a tiny JPEG
    /// XL codestream (jxl-oxide's doc example).
    #[test]
    fn avif_and_jxl_decode() {
        let avif = std::fs::read(crate::tests_dir().join("media/sample.avif")).unwrap();
        let (w, h, px) = super::decode(&avif).expect("avif");
        assert_eq!((w, h, px.len()), (64, 48, 64 * 48 * 4));
        #[cfg(windows)]
        assert_eq!(super::wic_size(&avif), Some((64, 48)));
        let jxl = [
            0xff, 0x0a, 0x30, 0x54, 0x10, 0x09, 0x08, 0x06, 0x01, 0x00, 0x78, 0x00, 0x4b, 0x38, 0x41, 0x3c, 0xb6, 0x3a, 0x51, 0xfe, 0x00, 0x47, 0x1e, 0xa0, 0x85,
            0xb8, 0x27, 0x1a, 0x48, 0x45, 0x84, 0x1b, 0x71, 0x4f, 0xa8, 0x3e, 0x8e, 0x30, 0x03, 0x92, 0x84, 0x01,
        ];
        #[cfg(not(windows))] // WIC's JPEG XL codec is an optional Store extension
        {
            let (w, h, px) = super::decode(&jxl).expect("jxl");
            assert_eq!(px.len(), (w * h * 4) as usize);
        }
        let _ = jxl;
    }

    /// vendor/blitz-dom rasterizes SVG images that use filters (anyrender_svg has no SVG
    /// filters): the result shows the filter output (a green flood), not the black source rect.
    #[test]
    fn filtered_svg_images_are_rasterized() {
        let src = br##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><filter id="f" x="0" y="0" width="1" height="1"><feFlood flood-color="#00ff00"/></filter><rect width="4" height="4" filter="url(#f)"/></svg>"##;
        let (w, h, px) = blitz_dom::sarko_rasterize_svg(src).expect("rasterized");
        assert_eq!((w, h), (4, 4));
        assert_eq!(&px[0..4], &[0, 255, 0, 255]);
        let plain = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4"/></svg>"#;
        assert!(blitz_dom::sarko_rasterize_svg(plain).is_none());
    }
}
