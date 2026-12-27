//! sarko patch: compiled DXIL kept on disk, so shaders are not recompiled at every launch
//! (wgpu has no D3D12 pipeline cache). Std only, so its test runs alone:
//! `rustc --edition 2021 --test src/dx12/sarko_cache.rs -o t && ./t`.
//!
//! Files are untrusted input: bounded read, checksum, and the whole key (compiler, options,
//! HLSL) is stored and compared, so a hash collision or a damaged file is only a miss.
//! File: magic, key length (u32 LE), key, DXIL container, checksum of all before it (u64 LE).

use std::hash::{DefaultHasher, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::OnceLock;
use std::vec::Vec;
use std::{format, fs};

const MAGIC: &[u8; 8] = b"SRKDXIL1";
const MAX_ENTRY: u64 = 4 << 20;
const MAX_TOTAL: u64 = 32 << 20;

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Where to keep compiled shaders; unset means no disk cache. The first call wins.
pub fn set_dir(dir: PathBuf) {
    let _ = DIR.set(dir);
}

pub(crate) fn load(key: &[u8]) -> Option<Vec<u8>> {
    load_in(DIR.get()?, key)
}

pub(crate) fn store(key: &[u8], blob: &[u8]) {
    if let Some(dir) = DIR.get() {
        // A full or read-only disk only costs the next launch a compile.
        let _ = store_in(dir, key, blob, MAX_TOTAL);
    }
}

fn hash(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(bytes);
    h.finish()
}

fn path(dir: &Path, key: &[u8]) -> PathBuf {
    dir.join(format!("{:016x}.dxil", hash(key)))
}

fn load_in(dir: &Path, key: &[u8]) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let file = fs::File::open(path(dir, key)).ok()?;
    file.take(MAX_ENTRY + 1).read_to_end(&mut data).ok()?;
    if data.len() as u64 > MAX_ENTRY {
        return None;
    }
    let (body, sum) = data.split_at(data.len().checked_sub(8)?);
    if sum != hash(body).to_le_bytes() {
        return None;
    }
    let rest = body.strip_prefix(MAGIC)?;
    let len = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
    let rest = &rest[4..];
    let blob = rest.get(len..)?;
    (rest[..len] == *key && blob.starts_with(b"DXBC")).then(|| blob.to_vec())
}

fn store_in(dir: &Path, key: &[u8], blob: &[u8], cap: u64) -> std::io::Result<()> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let mut data = Vec::with_capacity(20 + key.len() + blob.len());
    data.extend_from_slice(MAGIC);
    data.extend_from_slice(&(key.len() as u32).to_le_bytes());
    data.extend_from_slice(key);
    data.extend_from_slice(blob);
    data.extend_from_slice(&hash(&data).to_le_bytes());
    if data.len() as u64 > MAX_ENTRY.min(cap) {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Relaxed)));
    let done = fs::write(&tmp, &data).and_then(|()| fs::rename(&tmp, path(dir, key)));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done?;
    prune(dir, cap)
}

/// Delete the oldest entries until the folder fits `cap`.
// ponytail: age is the write time, not the last use; touch on load if eviction ever churns.
fn prune(dir: &Path, cap: u64) -> std::io::Result<()> {
    let mut files: Vec<_> = fs::read_dir(dir)?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "dxil" || x == "tmp"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, len, file) in files {
        if total <= cap {
            break;
        }
        if fs::remove_file(file).is_ok() {
            total -= len;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_damage_and_cap() {
        let dir = std::env::temp_dir().join(format!("sarko-dxil-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        store_in(&dir, b"k1", b"DXBCone", MAX_TOTAL).unwrap();
        assert_eq!(load_in(&dir, b"k1").as_deref(), Some(&b"DXBCone"[..]));
        assert_eq!(load_in(&dir, b"k2"), None);
        // Another key's file under this name (collision): the stored key decides.
        fs::copy(path(&dir, b"k1"), path(&dir, b"k2")).unwrap();
        assert_eq!(load_in(&dir, b"k2"), None);
        let good = fs::read(path(&dir, b"k1")).unwrap();
        for bad in [&good[..0], &good[..7], &good[..good.len() - 1], &[0u8; 64][..]] {
            fs::write(path(&dir, b"k1"), bad).unwrap();
            assert_eq!(load_in(&dir, b"k1"), None);
        }
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 1;
            fs::write(path(&dir, b"k1"), &bad).unwrap();
            assert_eq!(load_in(&dir, b"k1"), None);
        }
        // A key length past the end, with a valid checksum.
        let mut bad = [&MAGIC[..], &u32::MAX.to_le_bytes(), b"k1DXBC"].concat();
        bad.extend_from_slice(&hash(&bad).to_le_bytes());
        fs::write(path(&dir, b"k1"), bad).unwrap();
        assert_eq!(load_in(&dir, b"k1"), None);
        for k in 0..20u8 {
            store_in(&dir, &[k], b"DXBCxxxxxxxxxxxxxxxx", 200).unwrap();
        }
        let total: u64 = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum();
        assert!(total <= 200, "{total}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
