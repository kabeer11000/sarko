//! `browser --selftest --faults`: a fatal fault leaves its line in crash.log whichever thread and
//! handler it reaches (logging/fault.rs). Children fault on purpose, after a tab started
//! SpiderMonkey, whose exception filter replaces the browser's.

use crate::engine::App;

/// (name, what crash.log must say, what the log must say)
#[cfg(windows)]
const CASES: [(&str, &str, &str); 5] = [
    // The page thread: only the vectored handler of common.rs sees it.
    ("page-execute", "exception 0xc0000005 at arena+0x", "Execute of"),
    ("page-read", "exception 0xc0000005 at ", "Read of 0x10 (0x10), free"),
    // SpiderMonkey's handler runs first and must not fault on the state of a tab that is gone.
    ("closed-tab", "exception 0xc0000005 at ", "Read of 0x18 (0x18), free"),
    // No fault: the allocator's hook.
    ("out-of-memory", "exception out-of-memory at arena", " bytes, 0 MB of its slot used"),
    // Any other thread: SpiderMonkey's filter, then the browser's.
    ("thread-write", "exception 0xc0000005 at ", "Write of 0x10 (0x10), free"),
];

#[cfg(windows)]
pub fn run(app: &mut App, child: bool) -> bool {
    if child {
        app.new_tab("data:text/html,<script>document.title = 'js'</script>");
        app.ensure_live();
        for _ in 0..50 {
            app.pump_network();
            app.tick_js();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let case = std::env::var("SARKO_TEST_FAULT").unwrap_or_default();
        // Safety: none. These faults are what the test is about.
        unsafe {
            match case.as_str() {
                "page-execute" => {
                    let arena = crate::arena::Arena::create().expect("arena");
                    let data = arena.enter(|| Box::leak(Box::new([0xc3u8; 64])).as_ptr());
                    std::mem::transmute::<*const u8, extern "C" fn()>(data)();
                }
                "closed-tab" => {
                    app.tabs.clear();
                    std::ptr::read_volatile(std::hint::black_box(0x18 as *const u8));
                }
                "out-of-memory" => {
                    let arena = crate::arena::Arena::create().expect("arena");
                    drop(arena.enter(|| std::hint::black_box(Vec::<u8>::with_capacity(crate::arena::SLOT_SIZE))));
                }
                "page-read" => drop(std::ptr::read_volatile(std::hint::black_box(0x10 as *const u8))),
                _ => {
                    let _ = std::thread::spawn(|| std::ptr::write_volatile(std::hint::black_box(0x10 as *mut u8), 1)).join();
                }
            }
        }
        return false;
    }
    let dir = app.dir.join("faults");
    let mut ok = true;
    for (name, summary, detail) in CASES {
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let out = std::process::Command::new(crate::common::child_exe())
            .args(["--selftest-child", "--faults"])
            .env("SARKO_TEST_FAULT", name)
            .env("SARKO_DATA", &dir)
            .output();
        let code = out.as_ref().ok().and_then(|o| o.status.code());
        let mut log = out.map(|o| String::from_utf8_lossy(&o.stderr).into_owned() + &String::from_utf8_lossy(&o.stdout)).unwrap_or_default();
        for f in std::fs::read_dir(dir.join("logs")).into_iter().flatten().flatten() {
            log += &std::fs::read_to_string(f.path()).unwrap_or_default();
        }
        let crash = std::fs::read_to_string(dir.join("crash.log")).unwrap_or_default();
        let line = log.lines().find(|l| l.contains("CRASH exception") || l.contains("CRASH out of memory")).unwrap_or("no detail line");
        let pass = crash.lines().count() == 1 && crash.contains(summary) && line.contains(detail) && code != Some(0);
        println!("  {} {name}: crash.log {:?}; {line}", if pass { "PASS" } else { "FAIL" }, crash.trim());
        ok &= pass;
    }
    println!("FAULTS {}", if ok { "PASS" } else { "FAIL" });
    ok
}

/// ponytail: Windows only; Linux signals share `record`, and its handler has no test yet.
#[cfg(not(windows))]
pub fn run(_app: &mut App, _child: bool) -> bool {
    println!("FAULTS PASS (not run on this system)");
    true
}
