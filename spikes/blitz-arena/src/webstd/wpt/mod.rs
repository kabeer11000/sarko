//! `browser --selftest --wpt [filter] [--wpt-jobs N] [--wpt-shard i/n]`: run the imported
//! web-platform-tests (tests/wpt/MANIFEST.txt, made by scripts/wpt/import.sh) headless and
//! print pass counts per test, per directory and in total.
//!
//! This process is only a supervisor: N worker processes (`--wpt-child`, child.rs) run the
//! tests, one tab per test, fed one test at a time over stdin. A worker that crashes or hangs
//! (no result by the deadline) is killed and replaced; its test is recorded as CRASH or
//! TIMEOUT and the run continues. `filter` keeps manifest lines containing any of its
//! comma-separated parts (`dom/nodes/,url/`: a part ending in `/` is a directory prefix). `--wpt-shard i/n` (1-based) keeps the
//! directories whose hash falls in shard i, so a directory never splits across machines.
//! SARKO_WPT_OUT=<file> writes a wptreport-style JSON (scripts/wpt/report.py reads it).
//! SARKO_WPT_SERVER=<base url> runs tests/wpt/MANIFEST-server.txt (tests needing Python
//! handlers) against an upstream wptserve instead (scripts/wpt/wptserve.sh).
//! SARKO_WPT_MANIFEST=<file in tests/wpt> picks another list; `sarko-selftest.txt` checks the
//! runner itself (a hanging test is killed and the next one still runs).
//! `--wpt-reftest` (after the filter) runs reftests instead: tests/wpt/MANIFEST-reftest.txt,
//! compared by pixels in the workers (reftest.rs); `sarko-reftest-selftest.txt` checks that mode.
//! Tests and their expectations: tasks/conformance.md.

mod child;
mod driver;
mod reftest;
pub mod serve; // also serves Speedometer (bench --only speedometer)

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

pub use child::main as child_main;

pub fn root() -> PathBuf {
    crate::tests_dir().join("wpt")
}

fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

/// `--wpt-reftest`: reftests instead of testharness tests (reftest.rs).
pub fn reftest_mode() -> bool {
    std::env::args().any(|a| a == "--wpt-reftest")
}

/// Directory of a test URL (no query), the unit of sharding and of the per-directory table.
fn dir_of(url: &str) -> &str {
    let path = url.split('?').next().unwrap_or(url);
    path.rsplit_once('/').map_or("", |(d, _)| d).trim_start_matches('/')
}

fn shard_of(dir: &str, n: u64) -> u64 {
    // FNV-1a: stable across builds and processes, unlike std's hasher.
    dir.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3)) % n
}

/// Manifest lines: `<url>[\t<flags>[\t...]]`, `#` comments; flags `long`, and `ref` for chain
/// references in MANIFEST-reftest.txt (not tests themselves). Returns (url, long).
fn tests(filter: Option<&str>, shard: Option<(u64, u64)>) -> Vec<(String, bool)> {
    let default = if reftest_mode() {
        "MANIFEST-reftest.txt"
    } else if std::env::var_os("SARKO_WPT_SERVER").is_some() {
        "MANIFEST-server.txt"
    } else {
        "MANIFEST.txt"
    };
    let file = std::env::var("SARKO_WPT_MANIFEST").unwrap_or_else(|_| default.into());
    let manifest = std::fs::read_to_string(root().join(file)).unwrap_or_default();
    let parts: Vec<&str> = filter.map_or(Vec::new(), |f| f.split(',').filter(|p| !p.is_empty()).collect());
    manifest
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut cols = l.split('\t');
            let url = cols.next().unwrap_or("").trim();
            let flags: Vec<&str> = cols.next().unwrap_or("").split(',').map(str::trim).collect();
            (!flags.contains(&"ref")).then(|| (if url.starts_with('/') { url.to_string() } else { format!("/{url}") }, flags.contains(&"long")))
        })
        // `dom/` is a directory prefix (not `xdom/`); anything else matches anywhere in the URL.
        .filter(|(u, _)| parts.is_empty() || parts.iter().any(|p| if p.ends_with('/') { u[1..].starts_with(p.trim_start_matches('/')) } else { u.contains(p) }))
        .filter(|(u, _)| shard.is_none_or(|(i, n)| shard_of(dir_of(u), n) == i - 1))
        .collect()
}

