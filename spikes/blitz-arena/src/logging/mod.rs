//! One logger for the engine and the apps, behind the `log` facade:
//! `log::warn!(target: "net", "...")`. Lines read `HH:MM:SS.mmm LEVEL area: message`.
//!
//! - Areas are the `target`s: net, js, page-console, page-error, render, gpu, media, session, hibernate,
//!   update, telemetry, startup, crash, ... Crates logging through `log` themselves appear
//!   under their crate name (wgpu_core, naga, ...).
//! - SARKO_LOG picks levels: `info`, `net=debug,js=info`, `page-console=info` (comma list of
//!   `level` or `area=level`; levels error, warn, info, debug, trace, off). Unset: warn and
//!   error plus the startup/session/update/telemetry info lines, page console off; test modes
//!   default to info (page console included) on stderr only.
//! - Sinks: stderr when the process has one (a terminal, a redirect, a selftest parent's pipe),
//!   and `<profile>/logs/sarko-YYYY-MM-DD.log` for the browser (5 files of 5 MB per day, 7 days).
//! - Messages are tidied (tidy.rs): data: URLs and base64 runs become their size, long URLs
//!   are shortened, lines stop at 300 chars; identical lines collapse into "(repeated N times)".
//! - page-error: errors and rejections a page did not catch, on by default. They stay in the local
//!   file. While page-console is on they are logged there instead.
//! - Engine warn/error lines (not page-console or page-error: they may hold page text) are also counted by signature for
//!   telemetry when it is on (`collect_signatures`, `take_signatures`).
//!
//! Hazards (CLAUDE.md): the logger, its file handle and its maps are process globals on the
//! system heap; every call formats and stores under `arena::outside`, so a log call from page
//! code inside a tab arena never allocates there.

pub mod fault;
pub mod summary;
pub mod tidy;

use crate::arena;
use log::{Level, LevelFilter, Log, Metadata, Record};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const FILE_MAX: u64 = 5 << 20;
const FILES_PER_DAY: usize = 5;
const KEEP_DAYS: u64 = 7;
/// Distinct telemetry signatures kept between sends.
const MAX_SIGS: usize = 100;
/// sarko's own areas (log targets). A new area must be added here, or it logs errors only.
pub const AREAS: &[&str] = &[
    "anim", "boot", "crash", "devtools", "dnd", "dom", "editing", "embed", "gpu", "hibernate", "host", "image", "input", "js", "load", "media", "net", "page-console", "page-error", "probe", "process", "prof", "render", "session",
    "startup", "telemetry", "ui", "update",
];
const RELEASE_DEFAULT: &str = "warn,startup=info,session=info,update=info,telemetry=info,page-console=off";
const TEST_DEFAULT: &str = "info";

struct Filter {
    default: LevelFilter,
    areas: Vec<(String, LevelFilter)>,
}

impl Filter {
    fn parse(spec: &str, base: Option<Filter>) -> Filter {
        let mut f = base.unwrap_or(Filter { default: LevelFilter::Warn, areas: Vec::new() });
        for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part.split_once('=') {
                Some((area, level)) => {
                    if let Ok(l) = level.trim().parse() {
                        f.areas.retain(|(a, _)| a != area.trim());
                        f.areas.push((area.trim().to_string(), l));
                    }
                }
                None => {
                    if let Ok(l) = part.parse() {
                        f.default = l;
                    }
                }
            }
        }
        f
    }

    /// Third-party crates (any area not in AREAS) log errors only unless SARKO_LOG names them:
    /// their warnings (simplecss skipping @media, wgpu notes) are noise to sarko users.
    fn level(&self, area: &str) -> LevelFilter {
        let own = AREAS.contains(&area);
        self.areas.iter().find(|(a, _)| a == area).map_or(if own { self.default } else { self.default.min(LevelFilter::Error) }, |(_, l)| *l)
    }

    fn max(&self) -> LevelFilter {
        self.areas.iter().map(|(_, l)| *l).fold(self.default, std::cmp::max)
    }
}

struct LogFile {
    dir: PathBuf,
    day: String,
    file: Option<std::fs::File>,
    size: u64,
}

impl LogFile {
    fn path(&self, day: &str, k: usize) -> PathBuf {
        self.dir.join(if k == 0 { format!("sarko-{day}.log") } else { format!("sarko-{day}.{k}.log") })
    }

    fn write(&mut self, day: &str, line: &str) {
        if self.day != day || self.file.is_none() {
            self.day = day.to_string();
            self.file = std::fs::OpenOptions::new().create(true).append(true).open(self.path(day, 0)).ok();
            self.size = self.file.as_ref().and_then(|f| f.metadata().ok()).map_or(0, |m| m.len());
        }
        if self.size > FILE_MAX {
            // Roll: .3 -> .4, ..., .log -> .1; the oldest falls off.
            self.file = None;
            for k in (0..FILES_PER_DAY - 1).rev() {
                let _ = std::fs::rename(self.path(day, k), self.path(day, k + 1));
            }
            self.file = std::fs::OpenOptions::new().create(true).append(true).open(self.path(day, 0)).ok();
            self.size = 0;
        }
        if let Some(f) = self.file.as_mut() {
            if f.write_all(line.as_bytes()).is_ok() {
                self.size += line.len() as u64;
            }
        }
    }
}

