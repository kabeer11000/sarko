//! GPU presentation in process mode (tasks/process2.md): the content process records each
//! frame as a vello scene (`Renderer::recorder`, no GPU device), `Tx::encode` writes the
//! scene's encoding into the frame section, and the broker `Rx::decode`s it into a scene its
//! own GPU renderer draws under the chrome.
//!
//! The encoding is vello's own (plain streams plus late-bound resources), so the broker rasters
//! exactly what an in-process GPU renderer would. Resources:
//! - font-pack fonts are pinned at the same address in every process: sent as (address,
//!   length) and checked against the broker's own pack mapping;
//! - every other blob (web fonts, decoded images, filter images) goes over once per process
//!   with its id; the broker keeps it until the content process says to forget it (unused for
//!   `KEEP` frames);
//! - a WebGL canvas is named by its node: the broker drew it (gpu/gl/remote.rs) and has the texture;
//! - a CSS filter is a scene and a list of operations with an id (`encode_filters`), sent once;
//!   the broker runs it on its GPU (render_fx.rs) and later scenes name the image by that id.
//!
//! A page usually goes as retained layers instead of one scene (scene/layers.rs).
//!
//! The content process is untrusted: decoding never panics, and resource indices and ranges
//! are checked against the decoded streams (vello indexes with them on the broker's CPU side).

#[path = "scene/layers.rs"]
pub mod layers;

use crate::common::pack::{self, Bytes};
use crate::render_fx::FxJob;
use crate::render_layers::placeholder;
use blitz_paint::FilterOp;
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use vello::low_level::vello_encoding::{self as enc, DrawTag, Encoding, GlyphRun, Patch, PathTag, Resources, StreamOffsets, Style, Transform};
use vello::kurbo::{Cap, Diagonal2, Join, Rect, Stroke};
use vello::peniko::color::{ColorSpaceTag, DynamicColor, Flags, HueDirection, Missing};
use vello::peniko::{self, Blob, ColorStop, Extend, Fill, FontData, ImageAlphaType, ImageData, ImageFormat, InterpolationAlphaSpace};

const MAGIC: u32 = 0x5343_4e32; // "SCN2" (ramp patches carry colour space and hue)
/// A frame cut at its videos: several scenes (`encode_cut`).
const CUT: u32 = 0x5343_5631; // "SCV1"
/// The filter regions of the frame that follows (`encode_filters`).
const FILTERS: u32 = 0x5343_4631; // "SCF1"
/// New filter regions one frame may carry, their largest side (blitz-paint's) and longest chain.
const MAX_FILTERS: usize = 1024;
const MAX_SIDE: u32 = 4096;
const MAX_OPS: usize = 64;
/// Frames a filtered image may go unused: longer than blitz-paint's EffectsCache keeps one.
const KEEP_FILTER: u64 = 4;
/// Videos one frame may carry.
const MAX_VIDEOS: usize = 16;

/// A video of a cut frame: the player's handle, where it goes (frame coordinates), its
/// coverage mask and what is painted above it.
pub struct Over {
    pub handle: f64,
    pub rect: Rect,
    pub cov: vello::Scene,
    pub above: vello::Scene,
}
/// Frames a shipped blob may go unused before both sides drop it.
const KEEP: u64 = 300;

/// Content side: which blobs the broker already has.
#[derive(Default)]
pub struct Tx {
    /// blob id -> frame it was last used in
    sent: HashMap<u64, u64>,
    forget: Vec<u64>,
    frame: u64,
}

/// Broker side, one per content process: the blobs it sent.
pub struct Rx {
    blobs: HashMap<u64, Blob<u8>>,
    /// Pinned font-pack blobs by (address, length): one blob id each, so vello's glyph cache
    /// keeps hitting across frames and processes.
    pinned: HashMap<(usize, usize), Blob<u8>>,
    pack: Arc<Vec<&'static [u8]>>,
    /// Filter regions by the process's id, with the frame they were last used in.
    filters: HashMap<u64, (Arc<FxJob>, u64)>,
    /// Those the scenes decoded so far draw.
    uses: Vec<Arc<FxJob>>,
    frame: u64,
    /// The process's key for its WebGL canvases (gpu/gl/remote.rs `owner`).
    slot: usize,
}

fn pinned(addr: usize) -> bool {
    (pack::PACK_BASE..pack::PACK_BASE + pack::FILES.len() * (32 << 20)).contains(&addr)
}

/// The canvas a stand-in blob is for (gpu/compose.rs `stand_in`; those hold no bytes).
fn canvas(b: &Blob<u8>) -> Option<u64> {
    if b.data().is_empty() { crate::gpu::node_of(b.id()) } else { None }
}