enum Msg {
    Result(usize, u64, String),
    Exit(usize, u64),
}

struct Worker {
    proc: Child,
    stdin: ChildStdin,
    generation: u64,
    /// Test index and kill deadline of the test it is running.
    current: Option<(usize, Instant)>,
}

fn spawn(slot: usize, generation: u64, tx: Sender<Msg>) -> Worker {
    let exe = std::env::current_exe().unwrap_or_else(|_| "browser".into());
    // Own data folder per worker: parallel processes must not share caches or session files.
    let data = crate::engine::data_dir().join(format!("wpt{slot}"));
    let mut proc = match Command::new(exe)
        .args(["--selftest", "--wpt-child"])
        .args(reftest_mode().then_some("--wpt-reftest"))
        .env("SARKO_DATA", &data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(p) => p,
        Err(e) => {
            println!("wpt: cannot start a worker process: {e}");
            std::process::exit(1)
        }
    };
    let stdin = proc.stdin.take().expect("piped stdin");
    let stdout = proc.stdout.take().expect("piped stdout");
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Some(r) = line.strip_prefix(child::PREFIX) {
                let _ = tx.send(Msg::Result(slot, generation, r.to_string()));
            }
        }
        let _ = tx.send(Msg::Exit(slot, generation));
    });
    Worker { proc, stdin, generation, current: None }
}

/// (pass, total) of one result: harness errors with no subtests count as one failure; a
/// reftest (status PASS or FAIL, no subtests) counts as one.
fn score(r: &Value) -> (usize, usize) {
    let subs = r["subtests"].as_array().map_or(&[][..], |v| v.as_slice());
    if subs.is_empty() && r["status"] != "OK" {
        return ((r["status"] == "PASS") as usize, 1);
    }
    (subs.iter().filter(|s| s["status"] == "PASS").count(), subs.len())
}

