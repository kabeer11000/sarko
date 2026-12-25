//! The embedded Chrome DevTools front end: the pinned npm archive (scripts/fetch-devtools.sh)
//! as bytes in the exe, unpacked into memory on the first request. Read only by the server's
//! connection threads, so everything here is on the system heap (invariants 4 and 5). A build
//! without the archive has no front end (F12 says so); the CDP server works without it.

use std::collections::HashMap;
use std::io::Read;
use std::sync::OnceLock;

#[cfg(sarko_devtools_ui)]
const ARCHIVE: &[u8] = include_bytes!(env!("SARKO_DEVTOOLS_TGZ"));
#[cfg(not(sarko_devtools_ui))]
const ARCHIVE: &[u8] = &[];

/// Shipped with the front end (served at /devtools/<token>/LICENSE.txt).
const LICENSE: &str = include_str!("FRONTEND-LICENSE.txt");

const ROOT: &str = "package/public/front_end/";

pub const AVAILABLE: bool = !ARCHIVE.is_empty();

struct Files {
    tar: Vec<u8>,
    /// Path under front_end/ -> (offset, length) in `tar`.
    index: HashMap<String, (usize, usize)>,
}

fn files() -> &'static Files {
    static FILES: OnceLock<Files> = OnceLock::new();
    FILES.get_or_init(|| {
        let mut tar = Vec::new();
        if let Err(e) = flate2::read::GzDecoder::new(ARCHIVE).read_to_end(&mut tar) {
            log::error!(target: "devtools", "front end archive: {e}");
        }
        let index = index(&tar);
        Files { tar, index }
    })
}

/// The regular files under `ROOT` of a ustar archive: 512-byte header blocks, each followed by
/// the file padded to 512.
fn index(tar: &[u8]) -> HashMap<String, (usize, usize)> {
    let field = |b: &[u8]| String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap_or(&[])).into_owned();
    let mut out = HashMap::new();
    let mut at = 0;
    while let Some(h) = tar.get(at..at + 512).filter(|h| h[0] != 0) {
        let Ok(size) = usize::from_str_radix(field(&h[124..136]).trim(), 8) else { break };
        let (name, prefix) = (field(&h[..100]), field(&h[345..500]));
        let path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        if let Some(rest) = path.strip_prefix(ROOT).filter(|_| matches!(h[156], 0 | b'0') && at + 512 + size <= tar.len()) {
            out.insert(rest.to_string(), (at + 512, size));
        }
        at += 512 + size.div_ceil(512) * 512;
    }
    out
}

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "avif" => "image/avif",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// (content type, body) of `path` under the front end's root; a lookup in the archive's own
/// names, so no path can leave it.
pub fn file(path: &str) -> Option<(&'static str, &'static [u8])> {
    if path == "LICENSE.txt" {
        return Some((mime(path), LICENSE.as_bytes()));
    }
    let f = files();
    let &(at, len) = f.index.get(path)?;
    Some((mime(path), &f.tar[at..at + len]))
}
