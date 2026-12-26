//! Release identity and self-update.
//!
//! A release build carries its tag (`SARKO_RELEASE_TAG=alpha-YYYYMMDD-N`, set by
//! scripts/release-alpha.sh at build time); development builds have none and never update,
//! install themselves or send telemetry.
//!
//! Update: a helper thread (system heap only) checks `CHECK_DELAY` after the start, then every
//! `CHECK_EVERY`, and whenever the user asks (`check_now`; Settings > About). Each check asks
//! GitHub for the latest release; when its tag is newer, download the gzipped exe for this
//! OS/arch (`asset_name`), check its SHA-256 (GitHub's asset digest, else a `<asset>.sha256`
//! file), and swap it in place: the running exe is renamed to `<exe>.old` (Windows and Unix
//! both allow renaming a running executable) and the new one takes its name, so the next
//! start runs it. `cleanup` deletes the `.old` file on the following start.
//! The "Automatic updates" setting turns the timed checks off (a manual one still works);
//! SARKO_UPDATE=0 turns everything off. `status` is what the UI shows; once an update is
//! swapped in, checks stop (the running exe is now `<exe>.old`) and "Restart to update"
//! (`relaunch`) starts the new one, which restores the session.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// This build's release tag, None for development builds.
pub const TAG: Option<&str> = option_env!("SARKO_RELEASE_TAG");
const REPO: &str = "kabeer11000/sarko";
const CHECK_DELAY: Duration = Duration::from_secs(20);
const CHECK_EVERY: Duration = Duration::from_secs(4 * 3600);
/// Marks the process `relaunch` starts: it waits for the profile lock and restores the session.
pub const RESTARTED: &str = "--restarted";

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

/// `<exe>.old`, `<exe>.old1`, ... : more than one, because a process started before an earlier
/// update still runs from its `.old` file, which then cannot be removed or overwritten.
const OLD_NAMES: u32 = 10;

fn old_path(exe: &Path, n: u32) -> PathBuf {
    let mut s = exe.as_os_str().to_owned();
    s.push(".old");
    if n > 0 {
        s.push(n.to_string());
    }
    PathBuf::from(s)
}

/// At start: the exe an earlier update or install replaced is no longer running.
pub fn cleanup() {
    if let Ok(exe) = std::env::current_exe() {
        for n in 0..OLD_NAMES {
            let _ = std::fs::remove_file(old_path(&exe, n));
        }
    }
}

/// Put `new` (a complete exe beside `target`) in `target`'s place, also while `target` runs:
/// `target` moves to `<target>.old`, then `new` is renamed to `target`. On failure the old exe
/// is put back.
pub fn swap_in(new: &Path, target: &Path) -> std::io::Result<()> {
    // The first name that is free, or can be freed.
    let old = (0..OLD_NAMES)
        .map(|n| old_path(target, n))
        .find(|p| {
            let _ = std::fs::remove_file(p);
            !p.exists()
        })
        .ok_or_else(|| std::io::Error::other("close every sarko window and try again"))?;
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

/// What the updater is doing, for Settings > About and the toolbar.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Status {
    /// Not checked yet (and development builds, which never check).
    #[default]
    Idle,
    Checking,
    UpToDate,
    /// (tag, percent)
    Downloading(String, u8),
    /// Swapped in; the next start runs it.
    Ready(String),
    Failed(String),
}

/// (status, when the last check finished).
static STATE: Mutex<(Status, Option<Instant>)> = Mutex::new((Status::Idle, None));
static CHANGED: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
static AUTO: AtomicBool = AtomicBool::new(true);
static WAKE: OnceLock<SyncSender<()>> = OnceLock::new();
/// The exe's path at start: on Linux current_exe() follows the rename to `.old`.
static EXE: OnceLock<PathBuf> = OnceLock::new();

/// Why this run never updates, None when it can.
pub fn disabled() -> Option<&'static str> {
    if TAG.is_none() {
        Some("This is a development build. It does not update itself.")
    } else if std::env::var("SARKO_UPDATE").as_deref() == Ok("0") {
        Some("Updates are turned off by SARKO_UPDATE=0.")
    } else {
        None
    }
}

pub fn status() -> Status {
    crate::arena::outside(|| STATE.lock().unwrap_or_else(|e| e.into_inner()).0.clone())
}

/// Time since the last finished check.
pub fn checked_ago() -> Option<Duration> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).1.map(|t| t.elapsed())
}

/// An update waits for a restart (lock-free: asked on every chrome rebuild).
pub fn ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// The status changed since the last call.
pub fn take_changed() -> bool {
    CHANGED.swap(false, Ordering::Acquire)
}

/// Publish a status (also the selftest's way to show each state).
pub(crate) fn set_status(s: Status) {
    crate::arena::outside(|| {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        READY.store(matches!(s, Status::Ready(_)), Ordering::Release);
        if matches!(s, Status::UpToDate | Status::Ready(_) | Status::Failed(_)) {
            st.1 = Some(Instant::now());
        }
        st.0 = s;
    });
    CHANGED.store(true, Ordering::Release);
}

/// The "Automatic updates" setting changed; turning it on checks at once.
pub fn set_auto(on: bool) {
    if !AUTO.swap(on, Ordering::Relaxed) && on {
        check_now();
    }
}

