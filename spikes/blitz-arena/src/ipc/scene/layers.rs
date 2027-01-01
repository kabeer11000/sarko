//! A tab process's page as retained layers (render_layers.rs), so that scrolling only moves them:
//! the content process paints with the same code as a page of the browser process and sends the
//! items that changed (`Tx::encode_page`); the broker keeps every item's scene (`Strip`), so it can
//! render any of them again without asking (another tab in between, a lost device, an overflow).
//!
//! An item of which a few rows changed comes as patches of those rows over the scene held.
//! ponytail: once the band moves, a scrolled item is sent and drawn whole; patch the exposed rows too
//! if band moves show on slow GPUs.

use super::{bad, In, Out, Rx, Tx, MAX_SIDE};
use crate::render_fx::FxJob;
use crate::render_layers::{hides, Body, Draw, Item, LayerFrame, MAX_PATCHES};
use blitz_paint::FilterOp;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use vello::kurbo::{Affine, BezPath, Rect, Shape};
use vello::peniko::Fill;

pub(super) const PAGE: u32 = 0x5343_4c31; // "SCL1"
const MAX_ITEMS: usize = 1024;
/// The largest texture (WebGPU's default limit, which the renderer's device has).
const MAX_TEXTURE: u32 = 8192;

/// What an item is (render_layers.rs `Body`); a video by its player's handle.
pub enum What {
    Run,
    Backdrop { region: Rect, w: u32, h: u32, k: f64, ops: Vec<FilterOp> },
    Video { handle: f64, rect: Rect },
}

/// One item as the broker keeps it (fields: render_layers.rs `Item`).
pub struct Strip {
    pub band: bool,
    pub cols: u32,
    pub rows: u32,
    pub origin: [u32; 2],
    pub bounds: [u32; 4],
    pub offset: u32,
    pub what: What,
    pub scene: Arc<vello::Scene>,
    /// The filtered images `scene` draws.
    pub filters: Vec<Arc<FxJob>>,
    /// Names `scene` among all ever received.
    pub version: u64,
    /// Drawn over `scene`, oldest first: what these rows show now.
    pub patches: Vec<Patch>,
}

/// Texture rows `rows` (first, count) of an item, the first at y = 0 of `scene`.
#[derive(Clone)]
pub struct Patch {
    pub rows: (u32, u32),
    pub scene: Arc<vello::Scene>,
    pub filters: Vec<Arc<FxJob>>,
    /// Counts with `Strip::version`.
    pub version: u64,
}

impl Strip {
    /// What a renderer that drew all of it holds (`Strip::draw`).
    pub(crate) fn held(&self) -> (u64, u64) {
        (self.version, self.patches.last().map_or(self.version, |p| p.version))
    }

    /// What a renderer that holds `held` has to draw, and the filtered images in that.
    pub(crate) fn draw(&self, held: Option<(u64, u64)>) -> (Draw, Vec<Arc<FxJob>>) {
        let since = match held {
            Some(h) if h == self.held() => return (Draw::Keep, Vec::new()),
            Some((version, last)) if version == self.version => last,
            _ => return (Draw::Full(self.whole()), self.filters.iter().chain(self.patches.iter().flat_map(|p| &p.filters)).cloned().collect()),
        };
        let new = || self.patches.iter().filter(|p| p.version > since);
        (Draw::Rows(new().map(|p| (p.rows.0, p.rows.1, (*p.scene).clone())).collect()), new().flat_map(|p| p.filters.clone()).collect())
    }

