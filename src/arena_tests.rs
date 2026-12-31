//! Arena tests (included from arena.rs as `arena::tests`).

use super::*;
use std::collections::HashMap;

trait Speak {
    fn speak(&self) -> String;
}
struct Dog(u32);
impl Speak for Dog {
    fn speak(&self) -> String {
        format!("woof {}", self.0)
    }
}

struct Root {
    words: Vec<String>,
    map: HashMap<String, usize>,
    pet: Box<dyn Speak>,
}

/// State of the page holding `addr` (0 = not committed; Linux reports no-access pages as 0 too).
pub(super) fn page_state(addr: usize) -> u32 {
    let page = addr & !(PAGE - 1);
    let q = unsafe { os::query_pages(page, PAGE) };
    q[0].2
}

fn snap_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("sarko-test-{name}-{}.snap", std::process::id()))
}

#[test]
fn alloc_free_reuse() {
    let a = Arena::create().unwrap();
    a.enter(|| {
        let mut v: Vec<Vec<u8>> = (0..1000).map(|i| vec![i as u8; i * 37 % 5000]).collect();
        v.truncate(10);
        let big = vec![7u8; 200_000];
        assert!(big.iter().all(|&b| b == 7));
        assert!(slot_of(big.as_ptr() as usize) == Some(a.slot()));
        let mut grow = Vec::new();
        for i in 0..100_000u32 {
            grow.push(i);
        }
        assert_eq!(grow[99_999], 99_999);
    });
    let s = String::from("outside");
    assert!(slot_of(s.as_ptr() as usize).is_none());
}

/// Growing buffers that double (a JS engine's string builders) must reuse freed space:
/// before free-list merging, every round bumped fresh space until the slot was full.
#[test]
fn large_churn_reuses_space() {
    let a = Arena::create().unwrap();
    let top = || unsafe { header(a.slot()).top };
    a.enter(|| {
        let keep = vec![1u8; 40]; // a small live block in front, as in real heaps
        let mut after_first = 0;
        for round in 0..200 {
            let mut parts = Vec::new();
            let mut b: Vec<u8> = Vec::with_capacity(64 << 10);
            while b.capacity() < (8 << 20) {
                b.reserve(b.capacity() * 2 - b.len());
                b.resize(b.capacity() / 2, round as u8);
                parts.push(vec![0u8; 50_000]); // interleaved large blocks that die later
            }
            drop(parts);
            drop(b);
            if round == 0 {
                after_first = top();
            }
        }
        // 200 rounds of ~16 MB each would need 3+ GB without reuse.
        assert!(top() <= after_first + (1 << 20), "top grew from {after_first} to {}", top());
        assert_eq!(keep[39], 1);
    });
}

/// Adjacent free large blocks merge, so a request larger than either fits again, and a
/// freed block at the top returns to the bump region.
#[test]
fn large_free_merges_and_trims() {
    let a = Arena::create().unwrap();
    let top = || unsafe { header(a.slot()).top };
    a.enter(|| {
        let x = vec![0u8; 100_000];
        let y = vec![0u8; 100_000];
        let z = vec![0u8; 100_000];
        let fence = vec![0u8; 100_000];
        let (xp, t0) = (x.as_ptr() as usize, top());
        drop(y);
        drop(x);
        drop(z);
        let big = vec![0u8; 290_000]; // fits only in x+y+z merged
        assert_eq!(big.as_ptr() as usize, xp, "merged block reused");
        assert_eq!(top(), t0, "no new bump space");
        drop(big);
        drop(fence);
        assert!(top() < t0, "free blocks at the top return to the bump region");
    });
}

/// A revive can bring a given-back page back as committed no-access memory; `recommit` must
/// make it writable (it only looked at the commit state: tabs crashed on their first reuse).
#[cfg(windows)]
#[test]
fn recommit_restores_committed_no_access_pages() {
    let a = Arena::create().unwrap();
    a.enter(|| {
        let v = vec![1u8; 3 * PAGE];
        let p = (v.as_ptr() as usize).next_multiple_of(PAGE);
        // Safety: a whole page inside `v`, not touched until recommitted.
        assert!(unsafe { os::protect(p, PAGE, PAGE_NOACCESS) });
        assert!(unsafe { os::recommit(p, PAGE) });
        // Safety: a whole page inside `v`, writable again.
        unsafe { std::ptr::write_volatile(p as *mut u8, 2) };
    });
}

/// Freed large blocks give their whole snapshot chunks back (decommit on Windows, discard
/// on POSIX) and are reused intact: before a hibernate (revived as reserved gaps), and after a
/// revive, where a block that was live at the hibernate sits in a copy-on-write view (no-access
/// view pages on Windows until reused).
#[test]
fn freed_pages_decommitted_and_reused() {
    let path = snap_path("decommit");
    let a = Arena::create().unwrap();
    let len = (1 << 20) + 12_288; // not chunk aligned
    type Root = (Vec<u8>, Vec<u8>, Vec<u8>);
    let fp = a.enter(|| {
        let before = vec![1u8; 40_000];
        let freed = vec![7u8; len];
        let kept = vec![4u8; len]; // live at the hibernate: in a view after the revive
        let after = vec![2u8; 40_000]; // keeps the blocks below the top (else trimmed)
        let fp = freed.as_ptr() as usize;
        let used = a.used();
        drop(freed);
        if cfg!(windows) {
            assert_eq!(page_state(fp + (512 << 10)), 0, "interior decommitted");
            assert!(a.used() + (1 << 20) - (128 << 10) <= used, "used {} -> {}", used, a.used());
        }
        let again = vec![3u8; len];
        assert_eq!(again.as_ptr() as usize, fp, "reused in place");
        drop(again);
        a.set_root(Box::into_raw(Box::new((before, kept, after))) as usize);
        fp
    });
    let a = a.hibernate(&path).unwrap().revive(&path).unwrap();
    let root = unsafe { &mut *(a.root() as *mut Root) };
    assert!(root.0.iter().all(|&b| b == 1) && root.1.iter().all(|&b| b == 4) && root.2.iter().all(|&b| b == 2));
    a.enter(|| {
        let again = vec![9u8; len];
        assert_eq!(again.as_ptr() as usize, fp, "reused after revive");
        assert!(again.iter().all(|&b| b == 9));
        let kp = root.1.as_ptr() as usize;
        drop(std::mem::take(&mut root.1)); // freed inside the view
        if cfg!(windows) {
            assert_eq!(page_state(kp + (512 << 10)), PAGE_NOACCESS, "view pages given up");
        }
        let into = vec![6u8; len];
        assert_eq!(into.as_ptr() as usize, kp, "view block reused");
        assert!(into.iter().all(|&b| b == 6));
        let small: Vec<Box<[u8; 64]>> = (0..20_000).map(|_| Box::new([5u8; 64])).collect();
        assert!(small.iter().all(|b| b[63] == 5));
        drop((again, into, small));
    });
    assert!(root.0.iter().all(|&b| b == 1) && root.2.iter().all(|&b| b == 2));
    drop(a);
    let _ = std::fs::remove_file(&path);
}