/// "Check for updates". No-op where `disabled`, while a check runs and once one is ready.
pub fn check_now() {
    if let Some(wake) = WAKE.get() {
        if matches!(status(), Status::Idle | Status::UpToDate | Status::Failed(_)) {
            set_status(Status::Checking);
            let _ = wake.try_send(());
        }
    }
}

/// Start the update thread (release builds); `auto`: the timed checks.
pub fn start(auto: bool) {
    AUTO.store(auto, Ordering::Relaxed);
    let (Some(current), None) = (TAG, disabled()) else { return };
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = EXE.get_or_init(|| exe);
    let (tx, rx) = sync_channel(1);
    if WAKE.set(tx).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new().name("update".into()).spawn(move || {
        let mut wait = CHECK_DELAY;
        loop {
            match rx.recv_timeout(wait) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) if AUTO.load(Ordering::Relaxed) => set_status(Status::Checking),
                Err(RecvTimeoutError::Timeout) => {
                    wait = CHECK_EVERY;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
            wait = CHECK_EVERY;
            match check_and_install(current, exe) {
                Ok(Some(tag)) => {
                    log::info!(target: "update", "{tag} installed; it runs from the next start");
                    crate::install::set_version(&tag);
                    set_status(Status::Ready(tag));
                    return;
                }
                Ok(None) => {
                    log::info!(target: "update", "{current} is the latest release");
                    set_status(Status::UpToDate);
                }
                Err(e) => {
                    log::warn!(target: "update", "update check failed: {e}");
                    set_status(Status::Failed(e));
                }
            }
        }
    });
    if let Err(e) = spawned {
        log::warn!(target: "update", "no update thread: {e}");
    }
}

/// Check and install before going on, for a build that keeps crashing at start: true when a
/// newer exe is in place (then `relaunch`). Waits `APPLY_WAIT` for an answer, and as long as
/// a download is moving.
pub fn apply_now() -> bool {
    const APPLY_WAIT: Duration = Duration::from_secs(20);
    const APPLY_LIMIT: Duration = Duration::from_secs(300);
    let (Some(current), None) = (TAG, disabled()) else { return false };
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = EXE.get_or_init(|| exe);
    let (tx, rx) = sync_channel(1);
    let spawned = std::thread::Builder::new().name("update-now".into()).spawn(move || {
        let _ = tx.send(check_and_install(current, exe));
    });
    if spawned.is_err() {
        return false;
    }
    let t0 = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(Ok(Some(tag))) => {
                log::warn!(target: "update", "{tag} installed after repeated crashes; restarting into it");
                crate::install::set_version(&tag);
                return true;
            }
            Ok(Ok(None)) => return false,
            Ok(Err(e)) => {
                log::warn!(target: "update", "update check failed: {e}");
                return false;
            }
            Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => {
                let downloading = matches!(status(), Status::Downloading(..));
                if t0.elapsed() >= if downloading { APPLY_LIMIT } else { APPLY_WAIT } {
                    return false;
                }
            }
        }
    }
}

/// The flags a restarted browser keeps: URLs and --fresh would undo the session restore.
fn restart_args(args: impl Iterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = args.filter(|a| a.starts_with("--") && a != "--fresh" && a != RESTARTED).collect();
    v.push(RESTARTED.into());
    v
}

/// After the session is saved, just before exiting: start the (new) exe again.
pub fn relaunch() {
    let Some(exe) = EXE.get().cloned().or_else(|| std::env::current_exe().ok()) else { return };
    if let Err(e) = std::process::Command::new(&exe).args(restart_args(std::env::args().skip(1))).spawn() {
        log::error!(target: "update", "restart {}: {e}", exe.display());
    }
}

/// Some(tag) when a newer release was downloaded and swapped in.
fn check_and_install(current: &str, exe: &Path) -> Result<Option<String>, String> {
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
    let size = asset["size"].as_u64().unwrap_or(0);
    let mut new = exe.as_os_str().to_owned();
    new.push(".new");
    let new = PathBuf::from(new);
    set_status(Status::Downloading(tag.to_string(), 0));
    let body = Progress { inner: get(url)?, got: 0, size, shown: 0, tag };
    let res = download(body, &new, &want).and_then(|_| swap_in(&new, exe).map_err(|e| format!("replace {}: {e}", exe.display())));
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

/// Publishes the download's percentage as it is read.
struct Progress<'a, R> {
    inner: R,
    got: u64,
    size: u64,
    shown: u8,
    tag: &'a str,
}

impl<R: Read> Read for Progress<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.got += n as u64;
        let pct = (self.got * 100).checked_div(self.size).unwrap_or(0).min(100) as u8;
        if pct != self.shown {
            self.shown = pct;
            set_status(Status::Downloading(self.tag.to_string(), pct));
        }
        Ok(n)
    }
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
    fn restart_keeps_flags_only() {
        let args = ["--portable", "https://a.example", "--fresh", RESTARTED].map(String::from);
        assert_eq!(restart_args(args.into_iter()), ["--portable", RESTARTED]);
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
        assert_eq!(std::fs::read(old_path(&target, 0)).unwrap(), b"old");
        // An `.old` that cannot be removed (a process still runs from it): the next name is used.
        let stuck = old_path(&target, 0);
        std::fs::remove_file(&stuck).unwrap();
        std::fs::create_dir_all(stuck.join("busy")).unwrap();
        std::fs::write(&new, b"newer").unwrap();
        swap_in(&new, &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"newer");
        assert_eq!(std::fs::read(old_path(&target, 1)).unwrap(), exe);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
