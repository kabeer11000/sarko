//! Favicons: fetched once per host with the shell's own `Fetcher` (system heap, never seen by
//! tab arenas), normalised to a 32x32 PNG (SVG kept as is) and served to the chrome document
//! through `ChromeNet` while it is built. The page's `<link rel=icon>` wins over /favicon.ico.
//! Normalised icons are also kept in `<data>/favicons/<key>` so later runs and the internal
//! pages (new tab tiles, bookmarks) have them without a fetch. ponytail: never refreshed.

use crate::engine::{App, State, outside_copy};
use crate::net::Fetcher;
use blitz_dom::local_name;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};
use std::cell::Cell;
use std::collections::HashMap;

/// Largest icon response kept (bytes).
const MAX_BYTES: usize = 512 * 1024;
/// Prefix of the URLs the chrome documents use for icons; the rest is the host key.
const SCHEME: &str = "http://sarko-icon/";

enum Slot {
    Pending,
    Missing,
    Ready(Vec<u8>),
}

#[derive(Default)]
pub struct Icons {
    fetcher: Option<Fetcher>,
    by_host: HashMap<String, Slot>,
    /// Request id -> (host key, fallback URL if this one fails).
    reqs: HashMap<u32, (String, Option<String>)>,
    next: u32,
    /// `<data>/favicons` (None: memory only).
    dir: Option<std::path::PathBuf>,
}

/// (cache key, origin) of a page URL, None for non-http pages. The key is URL-path safe.
fn key(url: &str) -> Option<(String, String)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let origin = u.origin().ascii_serialization();
    Some((origin.replace("://", "-").replace(':', "-"), origin))
}

/// `<img src>` for a page's favicon, if it has arrived.
pub fn src(icons: &Icons, page_url: &str) -> Option<String> {
    let (k, _) = key(page_url)?;
    matches!(icons.by_host.get(&k), Some(Slot::Ready(_))).then(|| format!("{SCHEME}{k}"))
}

/// `data:` URL of a page's favicon from memory or the disk cache (internal pages: they live in
/// tab arenas and must not depend on the shell's cache after a revive).
pub fn data_url(icons: &Icons, page_url: &str) -> Option<String> {
    use base64::Engine;
    let (k, _) = key(page_url)?;
    let bytes = match icons.by_host.get(&k) {
        Some(Slot::Ready(b)) => b.clone(),
        _ => std::fs::read(icons.dir.as_ref()?.join(&k)).ok()?,
    };
    let mime = if bytes.starts_with(b"\x89PNG") { "image/png" } else { "image/svg+xml" };
    Some(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

impl Icons {
    pub fn set_dir(&mut self, data: &std::path::Path) {
        let d = data.join("favicons");
        let _ = std::fs::create_dir_all(&d);
        self.dir = Some(d);
    }

    fn start(&mut self, host: String, url: String, fallback: Option<String>) {
        let id = self.next;
        self.next += 1;
        self.reqs.insert(id, (host, fallback));
        self.fetcher.get_or_insert_with(Fetcher::new).start_kind(0, id, url, "image");
    }
}

/// The icon the document names (`<link rel=icon>`), resolved. Call inside its arena.
pub(crate) fn linked(doc: &blitz_dom::BaseDocument) -> Option<String> {
    for sel in ["link[rel~=icon][type='image/svg+xml']", "link[rel~=icon]", "link[rel='shortcut icon']", "link[rel~=apple-touch-icon]"] {
        let found = doc.query_selector(sel).ok().flatten().and_then(|n| doc.get_node(n));
        if let Some(href) = found.and_then(|n| n.attr(local_name!("href"))) {
            return doc.url().join(href).ok().map(|u| outside_copy(u.as_str()));
        }
    }
    None
}

/// Start fetches for new hosts and take finished ones. True when an icon arrived.
pub fn tick(app: &mut App) -> bool {
    let mut wanted = Vec::new();
    for (i, t) in app.tabs.iter().enumerate() {
        let Some((k, origin)) = key(t.url()) else { continue };
        if t.doc_req.is_some() || app.shell.icons.by_host.contains_key(&k) {
            continue;
        }
        // A live page may name its icon; hibernated ones fall back to /favicon.ico.
        let linked = match (&t.state, t.root()) {
            (State::Live(a), Some(r)) => a.enter(|| linked(&r.doc)),
            // Its process said (page_op::ICON), before it said the load was done.
            (State::Remote(_), _) => app.remote_tab(i).and_then(|t| t.icon.clone()).filter(|u| ["http://", "https://", "data:"].iter().any(|p| u.starts_with(p))),
            _ => None,
        };
        wanted.push((k, origin, linked));
    }
    let icons = &mut app.shell.icons;
    let mut changed = false;
    for (k, origin, linked) in wanted {
        if icons.by_host.contains_key(&k) {
            continue; // two tabs on one host
        }
        if let Some(b) = icons.dir.as_ref().and_then(|d| std::fs::read(d.join(&k)).ok()) {
            icons.by_host.insert(k, Slot::Ready(b));
            changed = true;
            continue;
        }
        icons.by_host.insert(k.clone(), Slot::Pending);
        let ico = format!("{origin}/favicon.ico");
        match linked {
            Some(l) if l != ico => icons.start(k, l, Some(ico)),
            _ => icons.start(k, ico, None),
        }
    }
    let Some(f) = &icons.fetcher else { return changed };
    let done = f.poll();
    for (_, id, res) in done {
        let Some((host, fallback)) = icons.reqs.remove(&id) else { continue };
        let icon = res.ok().filter(|r| r.status < 400 && r.body.len() <= MAX_BYTES).and_then(|r| normalise(&r.body));
        match (icon, fallback) {
            (Some(png), _) => {
                if let Some(d) = &icons.dir {
                    let _ = std::fs::write(d.join(&host), &png);
                }
                icons.by_host.insert(host, Slot::Ready(png));
                changed = true;
            }
            (None, Some(url)) => icons.start(host, url, None),
            (None, None) => {
                icons.by_host.insert(host, Slot::Missing);
            }
        }
    }
    changed
}

/// Any raster icon (PNG/GIF/JPEG/WebP, ICO with PNG or 32-bit BMP images) as a 32x32 PNG;
/// SVG bytes unchanged. None if it cannot be decoded.
pub fn normalise(bytes: &[u8]) -> Option<Vec<u8>> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]).to_ascii_lowercase();
    if head.contains("<svg") || (head.trim_start().starts_with("<?xml") && String::from_utf8_lossy(bytes).contains("<svg")) {
        return Some(bytes.to_vec());
    }
    let img = match ico_image(bytes) {
        Some(Ico::Png(p)) => image::load_from_memory(p).ok()?.to_rgba8(),
        Some(Ico::Bmp(rgba)) => rgba,
        None => image::load_from_memory(bytes).ok()?.to_rgba8(),
    };
    let img = if img.width() == 32 && img.height() == 32 { img } else { image::imageops::resize(&img, 32, 32, image::imageops::FilterType::Triangle) };
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, 32, 32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().ok()?.write_image_data(img.as_raw()).ok()?;
    Some(out)
}