    /// The item as one scene: each stretch of rows from the last patch that covers it, and every
    /// scene once (a copy per stretch overflows vello's first buffers on a long page).
    pub(crate) fn whole(&self) -> vello::Scene {
        if self.patches.is_empty() {
            return (*self.scene).clone();
        }
        let mut cuts: Vec<u32> = self.patches.iter().flat_map(|p| [p.rows.0, p.rows.0 + p.rows.1]).chain([0, self.rows]).collect();
        cuts.sort_unstable();
        cuts.dedup();
        let scenes: Vec<_> = std::iter::once((&self.scene, 0)).chain(self.patches.iter().map(|p| (&p.scene, p.rows.0))).collect();
        let mut clips = vec![BezPath::new(); scenes.len()];
        for w in cuts.windows(2) {
            let shows = self.patches.iter().rposition(|p| hides(p.rows, (w[0], w[1] - w[0]))).map_or(0, |i| i + 1);
            clips[shows].extend(Rect::new(0.0, w[0] as f64, self.cols as f64, w[1] as f64).path_elements(0.1));
        }
        let mut all = vello::Scene::new();
        for ((scene, at), clip) in scenes.into_iter().zip(clips).filter(|(_, clip)| !clip.elements().is_empty()) {
            all.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
            all.append(scene, Some(Affine::translate((0.0, at as f64))));
            all.pop_layer();
        }
        all
    }
}

/// A page, device px.
#[derive(Default)]
pub struct Page {
    pub shift: i64,
    pub band: u32,
    pub size: (u32, u32),
    pub strips: Vec<Strip>,
}

impl Page {
    pub fn videos(&self) -> usize {
        self.strips.iter().filter(|s| matches!(s.what, What::Video { .. })).count()
    }
}

impl Out<'_> {
    fn rect(&mut self, r: &Rect) {
        [r.x0, r.y0, r.x1, r.y1].into_iter().for_each(|v| self.f64(v));
    }
}

impl In<'_> {
    fn rect(&mut self) -> io::Result<Rect> {
        let r = Rect::new(self.f64()?, self.f64()?, self.f64()?, self.f64()?);
        if r.is_finite() && r.abs().width().max(r.abs().height()) < 1e6 && r.origin().to_vec2().hypot() < 1e6 { Ok(r) } else { Err(bad()) }
    }
}

impl Tx {
    /// Write the page `lf` of a frame of `w` x `h` CSS px. The number of bytes written, or None
    /// if it does not fit.
    pub(crate) fn encode_page(&mut self, lf: &LayerFrame, w: u32, h: u32, out: &mut [u8]) -> Option<usize> {
        let mut at = {
            let mut o = Out { b: &mut *out, n: 0, ok: true };
            [PAGE, w, h, lf.band, lf.size.0, lf.size.1].into_iter().for_each(|v| o.u32(v));
            o.u64(lf.shift as u64);
            o.u32(lf.items.len() as u32);
            o.ok.then_some(o.n)?
        };
        for Item { band, cols, rows, origin, bounds, offset, draw, body } in &lf.items {
            let mut o = Out { b: out.get_mut(at..)?, n: 0, ok: true };
            o.u8(*band as u8);
            [cols, rows, offset].into_iter().chain(origin).chain(bounds).for_each(|v| o.u32(*v));
            match body {
                Body::Run => o.u8(0),
                Body::Backdrop { region, w, h, k, ops } => {
                    o.u8(1);
                    o.rect(region);
                    o.u32(*w);
                    o.u32(*h);
                    o.f64(*k);
                    o.ops(ops);
                }
                Body::Video { out, rect } => {
                    o.u8(2);
                    o.f64(crate::media::handle_of(out));
                    o.rect(rect);
                }
            }
            match draw {
                Draw::Keep => o.u8(0),
                Draw::Full(_) => o.u8(1),
                Draw::Rows(patches) => {
                    o.u8(2);
                    o.u32(patches.len() as u32);
                }
            }
            at += o.ok.then_some(o.n)?;
            let mut put = |scene: &vello::Scene, rows: u32, at: &mut usize, out: &mut [u8]| {
                let len = self.encode(scene, *cols, rows, out.get_mut(*at + 4..)?)?;
                out[*at..*at + 4].copy_from_slice(&(len as u32).to_le_bytes());
                *at += 4 + len;
                Some(())
            };
            match draw {
                Draw::Keep => {}
                Draw::Full(scene) => put(scene, *rows, &mut at, out)?,
                Draw::Rows(patches) => {
                    for (from, n, scene) in patches {
                        let mut o = Out { b: out.get_mut(at..)?, n: 0, ok: true };
                        o.u32(*from);
                        o.u32(*n);
                        at += o.ok.then_some(o.n)?;
                        put(scene, *n, &mut at, out)?;
                    }
                }
            }
        }
        Some(at)
    }
}

