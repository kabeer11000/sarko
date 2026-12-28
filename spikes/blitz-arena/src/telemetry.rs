//! Anonymous product telemetry to the sarko analytics service (services/analytics: the
//! accepted fields and their checks are listed there).
//!
//! Sent: a random install id (`<profile>/install-id`, not derived from the machine or user),
//! the release tag, OS/arch, and events: start (first frame ms, cold/warm), session restore
//! (tabs, ms), crashes of the previous runs (from crash.log: "panic <file:line>" or
//! "exception <code>"), and warn/error log signatures (src/logging/tidy.rs strips URLs, paths,
//! numbers and quoted text), and under `session`: GPU name and backend, thread count and window
//! size with the time until the GPU was ready, and frames over 100 ms (at most one per 5 s) as
//! their slowest phase (input, net, script, frames, sleep, devtools, checkpoint, tick, resolve,
//! paint, chrome, handoff, or a render-thread phase). Never URLs, page content, cookies or typed text.
//!
//! Release builds only (update::TAG), never in test modes; off with the "Usage statistics"
//! setting or SARKO_TELEMETRY=0. Events queue in memory (outside every arena) and a helper
//! thread posts them `FIRST_SEND` after the start and then every `SEND_EVERY`. Exit never waits
//! for the network (the profile is still locked then): `save` writes what is left to
//! `<profile>/telemetry-pending` and the next start sends it.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

const ENDPOINT: &str = "https://sarko-analytics.onrender.com/v1/events";
const FIRST_SEND: Duration = Duration::from_secs(30);
const SEND_EVERY: Duration = Duration::from_secs(600);
/// Unsent batches kept on disk (runs too short or too offline to send); the oldest go first.
const MAX_PENDING: usize = 8;
/// The service drops batches over 200 events.
const MAX_BATCH: usize = 200;

struct State {
    dir: PathBuf,
    install: String,
    events: Vec<serde_json::Value>,
    /// {version, events} batches earlier runs left unsent.
    carried: Vec<serde_json::Value>,
}

fn pending_path(dir: &Path) -> PathBuf {
    dir.join("telemetry-pending")
}

/// The batches `store_pending` left, removed from disk.
fn take_pending(dir: &Path) -> Vec<serde_json::Value> {
    let path = pending_path(dir);
    let batches = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let _ = std::fs::remove_file(path);
    batches
}

fn store_pending(dir: &Path, batches: &[serde_json::Value]) {
    let keep = &batches[batches.len().saturating_sub(MAX_PENDING)..];
    if !keep.is_empty() && let Ok(b) = serde_json::to_vec(keep) {
        let _ = std::fs::write(pending_path(dir), b);
    }
}

static ON: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<Option<State>> = Mutex::new(None);

fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// 32 hex digits from the OS-seeded std hasher, time and pid: not secret, only unique.
fn new_install_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    (0..2)
        .map(|k| {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(unix_ms() ^ ((std::process::id() as u64) << 32) ^ k);
            format!("{:016x}", h.finish())
        })
        .collect()
}

fn install_id(dir: &Path) -> String {
    let path = dir.join("install-id");
    if let Some(id) = std::fs::read_to_string(&path).ok().map(|s| s.trim().to_string()).filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
        return id;
    }
    let id = new_install_id();
    let _ = std::fs::write(&path, &id);
    id
}