enum Ico<'a> {
    Png(&'a [u8]),
    Bmp(image::RgbaImage),
}

/// The ICO entry closest to 32 px: embedded PNG, or a 32-bit BMP decoded here (the image
/// crate in this build has no ICO/BMP support). ponytail: palette BMP entries are skipped.
fn ico_image(b: &[u8]) -> Option<Ico<'_>> {
    let u16le = |o: usize| Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?));
    let u32le = |o: usize| Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?));
    if b.get(..4)? != [0, 0, 1, 0] {
        return None;
    }
    let n = u16le(4)? as usize;
    let best = (0..n)
        .filter_map(|i| {
            let o = 6 + 16 * i;
            let w = match *b.get(o)? as i32 {
                0 => 256,
                w => w,
            };
            Some(((w - 32).abs(), -(u16le(o + 6)? as i32), u32le(o + 8)? as usize, u32le(o + 12)? as usize))
        })
        .min()?;
    let data = b.get(best.3..best.3.checked_add(best.2)?)?;
    if data.starts_with(b"\x89PNG") {
        return Some(Ico::Png(data));
    }
    let d16 = |o: usize| Some(u16::from_le_bytes(data.get(o..o + 2)?.try_into().ok()?));
    let d32 = |o: usize| Some(i32::from_le_bytes(data.get(o..o + 4)?.try_into().ok()?));
    let (hdr, w, h2, bpp) = (d32(0)? as usize, d32(4)?, d32(8)?, d16(14)?);
    let h = h2 / 2; // XOR image + AND mask
    if bpp != 32 || !(1..=256).contains(&w) || !(1..=256).contains(&h) {
        return None;
    }
    let (w, h) = (w as u32, h as u32);
    let px = data.get(hdr..hdr + (w * h * 4) as usize)?;
    let mut img = image::RgbaImage::new(w, h);
    let opaque = px.chunks_exact(4).all(|p| p[3] == 0); // old icons: alpha in the AND mask
    for y in 0..h {
        for x in 0..w {
            let p = &px[(((h - 1 - y) * w + x) * 4) as usize..][..4];
            img.put_pixel(x, y, image::Rgba([p[2], p[1], p[0], if opaque { 255 } else { p[3] }]));
        }
    }
    Some(Ico::Bmp(img))
}

thread_local! {
    /// The icon cache while a chrome document is built (`serve`); read by ChromeNet.
    static SERVING: Cell<*const Icons> = const { Cell::new(std::ptr::null()) };
}

/// Run `f` (chrome document builds) with `icons` reachable from ChromeNet.
pub fn serve<R>(icons: &Icons, f: impl FnOnce() -> R) -> R {
    SERVING.set(icons);
    let r = f();
    SERVING.set(std::ptr::null());
    r
}

/// Net provider of the chrome documents: answers icon URLs from the cache, synchronously.
/// Lives in the chrome arena and holds nothing.
pub struct ChromeNet;

impl NetProvider for ChromeNet {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url = request.url.as_str();
        let p = SERVING.get();
        // SAFETY: set by `serve` for the duration of the build that calls us; null otherwise.
        let bytes = url.strip_prefix(SCHEME).and_then(|k| unsafe { p.as_ref() }?.by_host.get(k)).and_then(|s| match s {
            Slot::Ready(b) => Some(Bytes::from(b.clone())), // copied into the chrome arena
            _ => None,
        });
        if let Some(b) = bytes {
            handler.bytes(url.to_string(), b);
        }
    }
}