struct State {
    filter: Filter,
    file: Option<LogFile>,
    stderr: bool,
    /// Last line written (level, area, message) and how often it came again since.
    last: (Level, String, String),
    repeats: u32,
    sigs: HashMap<(Level, String), u32>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static SIGS_ON: AtomicBool = AtomicBool::new(false);

struct Logger;
static LOGGER: Logger = Logger;

/// Does this process have a stderr worth writing to (a console or a redirect)?
fn has_stderr() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
        // SAFETY: plain query of this process's standard handle.
        let h = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        !h.is_null() && h != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE
    }
    #[cfg(not(windows))]
    true
}

/// Local wall-clock time: (YYYY-MM-DD, HH:MM:SS.mmm).
pub fn now_local() -> (String, String) {
    #[cfg(windows)]
    {
        // SAFETY: GetLocalTime fills the struct it is given.
        let t = unsafe {
            let mut t = std::mem::zeroed::<windows_sys::Win32::Foundation::SYSTEMTIME>();
            windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
            t
        };
        (format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay), format!("{:02}:{:02}:{:02}.{:03}", t.wHour, t.wMinute, t.wSecond, t.wMilliseconds))
    }
    #[cfg(not(windows))]
    {
        // ponytail: UTC off Windows (no tz database in std); use localtime_r if it matters.
        let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let (secs, ms) = (d.as_secs(), d.subsec_millis());
        let (days, s) = (secs / 86400, secs % 86400);
        let (y, m, dd) = civil_from_days(days as i64);
        (format!("{y:04}-{m:02}-{dd:02}"), format!("{:02}:{:02}:{:02}.{ms:03}", s / 3600, s / 60 % 60, s % 60))
    }
}

/// Days since 1970-01-01 to (year, month, day) (Howard Hinnant's algorithm).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

/// The area of a record: our short targets as they are, a crate's module path by its crate.
fn area<'a>(target: &'a str) -> &'a str {
    target.split("::").next().unwrap_or(target)
}

impl State {
    fn emit(&mut self, level: Level, area: &str, msg: &str) {
        let (day, time) = now_local();
        let line = format!("{time} {:<5} {area}: {msg}\n", level.as_str());
        if self.stderr {
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
        if let Some(f) = self.file.as_mut() {
            f.write(&day, &line);
        }
    }

    fn flush_repeats(&mut self) {
        if self.repeats > 0 {
            let (level, area, _) = self.last.clone();
            let n = std::mem::take(&mut self.repeats);
            self.emit(level, &area, &format!("(repeated {n} times)"));
        }
    }
}

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        STATE.lock().ok().and_then(|g| g.as_ref().map(|s| m.level() <= s.filter.level(area(m.target())))).unwrap_or(false)
    }

    fn log(&self, r: &Record) {
        arena::outside(|| {
            let area = area(r.target());
            let on = STATE.lock().ok().and_then(|g| g.as_ref().map(|s| r.level() <= s.filter.level(area)));
            if on != Some(true) {
                return;
            }
            // Formatted before taking the lock: a Display impl that logs must not deadlock.
            let raw = r.args().to_string();
            let Ok(mut g) = STATE.lock() else { return };
            let Some(s) = g.as_mut() else { return };
            if SIGS_ON.load(Relaxed) && r.level() <= Level::Warn && !area.starts_with("page-") {
                if let Some(sig) = tidy::signature(area, &raw) {
                    let n = s.sigs.len();
                    if let Some(c) = s.sigs.get_mut(&(r.level(), sig.clone())) {
                        *c += 1;
                    } else if n < MAX_SIGS {
                        s.sigs.insert((r.level(), sig), 1);
                    }
                }
            }
            let msg = tidy::tidy(&raw);
            if s.last.0 == r.level() && s.last.1 == area && s.last.2 == msg {
                s.repeats += 1;
                return;
            }
            s.flush_repeats();
            s.emit(r.level(), area, &msg);
            s.last = (r.level(), area.to_string(), msg);
        });
    }

    fn flush(&self) {
        arena::outside(|| {
            if let Ok(mut g) = STATE.lock() {
                if let Some(s) = g.as_mut() {
                    s.flush_repeats();
                }
            }
        });
    }
}

/// Install the logger. `dir`: the profile folder (log files under `<dir>/logs`), None for no
/// file (tests, content processes). Call once, early, outside every arena.
pub fn init(dir: Option<&Path>, test_mode: bool) {
    arena::outside(|| {
        let spec = std::env::var("SARKO_LOG").unwrap_or_default();
        let base = Filter::parse(if test_mode { TEST_DEFAULT } else { RELEASE_DEFAULT }, None);
        let filter = Filter::parse(&spec, Some(base));
        let file = dir.map(|d| {
            let dir = d.join("logs");
            let _ = std::fs::create_dir_all(&dir);
            prune(&dir);
            LogFile { dir, day: String::new(), file: None, size: 0 }
        });
        log::set_max_level(filter.max());
        *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(State { filter, file, stderr: has_stderr(), last: (Level::Trace, String::new(), String::new()), repeats: 0, sigs: HashMap::new() });
        let _ = log::set_logger(&LOGGER);
    });
}