/// Writes into the section; `ok` turns false once it is full (the frame then goes as pixels).
struct Out<'a> {
    b: &'a mut [u8],
    n: usize,
    ok: bool,
}

impl Out<'_> {
    fn raw(&mut self, v: &[u8]) {
        if self.ok && self.b.len() - self.n >= v.len() {
            self.b[self.n..self.n + v.len()].copy_from_slice(v);
            self.n += v.len();
        } else {
            self.ok = false;
        }
    }
    fn u8(&mut self, v: u8) {
        self.raw(&[v]);
    }
    fn u32(&mut self, v: u32) {
        self.raw(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.raw(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }
    fn f64(&mut self, v: f64) {
        self.u64(v.to_bits());
    }
    /// A slice of plain numbers (no padding) as its bytes, with its length first.
    fn pod<T: Copy>(&mut self, v: &[T]) {
        self.u32(v.len() as u32);
        // SAFETY: callers pass slices of u8/i16/u32/f32 or #[repr(C)] structs of them (vello's
        // Pod stream types): no padding, every byte initialised.
        self.raw(unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) });
    }
    fn transform(&mut self, t: &Transform) {
        t.matrix.iter().chain(&t.translation).for_each(|v| self.f32(*v));
    }
    fn opt_transform(&mut self, t: &Option<Transform>) {
        self.u8(t.is_some() as u8);
        if let Some(t) = t {
            self.transform(t);
        }
    }
    fn range(&mut self, r: &std::ops::Range<usize>) {
        self.u64(r.start as u64);
        self.u64(r.end as u64);
    }
    fn ops(&mut self, ops: &[FilterOp]) {
        self.u32(ops.len() as u32);
        for op in ops {
            match op {
                FilterOp::Blur(s) => {
                    self.u8(0);
                    self.f32(*s);
                }
                FilterOp::Shadow(dx, dy, s, c) => {
                    self.u8(1);
                    [*dx, *dy, *s].iter().chain(c).for_each(|v| self.f32(*v));
                }
                FilterOp::Color(m, a) => {
                    self.u8(2);
                    m.iter().flatten().chain([a]).for_each(|v| self.f32(*v));
                }
            }
        }
    }
    fn blob(&mut self, b: &Blob<u8>) {
        let d = b.data();
        if pinned(d.as_ptr() as usize) {
            self.u8(0);
            self.u64(d.as_ptr() as u64);
            self.u64(d.len() as u64);
        } else if let Some(node) = canvas(b) {
            self.u8(2);
            self.u64(node);
        } else if d.is_empty() {
            self.u8(3); // a filtered image
            self.u64(b.id());
        } else {
            self.u8(1);
            self.u64(b.id());
        }
    }
    fn style(&mut self, s: &peniko::Style) {
        match s {
            peniko::Style::Fill(f) => {
                self.u8(0);
                self.u8(*f as u8);
            }
            peniko::Style::Stroke(k) => {
                self.u8(1);
                self.f64(k.width);
                self.u8(k.join as u8);
                self.f64(k.miter_limit);
                self.u8(k.start_cap as u8);
                self.u8(k.end_cap as u8);
                self.u32(k.dash_pattern.len() as u32);
                k.dash_pattern.iter().for_each(|d| self.f64(*d));
                self.f64(k.dash_offset);
            }
        }
    }
}