/// A full slot still serves small allocations from free large blocks.
#[test]
fn small_refill_from_large_when_full() {
    let a = Arena::create().unwrap();
    a.enter(|| {
        let big = vec![0u8; 1 << 20];
        let fence = vec![0u8; 16];
        let h = unsafe { header(a.slot()) };
        drop(big);
        // Pretend the slot is full: bump() cannot commit past SLOT_SIZE.
        let old_top = h.top;
        h.top = SLOT_SIZE;
        let v: Vec<Box<[u64; 5]>> = (0..2000).map(|i| Box::new([i; 5])).collect();
        assert!(v.iter().enumerate().all(|(i, b)| b[4] == i as u64));
        assert!(v.iter().all(|b| slot_of(&**b as *const _ as usize) == Some(a.slot())));
        drop(v);
        h.top = old_top;
        assert_eq!(fence.len(), 16);
    });
}

#[test]
fn audit_finds_outside_pointers() {
    let a = Arena::create().unwrap();
    let outside_box = Box::new(12345u64); // system heap
    let leak: &'static u64 = Box::leak(outside_box);
    a.enter(|| {
        let inside: Box<(Vec<String>, usize)> = Box::new((vec!["only arena data".into()], 7));
        a.set_root(Box::into_raw(inside) as usize);
    });
    assert!(a.audit().clean(), "{:?}", a.audit());
    a.enter(|| {
        // black_box: an unused, forgotten Box may be optimised away entirely.
        std::hint::black_box(Box::into_raw(Box::new(leak)));
    });
    let report = a.audit();
    assert_eq!(report.counts.get("heap"), Some(&1), "{report:?}");
}

/// Hibernate into and revive from open files only (the broker-handle path).
#[test]
fn handles_round_trip() {
    let path = snap_path("handles");
    let a = Arena::create().unwrap();
    let slot = a.slot();
    a.enter(|| {
        let root = Box::new((vec![String::from("by handle"); 3], (0..50_000u32).collect::<Vec<_>>()));
        a.set_root(Box::into_raw(root) as usize);
    });
    let h = a.hibernate_to(File::create(&path).unwrap(), false).unwrap();
    let f = os::open_rx(&path).unwrap();
    // revive_from (fresh process, slot free) differs only in claiming the slot itself.
    let a = h.revive_file(f).unwrap();
    assert_eq!(a.slot(), slot);
    let root = unsafe { &*(a.root() as *const (Vec<String>, Vec<u32>)) };
    assert_eq!(root.0[2], "by handle");
    assert_eq!(root.1[49_999], 49_999);
    drop(a);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn v3_skips_zero_and_free_chunks() {
    let path = snap_path("sparse");
    let a = Arena::create().unwrap();
    a.enter(|| {
        let zeros = vec![0u8; 24 << 20]; // committed, never written: zero chunks
        let freed = vec![7u8; 16 << 20]; // written, then freed: free-block interior
        let fence = vec![1u8; 1 << 20]; // keeps the freed block below the top (else trimmed)
        drop(freed);
        let data: Vec<u64> = (0..100_000).collect();
        let root = Box::new((zeros, data, fence));
        a.set_root(Box::into_raw(root) as usize);
    });
    let used = a.used();
    let h = a.hibernate(&path).unwrap();
    let file = std::fs::metadata(&path).unwrap().len() as usize;
    // The freed 16 MB is decommitted on Windows (POSIX discards it but keeps it mapped).
    let want = if cfg!(windows) { 24 << 20 } else { 40 << 20 };
    assert!(used > want && used < want + (6 << 20), "arena used {used}");
    assert!(file < 6 << 20, "snapshot {file} bytes for {used} bytes of arena"); // + 1 MB fence
    let a = h.revive(&path).unwrap();
    let root = unsafe { &*(a.root() as *const (Vec<u8>, Vec<u64>, Vec<u8>)) };
    assert!(root.0.iter().all(|&b| b == 0) && root.0.len() == 24 << 20);
    assert_eq!(root.1[99_999], 99_999);
    // The freed region is reusable after revive.
    a.enter(|| {
        let again = vec![9u8; 16 << 20];
        assert!(again.iter().all(|&b| b == 9));
    });
    drop(a);
    let _ = std::fs::remove_file(&path);
}

/// Page protections survive, and executable pages still run, in a fresh process.
#[test]
fn v3_protections_and_exec_in_child() {
    let path = snap_path("prot");
    let a = Arena::create().unwrap();
    let (code, ro, na) = a.enter(|| {
        // A page-aligned large block holding three pages.
        let layout = std::alloc::Layout::from_size_align(3 * PAGE, PAGE).unwrap();
        let p = unsafe { std::alloc::alloc(layout) } as usize;
        // x86_64: mov eax, 42 ; ret. aarch64: mov w0, #42 ; ret.
        let code: &[u8] = if cfg!(target_arch = "aarch64") { &[0x40, 0x05, 0x80, 0x52, 0xC0, 0x03, 0x5F, 0xD6] } else { &[0xB8, 42, 0, 0, 0, 0xC3] };
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), p as *mut u8, code.len());
            *((p + PAGE) as *mut u64) = 0xC0FFEE;
            assert!(os::protect(p, PAGE, PAGE_EXECUTE_READ));
            assert!(os::protect(p + PAGE, PAGE, PAGE_READONLY));
            assert!(os::protect(p + 2 * PAGE, PAGE, PAGE_NOACCESS));
        }
        (p, p + PAGE, p + 2 * PAGE)
    });
    a.set_root(code);
    drop(a.hibernate(&path).unwrap());
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "arena::tests::v3_child_side", "--ignored", "--nocapture"])
        .env("SARKO_V3_SNAP", &path)
        .env("SARKO_V3_ADDRS", format!("{code},{ro},{na}"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success() && text.contains("V3 CHILD OK"), "child failed:\n{text}");
}

