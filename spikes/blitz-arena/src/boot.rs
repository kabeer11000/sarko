//! Boot profile: where a new document's JS setup goes (jsdom::ensure_ctx). Each step's time
//! is added to a process total, read by bench `--only boot` (`take`); `SARKO_BOOT_PROFILE=1`
//! also prints every document's breakdown to stderr. Plain statics with no heap behind them:
//! ensure_ctx runs inside the tab arena, and nothing here may capture arena memory.
//! Findings and numbers: tasks/boot-fast.md.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::time::Instant;

const MAX: usize = 48;

struct Stats {
    names: [&'static str; MAX],
    us: [u64; MAX],
    docs: u64,
}

static STATS: Mutex<Stats> = Mutex::new(Stats { names: [""; MAX], us: [0; MAX], docs: 0 });
/// Parts of the current lap timed deeper down (`sub`), charged separately by the next lap.
static SUBS: Mutex<([(&'static str, u64); 4], usize)> = Mutex::new(([("", 0); 4], 0));
/// 0 unknown, 1 off, 2 on.
static PRINT: AtomicU8 = AtomicU8::new(0);

fn print() -> bool {
    if PRINT.load(Relaxed) == 0 {
        let on = crate::arena::outside(|| std::env::var_os("SARKO_BOOT_PROFILE").is_some());
        PRINT.store(if on { 2 } else { 1 }, Relaxed);
    }
    PRINT.load(Relaxed) == 2
}

/// `SARKO_BOOT_CACHE`: unset = the self-hosted code cache (js_sm/world.rs) and the boot script
/// stencil cache (js_sm/stencil.rs) are on; `0` = both off, `nosh` / `nost` = one off, `nodl` =
/// the cache without delazifications (A/B).
pub fn cache_on(which: &str) -> bool {
    static MODE: Mutex<Option<u8>> = Mutex::new(None);
    let mut m = MODE.lock().unwrap_or_else(|e| e.into_inner());
    let mode = *m.get_or_insert_with(|| {
        crate::arena::outside(|| match std::env::var("SARKO_BOOT_CACHE").as_deref() {
            Ok("0") => 3,
            Ok("nosh") => 1,
            Ok("nost") => 2,
            Ok("nodl") => 4,
            _ => 0,
        })
    });
    let bit = match which {
        "sh" => 1,
        "st" => 2,
        _ => 4,
    };
    mode & bit == 0
}

/// Lap timer over the steps of one boot. Steps are recorded by position, so every boot must
/// lap the same names in the same order (a different order only mislabels the profile).
pub struct Laps {
    start: Instant,
    last: Instant,
    i: usize,
    us: [u64; MAX],
}

impl Laps {
    pub fn start() -> Laps {
        let now = Instant::now();
        Laps { start: now, last: now, i: 0, us: [0; MAX] }
    }

    /// Charge the time since the previous lap to `name`, minus the parts timed by `sub`.
    pub fn lap(&mut self, name: &'static str) {
        let now = Instant::now();
        let mut us = (now - self.last).as_micros() as u64;
        let (subs, n) = std::mem::replace(&mut *SUBS.lock().unwrap_or_else(|e| e.into_inner()), ([("", 0); 4], 0));
        for &(sub, sub_us) in &subs[..n] {
            us = us.saturating_sub(sub_us);
            self.record(sub, sub_us);
        }
        self.record(name, us);
        self.last = now;
    }

    fn record(&mut self, name: &'static str, us: u64) {
        if self.i < MAX {
            self.us[self.i] = us;
            STATS.lock().unwrap_or_else(|e| e.into_inner()).names[self.i] = name;
            self.i += 1;
        }
    }

    pub fn done(self) {
        let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
        for (k, us) in self.us[..self.i].iter().enumerate() {
            s.us[k] += us;
        }
        s.docs += 1;
        let names = s.names;
        drop(s);
        if print() {
            let total = self.start.elapsed().as_micros() as f64 / 1000.0;
            crate::arena::outside(|| {
                let parts: Vec<String> = (0..self.i).map(|k| format!("{} {:.1}", names[k], self.us[k] as f64 / 1000.0)).collect();
                eprintln!("[boot] {total:.1} ms: {}", parts.join(", "));
            });
        }
    }
}

/// Time a part of the current lap since `t` (code under ensure_ctx, e.g. world creation).
pub fn sub(name: &'static str, t: Instant) {
    let us = t.elapsed().as_micros() as u64;
    let mut s = SUBS.lock().unwrap_or_else(|e| e.into_inner());
    if s.1 < s.0.len() {
        let n = s.1;
        s.0[n] = (name, us);
        s.1 += 1;
    }
}

/// Totals since the last call (ms per step, summed over documents) and the document count;
/// resets them. Call outside arenas.
pub fn take() -> (Vec<(&'static str, f64)>, u64) {
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    let out = (0..MAX).filter(|&k| !s.names[k].is_empty()).map(|k| (s.names[k], s.us[k] as f64 / 1000.0)).collect();
    let docs = s.docs;
    s.us = [0; MAX];
    s.docs = 0;
    (out, docs)
}
