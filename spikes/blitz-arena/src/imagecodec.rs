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

fn cache_get(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let key = image_key(bytes);
    let hit = arena::outside(|| {
        let mut c = DECODED.lock().ok()?;
        c.tick += 1;
        let tick = c.tick;
        c.map.get_mut(&key).map(|e| {
            e.3 = tick;
            (e.0, e.1, e.2.clone())
        })
    })?;
    let (w, h, px) = hit;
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

/// Off Windows: AVIF through the `image` crate's dav1d decoder (system libdav1d; a decoder's
/// worker threads live and die within the call, outside arenas), JPEG XL through jxl-oxide
/// (pure Rust, built without its rayon pool). HEIF (HEVC) has no decoder here, as in Firefox
/// and Chrome.
#[cfg(not(windows))]
fn wic(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let log = |what: &str, e: &dyn std::fmt::Display| {
        if std::env::var_os("SARKO_LOG_IMAGES").is_some() {
            eprintln!("[image] {what}: {e}");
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
            eprintln!("[image] WIC {what}: {e}");
        }
    })
    .ok()
}

#[cfg(windows)]
fn wic(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    // Safety: plain COM calls on this thread; every interface is released before returning and
    // `bytes` outlives the stream that reads it.
    unsafe {
        // S_FALSE / RPC_E_CHANGED_MODE (already initialised, maybe as STA) are fine: WIC works
        // in either apartment.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory = step(CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER), "factory")?;
        let stream = step(factory.CreateStream(), "stream")?;
        step(stream.InitializeFromMemory(bytes), "stream init")?;
        let decoder = step(factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand), "decoder")?;
        let frame = step(decoder.GetFrame(0), "frame")?;
        let conv = step(factory.CreateFormatConverter(), "converter")?;
        step(conv.Initialize(&frame, &GUID_WICPixelFormat32bppRGBA, WICBitmapDitherTypeNone, None::<&IWICPalette>, 0.0, WICBitmapPaletteTypeCustom), "convert")?;
        let (mut w, mut h) = (0u32, 0u32);
        step(conv.GetSize(&mut w, &mut h), "size")?;
        // Guard against absurd sizes from a hostile file (64 Mpx cap).
        if w == 0 || h == 0 || (w as u64) * (h as u64) > 64 << 20 {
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
    /// The native decoders (WIC, or dav1d + jxl-oxide): the jstest AVIF fixture and a tiny JPEG
    /// XL codestream (jxl-oxide's doc example).
    #[test]
    fn avif_and_jxl_decode() {
        let avif = std::fs::read(crate::tests_dir().join("media/sample.avif")).unwrap();
        let (w, h, px) = super::decode(&avif).expect("avif");
        assert_eq!((w, h, px.len()), (64, 48, 64 * 48 * 4));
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