#[test]
#[ignore]
fn v3_child_side() {
    let Ok(path) = std::env::var("SARKO_V3_SNAP") else { return };
    let path = std::path::PathBuf::from(path);
    let addrs: Vec<usize> = std::env::var("SARKO_V3_ADDRS").unwrap().split(',').map(|v| v.parse().unwrap()).collect();
    let a = Hibernated::open(&path).unwrap().revive(&path).unwrap();
    assert_eq!(page_state(addrs[0]), PAGE_EXECUTE_READ);
    assert_eq!(page_state(addrs[1]), PAGE_READONLY);
    assert_eq!(page_state(addrs[2]), if cfg!(windows) { PAGE_NOACCESS } else { 0 });
    assert_eq!(unsafe { *(addrs[1] as *const u64) }, 0xC0FFEE);
    let f: extern "C" fn() -> u32 = unsafe { std::mem::transmute(addrs[0]) };
    assert_eq!(f(), 42);
    drop(a);
    println!("V3 CHILD OK");
}

#[test]
fn hibernate_revive_same_process() {
    let path = snap_path("same");
    let a = Arena::create().unwrap();
    a.enter(|| {
        let root = Box::new(Root {
            words: vec!["alpha".into(), "beta".into()],
            map: HashMap::from([("k".to_string(), 42)]),
            pet: Box::new(Dog(7)),
        });
        a.set_root(Box::into_raw(root) as usize);
    });
    let h = a.hibernate(&path).unwrap();
    let a = h.revive(&path).unwrap();
    let root = unsafe { &mut *(a.root() as *mut Root) };
    assert_eq!(root.words, ["alpha", "beta"]);
    assert_eq!(root.map["k"], 42);
    assert_eq!(root.pet.speak(), "woof 7");
    // Mutate after revive (copy-on-write pages + growth past the file end).
    a.enter(|| {
        root.words.push("gamma".repeat(100_000));
    });
    let h = a.hibernate(&path).unwrap();
    let a = h.revive(&path).unwrap();
    let root = unsafe { &*(a.root() as *const Root) };
    assert_eq!(root.words.len(), 3);
    assert_eq!(root.words[2].len(), 500_000);
    drop(a);
    let _ = std::fs::remove_file(&path);
}

/// Writes a snapshot, then revives it in a fresh process (the real use case: vtables
/// and code pointers must still be valid, which needs the exe at a fixed address).
#[test]
fn revive_in_child_process() {
    let path = snap_path("child");
    let a = Arena::create().unwrap();
    let slot = a.slot();
    a.enter(|| {
        let root = Box::new(Root {
            words: vec!["from parent".into()],
            map: HashMap::from([("n".to_string(), slot)]),
            pet: Box::new(Dog(99)),
        });
        a.set_root(Box::into_raw(root) as usize);
    });
    drop(a.hibernate(&path).unwrap());
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "arena::tests::child_side", "--ignored", "--nocapture"])
        .env("SARKO_CHILD_SNAP", &path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("CHILD OK"), "child failed:\n{text}");
    println!("{}", text.lines().find(|l| l.starts_with("CHILD OK")).unwrap_or_default());
    let _ = std::fs::remove_file(&path);
}

/// A copy of the same build with a new mtime (a re-download) revives the snapshot: the build
/// id is the image's link stamp, not file metadata. Windows only (the stamp is from PE).
#[cfg(windows)]
#[test]
fn revive_in_copied_exe() {
    let path = snap_path("copied");
    let a = Arena::create().unwrap();
    let slot = a.slot();
    a.enter(|| {
        let root = Box::new(Root { words: vec!["from parent".into()], map: HashMap::from([("n".to_string(), slot)]), pet: Box::new(Dog(99)) });
        a.set_root(Box::into_raw(root) as usize);
    });
    drop(a.hibernate(&path).unwrap());
    let exe = std::env::current_exe().unwrap();
    let copy = exe.with_file_name(format!("sarko-copied-{}.exe", std::process::id()));
    std::fs::copy(&exe, &copy).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&copy).unwrap().set_modified(later).unwrap();
    let out = std::process::Command::new(&copy)
        .args(["--exact", "arena::tests::child_side", "--ignored", "--nocapture"])
        .env("SARKO_CHILD_SNAP", &path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    let _ = std::fs::remove_file(&copy);
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success() && text.contains("CHILD OK"), "child failed:\n{text}");
}

/// The id read from the exe file is the id the running exe reports (engine store lookups rely
/// on it). Linux: needs the linker's GNU build-id note (CI asserts it is there); macOS: LC_UUID.
#[test]
fn file_build_id_matches_running() {
    let id = super::file_build_id(&std::env::current_exe().unwrap());
    if cfg!(any(windows, target_os = "linux", target_os = "macos")) {
        assert_eq!(id, Some(super::build_id()));
    }
}

/// The frozen header prefix names the writer of a snapshot.
#[test]
fn peek_writer_reads_prefix() {
    let path = snap_path("peek");
    let a = Arena::create().unwrap();
    drop(a.hibernate(&path).unwrap());
    let w = super::peek_writer(&path).unwrap().unwrap();
    assert_eq!((w.version, w.engine), (super::VERSION, super::build_id()));
    std::fs::write(&path, [7u8; 64]).unwrap();
    assert_eq!(super::peek_writer(&path).unwrap(), None);
    let _ = std::fs::remove_file(&path);
}

