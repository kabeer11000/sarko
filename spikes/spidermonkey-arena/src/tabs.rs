//! S3.2c prototype (feature `patched`, SpiderMonkey built from ../mozjs-sys): a tab runtime
//! in its own arena shares a process with an unrelated runtime, is hibernated, and revives in
//! another process that has its own JS_Init and its own unrelated runtime. No SpiderMonkey
//! statics are adopted, only the tab thread's TLS words. The three process-wide blockers of
//! S3.2b are handled by:
//! - JIT pool: a per-tab executable pool reserved inside the tab's arena
//!   (`sarko_NewExecutableMemory`), selected per thread; code ships in the snapshot.
//! - source-text cache: a per-tab SharedImmutableStringsCache, selected per thread.
//! - helper tasks: routed to the tab by the task object's address (no patch).
//!   `sm-arena tabs` (parent) spawns `sm-arena tabs-child <snap>`.

use crate::*;
use mozjs::rust::JSEngineHandle;
use std::sync::mpsc;

unsafe extern "C" {
    fn sarko_NewStringsCache() -> *mut c_void;
    fn sarko_SetThreadStringsCache(cache: *mut c_void) -> *mut c_void;
    fn sarko_NewExecutableMemory(bytes: usize) -> *mut c_void;
    fn sarko_SetThreadExecutableMemory(pool: *mut c_void) -> *mut c_void;
    fn sarko_ReregisterExecutableMemory(pool: *mut c_void) -> bool;
}

/// Per-tab JIT code reservation (inside the slot; only touched pages are committed).
const POOL_BYTES: usize = 64 << 20;
/// Arena header user words holding the tab's cache and pool (word 1 is the carve table).
const W_CACHE: usize = 2;
const W_POOL: usize = 3;

/// Select a tab's cache and pool on this thread; restores the previous ones on drop.
pub struct TaskScope(Option<(*mut c_void, *mut c_void)>);

impl TaskScope {
    pub fn enter(slot: usize) -> TaskScope {
        if slot == hooks::NONE {
            return TaskScope(None);
        }
        let (c, p) = (*arena::user_word(slot, W_CACHE), *arena::user_word(slot, W_POOL));
        // Safety: c and p are this tab's objects (or null), alive while the slot is mapped.
        unsafe { TaskScope(Some((sarko_SetThreadStringsCache(c as _), sarko_SetThreadExecutableMemory(p as _)))) }
    }
}

impl Drop for TaskScope {
    fn drop(&mut self) {
        if let Some((c, p)) = self.0 {
            unsafe {
                sarko_SetThreadStringsCache(c);
                sarko_SetThreadExecutableMemory(p);
            }
        }
    }
}

/// An unrelated runtime on its own thread, outside any arena, using the process-wide pool
/// and cache. Each message runs JIT-hot code plus a full GC and replies with the result.
fn neighbour(h: JSEngineHandle) -> (mpsc::Sender<()>, mpsc::Receiver<String>) {
    let (tx, rx) = mpsc::channel::<()>();
    let (rtx, rrx) = mpsc::channel::<String>();
    arena::outside(|| {
        std::thread::spawn(move || {
            let mut rt = Runtime::new(h);
            let cx = unsafe { rt.cx().raw_cx() };
            let g = unsafe { mozjs::jsapi::JS_NewGlobalObject(cx, &SIMPLE_GLOBAL_CLASS, std::ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*RealmOptions::default()) };
            rooted!(in(cx) let g = g);
            let mut round = 0;
            while rx.recv().is_ok() {
                rooted!(in(cx) let mut rval = UndefinedValue());
                let opts = CompileOptionsWrapper::new(rt.cx_no_gc(), c"neighbour.js".to_owned(), 1);
                let src = format!("function nf(n) {{ let s = 0; for (let i = 0; i < n; i++) s = (s + i * 3) % 1000; return s }} var o{round} = []; for (let i = 0; i < 1e5; i++) o{round}.push({{i}}); let r = 0; for (let k = 0; k < 30; k++) r += nf(2e5); r + o{round}.length");
                let ok = evaluate_script(rt.cx(), g.handle(), &src, rval.handle_mut(), opts).is_ok();
                unsafe { mozjs::jsapi::JS_GC(cx, mozjs::jsapi::GCReason::API) };
                round += 1;
                let _ = rtx.send(if ok { format!("{}", rval.get().to_number()) } else { "<threw>".into() });
            }
            std::mem::forget(rt);
        });
    });
    (tx, rrx)
}

fn ask(n: &(mpsc::Sender<()>, mpsc::Receiver<String>), tag: &str) {
    n.0.send(()).unwrap();
    println!("{tag}: neighbour runtime (thread 2, process pool + cache) = {}", n.1.recv().unwrap());
}

fn committed(base: usize, len: usize) -> usize {
    regions(base, len).iter().map(|r| r.1).sum()
}

fn pool_base(pool: usize) -> usize {
    // ProcessExecutableMemory's first field is base_ (start of the code pages).
    unsafe { *(pool as *const usize) }
}