/// Short tag for a crash.log line "<unix time> <what>": "panic src/x.rs:12", "exception 0xc0000005
/// at browser.exe+0x1242130" (logging/fault.rs).
fn crash_tag(line: &str) -> Option<String> {
    let what = line.split_once(' ')?.1.trim();
    let tag = match (what.strip_prefix("exception "), what.strip_prefix("panic ")) {
        (Some(rest), _) => {
            let mut words = rest.split_whitespace();
            let code = words.next()?;
            // An absolute address (older lines) differs in every run.
            match words.nth(1).filter(|place| !place.starts_with("0x")) {
                Some(place) => format!("exception {code} at {place}"),
                None => format!("exception {code}"),
            }
        }
        // Panic locations of dependencies are absolute build-machine paths: keep the last two
        // components ("src/x.rs:12").
        (_, Some(at)) => {
            let at = at.replace('\\', "/");
            let parts: Vec<&str> = at.rsplitn(3, '/').collect();
            format!("panic {}", parts.iter().take(2).rev().copied().collect::<Vec<_>>().join("/"))
        }
        _ => what.to_string(),
    };
    let tag: String = tag.chars().filter(|c| c.is_ascii_alphanumeric() || "_.-:/+ ".contains(*c)).take(64).collect();
    (!tag.is_empty()).then_some(tag)
}

/// crash.log lines appended since the last start (offset kept in `telemetry-crash-offset`).
fn new_crashes(dir: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join("crash.log")).unwrap_or_default();
    let mark = dir.join("telemetry-crash-offset");
    let seen: usize = std::fs::read_to_string(&mark).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let _ = std::fs::write(&mark, text.len().to_string());
    // A shorter file was rotated or cleared: everything in it is new.
    let from = if seen <= text.len() && text.is_char_boundary(seen) { seen } else { 0 };
    text[from..].lines().filter_map(crash_tag).collect()
}

/// Start telemetry for the profile at `dir` (release builds with the setting on).
pub fn init(dir: &Path, enabled: bool) {
    if crate::update::TAG.is_none() || !enabled || std::env::var("SARKO_TELEMETRY").as_deref() == Ok("0") {
        return;
    }
    crate::arena::outside(|| {
        let crashes = new_crashes(dir);
        if let Ok(mut g) = STATE.lock() {
            *g = Some(State { dir: dir.to_path_buf(), install: install_id(dir), events: Vec::new(), carried: take_pending(dir) });
        }
        ON.store(true, Relaxed);
        for c in crashes {
            event("crash", None, None, Some(&c));
        }
        crate::logging::collect_signatures(true);
        let spawned = std::thread::Builder::new().name("telemetry".into()).spawn(|| {
            let mut wait = FIRST_SEND;
            loop {
                std::thread::sleep(wait);
                wait = SEND_EVERY;
                send(Duration::from_secs(20));
            }
        });
        if let Err(e) = spawned {
            log::warn!(target: "telemetry", "no telemetry thread: {e}");
        }
    });
}

/// Queue an event (names the service accepts: start, crash, wake, hibernate, page_load,
/// restore, session). No-op while telemetry is off.
pub fn event(name: &str, ms: Option<f64>, n: Option<u64>, tag: Option<&str>) {
    if !ON.load(Relaxed) {
        return;
    }
    crate::arena::outside(|| {
        let mut e = serde_json::json!({ "name": name, "t": unix_ms() });
        if let Some(ms) = ms {
            e["ms"] = ms.into();
        }
        if let Some(n) = n {
            e["n"] = n.into();
        }
        if let Some(t) = tag {
            e["tag"] = clean_tag(t).into();
        }
        if let Ok(mut g) = STATE.lock()
            && let Some(s) = g.as_mut()
            && s.events.len() < 4 * MAX_BATCH
        {
            s.events.push(e);
        }
    });
}

/// What the service accepts in a tag (services/analytics SHORT): else it drops the field.
fn clean_tag(t: &str) -> String {
    t.chars().filter(|c| c.is_ascii_alphanumeric() || "_.-:/ ".contains(*c)).take(64).collect()
}

static STAGES: Mutex<Vec<(&str, f64)>> = Mutex::new(Vec::new());

/// Time one start-up stage took; the first report of a name counts.
pub fn stage(name: &'static str, took: Duration) {
    crate::arena::outside(|| {
        if let Ok(mut s) = STAGES.lock()
            && s.len() < 16
            && s.iter().all(|(n, _)| *n != name)
        {
            s.push((name, took.as_secs_f64() * 1e3));
        }
    });
}