#[test]
#[ignore]
fn child_side() {
    let Ok(path) = std::env::var("SARKO_CHILD_SNAP") else { return };
    let path = std::path::PathBuf::from(path);
    let a = Hibernated::open(&path).unwrap().revive(&path).unwrap();
    let root = unsafe { &*(a.root() as *const Root) };
    assert_eq!(root.words, ["from parent"]);
    assert_eq!(root.map["n"], a.slot());
    assert_eq!(root.pet.speak(), "woof 99");
    let [words, micros, ..] = &super::REBASE_STATS;
    println!("CHILD OK (rebase: {} words in {} us)", words.load(Ordering::Relaxed), micros.load(Ordering::Relaxed));
}
/// Root of the incremental tests: a large buffer, a counter page and a grow-only list.
type IncRoot = (Vec<u64>, Vec<u64>, Vec<Vec<u8>>);

fn inc_check(root: &IncRoot, rounds: u64) {
    assert!(root.0.iter().enumerate().all(|(i, &v)| v == i as u64 * 3 + if i % 100_000 == 0 { rounds } else { 0 }));
    assert_eq!(root.1[0], rounds);
    assert_eq!(root.2.len() as u64, rounds);
    assert!(root.2.iter().enumerate().all(|(i, b)| b.len() == 300_000 && b.iter().all(|&x| x == i as u8 + 1)));
}

/// Re-hibernating a revived arena to its own file rewrites only what changed, in place, and
/// the result revives correctly here and in a fresh process.
#[test]
fn v4_incremental_in_place() {
    let path = snap_path("inc");
    let a = Arena::create().unwrap();
    a.enter(|| {
        let root: Box<IncRoot> = Box::new(((0..2_000_000u64).map(|i| i * 3).collect(), vec![0; 16], Vec::new()));
        a.set_root(Box::into_raw(root) as usize);
    });
    let mut h = a.hibernate(&path).unwrap();
    let first = std::fs::metadata(&path).unwrap().len();
    for round in 1..=3u64 {
        let a = h.revive(&path).unwrap();
        let root = unsafe { &mut *(a.root() as *mut IncRoot) };
        inc_check(root, round - 1);
        a.enter(|| {
            for i in (0..root.0.len()).step_by(100_000) {
                root.0[i] += 1;
            }
            root.1[0] = round;
            root.2.push(vec![round as u8; 300_000]);
        });
        h = a.hibernate(&path).unwrap();
        let len = std::fs::metadata(&path).unwrap().len();
        // Appended: about one 300 KB buffer (+ chunk rounding and the vec's growth) per round.
        assert!(len <= first + round * (300_000 + 4 * GRAN as u64), "round {round}: {len} bytes, first {first}");
    }
    let a = h.revive(&path).unwrap();
    inc_check(unsafe { &*(a.root() as *const IncRoot) }, 3);
    drop(a);
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "arena::tests::v4_inc_child_side", "--ignored", "--nocapture"])
        .env("SARKO_V4_SNAP", &path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success() && text.contains("V4 CHILD OK"), "child failed:\n{text}");
}

#[test]
#[ignore]
fn v4_inc_child_side() {
    let Ok(path) = std::env::var("SARKO_V4_SNAP") else { return };
    let path = std::path::PathBuf::from(path);
    let a = Hibernated::open(&path).unwrap().revive(&path).unwrap();
    inc_check(unsafe { &*(a.root() as *const IncRoot) }, 3);
    drop(a);
    println!("V4 CHILD OK");
}

/// Once most of the stored data is gone, the in-place file is rewritten whole (no garbage).
#[test]
fn v4_compacts_when_garbage_dominates() {
    let path = snap_path("compact");
    let a = Arena::create().unwrap();
    a.enter(|| {
        let root: Box<(Vec<u8>, Vec<u8>, Vec<u8>)> = Box::new((vec![5u8; 8 << 20], vec![6u8; 64 << 10], vec![7u8; 16]));
        a.set_root(Box::into_raw(root) as usize);
    });
    let h = a.hibernate(&path).unwrap();
    let first = std::fs::metadata(&path).unwrap().len();
    let a = h.revive(&path).unwrap();
    let root = unsafe { &mut *(a.root() as *mut (Vec<u8>, Vec<u8>, Vec<u8>)) };
    a.enter(|| root.0 = Vec::new()); // frees 8 MB below a live block: a free large block
    let h = a.hibernate(&path).unwrap();
    let second = std::fs::metadata(&path).unwrap().len();
    assert!(second < first / 4, "not compacted: {first} -> {second}");
    let a = h.revive(&path).unwrap();
    let root = unsafe { &*(a.root() as *const (Vec<u8>, Vec<u8>, Vec<u8>)) };
    assert!(root.0.is_empty() && root.1.iter().all(|&b| b == 6) && root.2 == [7u8; 16]);
    drop(a);
    let _ = std::fs::remove_file(&path);
}