/// Delete log files older than KEEP_DAYS.
fn prune(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() > KEEP_DAYS * 86400);
        if old && e.file_name().to_string_lossy().starts_with("sarko-") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// The folder log files go to, if this process writes any.
pub fn log_dir() -> Option<PathBuf> {
    STATE.lock().ok()?.as_ref()?.file.as_ref().map(|f| f.dir.clone())
}

static RUNNING: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Deaths the crash handlers never see (stack overflow, failed allocation, fail-fast, a kill).
/// Rust reports the first two on stderr, which a GUI process does not have, so it goes to
/// `logs/stderr.log`; the `running` marker catches the rest. True when the previous run left
/// the marker behind, i.e. never reached `clean_exit`, and crash.log has no line of its own for it.
pub fn watch_exit(dir: &Path) -> bool {
    let marker = dir.join("running");
    let unclean = marker.exists();
    // The marker is written once, at the start: a newer crash.log holds that run's crash.
    let written = |p: &Path| p.metadata().and_then(|m| m.modified()).ok();
    let known = unclean && written(&dir.join("crash.log")) > written(&marker);
    if unclean {
        crate::arena::verify_all(); // the last run may have left a snapshot half written
        log::error!(target: "crash", "the previous run did not exit cleanly (it crashed or was ended); see logs/stderr.log");
    }
    let _ = std::fs::write(&marker, b"");
    let _ = RUNNING.set(marker);
    #[cfg(windows)]
    if !has_stderr() {
        use std::os::windows::io::IntoRawHandle;
        use windows_sys::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE};
        if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("logs").join("stderr.log")) {
            // SAFETY: the handle is a file this process owns and never closes.
            unsafe { SetStdHandle(STD_ERROR_HANDLE, f.into_raw_handle() as _) };
        }
    }
    unclean && !known
}

/// The run is ending normally: the next start reports nothing.
pub fn clean_exit() {
    if let Some(m) = RUNNING.get() {
        let _ = std::fs::remove_file(m);
    }
}

/// Write a line even when the logger lock may be held (crash handlers): falls back to stderr.
pub fn crash_line(msg: &str) {
    arena::outside(|| match STATE.try_lock() {
        Ok(mut g) => match g.as_mut() {
            Some(s) => {
                s.flush_repeats();
                s.emit(Level::Error, "crash", msg);
            }
            None => eprintln!("{msg}"),
        },
        Err(_) => eprintln!("{msg}"),
    });
}

/// Telemetry: start (or stop) counting warn/error signatures.
pub fn collect_signatures(on: bool) {
    SIGS_ON.store(on, Relaxed);
}

/// Telemetry: the signatures counted since the last call, as (level, signature, count).
pub fn take_signatures() -> Vec<(Level, String, u32)> {
    arena::outside(|| {
        let Ok(mut g) = STATE.lock() else { return Vec::new() };
        g.as_mut().map(|s| s.sigs.drain().map(|((l, sig), n)| (l, sig, n)).collect()).unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn filter_spec() {
        let base = super::Filter::parse(super::RELEASE_DEFAULT, None);
        assert_eq!(base.level("net"), log::LevelFilter::Warn);
        assert_eq!(base.level("session"), log::LevelFilter::Info);
        assert_eq!(base.level("page-console"), log::LevelFilter::Off);
        assert_eq!((super::area("page-error"), base.level("page-error")), ("page-error", log::LevelFilter::Warn));
        let f = super::Filter::parse("net=debug,page-console=info", Some(base));
        assert_eq!(f.level("net"), log::LevelFilter::Debug);
        assert_eq!(f.level("page-console"), log::LevelFilter::Info);
        assert_eq!(f.max(), log::LevelFilter::Debug);
        assert_eq!(f.level("simplecss"), log::LevelFilter::Error);
        assert_eq!(super::civil_from_days(20445), (2025, 12, 23));
    }
}

/// A backtrace for the log: symbol names only (no file paths, which hold user names), without
/// the panic and backtrace machinery, at most 16 frames.
pub fn short_backtrace() -> String {
    let bt = std::backtrace::Backtrace::force_capture().to_string();
    let frames: Vec<&str> = bt
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("at "))
        .filter_map(|l| l.split_once(": ").map(|(_, sym)| sym))
        .filter(|s| !["std::", "core::", "backtrace", "alloc::", "__", "rust_begin_unwind", "blitz_arena::logging"].iter().any(|p| s.starts_with(p)))
        .take(16)
        .collect();
    format!("backtrace: {}", frames.join(" < "))
}
