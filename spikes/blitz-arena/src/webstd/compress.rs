//! Compression Streams (https://compression.spec.whatwg.org/): the codec behind
//! CompressionStream / DecompressionStream in webstd/compression.js.
//!
//! Ops 1150..=1159: 1150 new coder (format, decompress) -> id or Null for an unknown format,
//! 1151 write (id, bytes) -> output bytes, 1152 finish (id) -> final output bytes (and frees the
//! coder), 1153 drop (id), 1154 take the error that followed the last write's output (or Null). Errors come back as Ret::Throw; the JS side turns them into the
//! TypeError the spec requires.
//!
//! flate2's streaming write coders do the framing checks the corrupt-input tests need: zlib
//! header and Adler-32, gzip header, CRC-32 and ISIZE (one member, as in Chrome: bytes after it
//! are an error), data after the end of a stream (a write that consumes nothing), and a
//! truncated stream at finish. Decoders flush after every chunk, so output is readable before
//! the stream is closed; encoders do not (flushing per chunk costs ratio). Brotli is RFC 7932 through the `brotli` crate (same version as reqwest's).
//!
//! Output is handed to JS by moving the coder's sink Vec out (no copy).
//! Hibernation: coders live in the tab's JsState (arena memory). flate2 here is miniz_oxide
//! (pure Rust, Rust allocator, no statics); brotli allocates through alloc-stdlib (the Rust
//! allocator) and its tables are consts.

use crate::engine::Root;
use crate::js::{Arg, Ret};
use flate2::write::{DeflateDecoder, DeflateEncoder, GzDecoder, GzEncoder, ZlibDecoder, ZlibEncoder};
use flate2::Compression;
use std::io::Write;

/// Output of one chunk past which the stream errors (decompression bombs: a small chunk
/// that inflates without bound; output is handed to JS after every chunk).
const OUTPUT_CAP: u64 = 1 << 30;

enum Coder {
    Gz(GzEncoder<Vec<u8>>),
    Zlib(ZlibEncoder<Vec<u8>>),
    Raw(DeflateEncoder<Vec<u8>>),
    Br(Box<brotli::CompressorWriter<Vec<u8>>>),
    UnGz(GzDecoder<Vec<u8>>),
    UnZlib(ZlibDecoder<Vec<u8>>),
    UnRaw(DeflateDecoder<Vec<u8>>),
    UnBr(Box<brotli::DecompressorWriter<Vec<u8>>>),
}

impl Coder {
    fn new(format: &str, decompress: bool) -> Option<Coder> {
        let level = Compression::default();
        Some(match (format, decompress) {
            ("gzip", false) => Coder::Gz(GzEncoder::new(Vec::new(), level)),
            ("deflate", false) => Coder::Zlib(ZlibEncoder::new(Vec::new(), level)),
            ("deflate-raw", false) => Coder::Raw(DeflateEncoder::new(Vec::new(), level)),
            // Quality 5 / window 22: Chrome's choice for Brotli streams (speed over ratio).
            ("brotli", false) => Coder::Br(Box::new(brotli::CompressorWriter::new(Vec::new(), 4096, 5, 22))),
            ("gzip", true) => Coder::UnGz(GzDecoder::new(Vec::new())),
            ("deflate", true) => Coder::UnZlib(ZlibDecoder::new(Vec::new())),
            ("deflate-raw", true) => Coder::UnRaw(DeflateDecoder::new(Vec::new())),
            ("brotli", true) => Coder::UnBr(Box::new(brotli::DecompressorWriter::new(Vec::new(), 4096))),
            _ => return None,
        })
    }

    fn sink(&mut self) -> &mut Vec<u8> {
        match self {
            Coder::Gz(c) => c.get_mut(),
            Coder::Zlib(c) => c.get_mut(),
            Coder::Raw(c) => c.get_mut(),
            Coder::Br(c) => c.get_mut(),
            Coder::UnGz(c) => c.get_mut(),
            Coder::UnZlib(c) => c.get_mut(),
            Coder::UnRaw(c) => c.get_mut(),
            Coder::UnBr(c) => c.get_mut(),
        }
    }

    fn writer(&mut self) -> &mut dyn Write {
        match self {
            Coder::Gz(c) => c,
            Coder::Zlib(c) => c,
            Coder::Raw(c) => c,
            Coder::Br(c) => &mut **c,
            Coder::UnGz(c) => c,
            Coder::UnZlib(c) => c,
            Coder::UnRaw(c) => c,
            Coder::UnBr(c) => &mut **c,
        }
    }

    fn decoder(&self) -> bool {
        matches!(self, Coder::UnGz(_) | Coder::UnZlib(_) | Coder::UnRaw(_) | Coder::UnBr(_))
    }

    /// Feed `data`: the output so far, and an error that ends the stream. Output decoded before
    /// an error is still returned (the spec enqueues it, then throws). A decoder that stops
    /// consuming input mid-chunk has reached the end of its stream: the rest is "data after the
    /// end".
    fn write(&mut self, data: &[u8]) -> (Vec<u8>, Option<String>) {
        let mut rest = data;
        let mut err = None;
        while !rest.is_empty() && err.is_none() {
            match self.writer().write(rest) {
                Ok(0) => err = Some("data after the end of the compressed stream".to_string()),
                Ok(n) => rest = &rest[n..],
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => err = Some(format!("corrupt compressed data: {e}")),
            }
            if self.sink().len() as u64 > OUTPUT_CAP {
                err = Some("decompressed output too large".to_string());
            }
        }
        // Encoders keep buffering (ratio); decoders hand over everything decoded so far.
        if err.is_none() && self.decoder() {
            if let Err(e) = self.writer().flush() {
                err = Some(format!("corrupt compressed data: {e}"));
            }
        }
        (std::mem::take(self.sink()), err)
    }