/// The dirty-page rule incremental hibernate relies on: a view page stays in a write-copy
/// form until written, and a written page never reports one again, even when a write-copy
/// protection is requested later (what SpiderMonkey's page hooks do on recommit).
#[test]
fn v4_written_view_pages_are_dirty() {
    let path = snap_path("dirty");
    let a = Arena::create().unwrap();
    let n = 6;
    let p = a.enter(|| {
        let layout = std::alloc::Layout::from_size_align(n * PAGE, PAGE).unwrap();
        let p = unsafe { std::alloc::alloc(layout) } as usize;
        unsafe { std::ptr::write_bytes(p as *mut u8, 1, n * PAGE) };
        p
    });
    let h = a.hibernate(&path).unwrap();
    let a = h.revive(&path).unwrap();
    let base = slot_base(a.slot());
    let pg = |i: usize| p + i * PAGE;
    let clean = |i: usize| {
        let q = unsafe { snapshot::query_pages(base, round_up(header(a.slot()).top, GRAN)) };
        let off = pg(i) - base;
        q.iter().find(|r| r.0 <= off && off < r.0 + r.1).unwrap().3
    };
    // macOS reports no clean pages yet (arena_os/macos.rs query_pages): every page is
    // rewritten, which the round trip at the end still checks.
    let tracks = !cfg!(target_os = "macos");
    assert!(!tracks || (0..n).all(clean));
    unsafe {
        let protect = |i: usize, prot: u32| assert!(os::protect(pg(i), PAGE, prot));
        *(pg(0) as *mut u8) = 2; // written
        protect(1, PAGE_EXECUTE_READ); // not written, protection changed
        *(pg(2) as *mut u8) = 3; // written, then RX and back to write-copy
        protect(2, PAGE_EXECUTE_READ);
        protect(2, PAGE_WRITECOPY);
        *(pg(3) as *mut u8) = 9; // written, decommitted (no-access), recommitted, written again
        protect(3, PAGE_NOACCESS);
        protect(3, PAGE_WRITECOPY);
        *(pg(3) as *mut u8) = 4;
        protect(4, PAGE_EXECUTE_READ); // not written: RX and back
        protect(4, PAGE_WRITECOPY);
    }
    assert!(!clean(0), "written page");
    // Windows: a re-protected page counts as dirty (conservative); Linux sees it was not written.
    assert_eq!(clean(1), tracks && !cfg!(windows), "re-protected page");
    assert!(!clean(2), "written, then write-copy requested again");
    assert!(!clean(3), "written, no-access, write-copy, written");
    assert!(!tracks || clean(4) && clean(5), "untouched pages");
    let h = a.hibernate(&path).unwrap();
    let a = h.revive(&path).unwrap();
    let got: Vec<u8> = (0..n).map(|i| unsafe { *(pg(i) as *const u8) }).collect();
    assert_eq!(got, [2, 1, 3, 4, 1, 1]);
    drop(a);
    let _ = std::fs::remove_file(&path);
}

/// Rapid round trips in place: each revive must wait for the release of the previous mapping.
/// (The race fixed with per-slot counters, a release still closing one file while the next is
/// queued, needs a slow close to show; the bench hibernation suite on C: hit it.)
#[test]
fn rapid_round_trips_in_place() {
    let path = snap_path("rapid");
    let a = Arena::create().unwrap();
    a.enter(|| {
        let root: Box<(Vec<u64>, u64)> = Box::new(((0..300_000u64).collect(), 0));
        a.set_root(Box::into_raw(root) as usize);
    });
    let mut h = a.hibernate(&path).unwrap();
    for round in 1..=200u64 {
        let a = h.revive(&path).unwrap();
        let root = unsafe { &mut *(a.root() as *mut (Vec<u64>, u64)) };
        assert_eq!(root.1, round - 1);
        root.1 = round;
        root.0[(round as usize * 1009) % 300_000] += 1;
        h = a.hibernate(&path).unwrap();
        if round % 7 == 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    let a = h.revive(&path).unwrap();
    let root = unsafe { &*(a.root() as *const (Vec<u64>, u64)) };
    assert_eq!(root.1, 200);
    assert_eq!(root.0.iter().sum::<u64>(), (0..300_000u64).sum::<u64>() + 200);
    drop(a);
    let _ = std::fs::remove_file(&path);
}

/// Phase timings of the snapshot paths on a synthetic 64 MB arena (not a gate; run with
/// `cargo test -p sarko --release -- --ignored --nocapture snapshot_timings`, folder from
/// SARKO_SNAP_BENCH_DIR, default temp). Numbers go to tasks/snapshot-perf.md.
#[test]
#[ignore]
fn snapshot_timings() {
    let dir = std::env::var("SARKO_SNAP_BENCH_DIR").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    let (pa, pb) = (dir.join("sarko-timings-a.snap"), dir.join("sarko-timings-b.snap"));
    let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e3;
    type R = (Vec<Box<[u64; 6]>>, Vec<u8>, Vec<u8>);
    let mut rows: Vec<[f64; 6]> = Vec::new();
    for _ in 0..5 {
        let a = Arena::create().unwrap();
        a.enter(|| {
            // ~24 MB of small objects (DOM-like), 24 MB of data, 16 MB of zeros.
            let small: Vec<Box<[u64; 6]>> = (0..500_000u64).map(|i| Box::new([i; 6])).collect();
            let data: Vec<u8> = (0..24usize << 20).map(|i| (i * 7 >> 3) as u8).collect();
            a.set_root(Box::into_raw(Box::new((small, data, vec![0u8; 16 << 20]))) as usize);
        });
        let t = std::time::Instant::now();
        let h = a.hibernate(&pa).unwrap();
        let hib = ms(t);
        let t = std::time::Instant::now();
        let a = h.revive(&pa).unwrap();
        let rev = ms(t);
        let root = unsafe { &mut *(a.root() as *mut R) };
        let t = std::time::Instant::now();
        let sum: u64 = root.0.iter().map(|b| b[5]).sum::<u64>() + root.1.iter().map(|&b| b as u64).sum::<u64>();
        std::hint::black_box(sum);
        let touch = ms(t);
        let t = std::time::Instant::now();
        for i in (0..root.0.len()).step_by(500) {
            root.0[i][0] += 1; // ~1000 small objects written: a frame's worth of style/layout writes
        }
        let write = ms(t);
        let t = std::time::Instant::now();
        let h = a.hibernate(&pa).unwrap();
        let rehib = ms(t);
        let a = h.revive(&pa).unwrap();
        let t = std::time::Instant::now();
        let h = a.hibernate(&pb).unwrap();
        let full = ms(t);
        drop(h);
        rows.push([hib, rev, touch, write, rehib, full]);
    }
    let med = |k: usize| {
        let mut v: Vec<f64> = rows.iter().map(|r| r[k]).collect();
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len()) as f64 / 1048576.0;
    println!(
        "TIMINGS hibernate {:.2} ms, revive {:.2} ms, read all after revive {:.2} ms, write 1000 objects {:.2} ms, re-hibernate same file {:.2} ms, re-hibernate other file {:.2} ms; files {:.1} / {:.1} MB",
        med(0), med(1), med(2), med(3), med(4), med(5), size(&pa), size(&pb)
    );
    let _ = (std::fs::remove_file(&pa), std::fs::remove_file(&pb));
}


/// Drop `path`'s pages from the OS file cache (this file only; no handle or view of it may be
/// open). Windows: a non-buffered open makes the file system flush and purge the file's cache
/// section; Linux: flush, then POSIX_FADV_DONTNEED. tasks/snapshot-perf.md, "Cold revive".
fn evict(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
        drop(std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(path).unwrap());
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let f = File::open(path).unwrap();
        f.sync_all().unwrap();
        // Safety: advice on an open descriptor.
        assert_eq!(unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) }, 0);
    }
    // ponytail: no per-file cache eviction on macOS (`purge` drops the whole cache).
    #[cfg(target_os = "macos")]
    let _ = path;
}