fn snap_file() -> std::path::PathBuf {
    snap_path("sm-tabs.snap")
}

pub fn run() {
    hooks::install();
    install_crash_reporter();
    start_worker();
    ROUTE_BY_ADDRESS.store(true, SeqCst);
    // Process-wide init outside any arena: the multi-tab layout.
    let engine = JSEngine::init().expect("JS_Init");
    unsafe { set_helper_thread_task_callback(dispatch, 1, 8 << 20) };
    let nb = neighbour(engine.handle());
    ask(&nb, "parent, before the tab");
    let a = arena::Arena::create().unwrap();
    let slot = a.slot();
    let root = a.enter(|| {
        let (cache, pool) = unsafe { (sarko_NewStringsCache(), sarko_NewExecutableMemory(POOL_BYTES)) };
        assert!(!cache.is_null() && !pool.is_null(), "patched SpiderMonkey entry points failed");
        *arena::user_word(slot, W_CACHE) = cache as usize;
        *arena::user_word(slot, W_POOL) = pool as usize;
        println!("tab: own strings cache {cache:p}, own JIT pool {pool:p} with code at {:#x} (in slot: {})", pool_base(pool as usize), arena::slot_of(pool_base(pool as usize)) == Some(slot));
        let _scope = TaskScope::enter(slot);
        let mut root = build(engine);
        for _ in 0..20 {
            eval(&mut root, "probe()");
        }
        gc(&mut root);
        for _ in 0..25 {
            eval(&mut root, "probe()");
        }
        timed_probe(&mut root, "parent tab probe before hibernate");
        Box::into_raw(root)
    });
    ask(&nb, "parent, tab built");
    drain();
    a.set_root(root as usize);
    let pool = *arena::user_word(slot, W_POOL);
    println!("tab JIT pages committed in its own pool: {} KB; process pool: {} KB", committed(pool_base(pool), POOL_BYTES) / 1024, exec_committed() / 1024);
    print_counters("parent");
    print_audit(&a);
    let path = snap_file();
    let layout = statics::layout(&statics::map_path());
    std::fs::write(path.with_extension("statics"), statics::capture(&layout)).unwrap();
    let t = Instant::now();
    let _h = a.hibernate(&path).unwrap();
    println!("hibernate {:.1} ms, file {} KB (JIT code inside, no sidecar)", t.elapsed().as_secs_f64() * 1e3, std::fs::metadata(&path).unwrap().len() / 1024);
    ask(&nb, "parent, tab hibernated");
    let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["tabs-child", path.to_str().unwrap()]).output().unwrap();
    println!("---- child (exit {:?}) ----", out.status.code());
    print!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    for ext in ["snap", "statics"] {
        let _ = std::fs::remove_file(path.with_extension(ext));
    }
    exit_now();
}

pub fn child(path: &str) {
    hooks::install();
    install_crash_reporter();
    start_worker();
    ROUTE_BY_ADDRESS.store(true, SeqCst);
    let path = std::path::Path::new(path);
    let engine = JSEngine::init().expect("child JS_Init");
    unsafe { set_helper_thread_task_callback(dispatch, 1, 8 << 20) };
    let nb = neighbour(engine.handle());
    ask(&nb, "child, before revive");
    let layout = statics::layout(&statics::map_path());
    let st = std::fs::read(path.with_extension("statics")).unwrap();
    let t = Instant::now();
    let a = arena::Hibernated::open(path).unwrap().revive(path).unwrap();
    let revive_ms = t.elapsed().as_secs_f64() * 1e3;
    let slot = a.slot();
    // Only this thread's SpiderMonkey thread-locals (TlsContext etc.); no statics.
    let tls = statics::restore(&layout, &st, false, true);
    let _scope = TaskScope::enter(slot);
    let pool = *arena::user_word(slot, W_POOL);
    let reg = unsafe { sarko_ReregisterExecutableMemory(pool as _) };
    println!("child: revive {revive_ms:.3} ms, adopted {tls} bytes of TLS, 0 of statics; unwind table registered again: {reg}; total {:.3} ms", t.elapsed().as_secs_f64() * 1e3);
    let root = unsafe { &mut *(a.root() as *mut Root) };
    let before = committed(pool_base(pool), POOL_BYTES);
    a.enter(|| {
        timed_probe(root, "child tab probe");
        println!("child: tab JIT pages before/after first probe: {} / {} KB", before / 1024, committed(pool_base(pool), POOL_BYTES) / 1024);
        gc(root);
        timed_probe(root, "child tab probe after full GC");
        for _ in 0..5 {
            eval(root, "for (let i = 0; i < 20000; i++) m.set('x' + i, {i}); m.size");
            gc(root);
        }
        timed_probe(root, "child tab probe after 5 alloc+GC rounds");
    });
    ask(&nb, "child, after tab work");
    a.enter(|| timed_probe(root, "child tab probe after neighbour GC"));
    drain();
    print_counters("child");
    println!("CHILD OK");
    std::mem::forget(a);
    exit_now();
}
