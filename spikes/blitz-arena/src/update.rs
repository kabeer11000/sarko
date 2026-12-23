//! Release identity and self-update.
//!
//! A release build carries its tag (`SARKO_RELEASE_TAG=alpha-YYYYMMDD-N`, set by
//! scripts/release-alpha.sh at build time); development builds have none and never update,
//! install themselves or send telemetry.
//!
//! Update: once per start (after `CHECK_DELAY`, on a helper thread, system heap only), ask
//! GitHub for the latest release; when its tag is newer, download the gzipped exe for this
//! OS/arch (`asset_name`), check its SHA-256 (GitHub's asset digest, else a `<asset>.sha256`
//! file), and swap it in place: the running exe is renamed to `<exe>.old` (Windows and Unix
//! both allow renaming a running executable) and the new one takes its name, so the next
//! start runs it. `cleanup` deletes the `.old` file on the following start.
//! Off with the "Updates" setting or SARKO_UPDATE=0.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// This build's release tag, None for development builds.
pub const TAG: Option<&str> = option_env!("SARKO_RELEASE_TAG");
const REPO: &str = "kabeer11000/sarko";
const CHECK_DELAY: Duration = Duration::from_secs(20);

/// "alpha-20261223-3" (or a development build's crate version) for the about page and telemetry.
pub fn version() -> &'static str {
    TAG.unwrap_or(concat!("dev-", env!("CARGO_PKG_VERSION")))
}

/// (date, n) of "alpha-YYYYMMDD-N"; None for any other tag.
fn tag_order(tag: &str) -> Option<(u32, u32)> {
    let mut it = tag.strip_prefix("alpha-")?.split('-');
    let date = it.next()?.parse().ok()?;
    let n = it.next()?.parse().ok()?;
    it.next().is_none().then_some((date, n))
}

/// Whether `latest` is a newer release than `current`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((tag_order(latest), tag_order(current)), (Some(l), Some(c)) if l > c)
}

/// The release asset for this platform: "sarko-windows-x64.exe.gz", "sarko-linux-x64.gz", ...
pub fn asset_name() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        a => a,
    };
    format!("sarko-{}-{arch}{}.gz", std::env::consts::OS, std::env::consts::EXE_SUFFIX)
}

fn old_path(exe: &Path) -> PathBuf {
    let mut s = exe.as_os_str().to_owned();
    s.push(".old");
    PathBuf::from(s)
}

/// At start: the exe an earlier update or install replaced is no longer running.
pub fn cleanup() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(old_path(&exe));
    }
}

/// Put `new` (a complete exe beside `target`) in `target`'s place, also while `target` runs:
/// `target` moves to `<target>.old`, then `new` is renamed to `target`. On failure the old exe
/// is put back.
pub fn swap_in(new: &Path, target: &Path) -> std::io::Result<()> {
    let old = old_path(target);
    let _ = std::fs::remove_file(&old);
    let had = target.exists();
    if had {
        std::fs::rename(target, &old)?;
    }
    if let Err(e) = std::fs::rename(new, target) {
        if had {
            let _ = std::fs::rename(&old, target);
        }
        return Err(e);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// The tag of an update installed by this run, until the chrome shows it (`take_ready`).
static READY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
static HAS_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Once, after an update was swapped in: its tag (the app loop asks every tick, lock-free).
pub fn take_ready() -> Option<String> {
    if !HAS_READY.swap(false, std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    // System heap: the tag is formatted into chrome state outside every arena.
    crate::arena::outside(|| READY.lock().ok()?.take())
}

/// Check for an update in the background (release builds, unless turned off).
pub fn start(enabled: bool) {
    let Some(current) = TAG else { return };
    if !enabled || std::env::var("SARKO_UPDATE").as_deref() == Ok("0") {
        return;
    }
    let spawned = std::thread::Builder::new().name("update".into()).spawn(move || {
        std::thread::sleep(CHECK_DELAY);
        match check_and_install(current) {
            Ok(Some(tag)) => {
                log::info!(target: "update", "{tag} installed; it runs from the next start");
                crate::install::set_version(&tag);
                if let Ok(mut r) = READY.lock() {
                    *r = Some(tag);
                    HAS_READY.store(true, std::sync::atomic::Ordering::Release);
                }
            }
            Ok(None) => log::info!(target: "update", "{current} is the latest release"),
            Err(e) => log::warn!(target: "update", "update check failed: {e}"),
        }
    });
    if let Err(e) = spawned {
        log::warn!(target: "update", "no update thread: {e}");
    }
}

/// Some(tag) when a newer release was downloaded and swapped in.
fn check_and_install(current: &str) -> Result<Option<String>, String> {
    let client = crate::net::plain_client(Duration::from_secs(900))?;
    let get = |url: &str| client.get(url).header("accept", "application/vnd.github+json").send().and_then(|r| r.error_for_status()).map_err(|e| e.to_string());
    let rel: serde_json::Value = get(&format!("https://api.github.com/repos/{REPO}/releases/latest"))?.text().map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))?;
    let tag = rel["tag_name"].as_str().ok_or("release without a tag")?;
    if !is_newer(tag, current) {
        return Ok(None);
    }
    let assets = rel["assets"].as_array().ok_or("release without assets")?;
    let find = |name: &str| assets.iter().find(|a| a["name"].as_str() == Some(name));
    let name = asset_name();
    let asset = find(&name).ok_or_else(|| format!("{tag} has no {name}"))?;
    let url = asset["browser_download_url"].as_str().ok_or("asset without a URL")?;
    let want = match asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")) {
        Some(d) => d.to_ascii_lowercase(),
        None => {
            let sums = find(&format!("{name}.sha256")).and_then(|a| a["browser_download_url"].as_str()).ok_or("no checksum for the update")?;
            let text = get(sums)?.text().map_err(|e| e.to_string())?;
            text.split_whitespace().next().ok_or("empty checksum file")?.to_ascii_lowercase()
        }
    };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut new = exe.as_os_str().to_owned();
    new.push(".new");
    let new = PathBuf::from(new);
    let res = download(get(url)?, &new, &want).and_then(|_| swap_in(&new, &exe).map_err(|e| format!("replace {}: {e}", exe.display())));
    if res.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    res.map(|_| Some(tag.to_string()))
}