/// Cold vs warm revive in a fresh process: a 48 MB arena (500k small objects, 24 MB data) is
/// hibernated once, then revived by child processes alternately with the file in the OS cache
/// and evicted from it; each child times the revive and reading every page in a scattered
/// order (as a first frame faults in DOM, style and layout pages). Run with --ignored
/// --nocapture; SARKO_SNAP_BENCH_DIR picks the disk.
#[test]
#[ignore]
fn cold_revive_timings() {
    let dir = std::env::var("SARKO_SNAP_BENCH_DIR").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    let path = dir.join(format!("sarko-cold-{}.snap", std::process::id()));
    let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e3;
    let a = Arena::create().unwrap();
    a.enter(|| {
        let small: Vec<Box<[u64; 6]>> = (0..500_000u64).map(|i| Box::new([i; 6])).collect();
        let data: Vec<u8> = (0..24usize << 20).map(|i| (i * 7 >> 3) as u8).collect();
        a.set_root(Box::into_raw(Box::new((small, data))) as usize);
    });
    let mut h = a.hibernate(&path).unwrap();
    h.close_file();
    drop(h);
    let read_ms = || {
        let t = std::time::Instant::now();
        std::hint::black_box(std::fs::read(&path).unwrap().len());
        ms(t)
    };
    let (mut rows, mut reads): (Vec<(bool, f64, f64)>, Vec<(f64, f64)>) = (Vec::new(), Vec::new());
    for round in 0..10 {
        let cold = round % 2 == 1;
        if cold {
            let warm_read = read_ms();
            evict(&path);
            let cold_read = read_ms();
            reads.push((warm_read, cold_read));
            evict(&path);
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "arena::tests::cold_child_side", "--ignored", "--nocapture"])
            .env("SARKO_CHILD_SNAP", &path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let line = text.lines().find_map(|l| l.strip_prefix("COLDCHILD ")).unwrap_or_else(|| panic!("child failed:\n{text}{}", String::from_utf8_lossy(&out.stderr)));
        let v: Vec<f64> = line.split(' ').map(|x| x.parse().unwrap()).collect();
        rows.push((cold, v[0], v[1]));
    }
    let med = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let col = |cold: bool, k: usize| med(rows.iter().filter(|r| r.0 == cold).map(|r| if k == 0 { r.1 } else { r.2 }).collect());
    let mb = std::fs::metadata(&path).map_or(0, |m| m.len()) as f64 / 1048576.0;
    println!(
        "COLD file {mb:.1} MB; whole-file read cached {:.2} ms, after eviction {:.2} ms; revive warm {:.2} / cold {:.2} ms; read every page (scattered) warm {:.2} / cold {:.2} ms",
        med(reads.iter().map(|r| r.0).collect()), med(reads.iter().map(|r| r.1).collect()), col(false, 0), col(true, 0), col(false, 1), col(true, 1)
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
#[ignore]
fn cold_child_side() {
    let Ok(path) = std::env::var("SARKO_CHILD_SNAP") else { return };
    let path = std::path::PathBuf::from(path);
    let t = std::time::Instant::now();
    let a = Hibernated::open(&path).unwrap().revive(&path).unwrap();
    let revive = t.elapsed().as_secs_f64() * 1e3;
    let root = unsafe { &*(a.root() as *const (Vec<Box<[u64; 6]>>, Vec<u8>)) };
    let t = std::time::Instant::now();
    // Scattered: a stride coprime to the length visits every object in a non-sequential order.
    let n = root.0.len();
    let mut sum = 0u64;
    for k in 0..n {
        sum = sum.wrapping_add(root.0[k * 7919 % n][5]);
    }
    for k in (0..root.1.len()).step_by(PAGE).rev() {
        sum = sum.wrapping_add(root.1[k] as u64);
    }
    std::hint::black_box(sum);
    println!("COLDCHILD {revive:.3} {:.3}", t.elapsed().as_secs_f64() * 1e3);
    std::mem::forget(a);
}

/// v5: small blocks carry no header. Same-class blocks from a fresh run sit exactly one class
/// size apart, `live` grows by the class size, and frees hand the same blocks back.
#[test]
fn small_blocks_have_no_header() {
    let a = Arena::create().unwrap();
    let live = || unsafe { header(a.slot()).live };
    let live0 = live();
    // The pointer list itself stays on the system heap (it would count in live).
    let ptrs: Vec<usize> = (0..64).map(|i| a.enter(|| Box::into_raw(Box::new([i as u64; 3])) as usize)).collect();
    // 24 bytes -> class 32: consecutive blocks of the run (no free blocks of that class yet).
    assert!(ptrs.windows(2).all(|w| w[1] - w[0] == 32), "{:?}", &ptrs[..4]);
    assert_eq!(live() - live0, 64 * 32);
    for (i, &p) in ptrs.iter().enumerate() {
        assert_eq!(unsafe { (*(p as *const [u64; 3]))[2] }, i as u64);
        assert_eq!(unsafe { usable(p as *const u8) }, 32);
    }
    ptrs.iter().for_each(|&p| a.enter(|| drop(unsafe { Box::from_raw(p as *mut [u64; 3]) })));
    assert_eq!(live(), live0);
    let again = a.enter(|| Box::into_raw(Box::new([9u64; 3])) as usize);
    assert!(ptrs.contains(&again), "a freed block is reused");
    a.enter(|| drop(unsafe { Box::from_raw(again as *mut [u64; 3]) }));
}

/// Over-aligned small allocations come from a class that is a multiple of the alignment.
#[test]
fn small_overaligned() {
    #[repr(align(64))]
    struct A64([u8; 100]);
    #[repr(align(4096))]
    struct APage([u8; 10]);
    let a = Arena::create().unwrap();
    a.enter(|| {
        let v: Vec<Box<A64>> = (0..200).map(|i| Box::new(A64([i as u8; 100]))).collect();
        assert!(v.iter().all(|b| (&**b as *const A64 as usize) % 64 == 0));
        assert!(v.iter().enumerate().all(|(i, b)| b.0[99] == i as u8));
        let p: Vec<Box<APage>> = (0..5).map(|i| Box::new(APage([i; 10]))).collect();
        assert!(p.iter().all(|b| (&**b as *const APage as usize) % 4096 == 0));
        assert!(p.iter().enumerate().all(|(i, b)| b.0[9] == i as u8));
    });
}

/// The page table outgrows the header's page (13 MiB of slot) and moves into a block of its
/// own; blocks on both sides of the move stay freeable and the table survives a revive.
#[test]
fn page_table_grows() {
    let path = snap_path("table");
    let a = Arena::create().unwrap();
    // 16 KiB pages: the first table covers ~250 MiB, so an untouched large block (no memory
    // until written) pushes the runs past it. Forgotten: it goes with the arena (a drop after
    // the arena is unmapped would free into an unmapped slot).
    let pad = a.enter(|| std::mem::ManuallyDrop::new(Vec::<u8>::with_capacity(if PAGE > 4096 { PAGE * PAGE } else { 0 }))).capacity();
    let live0 = unsafe { header(a.slot()).live };
    let v: Vec<Box<[u8; 1000]>> = a.enter(|| (0..40_000).map(|i| Box::new([i as u8; 1000])).collect());
    let h = unsafe { header(a.slot()) };
    assert!(h.table != slot_base(a.slot()) + HEADER_SIZE && h.table_len * PAGE > pad + (40 << 20), "table moved and covers the run pages");
    let root = a.enter(|| Box::into_raw(Box::new(v)) as usize);
    a.set_root(root);
    let a = a.hibernate(&path).unwrap().revive(&path).unwrap();
    let v = unsafe { Box::from_raw(a.root() as *mut Vec<Box<[u8; 1000]>>) };
    assert!(v.iter().enumerate().all(|(i, b)| b[999] == i as u8));
    a.enter(|| drop(v));
    assert_eq!(unsafe { header(a.slot()).live }, live0, "every small block found its class after the revive");
    drop(a);
    let _ = std::fs::remove_file(&path);
}

/// A damaged page or table is refused with InvalidData before anything runs, including after
/// an in-place rewrite (which keeps the checksums of the pages it did not write).
#[test]
fn damaged_snapshot_rejected() {
    let path = snap_path("damaged");
    let a = Arena::create().unwrap();
    a.enter(|| a.set_root(Box::into_raw(Box::new(vec![7u64; 100_000])) as usize));
    let a = a.hibernate(&path).unwrap().revive(&path).unwrap();
    let v = unsafe { &mut *(a.root() as *mut Vec<u64>) };
    v[50_000] = 8;
    let h = a.hibernate(&path).unwrap();
    let good = std::fs::read(&path).unwrap();
    // As after a reboot: only such a file is checked.
    let age = || std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)).unwrap();
    age();
    // Rewritten in place, read back from the file: the checksums agree. (`reopen` keeps the
    // slot claimed, so that no parallel test takes it meanwhile.)
    let a = h.reopen(&path).unwrap().revive(&path).unwrap();
    assert_eq!(unsafe { &*(a.root() as *const Vec<u64>) }.iter().sum::<u64>(), 700_001);
    let h = a.hibernate(&path).unwrap();
    let damaged = |at: usize| {
        let mut bytes = good.clone();
        bytes[at] ^= 1;
        // Not truncated: Windows refuses that while a view of the file may still be mapped.
        std::io::Write::write_all(&mut std::fs::OpenOptions::new().write(true).open(&path).unwrap(), &bytes).unwrap();
        age();
    };
    let refused = |r: io::Result<Arena>| {
        let err = r.err().expect("damage must be refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");
        assert!(err.to_string().contains("damaged"), "{err}");
    };
    damaged(2 * GRAN + 123); // one bit in the vector's data
    refused(h.reopen(&path).and_then(|h| h.revive(&path)));
    let table = u64::from_le_bytes(good[good.len() - 16..good.len() - 8].try_into().unwrap()) as usize;
    damaged(table + 16); // one bit in the table, refused before a slot is claimed
    refused(Hibernated::open(&path).and_then(|h| h.revive(&path)));
    let _ = std::fs::remove_file(&path);
}