    /// End the stream: trailers for encoders; for decoders an error if the input stopped
    /// before the end of the stream.
    fn finish(self) -> Result<Vec<u8>, String> {
        let truncated = |e: std::io::Error| format!("truncated or corrupt compressed data: {e}");
        match self {
            Coder::Gz(c) => c.finish().map_err(truncated),
            Coder::Zlib(c) => c.finish().map_err(truncated),
            Coder::Raw(c) => c.finish().map_err(truncated),
            Coder::Br(mut c) => c.flush().map(|()| c.into_inner()).map_err(truncated),
            Coder::UnGz(c) => c.finish().map_err(truncated),
            Coder::UnZlib(c) => c.finish().map_err(truncated),
            Coder::UnRaw(c) => c.finish().map_err(truncated),
            // into_inner reports a stream that did not reach its end as Err(the output).
            Coder::UnBr(c) => c.into_inner().map_err(|_| "truncated brotli stream".to_string()),
        }
    }
}

/// Coders in progress for one document.
#[derive(Default)]
pub struct State {
    next: u32,
    coders: Vec<(u32, Coder)>,
    /// Errors raised after output of the same chunk was returned (op 1154 takes them).
    pending: Vec<(u32, String)>,
}

fn root<'a>(p: *mut Root) -> &'a mut Root {
    // SAFETY: p is the live root of the arena the calling page runs in (engine contract).
    unsafe { &mut *p }
}

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let st = crate::web::worker_own(p).map_or_else(|| &mut root(p).js.compress, |w| &mut w.compress);
    let id = arg(0).int() as u32;
    let find = |st: &mut State| st.coders.iter().position(|c| c.0 == id);
    match op {
        1150 => match Coder::new(&arg(0).str(), arg(1).int() != 0) {
            Some(c) => {
                st.next += 1;
                st.coders.push((st.next, c));
                Ret::Num(st.next as f64)
            }
            None => Ret::Null,
        },
        1151 => {
            let Some(i) = find(st) else { return Ret::Throw("compression stream closed".into()) };
            match st.coders[i].1.write(arg(1).bytes()) {
                (out, None) => Ret::Bytes(out),
                (out, Some(e)) => {
                    st.coders.swap_remove(i);
                    if out.is_empty() {
                        return Ret::Throw(e);
                    }
                    st.pending.push((id, e));
                    Ret::Bytes(out)
                }
            }
        }
        1152 => {
            let Some(i) = find(st) else { return Ret::Throw("compression stream closed".into()) };
            match st.coders.swap_remove(i).1.finish() {
                Ok(out) => Ret::Bytes(out),
                Err(e) => Ret::Throw(e),
            }
        }
        1153 => {
            st.coders.retain(|c| c.0 != id);
            st.pending.retain(|c| c.0 != id);
            Ret::Undef
        }
        1154 => match st.pending.iter().position(|c| c.0 == id) {
            Some(i) => Ret::Str(st.pending.swap_remove(i).1),
            None => Ret::Null,
        },
        _ => Ret::Throw(format!("unknown compression op {op}")),
    }
}

#[cfg(test)]
mod tests {
    use super::Coder;

    fn round(format: &str, data: &[u8], chunk: usize) -> Vec<u8> {
        let mut enc = Coder::new(format, false).unwrap();
        let mut packed = Vec::new();
        for c in data.chunks(chunk.max(1)) {
            let (out, err) = enc.write(c);
            assert!(err.is_none());
            packed.extend(out);
        }
        packed.extend(enc.finish().unwrap());
        let mut dec = Coder::new(format, true).unwrap();
        let mut out = Vec::new();
        for c in packed.chunks(7) {
            let (o, err) = dec.write(c);
            assert!(err.is_none(), "{format}: {err:?}");
            out.extend(o);
        }
        out.extend(dec.finish().unwrap());
        out
    }

    #[test]
    fn round_trips_every_format() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
        for f in ["gzip", "deflate", "deflate-raw", "brotli"] {
            assert_eq!(round(f, &data, 4096), data, "{f}");
            assert_eq!(round(f, b"", 1), b"", "{f} empty");
        }
        assert!(Coder::new("zip", false).is_none());
    }

    #[test]
    fn rejects_corrupt_input() {
        for f in ["gzip", "deflate", "deflate-raw", "brotli"] {
            let mut enc = Coder::new(f, false).unwrap();
            let mut packed = enc.write(b"hello hello hello").0;
            packed.extend(enc.finish().unwrap());
            // Truncated.
            let mut dec = Coder::new(f, true).unwrap();
            let cut = dec.write(&packed[..packed.len() - 2]);
            assert!(cut.1.is_some() || dec.finish().is_err(), "{f} truncated");
            // Trailing junk: the output first, then the error, from the same write.
            let mut dec = Coder::new(f, true).unwrap();
            let (out, err) = dec.write(&[&packed[..], &[0u8][..]].concat());
            assert_eq!(out, b"hello hello hello", "{f} output before junk");
            assert!(err.is_some(), "{f} trailing junk");
            // Output is readable before the stream ends (no close).
            let mut dec = Coder::new(f, true).unwrap();
            assert_eq!(dec.write(&packed[..packed.len() - 1]).0, b"hello hello hello", "{f} early output");
        }
        let mut dec = Coder::new("deflate", true).unwrap();
        assert!(dec.write(b"not zlib at all").1.is_some() || dec.finish().is_err());
    }
}