impl Tx {
    /// Write `scene` (frame size w x h) into `out`; the number of bytes written, or None if it
    /// does not fit (nothing is recorded as sent then).
    pub fn encode(&mut self, scene: &vello::Scene, w: u32, h: u32, out: &mut [u8]) -> Option<usize> {
        let e = scene.encoding();
        let r = &e.resources;
        // Blobs the broker does not have yet.
        let mut fresh: Vec<&Blob<u8>> = Vec::new();
        let images = r.patches.iter().filter_map(|p| if let Patch::Image { image, .. } = p { Some(&image.data) } else { None });
        for b in images.chain(r.glyph_runs.iter().map(|g| &g.font.data)) {
            if !pinned(b.data().as_ptr() as usize) && !self.sent.contains_key(&b.id()) && !b.data().is_empty() && !fresh.iter().any(|f| f.id() == b.id()) {
                fresh.push(b);
            }
        }
        let mut o = Out { b: out, n: 0, ok: true };
        o.u32(MAGIC);
        o.u32(w);
        o.u32(h);
        o.u32(self.forget.len() as u32);
        self.forget.iter().for_each(|id| o.u64(*id));
        o.u32(fresh.len() as u32);
        for b in &fresh {
            o.u64(b.id());
            o.pod(b.data());
        }
        let tags: Vec<u8> = e.path_tags.iter().map(|t| t.0).collect();
        o.pod(&tags);
        o.pod(&e.path_data);
        let draw: Vec<u32> = e.draw_tags.iter().map(|t| t.0).collect();
        o.pod(&draw);
        o.pod(&e.draw_data);
        o.u32(e.transforms.len() as u32);
        e.transforms.iter().for_each(|t| o.transform(t));
        o.u32(e.styles.len() as u32);
        e.styles.iter().for_each(|s| {
            o.u32(s.flags_and_miter_limit);
            o.f32(s.line_width);
        });
        for v in [e.n_paths, e.n_path_segments, e.n_clips, e.n_open_clips, e.flags] {
            o.u32(v);
        }
        o.u32(r.patches.len() as u32);
        for p in &r.patches {
            match p {
                Patch::Ramp { draw_data_offset, stops, extend, interpolation } => {
                    o.u8(0);
                    o.u64(*draw_data_offset as u64);
                    o.range(stops);
                    o.u8(*extend as u8);
                    o.u8(matches!(interpolation.alpha, InterpolationAlphaSpace::Unpremultiplied) as u8);
                    o.u8(interpolation.cs as u8);
                    o.u8(interpolation.hue as u8);
                }
                Patch::GlyphRun { index } => {
                    o.u8(1);
                    o.u64(*index as u64);
                }
                Patch::Image { draw_data_offset, image } => {
                    o.u8(2);
                    o.u64(*draw_data_offset as u64);
                    o.blob(&image.data);
                    o.u8(image.format as u8);
                    o.u8(image.alpha_type as u8);
                    o.u32(image.width);
                    o.u32(image.height);
                }
            }
        }
        o.u32(r.color_stops.len() as u32);
        for s in &r.color_stops {
            o.f32(s.offset);
            o.u8(s.color.cs as u8);
            o.u8((0..4).fold(0u8, |m, i| m | ((s.color.flags.missing().contains(i) as u8) << i)));
            s.color.components.iter().for_each(|c| o.f32(*c));
        }
        o.u32(r.glyphs.len() as u32);
        r.glyphs.iter().for_each(|g| {
            o.u32(g.id);
            o.f32(g.x);
            o.f32(g.y);
        });
        o.u32(r.glyph_runs.len() as u32);
        for g in &r.glyph_runs {
            o.blob(&g.font.data);
            o.u32(g.font.index);
            o.transform(&g.transform);
            o.opt_transform(&g.glyph_transform);
            o.opt_transform(&g.brush_transform);
            o.f32(g.font_size);
            o.f64(g.font_embolden.amount.xx);
            o.f64(g.font_embolden.amount.yy);
            o.u8(g.font_embolden.join as u8);
            o.f64(g.font_embolden.miter_limit);
            o.f64(g.font_embolden.tolerance);
            o.u8(g.hint as u8);
            o.range(&g.normalized_coords);
            o.style(&g.style);
            o.range(&g.glyphs);
            let s = &g.stream_offsets;
            for v in [s.path_tags, s.path_data, s.draw_tags, s.draw_data, s.transforms, s.styles] {
                o.u64(v as u64);
            }
        }
        o.pod(&r.normalized_coords);
        if !o.ok {
            return None;
        }
        // Sent: remember the fresh blobs, and tell the broker next frame which ones went unused.
        self.forget.clear();
        self.frame += 1;
        let f = self.frame;
        for b in fresh {
            self.sent.insert(b.id(), f);
        }
        let images = r.patches.iter().filter_map(|p| if let Patch::Image { image, .. } = p { Some(&image.data) } else { None });
        for b in images.chain(r.glyph_runs.iter().map(|g| &g.font.data)) {
            if let Some(used) = self.sent.get_mut(&b.id()) {
                *used = f;
            }
        }
        let forget = &mut self.forget;
        self.sent.retain(|id, used| {
            let keep = f - *used <= KEEP;
            if !keep {
                forget.push(*id);
            }
            keep
        });
        Some(o.n)
    }
}

impl Tx {
    /// A frame cut at its videos (at most `MAX_VIDEOS`): `base`, then each video's coverage and
    /// what is above it. The number of bytes written, or None if it does not fit (the caller
    /// then stops sending scenes).
    pub fn encode_cut(&mut self, base: &vello::Scene, overs: &[Over], w: u32, h: u32, out: &mut [u8]) -> Option<usize> {
        let overs = &overs[..overs.len().min(MAX_VIDEOS)];
        out.get_mut(..4)?.copy_from_slice(&CUT.to_le_bytes());
        out.get_mut(4..8)?.copy_from_slice(&(overs.len() as u32).to_le_bytes());
        // One scene with its length in front.
        let mut scene = |s: &vello::Scene, at: usize, out: &mut [u8]| {
            let len = self.encode(s, w, h, out.get_mut(at + 4..)?)?;
            out[at..at + 4].copy_from_slice(&(len as u32).to_le_bytes());
            Some(at + 4 + len)
        };
        let mut at = scene(base, 8, out)?;
        for o in overs {
            for v in [o.handle, o.rect.x0, o.rect.y0, o.rect.x1, o.rect.y1] {
                out.get_mut(at..at + 8)?.copy_from_slice(&v.to_le_bytes());
                at += 8;
            }
            at = scene(&o.cov, at, out)?;
            at = scene(&o.above, at, out)?;
        }
        Some(at)
    }
}

