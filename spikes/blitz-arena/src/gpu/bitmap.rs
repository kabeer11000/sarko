//! createImageBitmap's decoding (boot.js), on threads of its own: a game decodes hundreds of
//! megabytes of images while its page runs.
//!
//! Hibernation: a tab with a decode under way does not sleep (engine.rs `loading_reason`); one
//! snapshotted at exit has its promises rejected on revive (web/mod.rs `on_revive`).

use crate::arena;
use crate::web::{self, Data, Key};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

struct Job {
    key: Key,
    id: u32,
    bytes: Vec<u8>,
    flip: bool,
}

/// Decode a copy of `bytes`; the answer is the event "img" with `decode`'s bytes, empty if they
/// are no image.
pub fn start(key: Key, id: u32, bytes: &[u8], flip: bool) {
    static JOBS: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    arena::outside(|| {
        let jobs = JOBS.get_or_init(|| {
            let (tx, rx) = channel();
            let rx: &'static Mutex<Receiver<Job>> = Box::leak(Box::new(Mutex::new(rx)));
            let n = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 4));
            for i in 0..n {
                let _ = std::thread::Builder::new().name(format!("bitmap-decode-{i}")).spawn(move || loop {
                    let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    let Ok(job) = job else { return };
                    // A decoder that panics on a broken file must not leave the promise waiting.
                    let px = std::panic::catch_unwind(|| decode(&job.bytes, job.flip)).ok().flatten();
                    web::post(job.key, job.id, "img", Data::Bytes(px.unwrap_or_default()));
                });
            }
            Mutex::new(tx)
        });
        let _ = jobs.lock().unwrap_or_else(|e| e.into_inner()).send(Job { key, id, bytes: bytes.to_vec(), flip });
    });
}

/// Width and height as u32 LE, then straight RGBA rows, the last one first if `flip`.
fn decode(bytes: &[u8], flip: bool) -> Option<Vec<u8>> {
    let (w, h, px) = match image::load_from_memory(bytes) {
        Ok(i) => (i.width(), i.height(), i.into_rgba8().into_raw()),
        Err(_) => crate::imagecodec::decode(bytes)?,
    };
    let mut out = Vec::with_capacity(8 + px.len());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    if flip {
        px.chunks_exact(w as usize * 4).rev().for_each(|row| out.extend_from_slice(row));
    } else {
        out.extend_from_slice(&px);
    }
    Some(out)
}

#[test]
fn flips_rows() {
    let img = image::RgbaImage::from_raw(1, 2, vec![1, 2, 3, 255, 4, 5, 6, 255]).expect("2 pixels");
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png).expect("png");
    let size = [1, 0, 0, 0, 2, 0, 0, 0];
    assert_eq!(decode(png.get_ref(), false), Some([&size[..], &[1, 2, 3, 255, 4, 5, 6, 255]].concat()));
    assert_eq!(decode(png.get_ref(), true), Some([&size[..], &[4, 5, 6, 255, 1, 2, 3, 255]].concat()));
    assert_eq!(decode(b"no image", false), None);
}