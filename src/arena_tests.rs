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
    use std::os::windows::fs::OpenOptionsExt;
    let path = snap_path("handles");
    let a = Arena::create().unwrap();
    let slot = a.slot();
    a.enter(|| {
        let root = Box::new((vec![String::from("by handle"); 3], (0..50_000u32).collect::<Vec<_>>()));
        a.set_root(Box::into_raw(root) as usize);
    });
    let h = a.hibernate_to(File::create(&path).unwrap(), false).unwrap();
    let f = std::fs::OpenOptions::new().read(true).access_mode(GENERIC_READ | GENERIC_EXECUTE).open(&path).unwrap();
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
    assert!(used > 40 << 20, "arena used {used}");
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
        unsafe {
            // mov eax, 42 ; ret
            std::ptr::copy_nonoverlapping([0xB8u8, 42, 0, 0, 0, 0xC3].as_ptr(), p as *mut u8, 6);
            *((p + PAGE) as *mut u64) = 0xC0FFEE;
            let mut old = 0;
            assert!(VirtualProtect(p as *mut c_void, PAGE, PAGE_EXECUTE_READ, &mut old) != 0);
            assert!(VirtualProtect((p + PAGE) as *mut c_void, PAGE, PAGE_READONLY, &mut old) != 0);
            assert!(VirtualProtect((p + 2 * PAGE) as *mut c_void, PAGE, PAGE_NOACCESS, &mut old) != 0);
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
    let prot = |addr: usize| {
        let mut mi = MemInfo::default();
        unsafe { VirtualQuery(addr as *const c_void, &mut mi, std::mem::size_of::<MemInfo>()) };
        mi.protect
    };
    assert_eq!(prot(addrs[0]), PAGE_EXECUTE_READ);
    assert_eq!(prot(addrs[1]), PAGE_READONLY);
    assert_eq!(prot(addrs[2]), PAGE_NOACCESS);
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
    println!("CHILD OK");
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