/// A snapshot written by an older format version is refused with InvalidData (the tab then
/// reloads from its URL), never mapped and misread.
#[test]
fn old_version_snapshot_rejected() {
    let path = snap_path("oldver");
    let a = Arena::create().unwrap();
    a.enter(|| a.set_root(Box::into_raw(Box::new(vec![1u64; 1000])) as usize));
    drop(a.hibernate(&path).unwrap());
    // Header: magic u64 at 0, version u32 at 8.
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[8..12].copy_from_slice(&4u32.to_le_bytes());
    std::fs::write(&path, &bytes).unwrap();
    let err = Hibernated::open(&path).err().expect("v4 snapshot must be refused");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("version 4"), "{err}");
    let _ = std::fs::remove_file(&path);
}

/// `Hibernated::user_word` reads the stored header word without mapping the snapshot, also
/// after an in-place re-hibernate changed it (session identity, blitz-arena session.rs).
#[test]
fn user_word_read_from_file() {
    let path = snap_path("userword");
    let a = Arena::create().unwrap();
    *user_word(a.slot(), 6) = 0x1234_5678_9abc_def1;
    let h = a.hibernate(&path).unwrap();
    assert_eq!(h.user_word(6).unwrap(), 0x1234_5678_9abc_def1);
    let a = h.revive(&path).unwrap();
    *user_word(a.slot(), 6) = 0x0fed_cba9;
    let h = a.hibernate(&path).unwrap().reopen(&path).unwrap(); // read back from the file
    assert_eq!(h.user_word(6).unwrap(), 0x0fed_cba9);
    drop(h);
    let _ = std::fs::remove_file(&path);
}

