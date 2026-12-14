//! Shared-memory frames for offscreen views (protocol v3, `create_view {target:
//! "shared_memory"}`). Each view gets one file in the profile's `frames` folder; the host
//! writes every frame into it and sends `frame_ready`. Clients map the file (C, Rust) or read
//! it (Node: `fs.readSync` at `offset`); both see the same OS page cache, no pipe copy.
//!
//! Layout (little endian):
//!   0     magic "SRKF", u32 version 1, u32 slots (2), u32 capacity (pixels per slot)
//!   64    per slot, 64 bytes: u64 seq (written after the pixels), u32 width, u32 height,
//!         u32 damage x, y, width, height
//!   192   slot pixels, `capacity` 0x00RRGGBB u32s each, rows top-down, stride = width * 4
//! Frames alternate between the two slots. A reader that falls two frames behind can read a
//! slot while it is rewritten: check the slot's seq before and after reading (seqlock).
//! Damage is the band of rows that changed since the previous frame (full width).
// ponytail: row-band damage from row hashes (no copy of the last frame kept); column ranges
// and partial writes if hosts composite large, mostly static views.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Positioned write (the file offset is not used).
fn write_at(f: &File, buf: &[u8], at: u64) -> std::io::Result<usize> {
    #[cfg(windows)]
    return std::os::windows::fs::FileExt::seek_write(f, buf, at);
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::write_at(f, buf, at);
}

const SLOTS: u64 = 2;
const HEADER: u64 = 64;
const SLOT_HEADER: u64 = 64;

pub struct Frames {
    path: PathBuf,
    file: File,
    capacity: u64,
    seq: u64,
    /// Hash of every row of the previous frame, and its size.
    rows: Vec<u64>,
    size: (u32, u32),
}

/// What `write` stored: for the `frame_ready` event.
pub struct Sent {
    pub seq: u64,
    pub slot: u32,
    pub offset: u64,
    pub damage: [u32; 4],
    pub copy_ms: f64,
}

impl Frames {
    pub fn create(path: PathBuf) -> Result<Frames, String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Frames { path, file, capacity: 0, seq: 0, rows: Vec::new(), size: (0, 0) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn offset(&self, slot: u64) -> u64 {
        HEADER + SLOTS * SLOT_HEADER + slot * self.capacity * 4
    }

    /// Store a frame of `w` x `h` pixels; None if the file cannot be written.
    pub fn write(&mut self, w: u32, h: u32, px: &[u32]) -> Option<Sent> {
        let t0 = Instant::now();
        let n = w as u64 * h as u64;
        if px.len() as u64 != n || n == 0 {
            return None;
        }
        if n > self.capacity {
            // Grow (the file is rewritten from the header on; clients use `offset`).
            self.capacity = n;
            let mut head = Vec::with_capacity(16);
            for v in [u32::from_le_bytes(*b"SRKF"), 1, SLOTS as u32, n as u32] {
                head.extend(v.to_le_bytes());
            }
            self.file.set_len(self.offset(SLOTS)).ok()?;
            write_at(&self.file, &head, 0).ok()?;
        }
        // Rows that changed since the previous frame.
        let rows: Vec<u64> = px.chunks_exact(w as usize).map(|r| r.iter().fold(0xcbf29ce484222325u64, |h, &p| (h ^ p as u64).wrapping_mul(0x100000001b3))).collect();
        let damage = if self.size != (w, h) {
            [0, 0, w, h]
        } else {
            match (rows.iter().zip(&self.rows).position(|(a, b)| a != b), rows.iter().zip(&self.rows).rposition(|(a, b)| a != b)) {
                (Some(a), Some(b)) => [0, a as u32, w, (b - a + 1) as u32],
                _ => [0, 0, 0, 0],
            }
        };
        self.rows = rows;
        self.size = (w, h);
        self.seq += 1;
        let slot = self.seq % SLOTS;
        let offset = self.offset(slot);
        // SAFETY: u32 pixels viewed as their bytes (no padding, alignment 1 for u8).
        let bytes = unsafe { std::slice::from_raw_parts(px.as_ptr() as *const u8, px.len() * 4) };
        write_at(&self.file, bytes, offset).ok()?;
        let mut sh = Vec::with_capacity(32);
        sh.extend(self.seq.to_le_bytes());
        for v in [w, h, damage[0], damage[1], damage[2], damage[3]] {
            sh.extend(v.to_le_bytes());
        }
        write_at(&self.file, &sh, HEADER + slot * SLOT_HEADER).ok()?;
        Some(Sent { seq: self.seq, slot: slot as u32, offset, damage, copy_ms: t0.elapsed().as_secs_f64() * 1000.0 })
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
