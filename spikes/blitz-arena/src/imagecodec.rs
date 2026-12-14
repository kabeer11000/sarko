//! Native image decoding through the Windows Imaging Component (WIC) for formats the `image`
//! crate lacks: AVIF and HEIF (ISO-BMFF `ftyp` boxes; AVIF needs the AV1 Video Extension that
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

/// Register the decoder with blitz-dom (once, at start-up, outside arenas).
pub fn install() {
    let _ = blitz_dom::SARKO_IMAGE_DECODER.set(decode);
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

// ponytail: no AVIF/HEIF/JXL decoder outside Windows yet (platform-ports.md 1.9: jxl-oxide, dav1d).
#[cfg(not(windows))]
fn wic(_bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    None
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