impl Tx {
    /// Write the frame's new filter regions and the ids of cached ones into `out`, in front of
    /// its scenes. The number of bytes written, or None if they do not fit.
    pub(crate) fn encode_filters(&mut self, jobs: &[FxJob], keeps: &[u64], out: &mut [u8]) -> Option<usize> {
        if jobs.is_empty() && keeps.is_empty() {
            return Some(0);
        }
        let mut at = {
            let mut o = Out { b: &mut *out, n: 0, ok: true };
            o.u32(FILTERS);
            o.pod(keeps);
            o.u32(jobs.len() as u32);
            o.ok.then_some(o.n)?
        };
        for j in jobs {
            let mut o = Out { b: out.get_mut(at..)?, n: 0, ok: true };
            o.u64(j.image.data.id());
            o.u32(j.w);
            o.u32(j.h);
            o.u8(j.clamp_edges as u8);
            o.ops(&j.ops);
            at += o.ok.then_some(o.n)?;
            let len = self.encode(&j.scene, j.w, j.h, out.get_mut(at + 4..)?)?;
            out[at..at + 4].copy_from_slice(&(len as u32).to_le_bytes());
            at += 4 + len;
        }
        Some(at)
    }
}

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed scene")
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if n > self.0.len() {
            return Err(bad());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().map_err(|_| bad())?))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().map_err(|_| bad())?))
    }
    fn usize(&mut self) -> io::Result<usize> {
        usize::try_from(self.u64()?).map_err(|_| bad())
    }
    fn f32(&mut self) -> io::Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn f64(&mut self) -> io::Result<f64> {
        Ok(f64::from_bits(self.u64()?))
    }
    fn ops(&mut self) -> io::Result<Vec<FilterOp>> {
        let n = self.count(5)?;
        if n > MAX_OPS {
            return Err(bad());
        }
        (0..n).map(|_| self.filter_op()).collect()
    }
    fn filter_op(&mut self) -> io::Result<FilterOp> {
        let kind = self.u8()?;
        let mut f = || self.f32().and_then(|v| if v.is_finite() { Ok(v) } else { Err(bad()) });
        // The render side loops over a deviation's pixels.
        let blur = |s: f32| s.clamp(0.0, MAX_SIDE as f32);
        Ok(match kind {
            0 => FilterOp::Blur(blur(f()?)),
            1 => FilterOp::Shadow(f()?, f()?, blur(f()?), [f()?, f()?, f()?, f()?]),
            2 => {
                let mut m = [[0.0; 4]; 3];
                for v in m.iter_mut().flatten() {
                    *v = f()?;
                }
                FilterOp::Color(m, f()?)
            }
            _ => return Err(bad()),
        })
    }
    /// A count of items that each take at least `min` bytes (bogus counts fail here).
    fn count(&mut self, min: usize) -> io::Result<usize> {
        let n = self.u32()? as usize;
        if n.saturating_mul(min) > self.0.len() {
            return Err(bad());
        }
        Ok(n)
    }
    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let n = self.count(1)?;
        self.take(n)
    }
    fn u32s(&mut self) -> io::Result<Vec<u32>> {
        let n = self.count(4)?;
        Ok(self.take(n * 4)?.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
    }
    fn transform(&mut self) -> io::Result<Transform> {
        Ok(Transform { matrix: [self.f32()?, self.f32()?, self.f32()?, self.f32()?], translation: [self.f32()?, self.f32()?] })
    }
    fn opt_transform(&mut self) -> io::Result<Option<Transform>> {
        Ok(if self.u8()? != 0 { Some(self.transform()?) } else { None })
    }
    fn range(&mut self) -> io::Result<std::ops::Range<usize>> {
        let (a, b) = (self.usize()?, self.usize()?);
        if a > b {
            return Err(bad());
        }
        Ok(a..b)
    }
    fn fill(&mut self) -> io::Result<Fill> {
        Ok(if self.u8()? == 0 { Fill::NonZero } else { Fill::EvenOdd })
    }
    fn join(&mut self) -> io::Result<Join> {
        Ok(match self.u8()? {
            0 => Join::Bevel,
            1 => Join::Miter,
            _ => Join::Round,
        })
    }
    fn cap(&mut self) -> io::Result<Cap> {
        Ok(match self.u8()? {
            0 => Cap::Butt,
            1 => Cap::Square,
            _ => Cap::Round,
        })
    }
    fn style(&mut self) -> io::Result<peniko::Style> {
        Ok(if self.u8()? == 0 {
            peniko::Style::Fill(self.fill()?)
        } else {
            let mut k = Stroke::new(self.f64()?);
            k.join = self.join()?;
            k.miter_limit = self.f64()?;
            k.start_cap = self.cap()?;
            k.end_cap = self.cap()?;
            let n = self.count(8)?;
            k.dash_pattern = (0..n).map(|_| self.f64()).collect::<io::Result<_>>()?;
            k.dash_offset = self.f64()?;
            peniko::Style::Stroke(k)
        })
    }
}