impl Rx {
    /// Decode what `encode_page` wrote; items it did not send again are taken from `old`.
    pub(super) fn decode_page(&mut self, b: &[u8], old: Page) -> io::Result<(Page, (u32, u32))> {
        static VERSION: AtomicU64 = AtomicU64::new(1);
        let mut i = In(b);
        i.u32()?;
        let css = (i.u32()?, i.u32()?);
        let (band, size, shift) = (i.u32()?, (i.u32()?, i.u32()?), i.u64()? as i64);
        let n = i.count(39)?;
        if n > MAX_ITEMS || size.0.max(size.1).max(band) > MAX_TEXTURE || shift.unsigned_abs() > MAX_TEXTURE as u64 {
            return Err(bad());
        }
        let mut old = old.strips.into_iter();
        let mut strips = Vec::with_capacity(n);
        for _ in 0..n {
            let banded = i.u8()? != 0;
            let mut v = [0u32; 9];
            for v in &mut v {
                *v = i.u32()?;
            }
            let [cols, rows, offset, x, y, x0, y0, x1, y1] = v;
            let tall = if banded { band } else { size.1 };
            if cols == 0 || rows == 0 || offset >= rows || x.saturating_add(cols) > size.0 || y.saturating_add(rows) > tall || x1 > size.0 || y1 > tall || x0 > x1 || y0 > y1 {
                return Err(bad());
            }
            let what = match i.u8()? {
                0 => What::Run,
                1 => {
                    let (region, w, h, k) = (i.rect()?, i.u32()?, i.u32()?, i.f64()?);
                    if w.min(h) == 0 || w.max(h) > MAX_SIDE || !(1.0..=16.0).contains(&k) {
                        return Err(bad());
                    }
                    What::Backdrop { region, w, h, k, ops: i.ops()? }
                }
                2 => What::Video { handle: i.f64()?, rect: i.rect()? },
                _ => return Err(bad()),
            };
            let before = old.next().filter(|s| (s.cols, s.rows) == (cols, rows));
            let mut scene = |i: &mut In| -> io::Result<_> {
                let mut scene = vello::Scene::new();
                self.uses.clear();
                self.decode(i.bytes()?, &mut scene)?;
                Ok((Arc::new(scene), std::mem::take(&mut self.uses), VERSION.fetch_add(1, Relaxed)))
            };
            let (scene, filters, version, patches) = match i.u8()? {
                1 => {
                    let (scene, filters, version) = scene(&mut i)?;
                    (scene, filters, version, Vec::new())
                }
                kind @ (0 | 2) => {
                    let s = before.ok_or_else(bad)?;
                    let mut patches = s.patches;
                    for _ in 0..if kind == 2 { i.count(12)? } else { 0 } {
                        let at = (i.u32()?, i.u32()?);
                        if at.1 == 0 || at.0.checked_add(at.1).is_none_or(|end| end > rows) {
                            return Err(bad());
                        }
                        patches.retain(|p| !hides(at, p.rows));
                        let (scene, filters, version) = scene(&mut i)?;
                        patches.push(Patch { rows: at, scene, filters, version });
                    }
                    if patches.len() > MAX_PATCHES {
                        return Err(bad());
                    }
                    (s.scene, s.filters, s.version, patches)
                }
                _ => return Err(bad()),
            };
            strips.push(Strip { band: banded, cols, rows, origin: [x, y], bounds: [x0, y0, x1, y1], offset, what, scene, filters, version, patches });
        }
        if !i.0.is_empty() {
            return Err(bad());
        }
        Ok((Page { shift, band, size, strips }, css))
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;
    use vello::peniko::Color;

    #[test]
    fn items_come_once_and_are_kept() {
        let mut s = vello::Scene::new();
        s.fill(Fill::NonZero, Affine::IDENTITY, Color::from_rgb8(1, 2, 3), None, &Rect::new(0.0, 0.0, 10.0, 10.0));
        let item = |band: bool, draw: Draw, body: Body| Item { band, cols: 100, rows: if band { 300 } else { 200 }, origin: [0, 0], bounds: [0, 0, 100, 200], offset: 0, draw, body };
        let frame = |draw: [Draw; 2], shift: i64| {
            let [a, b] = draw;
            let glass = Body::Backdrop { region: Rect::new(0.0, 0.0, 50.0, 20.0), w: 25, h: 10, k: 2.0, ops: vec![FilterOp::Blur(3.0)] };
            LayerFrame { shift, band: 300, items: vec![item(true, a, Body::Run), item(false, b, glass)], size: (100, 200), image: placeholder(100, 200) }
        };
        let (mut tx, mut rx, mut buf) = (Tx::default(), Rx::new(Arc::new(Vec::new()), 0), vec![0u8; 1 << 16]);
        let n = tx.encode_page(&frame([Draw::Full(s.clone()), Draw::Full(s.clone())], 0), 80, 160, &mut buf).unwrap();
        for k in 0..n {
            assert!(k < 4 || rx.decode_page(&buf[..k], Page::default()).is_err());
        }
        let (page, css) = rx.decode_page(&buf[..n], Page::default()).unwrap();
        assert_eq!((css, page.strips.len(), page.strips[1].version), ((80, 160), 2, page.strips[0].version + 1));
        // Scrolled: nothing but the shift goes over, and the scenes stay.
        let versions: Vec<u64> = page.strips.iter().map(|s| s.version).collect();
        let m = tx.encode_page(&frame([Draw::Keep, Draw::Keep], 40), 80, 160, &mut buf).unwrap();
        assert!(m < 256, "{m} bytes for a scroll step");
        assert!(rx.decode_page(&buf[..m], Page::default()).is_err(), "nothing to keep");
        let (page, _) = rx.decode_page(&buf[..m], page).unwrap();
        assert_eq!((page.shift, page.strips.iter().map(|s| s.version).collect::<Vec<_>>()), (40, versions));
        assert!(!page.strips[0].scene.encoding().is_empty());
        // A few rows changed: patches over the scene held, which hide earlier ones they cover.
        let mut patch = |rows: &[(u32, u32)], page: Page| {
            let draw = Draw::Rows(rows.iter().map(|r| (r.0, r.1, s.clone())).collect());
            let n = tx.encode_page(&frame([draw, Draw::Keep], 40), 80, 160, &mut buf).unwrap();
            rx.decode_page(&buf[..n], page).map(|p| p.0)
        };
        let drawn = |p: &Page, held| match p.strips[0].draw(Some(held)).0 {
            Draw::Keep => 0,
            Draw::Rows(r) => r.len(),
            Draw::Full(_) => 99,
        };
        let first = page.strips[0].held();
        let page = patch(&[(64, 64), (192, 64)], page).unwrap();
        let second = page.strips[0].held();
        assert_eq!((drawn(&page, first), drawn(&page, second), drawn(&page, (0, 0))), (2, 0, 99));
        let page = patch(&[(0, 128)], page).unwrap();
        assert_eq!(page.strips[0].patches.iter().map(|p| p.rows).collect::<Vec<_>>(), [(192, 64), (0, 128)]);
        assert_eq!((drawn(&page, second), drawn(&page, first)), (1, 2));
        let page = patch(&[(130, 10), (140, 10)], page).unwrap();
        assert!(patch(&[(150, 10)], page).is_err(), "more patches than are ever sent");
        assert!(patch(&[(200, 101)], Page::default()).is_err(), "nothing to patch");
    }
}