//! `Arena::audit`: scan an arena for pointers that leave it (invariant 2), classify them by
//! target (heap, mapped file, DLL) and name the target.

use super::*;

impl Arena {
    /// Conservatively scan the live allocations of this arena for words that point outside
    /// it, other than into our own executable image. Those are invariant violations: they
    /// dangle after a revive in another process (heap, mapped files) or after a reboot
    /// (system DLL images, whose base is randomised per boot on Windows, per exec on Linux).
    /// Runs outside every arena: its scratch (free list, the classifier's cached region bases)
    /// left in a tab arena would be stale DLL addresses there, which a later revive's rebase
    /// finds in unused capacity and cannot place after a DLL update (the tab then reloads).
    pub fn audit(&self) -> Audit {
        outside(|| self.audit_outside())
    }

    fn audit_outside(&self) -> Audit {
        quiesce(self.slot()); // background threads writing the arena would show transient values
        let slot = self.slot();
        let base = slot_base(slot);
        let h = unsafe { header(slot) };
        // Free blocks hold stale data; skip them.
        let mut free: Vec<(usize, usize)> = Vec::new();
        for (c, &head) in h.free.iter().enumerate() {
            let mut b = head;
            while b != 0 {
                free.push((b, b + CLASSES[c]));
                b = unsafe { *(b as *const usize) };
            }
            // The not yet handed out tail of the class's newest run.
            if h.run_next[c] < h.run_end[c] {
                free.push((h.run_next[c], h.run_end[c]));
            }
        }
        let mut b = h.large;
        while b != 0 {
            let size = unsafe { *((b + 8) as *const usize) };
            free.push((b, b + size));
            b = unsafe { *(b as *const usize) };
        }
        free.sort_unstable();
        let mut targets = os::Classifier::new();
        // Page runs of the used part, to skip decommitted / no-access ranges (e.g. left by a JS
        // engine inside the slot).
        // Safety: the query only reads the address-space layout.
        let pages = unsafe { os::query_pages(base, h.top) };
        let mut report = Audit::default();
        let mut fi = 0;
        let mut pi = 0;
        let mut addr = base + HEADER_SIZE;
        let end = base + h.top;
        while addr + 8 <= end {
            while fi < free.len() && free[fi].1 <= addr {
                fi += 1;
            }
            if fi < free.len() && free[fi].0 <= addr {
                addr = free[fi].1;
                continue;
            }
            while pi < pages.len() && base + pages[pi].0 + pages[pi].1 <= addr {
                pi += 1;
            }
            let Some(&(off, len, state, _)) = pages.get(pi) else { break };
            if !readable(state) {
                addr = base + off + len;
                continue;
            }
            let v = unsafe { *(addr as *const usize) };
            addr += 8;
            // Real object pointers are 8-aligned; this filters most small integers that
            // happen to fall in low mapped regions.
            if v % 8 != 0 || !(0x10000..0x8000_0000_0000).contains(&v) || slot_of(v).is_some() {
                continue;
            }
            let (kind, label) = match targets.classify(v) {
                os::Target::Skip => continue,
                os::Target::Noise => {
                    report.noise += 1;
                    continue;
                }
                os::Target::Hit(kind, label) => (kind, label),
            };
            *report.counts.entry(kind).or_default() += 1;
            *report.targets.entry(label).or_default() += 1;
            // Callers may confirm heap and DLL hits by offset (data vs pointer): keep all of them.
            if report.samples.len() < 40 || kind == "heap" || kind == "dll" {
                report.samples.push((addr - 8 - base, v, kind));
            }
        }
        report
    }
}

/// Result of `Arena::audit`.
#[derive(Default, Debug)]
pub struct Audit {
    /// Outside pointers by region kind: "heap", "mapped", "dll", "other".
    pub counts: std::collections::BTreeMap<&'static str, usize>,
    /// Outside pointers by target (module or mapped file name, or heap region).
    pub targets: std::collections::BTreeMap<String, usize>,
    /// (arena offset, value, kind) of the first few hits, plus every heap hit.
    pub samples: Vec<(usize, usize, &'static str)>,
    /// Words that looked like outside pointers but were judged to be integers.
    pub noise: usize,
}

impl Audit {
    pub fn clean(&self) -> bool {
        self.counts.is_empty()
    }
}