fn color_space(v: u8) -> io::Result<ColorSpaceTag> {
    use ColorSpaceTag::*;
    Ok(match v {
        0 => Srgb,
        1 => LinearSrgb,
        2 => Lab,
        3 => Lch,
        4 => Hsl,
        5 => Hwb,
        6 => Oklab,
        7 => Oklch,
        8 => DisplayP3,
        9 => A98Rgb,
        10 => ProphotoRgb,
        11 => Rec2020,
        12 => AcesCg,
        13 => XyzD50,
        14 => XyzD65,
        15 => Aces2065_1,
        _ => return Err(bad()),
    })
}

impl Rx {
    pub fn new(pack: Arc<Vec<&'static [u8]>>, slot: usize) -> Rx {
        Rx { blobs: HashMap::new(), pinned: HashMap::new(), pack, filters: HashMap::new(), uses: Vec::new(), frame: 0, slot }
    }

    /// The image a patch draws: a blob sent before, a WebGL canvas or a filtered image.
    fn image(&mut self, i: &mut In) -> io::Result<ImageData> {
        if i.0.first() == Some(&3) {
            i.u8()?;
            let id = i.u64()?;
            i.take(2)?; // format and alpha: the image's own count
            let (width, height) = (i.u32()?, i.u32()?);
            if width.max(height) > MAX_SIDE {
                return Err(bad());
            }
            let Some((job, used)) = self.filters.get_mut(&id) else {
                return Ok(placeholder(width, height)); // drawn as transparent
            };
            *used = self.frame;
            if !self.uses.iter().any(|j| Arc::ptr_eq(j, job)) {
                self.uses.push(job.clone());
            }
            return Ok(job.image.clone());
        }
        let node = (i.0.first() == Some(&2)).then(|| i.u8().and_then(|_| i.u64())).transpose()?;
        let data = if node.is_none() { self.blob(i)? } else { Blob::new(Arc::new(Vec::<u8>::new())) };
        let format = if i.u8()? == 0 { ImageFormat::Rgba8 } else { ImageFormat::Bgra8 };
        let alpha_type = if i.u8()? == 0 { ImageAlphaType::Alpha } else { ImageAlphaType::AlphaPremultiplied };
        let (width, height) = (i.u32()?, i.u32()?);
        if let Some(node) = node {
            if width.max(height) > 8192 {
                return Err(bad());
            }
            // Not presented yet: vello draws an image without bytes or texture as transparent.
            let shown = crate::gpu::image(self.slot, node, (width, height));
            return Ok(shown.unwrap_or(ImageData { data, format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width, height }));
        }
        // vello reads width * height pixels from the blob.
        if (width as usize).checked_mul(height as usize).and_then(|p| p.checked_mul(4)).is_none_or(|n| n > data.data().len()) {
            return Err(bad());
        }
        Ok(ImageData { data, format, alpha_type, width, height })
    }

    fn blob(&mut self, i: &mut In) -> io::Result<Blob<u8>> {
        if i.u8()? == 0 {
            let (addr, len) = (i.usize()?, i.usize()?);
            if let Some(b) = self.pinned.get(&(addr, len)) {
                return Ok(b.clone());
            }
            // Only inside this process's own mapping of the pack.
            let file = self.pack.iter().find(|f| {
                let start = f.as_ptr() as usize;
                addr >= start && addr.checked_add(len).is_some_and(|end| end <= start + f.len())
            });
            let f: &'static [u8] = *file.ok_or_else(bad)?;
            let start = addr - f.as_ptr() as usize;
            let b = Blob::new(Arc::new(Bytes(&f[start..start + len])));
            self.pinned.insert((addr, len), b.clone());
            Ok(b)
        } else {
            self.blobs.get(&i.u64()?).cloned().ok_or_else(bad)
        }
    }