/// Gunzip `body` into `out`, hashing the compressed bytes; Err unless the hash is `want` and
/// the result looks like an executable.
fn download(body: impl Read, out: &Path, want: &str) -> Result<(), String> {
    let mut hashed = Hashing { inner: body, ctx: ring::digest::Context::new(&ring::digest::SHA256) };
    let mut f = std::fs::File::create(out).map_err(|e| e.to_string())?;
    let mut gz = flate2::read::GzDecoder::new(&mut hashed);
    let mut head = [0u8; 4];
    gz.read_exact(&mut head).map_err(|e| e.to_string())?;
    f.write_all(&head).map_err(|e| e.to_string())?;
    let n = std::io::copy(&mut gz, &mut f).map_err(|e| e.to_string())?;
    drop(gz);
    // Whatever follows the gzip member still counts for the hash.
    std::io::copy(&mut hashed, &mut std::io::sink()).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())?;
    let got: String = hashed.ctx.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        return Err(format!("checksum mismatch: got {got}, want {want}"));
    }
    let exe_magic = if cfg!(windows) { head.starts_with(b"MZ") } else if cfg!(target_os = "macos") { head == [0xcf, 0xfa, 0xed, 0xfe] } else { head == *b"\x7fELF" };
    if !exe_magic || n < 1 << 20 {
        return Err("download is not an executable".into());
    }
    Ok(())
}

struct Hashing<R> {
    inner: R,
    ctx: ring::digest::Context,
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.ctx.update(&buf[..n]);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_assets() {
        assert!(is_newer("alpha-20261224-1", "alpha-20261223-9"));
        assert!(is_newer("alpha-20261223-10", "alpha-20261223-9"));
        assert!(!is_newer("alpha-20261223-3", "alpha-20261223-3"));
        assert!(!is_newer("v1.0", "alpha-20261223-3"));
        assert!(!is_newer("alpha-20261224-1-rc", "alpha-20261223-3"));
        assert!(asset_name().starts_with("sarko-") && asset_name().ends_with(".gz"));
    }

    #[test]
    fn download_checks_hash_and_swap_replaces() {
        let dir = std::env::temp_dir().join(format!("sarko-update-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let magic: &[u8] = if cfg!(windows) { b"MZ\0\0" } else if cfg!(target_os = "macos") { &[0xcf, 0xfa, 0xed, 0xfe] } else { b"\x7fELF" };
        let mut exe = magic.to_vec();
        exe.resize(2 << 20, 7);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&exe).unwrap();
        let gz = gz.finish().unwrap();
        let sum: String = ring::digest::digest(&ring::digest::SHA256, &gz).as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let new = dir.join("sarko.exe.new");
        assert!(download(&gz[..], &new, &"0".repeat(64)).is_err());
        download(&gz[..], &new, &sum).unwrap();
        let target = dir.join("sarko.exe");
        std::fs::write(&target, b"old").unwrap();
        swap_in(&new, &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), exe);
        assert_eq!(std::fs::read(old_path(&target)).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