/// A `deferred` snapshot (session restore) reads nothing until the revive, which refuses a
/// file that does not hold the expected word.
#[test]
fn deferred_checks_its_word_at_revive() {
    let path = snap_path("deferred");
    for (want, ok) in [(77, true), (78, false)] {
        let a = Arena::create().unwrap();
        *user_word(a.slot(), 6) = 77;
        let mut h = a.hibernate(&path).unwrap();
        h.close_file();
        h.want = Some((6, want)); // as `Hibernated::deferred`, keeping the slot claimed
        assert_eq!(h.user_word(6).unwrap(), want);
        h.rebase_later(&path); // nothing moved: the revive cancels it or waits for it
        assert_eq!(h.revive(&path).is_ok(), ok);
    }
    let _ = std::fs::remove_file(&path);
}

/// `hibernate_later` writes on a thread: a revive right away waits for it and sees the data,
/// and after `wait_written` the file opens on its own (another process could map it).
#[test]
fn hibernate_later_writes_in_background() {
    let path = snap_path("later");
    let a = Arena::create().unwrap();
    a.enter(|| a.set_root(Box::into_raw(Box::new(vec![7u64; 2_000_000])) as usize));
    let h = a.hibernate_later(&path).unwrap();
    let a = h.revive(&path).unwrap();
    let v = unsafe { &*(a.root() as *const Vec<u64>) };
    assert!(v.len() == 2_000_000 && v.iter().all(|&x| x == 7));
    let mut h = a.hibernate_later(&snap_path("later2")).unwrap(); // full write to another file
    h.wait_written().unwrap();
    assert_eq!(h.file_len(), Some(std::fs::metadata(snap_path("later2")).unwrap().len()));
    h.close_file(); // the revive reads the file on its own, as another process would
    let a = h.revive(&snap_path("later2")).unwrap();
    assert_eq!(unsafe { &*(a.root() as *const Vec<u64>) }[1_999_999], 7);
    drop(a);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(snap_path("later2"));
}

/// `hibernate_later` of a revived arena rewrites in place on the thread: the next revive waits
/// for it, the file alone holds the new data, and the footer ends where the kept table says.
#[test]
fn hibernate_later_in_place() {
    let path = snap_path("later-inplace");
    let a = Arena::create().unwrap();
    a.enter(|| a.set_root(Box::into_raw(Box::new(vec![7u64; 2_000_000])) as usize));
    let mut a = a.hibernate(&path).unwrap().revive(&path).unwrap();
    for round in 1..=3u64 {
        // Safety: the root is the vector made above, used only by this thread.
        unsafe { (&mut *(a.root() as *mut Vec<u64>))[round as usize] = 100 + round };
        let mut h = a.hibernate_later(&path).unwrap();
        h.wait_written().unwrap();
        assert_eq!(h.file_len(), Some(std::fs::metadata(&path).unwrap().len()));
        if round == 2 {
            h.close_file(); // read on its own, as another process would
        }
        a = h.revive(&path).unwrap();
        let v = unsafe { &*(a.root() as *const Vec<u64>) };
        assert!((1..=round).all(|r| v[r as usize] == 100 + r) && v[1_999_999] == 7);
    }
    drop(a);
    let _ = std::fs::remove_file(&path);
}

/// Alloc/free throughput (`--ignored alloc_throughput --nocapture`): a mixed workload shaped
/// like a tab's live blocks (mostly 16-256 B, some up to 4 KiB, a few 20-60 KiB), with a
/// sliding window of 10k live blocks, then Vec growth by pushes. Prints ns per operation.
#[test]
#[ignore]
fn alloc_throughput() {
    let a = Arena::create().unwrap();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    const OPS: usize = 2_000_000;
    let sizes: Vec<usize> = (0..OPS)
        .map(|_| match rnd() % 100 {
            0 => 20_000 + (rnd() % 40_000) as usize,
            1..=9 => 256 + (rnd() % 3840) as usize,
            _ => 16 + (rnd() % 240) as usize,
        })
        .collect();
    let picks: Vec<usize> = (0..OPS).map(|_| (rnd() % 10_000) as usize).collect();
    let mut live: Vec<(*mut u8, Layout)> = Vec::with_capacity(10_000);
    let t = std::time::Instant::now();
    a.enter(|| {
        for i in 0..OPS {
            let layout = Layout::from_size_align(sizes[i], if i % 16 == 0 { 64 } else { 8 }).unwrap();
            let p = unsafe { std::alloc::alloc(layout) };
            unsafe { *p = i as u8 };
            if live.len() < 10_000 {
                live.push((p, layout));
            } else {
                let (q, l) = std::mem::replace(&mut live[picks[i]], (p, layout));
                unsafe { std::alloc::dealloc(q, l) };
            }
        }
        for (q, l) in live.drain(..) {
            unsafe { std::alloc::dealloc(q, l) };
        }
    });
    let mixed = t.elapsed().as_secs_f64() * 1e9 / (OPS * 2) as f64;
    let t = std::time::Instant::now();
    a.enter(|| {
        for _ in 0..2000 {
            let mut v: Vec<u64> = Vec::new();
            for j in 0..2000u64 {
                v.push(j);
            }
            let mut s = String::new();
            for _ in 0..50 {
                s.push_str("abcdefgh");
            }
            std::hint::black_box((&v, &s));
        }
    });
    let grow = t.elapsed().as_secs_f64() * 1e3;
    println!("ALLOC mixed {mixed:.1} ns/op, grow {grow:.1} ms, top {} MB", unsafe { header(a.slot()).top } >> 20);
}