    /// Decode a frame of either kind: `scene` is what is under the first video, `overs` the
    /// videos, `filters` the filtered images both draw. Returns the frame size.
    pub(crate) fn decode_frame(&mut self, b: &[u8], scene: &mut vello::Scene, overs: &mut Vec<Over>, filters: &mut Vec<Arc<FxJob>>, page: &mut Option<layers::Page>) -> io::Result<(u32, u32)> {
        self.frame += 1;
        let b = self.decode_filters(b)?;
        self.uses.clear();
        let old = page.take();
        let tag = In(b).u32()?;
        let size = if tag == layers::PAGE || tag == layers::ANIM {
            scene.reset();
            overs.clear();
            let (new, size) = match old {
                Some(old) if tag == layers::ANIM => self.decode_anim(b, old)?,
                old if tag == layers::PAGE => self.decode_page(b, old.unwrap_or_default())?,
                _ => return Err(bad()),
            };
            *page = Some(new);
            size
        } else {
            self.decode_parts(b, scene, overs)?
        };
        *filters = std::mem::take(&mut self.uses);
        let f = self.frame;
        self.filters.retain(|_, (_, used)| f - *used <= KEEP_FILTER);
        crate::gpu::retire(self.slot, false);
        Ok(size)
    }

    /// The filter regions in front of a frame; returns the rest.
    fn decode_filters<'a>(&mut self, b: &'a [u8]) -> io::Result<&'a [u8]> {
        let mut i = In(b);
        if i.u32()? != FILTERS {
            return Ok(b);
        }
        for _ in 0..i.count(8)? {
            if let Some((_, used)) = self.filters.get_mut(&i.u64()?) {
                *used = self.frame;
            }
        }
        let n = i.count(29)?;
        if n > MAX_FILTERS {
            return Err(bad());
        }
        for _ in 0..n {
            let (id, w, h, clamp_edges) = (i.u64()?, i.u32()?, i.u32()?, i.u8()? != 0);
            if w.min(h) == 0 || w.max(h) > MAX_SIDE {
                return Err(bad());
            }
            let ops = i.ops()?;
            let mut scene = vello::Scene::new();
            self.uses.clear();
            self.decode(i.bytes()?, &mut scene)?;
            let needs = std::mem::take(&mut self.uses);
            let job = FxJob { scene, w, h, ops, clamp_edges, image: placeholder(w, h), needs };
            self.filters.insert(id, (Arc::new(job), self.frame));
        }
        Ok(i.0)
    }

    fn decode_parts(&mut self, b: &[u8], scene: &mut vello::Scene, overs: &mut Vec<Over>) -> io::Result<(u32, u32)> {
        overs.clear();
        let mut i = In(b);
        if i.u32()? != CUT {
            return self.decode(b, scene);
        }
        let n = i.u32()? as usize;
        if n > MAX_VIDEOS {
            return Err(bad());
        }
        let size = self.decode(i.bytes()?, scene)?;
        for _ in 0..n {
            let handle = i.f64()?;
            let rect = Rect::new(i.f64()?, i.f64()?, i.f64()?, i.f64()?);
            if !rect.is_finite() {
                return Err(bad());
            }
            let (mut cov, mut above) = (vello::Scene::new(), vello::Scene::new());
            self.decode(i.bytes()?, &mut cov)?;
            self.decode(i.bytes()?, &mut above)?;
            overs.push(Over { handle, rect, cov, above });
        }
        if !i.0.is_empty() {
            return Err(bad());
        }
        Ok(size)
    }

    /// Decode a frame `Tx::encode` wrote into `scene` (replaced). Returns the frame size.
    pub fn decode(&mut self, b: &[u8], scene: &mut vello::Scene) -> io::Result<(u32, u32)> {
        let mut i = In(b);
        if i.u32()? != MAGIC {
            return Err(bad());
        }
        let (w, h) = (i.u32()?, i.u32()?);
        for _ in 0..i.count(8)? {
            let id = i.u64()?;
            self.blobs.remove(&id);
        }
        for _ in 0..i.count(12)? {
            let id = i.u64()?;
            let data = i.bytes()?.to_vec();
            self.blobs.insert(id, Blob::from(data));
        }
        scene.reset();
        let e: &mut Encoding = scene.encoding_mut();
        e.path_tags = i.bytes()?.iter().map(|t| PathTag(*t)).collect();
        e.path_data = i.u32s()?;
        e.draw_tags = i.u32s()?.into_iter().map(DrawTag).collect();
        e.draw_data = i.u32s()?;
        e.transforms = (0..i.count(24)?).map(|_| i.transform()).collect::<io::Result<_>>()?;
        e.styles = (0..i.count(8)?).map(|_| Ok(Style { flags_and_miter_limit: i.u32()?, line_width: i.f32()? })).collect::<io::Result<_>>()?;
        (e.n_paths, e.n_path_segments, e.n_clips, e.n_open_clips, e.flags) = (i.u32()?, i.u32()?, i.u32()?, i.u32()?, i.u32()?);
        let mut r = Resources::default();
        for _ in 0..i.count(9)? {
            r.patches.push(match i.u8()? {
                0 => {
                    let draw_data_offset = i.usize()?;
                    let stops = i.range()?;
                    let extend = match i.u8()? {
                        0 => Extend::Pad,
                        1 => Extend::Repeat,
                        _ => Extend::Reflect,
                    };
                    let alpha = if i.u8()? == 1 { InterpolationAlphaSpace::Unpremultiplied } else { InterpolationAlphaSpace::Premultiplied };
                    let cs = color_space(i.u8()?)?;
                    let hue = match i.u8()? {
                        1 => HueDirection::Longer,
                        2 => HueDirection::Increasing,
                        3 => HueDirection::Decreasing,
                        _ => HueDirection::Shorter,
                    };
                    Patch::Ramp { draw_data_offset, stops, extend, interpolation: enc::Interpolation { cs, hue, alpha } }
                }
                1 => Patch::GlyphRun { index: i.usize()? },
                2 => {
                    let draw_data_offset = i.usize()?;
                    Patch::Image { draw_data_offset, image: self.image(&mut i)? }
                }
                _ => return Err(bad()),
            });
        }
        for _ in 0..i.count(22)? {
            let offset = i.f32()?;
            let cs = color_space(i.u8()?)?;
            let m = i.u8()?;
            let mut missing = Missing::EMPTY;
            (0..4).filter(|b| m & (1 << b) != 0).for_each(|b| missing.insert(b));
            let components = [i.f32()?, i.f32()?, i.f32()?, i.f32()?];
            r.color_stops.push(ColorStop { offset, color: DynamicColor { cs, flags: Flags::from_missing(missing), components } });
        }
        r.glyphs = (0..i.count(12)?).map(|_| Ok(enc::Glyph { id: i.u32()?, x: i.f32()?, y: i.f32()? })).collect::<io::Result<_>>()?;
        for _ in 0..i.count(60)? {
            let data = self.blob(&mut i)?;
            let font = FontData::new(data, i.u32()?);
            let (transform, glyph_transform, brush_transform, font_size) = (i.transform()?, i.opt_transform()?, i.opt_transform()?, i.f32()?);
            let amount = Diagonal2 { xx: i.f64()?, yy: i.f64()? };
            let mut font_embolden = enc::FontEmbolden::new(amount);
            font_embolden.join = i.join()?;
            font_embolden.miter_limit = i.f64()?;
            font_embolden.tolerance = i.f64()?;
            let hint = i.u8()? != 0;
            let normalized_coords = i.range()?;
            let style = i.style()?;
            let glyphs = i.range()?;
            let stream_offsets = StreamOffsets { path_tags: i.usize()?, path_data: i.usize()?, draw_tags: i.usize()?, draw_data: i.usize()?, transforms: i.usize()?, styles: i.usize()? };
            r.glyph_runs.push(GlyphRun { font, transform, glyph_transform, brush_transform, font_size, font_embolden, hint, normalized_coords, style, glyphs, stream_offsets });
        }
        let n = i.count(2)?;
        r.normalized_coords = i.take(n * 2)?.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        if !i.0.is_empty() {
            return Err(bad());
        }
        // vello indexes with these on the broker's CPU: keep them inside the decoded streams.
        let stream_ok = |s: &StreamOffsets| s.path_tags <= e.path_tags.len() && s.path_data <= e.path_data.len() && s.draw_tags <= e.draw_tags.len() && s.draw_data <= e.draw_data.len() && s.transforms <= e.transforms.len() && s.styles <= e.styles.len();
        let ok = r.patches.iter().all(|p| match p {
            Patch::Ramp { draw_data_offset, stops, .. } => *draw_data_offset < e.draw_data.len() * 4 && stops.end <= r.color_stops.len(),
            Patch::GlyphRun { index } => *index < r.glyph_runs.len(),
            Patch::Image { draw_data_offset, .. } => *draw_data_offset < e.draw_data.len() * 4,
        }) && r.glyph_runs.iter().all(|g| g.glyphs.end <= r.glyphs.len() && g.normalized_coords.end <= r.normalized_coords.len() && stream_ok(&g.stream_offsets));
        if !ok {
            e.reset();
            return Err(bad());
        }
        e.resources = r;
        Ok((w, h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vello::kurbo::Affine;
    use vello::peniko::Color;

    #[test]
    fn round_trip_and_garbage() {
        let mut s = vello::Scene::new();
        s.fill(Fill::NonZero, Affine::IDENTITY, Color::from_rgb8(1, 2, 3), None, &Rect::new(0.0, 0.0, 10.0, 10.0));
        let img = ImageData { data: Blob::from(vec![7u8; 16]), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: 2, height: 2 };
        s.draw_image(peniko::ImageBrushRef { image: &img, sampler: Default::default() }, Affine::translate((3.0, 4.0)));
        let mut buf = vec![0u8; 1 << 16];
        let mut tx = Tx::default();
        let n = tx.encode(&s, 10, 20, &mut buf).unwrap();
        let mut rx = Rx::new(Arc::new(Vec::new()), 0);
        let mut out = vello::Scene::new();
        assert_eq!(rx.decode(&buf[..n], &mut out).unwrap(), (10, 20));
        let (a, b) = (s.encoding(), out.encoding());
        assert_eq!((a.path_data.clone(), a.draw_data.clone(), a.n_paths, a.resources.patches.len()), (b.path_data.clone(), b.draw_data.clone(), b.n_paths, b.resources.patches.len()));
        // The image went over once; the next frame refers to it by id only.
        let m = tx.encode(&s, 10, 20, &mut buf).unwrap();
        assert!(m < n && rx.decode(&buf[..m], &mut out).is_ok());
        // Too small a section, truncations and garbage are errors, never panics.
        assert!(Tx::default().encode(&s, 1, 1, &mut [0u8; 64]).is_none());
        for k in 0..m {
            assert!(rx.decode(&buf[..k], &mut out).is_err());
        }
        assert!(rx.decode(&[0xff; 64], &mut out).is_err());
        // A filter region goes over once; later frames name its image, then it is forgotten.
        let job = FxJob { scene: s.clone(), w: 10, h: 10, ops: vec![FilterOp::Blur(2.0), FilterOp::Color([[1.0; 4]; 3], 0.5)], clamp_edges: true, image: placeholder(10, 10), needs: Vec::new() };
        let mut page = vello::Scene::new();
        page.draw_image(peniko::ImageBrushRef { image: &job.image, sampler: Default::default() }, Affine::IDENTITY);
        let (mut overs, mut got) = (Vec::new(), Vec::new());
        let keeps = [job.image.data.id()];
        let mut frame = |jobs: &[FxJob], buf: &mut [u8]| {
            let at = tx.encode_filters(jobs, &keeps, buf).unwrap();
            at + tx.encode(&page, 10, 20, &mut buf[at..]).unwrap()
        };
        let n = frame(std::slice::from_ref(&job), &mut buf);
        rx.decode_frame(&buf[..n], &mut out, &mut overs, &mut got, &mut None).unwrap();
        assert_eq!((got.len(), got[0].ops.clone(), got[0].clamp_edges), (1, job.ops.clone(), true));
        for k in 0..n {
            assert!(rx.decode_frame(&buf[..k], &mut out, &mut overs, &mut got, &mut None).is_err());
        }
        let first = rx.filters[&keeps[0]].0.image.data.id();
        let n = frame(&[], &mut buf);
        rx.decode_frame(&buf[..n], &mut out, &mut overs, &mut got, &mut None).unwrap();
        assert_eq!((got.len(), got[0].image.data.id()), (1, first));
        // A frame cut at a video, and its truncations.
        let n = tx.encode(&s, 10, 20, &mut buf).unwrap();
        for _ in 0..=KEEP_FILTER {
            rx.decode_frame(&buf[..n], &mut out, &mut overs, &mut got, &mut None).unwrap();
        }
        assert!(rx.filters.is_empty() && got.is_empty());
        let over = Over { handle: 5.0, rect: Rect::new(1.0, 2.0, 3.0, 4.0), cov: s.clone(), above: vello::Scene::new() };
        let c = tx.encode_cut(&s, &[over], 10, 20, &mut buf).unwrap();
        assert_eq!(rx.decode_frame(&buf[..c], &mut out, &mut overs, &mut got, &mut None).unwrap(), (10, 20));
        assert_eq!((overs.len(), overs[0].handle, overs[0].rect), (1, 5.0, Rect::new(1.0, 2.0, 3.0, 4.0)));
        assert!(overs[0].above.encoding().is_empty() && !overs[0].cov.encoding().is_empty());
        for k in 0..c {
            assert!(rx.decode_frame(&buf[..k], &mut out, &mut overs, &mut got, &mut None).is_err());
        }
    }
}