/// Start-up is over (GPU ready): log the stages and queue one `session` event for each.
pub fn stages_done() {
    crate::arena::outside(|| {
        let Ok(stages) = STAGES.lock().map(|s| s.clone()) else { return };
        for (name, ms) in &stages {
            log::info!(target: "startup", "stage {name}: {ms:.0} ms");
            event("session", Some(*ms), None, Some(&format!("stage {name}")));
        }
    });
}

/// Take everything unsent: (profile, install id, {version, events} batches).
fn drain() -> Option<(PathBuf, String, Vec<serde_json::Value>)> {
    let now = unix_ms();
    let logs = crate::logging::take_signatures().into_iter().map(|(level, sig, n)| {
        let level = if level == log::Level::Error { "error" } else { "warn" };
        serde_json::json!({ "name": "log", "t": now, "level": level, "sig": sig, "n": n })
    });
    let mut g = STATE.lock().ok()?;
    let s = g.as_mut()?;
    let mut events = std::mem::take(&mut s.events);
    events.extend(logs);
    let mut batches = std::mem::take(&mut s.carried);
    batches.extend(events.chunks(MAX_BATCH).map(|c| serde_json::json!({ "version": crate::update::version(), "events": c })));
    Some((s.dir.clone(), s.install.clone(), batches))
}

/// At exit, with the profile still locked: keep what is unsent for the next start.
pub fn save() {
    if !ON.load(Relaxed) {
        return;
    }
    crate::arena::outside(|| {
        if let Some((dir, _, batches)) = drain() {
            store_pending(&dir, &batches);
        }
    });
}

/// Post the queued events and log signatures now, waiting at most `timeout` per request
/// (helper thread).
fn send(timeout: Duration) {
    if !ON.load(Relaxed) {
        return;
    }
    crate::arena::outside(|| {
        let Some((_, install, batches)) = drain() else { return };
        if batches.is_empty() {
            return;
        }
        let Ok(client) = crate::net::plain_client(timeout) else { return };
        let os = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
        for batch in batches {
            let body = serde_json::json!({ "install": install, "version": batch["version"], "os": os, "events": batch["events"] });
            match client.post(ENDPOINT).header("content-type", "application/json").body(body.to_string()).send() {
                Ok(r) if r.status().is_success() => {}
                Ok(r) => log::info!(target: "telemetry", "send: status {}", r.status().as_u16()),
                // Offline: these events are dropped, not retried (they are statistics).
                Err(e) => log::info!(target: "telemetry", "send: {e}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn pending_batches_survive_one_restart() {
        let dir = std::env::temp_dir().join(format!("sarko-telemetry-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let batches: Vec<serde_json::Value> = (0..super::MAX_PENDING + 2).map(|i| serde_json::json!({ "version": "v", "events": [i] })).collect();
        super::store_pending(&dir, &batches);
        assert_eq!(super::take_pending(&dir), batches[2..]);
        assert!(super::take_pending(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_tags_and_ids() {
        assert_eq!(super::crash_tag("1798025273 panic src\\x.rs:12").as_deref(), Some("panic src/x.rs:12"));
        assert_eq!(super::crash_tag("1 panic C:\\Users\\me\\.cargo\\registry\\src\\a\\lib.rs:3").as_deref(), Some("panic a/lib.rs:3"));
        assert_eq!(super::crash_tag("1798025273 exception 0xc0000005 at 0x7ff612345678").as_deref(), Some("exception 0xc0000005"));
        assert_eq!(super::crash_tag("1798025273 exception 0xc0000005 at browser.exe+0x1242130").as_deref(), Some("exception 0xc0000005 at browser.exe+0x1242130"));
        assert_eq!(super::crash_tag("garbage"), None);
        assert_eq!(super::clean_tag("gpu: Intel(R) UHD [Dx12] 8t"), "gpu: IntelR UHD Dx12 8t");
        let id = super::new_install_id();
        assert!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(id, super::new_install_id());
    }
}
