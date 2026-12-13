//! SpiderMonkey side of the S3.2c three-engine benchmark. Same scripts and steps as the V8
//! harness (spikes/v8-arena/src/bench.rs) and the QuickJS one (spikes/v8-arena/bench/qjsbench.c).
//! `sm-arena bench <js-dir> <workload> [--jitless]`, one workload per process so the peak
//! working set belongs to that workload. Production config: helper tasks go to one embedder
//! worker (`SetHelperThreadTaskCallback`), as in the arena path. Switches:
//!   SMA_ARENA=1    everything inside an arena (IAT hooks, JS_Init in the slot)
//!   SMA_THREADS=1  SpiderMonkey's own helper-thread pool instead, for reference

use mozjs::jsapi::{JSGCParamKey, OnNewGlobalHookOption};
use mozjs::jsval::UndefinedValue;
use mozjs::rooted;
use mozjs::rust::{evaluate_script, CompileOptionsWrapper, JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS};
use std::sync::atomic::Ordering::SeqCst;
use std::time::Instant;

const PRELUDE: &str = "globalThis.self = globalThis; globalThis.console = { log() {}, warn() {}, error() {}, info() {} }; 0";
const OCTANE_DRIVER: &str = "var __r = []; BenchmarkSuite.RunSuites({ NotifyResult: function (n, s) { __r.push(s); }, NotifyError: function (n, e) { throw new Error(n + ': ' + e); }, NotifyScore: function () {} }); __r.join(' ')";
const REACT_APP: &str = r#"
function App(n) {
  var rows = [];
  for (var i = 0; i < n; i++)
    rows.push(React.createElement('tr', { key: i, className: i % 2 ? 'odd' : 'even' },
      React.createElement('td', null, 'Row ' + i),
      React.createElement('td', { style: { width: i % 50 } }, String(i * i))));
  return React.createElement('table', null, React.createElement('tbody', null, rows));
}
"#;

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

pub fn peak_working_set_kb() -> usize {
    #[repr(C)]
    #[derive(Default)]
    struct Counters { cb: u32, faults: u32, peak_ws: usize, ws: usize, rest: [usize; 6] }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(p: *mut std::ffi::c_void, c: *mut Counters, cb: u32) -> i32;
    }
    let mut c = Counters { cb: std::mem::size_of::<Counters>() as u32, ..Default::default() };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.peak_ws / 1024
}

/// JS string literal for `s` (for passing large sources into the global without a timed step).
fn js_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    out.push('"');
    for u in s.encode_utf16() {
        match u {
            0x20..=0x7e if u != b'"' as u16 && u != b'\\' as u16 => out.push(u as u8 as char),
            _ => out.push_str(&format!("\\u{u:04x}")),
        }
    }
    out.push('"');
    out
}

pub fn run(dir: &str, w: &str, jitless: bool) {
    let threads = std::env::var_os("SMA_THREADS").is_some();
    if jitless {
        unsafe { mozjs::jsapi::JS::DisableJitBackend() };
    }
    if std::env::var_os("SMA_ARENA").is_some() {
        crate::hooks::install();
        crate::start_worker();
        let a = crate::arena::Arena::create().unwrap();
        crate::hooks::CAPTURE.store(a.slot(), SeqCst);
        crate::WORKER_SLOT.store(a.slot(), SeqCst);
        let line = a.enter(|| run_inner(dir, w, threads));
        crate::drain();
        println!("{line} arena_used_kb={}", a.used() / 1024);
        std::mem::forget(a);
    } else {
        if !threads {
            crate::start_worker();
        }
        println!("{}", run_inner(dir, w, threads));
    }
    crate::exit_now();
}

fn run_inner(dir: &str, w: &str, threads: bool) -> String {
    let read = |n: &str| std::fs::read_to_string(std::path::Path::new(dir).join(n)).unwrap_or_else(|e| panic!("{n}: {e}"));
    let engine = JSEngine::init().expect("JS_Init");
    if !threads {
        unsafe { crate::set_helper_thread_task_callback(crate::dispatch, 1, 8 << 20) };
    }
    let mut rt = Runtime::new(engine.handle());
    let cx = unsafe { rt.cx().raw_cx() };
    let g = unsafe { mozjs::jsapi::JS_NewGlobalObject(cx, &SIMPLE_GLOBAL_CLASS, std::ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*RealmOptions::default()) };
    rooted!(in(cx) let global = g);
    let mut eval = |code: &str| -> String {
        rooted!(&in(rt.cx()) let mut rval = UndefinedValue());
        let opts = CompileOptionsWrapper::new(rt.cx_no_gc(), c"bench.js".to_owned(), 1);
        if evaluate_script(rt.cx(), global.handle(), code, rval.handle_mut(), opts).is_err() {
            eprintln!("exception in workload {w}");
            crate::exit_now();
        }
        let v = rval.get();
        if v.is_string() {
            unsafe { mozjs::conversions::jsstr_to_string(rt.cx_no_gc(), std::ptr::NonNull::new(v.to_string()).unwrap()) }
        } else if v.is_number() {
            v.to_number().to_string()
        } else {
            String::new()
        }
    };
    eval(PRELUDE);
    let (value, unit) = if let Some(name) = w.strip_prefix("octane:") {
        eval("Object.defineProperty(globalThis, 'performance', { value: {}, writable: true, configurable: true });");
        eval(&read("base.js"));
        eval(&read(&format!("{name}.js")));
        (eval(OCTANE_DRIVER).split_whitespace().next().and_then(|x| x.parse::<f64>().ok()).unwrap_or(f64::NAN), "score")
    } else if w == "three-compile" {
        eval(&format!("globalThis.SRC = {}; 0", js_literal(&read("three.js"))));
        let t = Instant::now();
        eval("new Function(SRC), 0");
        (ms(t), "ms")
    } else if w == "three-run" {
        let src = read("three.js");
        let t = Instant::now();
        eval(&src);
        (ms(t), "ms")
    } else {
        let react = read("react.js") + "\n" + &read("react-dom-server.js") + REACT_APP;
        let t = Instant::now();
        eval(&react);
        let load = ms(t);
        match w {
            "react-load" => (load, "ms"),
            "react-first" => {
                let t = Instant::now();
                eval("ReactDOMServer.renderToString(App(1000)).length");
                (ms(t), "ms")
            }
            "react-warm" => {
                for _ in 0..10 {
                    eval("ReactDOMServer.renderToString(App(1000)).length");
                }
                let t = Instant::now();
                eval("var n = 0; for (var k = 0; k < 30; k++) n += ReactDOMServer.renderToString(App(1000)).length; n");
                (ms(t), "ms")
            }
            _ => panic!("unknown workload {w}"),
        }
    };
    let heap_kb = unsafe { mozjs::jsapi::JS_GetGCParameter(cx, JSGCParamKey::JSGC_BYTES) } / 1024;
    let line = format!("RESULT {w} {value:.2} {unit} heap_kb={heap_kb} peak_ws_kb={}", peak_working_set_kb());
    // The runtime and engine are left alive: the process exits right after (exit_now).
    std::mem::forget(rt);
    std::mem::forget(engine);
    line
}
