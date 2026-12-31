//! Script time limit for SpiderMonkey: the outermost
//! engine entry arms a deadline (`js::time_limit_ms`, default 10 s here); a timer thread asks
//! the context to run its interrupt callback once the deadline passes, and the callback ends
//! the script (uncatchable) and reports it. The callback lives in the exe image, so the
//! pointer the runtime stores survives hibernation.
//!
//! The callback also ends a script that fills its tab's memory slot: running out would abort
//! the browser, and the tab is only unloaded (`App::discard_full`) between turns. The arena
//! allocator raises `arena::pressure::HIT` past the limit and the timer then interrupts.
//! Interrupts are requested only for a reason: WebAssembly takes one as a trap.

use mozjs::jsapi::JSContext;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering::SeqCst};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Deadline in ms since `start()`, 0 = disarmed.
static DEADLINE: AtomicU64 = AtomicU64::new(0);
static LIMIT: AtomicU64 = AtomicU64::new(0);
static CX: AtomicPtr<JSContext> = AtomicPtr::new(std::ptr::null_mut());
/// When the running entry was armed (framelog::now_us), 0 = none.
static ARMED_US: AtomicU64 = AtomicU64::new(0);

fn start() -> Instant {
    static T0: OnceLock<Instant> = OnceLock::new();
    *T0.get_or_init(Instant::now)
}

fn now_ms() -> u64 {
    start().elapsed().as_millis() as u64 + 1
}

fn spawn_timer() {
    static SPAWNED: OnceLock<()> = OnceLock::new();
    SPAWNED.get_or_init(|| {
        crate::arena::outside(|| {
            crate::arena::pressure::LIMIT.store(crate::engine::slot_limit(), SeqCst);
            std::thread::Builder::new()
                .name("sm-watchdog".into())
                .spawn(|| {
                    // SARKO_JS_SAMPLE=<ms> (1 = the default 300 ms): sampling interval.
                    let every = std::env::var("SARKO_JS_SAMPLE").ok().map(|v| v.parse::<u64>().unwrap_or(300)).map(|v| if v <= 1 { 300 } else { v.max(5) });
                    let sample = every.is_some();
                    let (every, tick) = (every.unwrap_or(300), every.unwrap_or(300).min(50));
                    // SARKO_ARENA_STATS: what fills the tab at each 512 MB more.
                    let mut next = std::env::var_os("SARKO_ARENA_STATS").map(|_| 512 << 20);
                    loop {
                        std::thread::sleep(Duration::from_millis(tick));
                        let d = DEADLINE.load(SeqCst);
                        let cx = CX.load(SeqCst);
                        if let (Some(n), Some(slot)) = (next.as_mut(), crate::arena::slot_of(cx as usize)) {
                            if d != 0 && crate::arena::stats::used(slot) > *n {
                                crate::logging::fault::what_fills(slot);
                                *n = crate::arena::stats::used(slot) + (512 << 20);
                            }
                        }
                        // SARKO_JS_SAMPLE: print the JS stack of a running script about every `every`
                        // ms (finds runaway loops and recursion; stdout).
                        if sample && d != 0 && !cx.is_null() && now_ms() % every < tick + 10 {
                            SAMPLE.store(true, SeqCst);
                            // Safety: as below.
                            unsafe { mozjs::jsapi::JS_RequestInterruptCallback(cx) };
                        }
                        // The page is being left: its long script ends now.
                        let armed = ARMED_US.load(SeqCst);
                        let leaving = crate::js::LEAVING.load(SeqCst) && armed != 0 && crate::framelog::now_us().saturating_sub(armed) > 500_000;
                        if leaving && d != 0 {
                            DEADLINE.store(1, SeqCst);
                        }
                        // Past the deadline, or a slot is filling up (module docs).
                        if d != 0 && !cx.is_null() && (leaving || crate::arena::pressure::HIT.swap(false, SeqCst) || now_ms() > d) {
                            // Safety: thread-safe by contract (js/public/Interrupt.h); cx is the
                            // context of the running entry. A late request after the entry ended
                            // only makes the next entry's callback find a fresh deadline.
                            unsafe { mozjs::jsapi::JS_RequestInterruptCallback(cx) };
                        }
                    }
                })
                .expect("SpiderMonkey watchdog thread");
        })
    });
}

pub fn arm(cx: *mut JSContext, limit_ms: u64) {
    spawn_timer();
    LIMIT.store(limit_ms, SeqCst);
    CX.store(cx, SeqCst);
    ARMED_US.store(crate::framelog::now_us(), SeqCst);
    DEADLINE.store(now_ms() + limit_ms, SeqCst);
}

/// The entry ended: how long it ran.
pub fn disarm() -> Duration {
    DEADLINE.store(0, SeqCst);
    let t = ARMED_US.swap(0, SeqCst);
    if t == 0 {
        return Duration::ZERO;
    }
    let ran = Duration::from_micros(crate::framelog::now_us().saturating_sub(t));
    crate::framelog::script_ran(ran);
    ran
}

/// JSInterruptCallback: false terminates the running script.
/// Set by the watchdog when SARKO_JS_SAMPLE wants the next interrupt to print the stack.
static SAMPLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub unsafe extern "C" fn interrupt(_cx: *mut JSContext) -> bool {
    if SAMPLE.swap(false, SeqCst) {
        println!("SAMPLE ----");
        // Safety: called on the context's own thread inside its interrupt callback.
        unsafe { mozjs::glue::DumpJSStack(_cx, false, false, false) };
    }
    // ponytail: a script that fills the last SLOT_HEADROOM within one 50 ms tick, or inside one
    // native call, still aborts (SARKO_PROCESS=1 contains that).
    if crate::arena::current_slot().is_some_and(crate::engine::slot_full) {
        let msg = "script terminated: the tab is out of memory";
        crate::js::log(super::current().host, crate::js::UNCAUGHT, msg);
        log::warn!(target: "js", "{msg}");
        crate::arena::current_slot().into_iter().for_each(crate::logging::fault::what_fills);
        return false;
    }
    let d = DEADLINE.load(SeqCst);
    if d == 0 || now_ms() <= d {
        return true;
    }
    DEADLINE.store(0, SeqCst);
    let msg = if crate::js::LEAVING.load(SeqCst) { "script terminated: the page is being left".to_string() } else { format!("script terminated: ran longer than {} ms", LIMIT.load(SeqCst)) };
    crate::js::log(super::current().host, crate::js::UNCAUGHT, &msg);
    // The page console is off in release builds: the owner's log must still say which script
    // froze the browser and for how long.
    let ran_ms = crate::framelog::now_us().saturating_sub(ARMED_US.load(SeqCst)) / 1000;
    let at = mozjs::rust::describe_scripted_caller(&super::wrap(_cx)).map(|c| format!("{}:{}", c.filename.chars().take(200).collect::<String>(), c.line)).unwrap_or_default();
    log::warn!(target: "js", "script killed by the watchdog after {ran_ms} ms in {at}");
    crate::framelog::script_killed();
    false
}