/// Runs the selected tests. Returns (passed, total) subtests.
pub fn run(filter: Option<&str>) -> (usize, usize) {
    // Tests start AudioContexts without a gesture (content processes inherit the variable).
    // SAFETY: the runner sets it before it starts any thread.
    unsafe { std::env::set_var("SARKO_AUTOPLAY", "1") };
    let shard = arg("--wpt-shard").and_then(|s| {
        let (i, n) = s.split_once('/')?;
        Some((i.parse().ok()?, n.parse().ok()?)).filter(|&(i, n): &(u64, u64)| i >= 1 && i <= n)
    });
    let jobs = arg("--wpt-jobs").and_then(|j| j.parse().ok()).unwrap_or(1usize).max(1);
    let tests = tests(filter, shard);
    let n = tests.len();
    let jobs = jobs.min(n.max(1));
    let (tx, rx) = channel();
    let mut workers: Vec<Worker> = (0..jobs).map(|s| spawn(s, 0, tx.clone())).collect();
    let mut results: Vec<Option<Value>> = vec![None; n];
    let (mut next, mut done) = (0, 0);
    let t0 = Instant::now();

    // Child limit: harness timeout plus slack; kill deadline: child limit plus startup slack.
    let limit = |long: bool| if long { 70 } else { 20 };
    let dispatch = |w: &mut Worker, next: &mut usize| {
        if *next < n {
            let (url, long) = &tests[*next];
            // A write to a dead worker fails silently: its Exit message records a CRASH.
            let _ = writeln!(w.stdin, "{url}\t{}", limit(*long)).and_then(|_| w.stdin.flush());
            w.current = Some((*next, Instant::now() + Duration::from_secs(limit(*long) + 15)));
            *next += 1;
        }
    };
    let record = |results: &mut Vec<Option<Value>>, i: usize, r: Value, done: &mut usize| {
        let (p, t) = score(&r);
        let note = match r["status"].as_str() {
            Some("OK" | "PASS") | None => String::new(),
            Some(s) => format!("  {s} {}", r["message"].as_str().unwrap_or("").chars().take(160).collect::<String>()),
        };
        println!("{p:>4}/{t:<4} {}{note}", tests[i].0);
        results[i] = Some(r);
        *done += 1;
    };
    for w in workers.iter_mut() {
        dispatch(w, &mut next);
    }
    while done < n {
        let msg = rx.recv_timeout(Duration::from_millis(200));
        let mut restart = None;
        match msg {
            Ok(Msg::Result(slot, g, line)) if workers[slot].generation == g => {
                if let Some((i, _)) = workers[slot].current.take() {
                    let r = serde_json::from_str(&line).unwrap_or_else(|_| json!({ "status": "ERROR", "message": "unreadable result", "subtests": [] }));
                    record(&mut results, i, r, &mut done);
                }
                dispatch(&mut workers[slot], &mut next);
            }
            Ok(Msg::Exit(slot, g)) if workers[slot].generation == g => restart = Some((slot, "CRASH", "worker process exited")),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {
                let now = Instant::now();
                if let Some(slot) = workers.iter().position(|w| w.current.is_some_and(|(_, d)| now > d)) {
                    restart = Some((slot, "TIMEOUT", "hang: worker killed"));
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if let Some((slot, status, message)) = restart {
            let w = &mut workers[slot];
            let _ = w.proc.kill();
            let _ = w.proc.wait();
            if let Some((i, _)) = w.current.take() {
                let r = json!({ "test": tests[i].0, "status": status, "message": message, "subtests": [], "reftest": reftest_mode() });
                record(&mut results, i, r, &mut done);
            }
            if done < n {
                let g = w.generation + 1;
                *w = spawn(slot, g, tx.clone());
                dispatch(w, &mut next);
            }
        }
    }
    for w in workers.iter_mut() {
        let _ = w.proc.kill();
        let _ = w.proc.wait();
    }

    // Per-directory table.
    let mut dirs: BTreeMap<&str, (usize, usize, usize, usize)> = BTreeMap::new();
    let (mut pass, mut total) = (0, 0);
    for (r, (url, _)) in results.iter().zip(&tests) {
        let Some(r) = r else { continue };
        let (p, t) = score(r);
        let e = dirs.entry(dir_of(url)).or_default();
        e.0 += p;
        e.1 += t;
        e.2 += 1;
        e.3 += (r["status"] != "OK" && r["status"] != "PASS") as usize;
        pass += p;
        total += t;
    }
    println!("\nWPT per directory (pass/total subtests, files, files not OK):");
    for (d, (p, t, f, bad)) in &dirs {
        println!("{p:>6}/{t:<6} {d}  ({f} files, {bad} not OK)");
    }
    println!("WPT TOTAL {pass}/{total} ({n} files, {:.0} s, {jobs} jobs)", t0.elapsed().as_secs_f64());

    if let Some(out) = std::env::var_os("SARKO_WPT_OUT") {
        let upstream = std::fs::read_to_string(root().join("UPSTREAM")).unwrap_or_default();
        let engine = if std::env::var("SARKO_JS").is_ok_and(|v| v == "quickjs") { "quickjs" } else { "spidermonkey" };
        let report = json!({
            "run_info": { "product": "sarko", "js": engine, "upstream": upstream.trim(), "filter": filter, "shard": arg("--wpt-shard"), "reftest": reftest_mode() },
            "results": results.into_iter().flatten().collect::<Vec<_>>(),
        });
        if let Err(e) = std::fs::write(&out, report.to_string()) {
            println!("wpt: cannot write {}: {e}", PathBuf::from(out).display());
        }
    }
    (pass, total)
}
