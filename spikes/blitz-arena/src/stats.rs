//! Where the engine reports timings and counts. Nothing happens until a host installs a sink
//! (the browser installs its telemetry), so embedders send nothing.
//!
//! Hibernation invariants: two function pointers in a process static, set once from outside
//! every arena; nothing is allocated here.

use std::sync::OnceLock;
use std::time::Duration;

pub struct Sink {
    /// Time one start-up stage took.
    pub stage: fn(&'static str, Duration),
    /// An event: name, milliseconds, count, tag.
    pub event: fn(&str, Option<f64>, Option<u64>, Option<&str>),
}

static SINK: OnceLock<Sink> = OnceLock::new();

/// The first install wins.
pub fn install(sink: Sink) {
    let _ = SINK.set(sink);
}

pub fn stage(name: &'static str, took: Duration) {
    if let Some(s) = SINK.get() {
        (s.stage)(name, took);
    }
}

pub fn event(name: &str, ms: Option<f64>, n: Option<u64>, tag: Option<&str>) {
    if let Some(s) = SINK.get() {
        (s.event)(name, ms, n, tag);
    }
}
