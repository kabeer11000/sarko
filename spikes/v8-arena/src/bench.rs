//! V8 side of the S3.2 V8-vs-QuickJS benchmark (QuickJS side: bench/qjsbench.c, same steps).
//! `v8-arena bench <js-dir> <workload> [--jitless]`, one workload per process so the peak
//! working set belongs to that workload. Runs with the production flags: single-threaded
//! platform, `--single-threaded`.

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

pub fn run(dir: &str, w: &str, jitless: bool) {
    // V8A_ARENA=1: the production setup (everything in an arena, sarko page allocator,
    // import hooks), to measure what the arena costs.
    if std::env::var_os("V8A_ARENA").is_some() {
        crate::hooks::install();
        let a = crate::arena::Arena::create().unwrap();
        crate::pages::bind(a.slot());
        a.enter(|| run_inner(dir, w, jitless, true));
        std::mem::forget(a);
    } else {
        run_inner(dir, w, jitless, false);
    }
}

fn run_inner(dir: &str, w: &str, jitless: bool, in_arena: bool) {
    let read = |n: &str| std::fs::read_to_string(std::path::Path::new(dir).join(n)).unwrap_or_else(|e| panic!("{n}: {e}"));
    // V8A_THREADS=1: V8's default worker pool (concurrent GC and compilers), for reference.
    let threads = std::env::var_os("V8A_THREADS").is_some();
    v8::V8::set_flags_from_string(match (jitless, threads) {
        (true, true) => "--jitless",
        (true, false) => "--single-threaded --jitless",
        (false, true) => "",
        (false, false) => "--single-threaded",
    });
    let platform = if threads { v8::new_default_platform(0, false) } else { v8::new_single_threaded_default_platform(false) };
    v8::V8::initialize_platform(platform.make_shared());
    if in_arena {
        crate::pages::install();
    }
    v8::V8::initialize();
    let mut isolate = v8::Isolate::new(Default::default());
    let ctx = {
        v8::scope!(let scope, &mut isolate);
        let c = v8::Context::new(scope, Default::default());
        v8::Global::new(scope, c)
    };
    let iso = &mut isolate;
    eval(iso, &ctx, PRELUDE);
    let (value, unit) = if let Some(name) = w.strip_prefix("octane:") {
        eval(iso, &ctx, "Object.defineProperty(globalThis, 'performance', { value: {}, writable: true, configurable: true });");
        eval(iso, &ctx, &read("base.js"));
        eval(iso, &ctx, &read(&format!("{name}.js")));
        (eval(iso, &ctx, OCTANE_DRIVER).split_whitespace().next().and_then(|x| x.parse::<f64>().ok()).unwrap_or(f64::NAN), "score")
    } else if w == "three-compile" {
        set_global_str(iso, &ctx, "SRC", &read("three.js"));
        let t = Instant::now();
        eval(iso, &ctx, "new Function(SRC), 0");
        (ms(t), "ms")
    } else if w == "three-run" {
        let src = read("three.js");
        let t = Instant::now();
        eval(iso, &ctx, &src);
        (ms(t), "ms")
    } else {
        let react = read("react.js") + "
" + &read("react-dom-server.js") + REACT_APP;
        let t = Instant::now();
        eval(iso, &ctx, &react);
        let load = ms(t);
        match w {
            "react-load" => (load, "ms"),
            "react-first" => {
                let t = Instant::now();
                eval(iso, &ctx, "ReactDOMServer.renderToString(App(1000)).length");
                (ms(t), "ms")
            }
            "react-warm" => {
                for _ in 0..10 {
                    eval(iso, &ctx, "ReactDOMServer.renderToString(App(1000)).length");
                }
                let t = Instant::now();
                eval(iso, &ctx, "var n = 0; for (var k = 0; k < 30; k++) n += ReactDOMServer.renderToString(App(1000)).length; n");
                (ms(t), "ms")
            }
            _ => panic!("unknown workload {w}"),
        }
    };
    let heap_kb = iso.get_heap_statistics().used_heap_size() / 1024;
    println!("RESULT {w} {value:.2} {unit} heap_kb={heap_kb} peak_ws_kb={}", peak_working_set_kb());
}

pub fn eval(isolate: &mut v8::Isolate, ctx: &v8::Global<v8::Context>, src: &str) -> String {
    v8::scope_with_context!(let scope, isolate, ctx);
    v8::tc_scope!(let tc, scope);
    let s = v8::String::new(tc, src).unwrap();
    match v8::Script::compile(tc, s, None).and_then(|s| s.run(tc)) {
        Some(v) => v.to_rust_string_lossy(tc),
        None => {
            let e = tc.exception().map(|e| e.to_rust_string_lossy(tc)).unwrap_or_default();
            eprintln!("exception: {e}");
            std::process::exit(2);
        }
    }
}

fn set_global_str(isolate: &mut v8::Isolate, ctx: &v8::Global<v8::Context>, name: &str, val: &str) {
    v8::scope_with_context!(let scope, isolate, ctx);
    let c = v8::Local::new(scope, ctx);
    let k = v8::String::new(scope, name).unwrap();
    let v = v8::String::new(scope, val).unwrap();
    c.global(scope).set(scope, k.into(), v.into()).unwrap();
}
