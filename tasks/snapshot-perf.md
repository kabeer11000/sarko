# Snapshot performance (hibernate, revive, size, first frame)

Stream: snapshot. Branch `snapshot-perf` (worktree E:/Software/sarko-wt/snapshot, from master
93b689f). Code: src/arena_snapshot.rs (format v4), src/arena.rs (release thread, kept handle),
src/arena_tests.rs, bench hibernation suite. Format reference: tasks/snapshot-format.md.

## How to measure

```
export CARGO_TARGET_DIR=E:/Software/sarko/target-agents/snapshot CARGO_BUILD_JOBS=4
cargo build -p blitz-arena --release --bin bench
# fixtures + real sites by name, E: (exFAT, HDD) and C: (NTFS, SSD), same process + child:
target-agents/snapshot/release/deps/bench.exe --quick --only hib --sites example,wikipedia,mdn
bench.exe --compare <old>/report.json <new>/report.json
# arena-only phases on a synthetic 58 MB arena (500k small objects, 24 MB data, 16 MB zeros):
SARKO_SNAP_BENCH_DIR=E:/... cargo test -p sarko --release -- --ignored --nocapture --exact arena::tests::snapshot_timings
```

Machine: 16 threads; E: exFAT on an HDD, C: NTFS SSD with real-time antivirus. Other agents'
builds ran during some runs (CPU load 0-36%). Numbers are medians of 3 bench runs (each 3
cycles per disk) unless noted. Reports: .verify/bench/20261214-1555{19,54}Z, 155616Z (before),
20261214-1705{50}Z, 170609Z, 170628Z (after). The snapshot is in the OS file cache when revived
(warm revive); cold revive is measured separately, see "Cold revive" below.

## Results (before = master 93b689f v3, after = c20d340 v4)

Before: reports 20261214-155519Z, -155554Z, -155616Z. After: -173023Z, -173053Z, -173120Z.
Times in ms, medians of 3 runs.

| page | disk | snapshot MB | hibernate | re-hibernate | revive (right after) | revive 200 ms later | 1st paint after revive | child revive | child 1st paint |
|---|---|---|---|---|---|---|---|---|---|
| example | E | 8.19 -> 8.25 | 14.5 -> 12.8 | 20.7 -> 2.25 | 0.34 -> 0.96 | 0.25 | 3.21 -> 4.25 | 0.32 -> 0.29 | 19.6 -> 21.9 |
| example | C | 8.19 -> 8.31 | 12.0 -> 9.44 | 12.4 -> 2.09 | 5.16 -> 0.98 | 0.23 | 3.02 -> 3.18 | 0.34 -> 0.32 | 25.8 -> 18.3 |
| wikipedia | E | 33.2 -> 36.4* | 33.7 -> 32.1 | 46.3 -> 5.51 | 0.77 -> 2.48 | 0.35 | 9.82 -> 12.3 | 0.99 -> 0.48 | 37.9 -> 43.1 |
| wikipedia | C | 33.3 -> 36.4* | 33.5 -> 30.8 | 39.0 -> 3.78 | 3.13 -> 2.11 | 0.49 | 10.2 -> 9.49 | 1.02 -> 0.56 | 37.8 -> 34.2 |
| mdn | E | 38.3 -> 37.9 | 38.5 -> 27.9 | 49.9 -> 5.12 | 0.80 -> 2.24 | 0.43 | 11.7 -> 8.93 | crash** | crash** |
| mdn | C | 38.3 -> 37.9 | 40.8 -> 35.5 | 48.7 -> 6.05 | 1.35 -> 2.49 | 0.51 | 11.2 -> 9.85 | crash** | crash** |
| table (heavy fixture, 60 MB arena) | E | 48.6 -> 48.8 | 42.6 -> 41.8 | 77.2 -> 12.0 | 0.62 -> 2.84 | 0.52 | 19.7 -> 19.1 | 0.60 -> 0.58 | 48.3 -> 47.4 |
| table | C | 48.7 -> 48.8 | 63.3 -> 42.4 | 58.7 -> 12.1 | 0.76 -> 3.37 | 0.61 | 22.3 -> 18.6 | 0.80 -> 0.65 | 44.1 -> 35.7 |
| article | E | 18.3 -> 18.2 | 27.8 -> 18.4 | 31.1 -> 2.99 | 0.42 -> 1.17 | 0.31 | 8.93 -> 5.58 | 0.58 -> 0.29 | 30.6 -> 22.8 |
| cards | E | 18.4 -> 18.4 | 23.9 -> 19.7 | 32.0 -> 5.41 | 0.43 -> 1.66 | 0.35 | 23.6 -> 21.4 | 0.52 -> 0.32 | 47.5 -> 38.1 |
| timers | E | 8.31 -> 8.13 | 15.8 -> 13.1 | 18.8 -> 2.15 | 0.34 -> 0.73 | 0.25 | 3.31 -> 2.81 | 0.30 -> 0.20 | 16.9 -> 18.1 |

(*) the live Wikipedia article grew between runs (arena 37.3 -> 41.0 MB); the snapshot/arena
ratio is unchanged (0.89). (**) see Open: pre-existing child crash on mdn. Single cells swing
by 2x with machine load (other agents' builds on the same HDD): first paint and child columns
do not run changed code beyond the map and move both ways between runs.

- `re-hibernate` (a revived tab hibernated again, the common case for tabs switched back and
  forth) is 8-12x faster: only the pages written since the revive are written.
- `hibernate` of a never-hibernated tab is 0-35% faster (no staging copy, no file close).
- `revive (right after)` is the bench's back-to-back hibernate + revive: it now includes the
  end of the background unmapping of the slot (1-3 ms for 30-60 MB arenas), above the CLAUDE.md
  +20% budget for E:. A revive that does not follow its hibernate within a few ms does not
  wait: `revive 200 ms later` is 0.2-0.6 ms, like or below the old E: numbers and 5-20x below
  the old C: numbers (the revive neither opens nor reads the file it just wrote: no 3-7 ms
  antivirus scan, no exFAT stall behind the lazy writer). Selftests agree: same-process revive
  0.19-0.35 ms, jstest SpiderMonkey 18 MB right after its hibernate 0.24-0.33 ms.
- First paint after revive, child revive and child first paint are unchanged within noise.
- Snapshot size is unchanged (same chunk selection; the table is < 1 KiB).

Synthetic 58 MB arena (snapshot_timings, E: exFAT, medians of 5; worst case: every page of
the arena read after revive, so all 15k pages are resident when it is unmapped):

| phase | before (v3) | after |
|---|---|---|
| hibernate (fresh arena) | 64.9 ms | 40-49 ms |
| revive (right after the hibernate) | 0.76 | 4-6 (waits for the 58 MB VirtualFree) |
| read every page after revive (soft faults) | 30.6 | 22-31 (unchanged) |
| write 1000 objects on 1000 pages (COW faults) | 2.49 | 1.9-2.6 (unchanged) |
| re-hibernate to the same file | 64.1 | 7.6-10.7 |
| re-hibernate to another file (full rewrite) | 77.3 | 52-66 |

## Where the time went (measured with temporary phase traces, removed)

- Full hibernate: plan (VirtualQuery walk + zero scan) 1-4 ms, writing 6-50 ms (kernel copy
  into the file cache, ~1 ms/MB, slower on exFAT), unmapping the arena 0.1-12 ms.
- Re-hibernate in place (before the release thread): plan 0.02-2 ms, copying dirty pages 0.2-8
  ms (2-3 us per page), then release 0.6-2 ms on C: and 6-15 ms on E:, of which ~7 ms was
  closing the snapshot file after modifying it (exFAT updates the directory entry on close).
- Revive: open + read header/table 0.06 ms on E:, 3-7 ms on C: (antivirus scan of a freshly
  written file on open); mapping 0.05-0.5 ms (11-20 views, 6-21 page runs). With 200 ms
  between hibernate and revive, reading header/table on exFAT stalled 40-650 ms in 6 of 14
  revives while the lazy writer flushed (fixed by keeping the table, c20d340); CreateFileMapping
  stalls 6-15 ms at times for the same reason (2 of 48 idle revives still show ~100 ms).
- First frame after revive: 1-6 ms above a warm paint. Soft faults on the file view cost
  ~1.8 us per page read and ~2.3 us per page written (COW copy); layout/style state survives in
  the arena, so no relayout happens.
- exFAT on this HDD stalls 100 ms - 3 s at times when creating/renaming files or opening a
  file while the lazy writer flushes (seen before and after, e.g. hibernate of `table` 1.07 s
  and 1.57 s in two runs, revive 73-300 ms in selftests of both builds). In-place re-hibernate
  avoids create/rename entirely.

## Ranked opportunities (expected gain, risk, invariants) and status

1. **Incremental in-place re-hibernate** -- DONE (4ec8852). Gain 8-12x on re-hibernate, less
   disk traffic. Risk: dirty detection must be exact. Basis: a write-copy view page reports
   PAGE_READWRITE once written and never a write-copy form again, also after VirtualProtect to
   PAGE_WRITECOPY (tested: v4_written_view_pages_are_dirty; QueryWorkingSetEx's shared bit
   agrees in every case, including pages trimmed from the working set). Invariants: none
   touched (memory layout unchanged); crash safety by clearing the footer first; never
   truncating.
2. **Release on a background thread** -- DONE (1ed2a80, 6ac896d, race fix d3078aa). Gain 1-15 ms per hibernate.
   Risk: the slot must not be remapped early (`wait_released` in Arena::fresh and revive; a
   compacting rewrite waits for the file to close before replacing it). One long-lived thread
   (a thread per job cost ~5 ms to start). Invariant 4/5: the thread runs outside every arena,
   allocates nothing in one, and its channel is a process global created under `outside`.
3. **Keep the snapshot handle (and its parsed table) from hibernate to revive** -- DONE
   (c9f5661, c20d340). Gain 3-7 ms per revive on NTFS with antivirus, ~7 ms on exFAT, and the
   40-650 ms exFAT read stalls. Risk: a kept handle to a file another process
   replaced would revive the older file (only if two processes share one profile, unsupported).
4. **Direct writes from arena memory in <= 1 MiB calls** -- DONE (4ec8852). Gain ~10-20% of
   a full hibernate. Measured: 256 KiB, 1 MiB and 4 MiB calls are equal; one 58 MB call is
   5-30x slower (cache-manager write throttling).
5. **Parallel chunk I/O** -- REJECTED: 2 threads equal, 4-8 threads 4-10x slower (writes
   beyond the valid data length serialise and force zero-fill).
6. **Pre-extending the file (SetEndOfFile)** -- REJECTED: no measurable change.
7. **Unbuffered / write-through writes** -- NOT DONE: hibernate would wait for the HDD
   (~100 MB/s: 0.3-0.5 s for 40 MB instead of 30 ms). Only useful for a background durable
   flush, which the lazy writer already does.
8. **Compression (lz4/zstd per chunk)** -- NOT DONE: breaks lazy mapping (revive would have to
   decompress everything: 33 MB at 2-4 GB/s = 10-15 ms instead of 0.4 ms) and costs ~60-100 ms
   to compress 40 MB at lz4 speeds, while the write it saves is a cache copy of ~30 ms. Worth it
   only as a separate cold tier (tabs hibernated for hours, or written to slow disks), see Open.
9. **Lazy (mapped) vs eager (read) revive** -- KEPT lazy: eager costs a copy of every stored
   page (5-15 ms for 30-50 MB), doubles memory (private copy plus file cache) and loses the
   clean/dirty tracking incremental hibernate relies on.
10. **PrefetchVirtualMemory** -- DONE (branch snapshot-cold): all stored chunks, on a
   background thread, at every revive. See "Cold revive".
11. **Skipping zero / freed pages inside stored chunks** -- NOT POSSIBLE with views: Windows maps
   file views at 64 KiB granularity. Whole zero/free chunks are already skipped.
12. **Avoiding work after revive** -- nothing to remove in arena code: style and layout survive
   in the arena; the first frame pays soft faults only (1-6 ms). The child process's first
   paint (~30-45 ms) is renderer cold start (glyph cache, vello init), see Open.
13. **Smaller metadata** -- nothing to gain: table < 1 KiB, header one page.
14. **Fewer VirtualProtect calls on revive** -- nothing to gain: map is 0.05-0.5 ms in total.

## Open

- mdn cross-process revive crash: fixed on master by sm-revive (mdn revives in the cold
  bench child, 2026-12-15).
- Child first paint ~30-45 ms vs ~3-12 ms in the parent: cold renderer caches in a fresh
  process (render stream: render.rs, glyph/image caches are outside arenas by design).
- exFAT stalls (100 ms - 3 s) on file create/rename (full hibernate) and section creation
  (revive) during lazy-writer flushes: worth a look with procmon/ETW; NTFS does not show them.
  Ideas: keep the section object too when a re-hibernate appended nothing (revive = views
  only); write full snapshots into a preallocated file per slot instead of tmp + rename.
- `revive_from` / `hibernate_to` (broker handle path, process model) always write in full; an
  in-place variant needs the broker to hand out one read/write/execute handle per tab.
- Cold tier: compress snapshots of tabs hibernated for a long time (not mapped again soon).
- tasks/platform-ports.md v4 items not done here: neutral page-state encoding, 16-byte build
  id, font pack hash (the header has the platform tag and page size).
- Running gates against the default data dir while another agent's browser selftest runs
  shares `%LOCALAPPDATA%\sarko-blitz\slot-N.snap` and can corrupt each other's snapshots (one
  SpiderMonkey jstest "corrupt footer" probably seen this way); gates here used SARKO_DATA on E:.
- Hazard record for tasks/blitz-statics.md (lead's file): arena.rs adds process globals
  `RELEASING` (per-slot AtomicU8) and the `arena-release` worker's channel (OnceLock, created
  under `outside`); neither holds arena memory, and the worker allocates nothing in an arena.

## Cold revive (branch snapshot-cold, 2026-12-15)

All numbers above are warm: the snapshot was written moments before and its pages were still
in the OS file cache. A tab revived after a reboot, or after the cache dropped its pages, reads
them from disk. This section measures that and makes it fast.

### Method

```
# from the worktree root; private data dir on E:; nothing on C:
SARKO_DATA='E:\...\data' bench.exe --quick --only hib --cold --sites example,wikipedia
```

`--cold` runs the hibernation suite on E: only (the C: disk row is skipped, the owner's C:
stays untouched) and adds per page, 3 rounds each (bench_parts/cold.rs):

1. hibernate the tab into its own folder, then `Hibernated::close_file()`: drops the handle the
   hibernate keeps for the next revive and waits until the release thread has unmapped the
   slot and closed the files (the cache cannot be purged while this process holds them);
2. a fresh child process (`--child-revive`) opens + revives + paints + runs one JS turn with
   the file in the cache: **warm**;
3. evict the file from the OS cache, prove it, evict again;
4. a fresh child does the same from disk: **cold**; then the parent revives and paints again.

Child columns: `open` (Hibernated::open: open, read header, footer, table), `revive` (map),
`wake` (revive + the engine's revive hooks: JS world, frames, web), `1st paint`, `JS turn`
(`document.querySelectorAll('*').length` evaluated in the page), `open to interactive` (open
through the JS turn).

Eviction, per file, no admin rights, the system standby list untouched: open the file with
FILE_FLAG_NO_BUFFERING and close it. When a non-cached handle opens a file that has no cached
handles open and no mapped views, the file system flushes and purges the file's data section
(FastFAT's FatOpenExistingFcb does exactly this; NTFS and, as measured, exFAT behave alike).
Proof, every round: read the whole file through the cache before and after. Before: 4-29 ms
(memory copy) for 9-49 MB; after: 130-660 ms, 55-80 MB/s, the HDD's speed. Medians per page:

| page | snapshot MB | cached read | read after eviction |
|---|---|---|---|
| example | 8.75 | 4.4 ms | 148-229 ms |
| wikipedia | 33.6 | 19-25 ms | 468-656 ms |
| table | 49.1 | 23-29 ms | 633-660 ms |

Caveats: the first read of a file just written is slow for another reason (on-access antivirus
scan, 7-400 ms), so the cached reference is the second read. The HDD's own DRAM cache is not
cleared (a reboot also power-cycles it); some cold `open` times of 1-3 ms suggest the drive
served the just-written header from it. Linux (later): posix_fadvise(POSIX_FADV_DONTNEED) after
closing every handle.

### Before (no prefetch): cold is 1.2-10x slower to interactive

E: (exFAT, HDD), medians of 3 runs x 3 rounds (reports .verify/bench/20261214-190949Z,
-191054Z, -191211Z; CPU load 8-43% from other agents and the owner). ms, warm -> cold:

| page | snapshot MB | open | wake (revive + hooks) | 1st paint | JS turn | open to interactive |
|---|---|---|---|---|---|---|
| simple | 0.31 | 8.5 -> 3.0 | 0.14 -> 0.65 | 28 -> 28 | - | 38 -> 33 |
| article | 18.9 | 7.5 -> 3.1 | 372 -> 705 | 34 -> 73 | 5.2 -> 129 | 426 -> 954 |
| cards | 19.1 | 7.6 -> 2.9 | 323 -> 734 | 40 -> 500 | 20 -> 179 | 402 -> 1356 |
| table | 49.1 | 20 -> 2.1 | 389 -> 790 | 41 -> 202 | 11 -> 282 | 519 -> 1255 |
| timers | 8.9 | 6.9 -> 3.5 | 285 -> 1049 | 18 -> 20 | 0.75 -> 77 | 386 -> 1177 |
| example | 8.75 | 7.6 -> 2.3 | 477 -> 592 | 25 -> 34 | 1.0 -> 32 | 534 -> 652 |
| wikipedia | 33.6 | 7.5 -> 18 | 356 -> 2158 | 39 -> 907 | 9.1 -> 927 | 407 -> 3934 |
| mdn | 38.6 | child crashes (pre-existing, see Open) | | | | |

- The mapping itself (`revive`, 0.05-0.5 ms) does no I/O; the cost is the page faults that
  follow, one small read per fault cluster, scattered over the file: 50-80 MB/s sequential
  becomes a few MB/s of random reads. The revive hooks, the first paint and the first JS turn
  each fault in their own part of the arena.
- `open` is pure HDD latency (header at the start of the file, table at the end): 1 ms to 2 s
  per round in both builds, no trend; median 2-18 ms.
- Warm `wake` in a fresh child is 280-480 ms for every page with JS (0.14 ms without): the
  revive hooks in a process whose JS engine is still cold, not snapshot I/O (`revive` is
  < 1 ms). This dominates warm time to interactive in a new process (session restore, process
  mode): for the JS engine stream.

### Options tried (one run each, E:, reports 20261214-185351Z .. -185941Z)

Cold open to interactive, ms (wikipedia / table / article):

| prefetch | wikipedia | table | article | note |
|---|---|---|---|---|
| none | 2578 | 3436 | 1892 | |
| all stored chunks, synchronous in revive | 1442 | 1849 | 800 | revive itself +120-660 ms |
| hot pages (in the working set at hibernate, new table section), synchronous | 2209 | 1584 | 1092 | JS turn still cold: pages not touched before the last hibernate |
| hot pages, background thread | 5201 | 1163 | 880 | |
| **all stored chunks, background thread** | **847** | 1269 | **673** | kept |

- Prefetching everything beats a hot list: a snapshot holds only live data (zero and free
  chunks are skipped), so "everything" is close to "what a tab touches" anyway, and one
  sequential read is what an HDD does best. A hot list cost a QueryWorkingSetEx over every
  stored page at hibernate and a format addition, and missed pages the next session needed.
- Background beats synchronous: the hooks and the paint fault in what they need first (the
  pages being read are waited for, not read twice) while the prefetch streams the rest.
- Not done: ordering chunks in the file by first use (the file is already in address order
  and read whole); a thread per revive (a long-lived worker instead, see below).

### Kept: background prefetch of every stored chunk (arena_snapshot.rs `Prefetch`)

`Hibernated::map` queues one PrefetchVirtualMemory job over all stored runs (address order,
file order for a full snapshot) to the `arena-prefetch` worker and returns. The OS reads the
ranges into the file cache in large I/Os; cached pages cost nothing, so warm revives are
unaffected. Pages are not added to the working set: first touch is a soft fault. A job whose
slot was hibernated (unmapped) or remapped in the meantime only fails or wastes the hint.
`arena_release.rs` now has one generic `background(worker, name, job)` (the release thread
and the prefetch thread are both long-lived workers that drop their jobs).
Also: `Hibernated::open` keeps the file and its parsed table for the revive (no second open
and no second header/table read at session restore).

After (reports 20261214-190628Z, -190742Z, -190835Z; CPU load 6-33%), warm -> cold:

| page | open | wake | 1st paint | JS turn | open to interactive | cold before -> after |
|---|---|---|---|---|---|---|
| simple | 7.9 -> 2.5 | 0.23 -> 0.77 | 19 -> 22 | - | 26 -> 30 | 33 -> 30 |
| article | 8.9 -> 19 | 353 -> 491 | 27 -> 30 | 3.1 -> 3.9 | 402 -> 546 | 954 -> **546** (1.7x) |
| cards | 6.0 -> 16 | 274 -> 480 | 41 -> 40 | 6.0 -> 5.8 | 330 -> 602 | 1356 -> **602** (2.3x) |
| table | 8.0 -> 46 | 286 -> 860 | 43 -> 49 | 13 -> 12 | 345 -> 1036 | 1255 -> **1036** (1.2x) |
| timers | 7.1 -> 3.3 | 416 -> 412 | 25 -> 20 | 0.84 -> 0.83 | 454 -> 472 | 1177 -> **472** (2.5x) |
| example | 7.6 -> 2.6 | 305 -> 389 | 21 -> 23 | 0.68 -> 0.81 | 334 -> 471 | 652 -> **471** (1.4x) |
| wikipedia | 9.3 -> 2.4 | 320 -> 850 | 49 -> 45 | 9.2 -> 9.4 | 388 -> 913 | 3934 -> **913** (4.3x) |

- Cold first paint and first JS turn are now at warm levels; what remains is the hooks
  waiting for the part of the sequential read they need (table: 49 MB at ~75 MB/s = 650 ms
  is the floor for reading it all; the hooks need most of it).
- Warm, same process (bench hibernation table, medians of the same runs, before -> after):
  revive 0.06-3.0 -> 0.05-2.9 ms, hibernate 13-42 -> 8-36 ms, re-hibernate 0.2-13 -> 0.2-12
  ms, first paint after revive unchanged, snapshot size unchanged (no format change). Within
  noise; nothing on the hibernate path changed.
- `revive 200 ms later` shows 100-470 ms outliers in 0-4 of 7 pages per run in both builds
  (exFAT stall while the lazy writer flushes, see "Where the time went"), not attributable.

### After the merge with master (os layer, mdn revives)

Since linux-port phase 0 the OS calls live in src/arena_os/{windows,linux}.rs: the revive
queues `Prefetch` (arena_snapshot.rs) on the os-neutral `arena-prefetch` worker, whose job
calls `os::prefetch(ranges)`: PrefetchVirtualMemory on Windows, MADV_WILLNEED on Linux.

Windows bench, merged build (c0642ea), E:, medians of 3 runs (reports
.verify/bench/20261214-195250Z, -195428Z, -195621Z; CPU load 30-44%, heavier than the runs
above, so cold reads are slower: 155-900 ms), warm -> cold open to interactive, ms:

| page | warm | cold | cold before the prefetch |
|---|---|---|---|
| article | 500 | 841 | 954 |
| cards | 526 | 883 | 1356 |
| table | 446 | 1510 | 1255 |
| timers | 464 | 895 | 1177 |
| example | 414 | 654 | 652 |
| wikipedia | 567 | 1074 | 3934 |
| mdn (revives now: sm-revive fix) | 678 | 1199 | not measured |

Cold first paint and JS turn stay at warm levels (mdn 48 -> 53 ms, 10.7 -> 8.9 ms); the rest
is the revive hooks waiting for their share of the sequential read on a busy disk.

Synthetic arena, same test on both systems (`arena::tests::cold_revive_timings`, ignored:
58 MB file of 500k small objects + 24 MB data; children revive alternately warm and evicted
and read every page in a scattered order), medians of 5 children per side, 3 runs:

| disk | whole-file read cached -> evicted | revive warm / cold | read every page warm / cold |
|---|---|---|---|
| E: exFAT HDD (Windows) | 29-35 -> 832-1046 ms | 0.7-0.9 / 31-570 ms | 38-41 / 748-827 ms |
| NVMe ext4 (Linux VM, /mnt/nvme, kernel 7.0, load avg ~10) | 36-43 -> 65-85 ms | 0.09-0.12 / 0.33-0.42 ms | 11-15 / 28-29 ms |

- On the HDD the cold touch is bound by reading the file (~65 MB/s): the prefetch turns
  scattered faults into one sequential read; little more is possible without reading less.
- On NVMe, before the Linux fix below, a cold touch took 205-243 ms (8x the 28 ms now; warm
  11-15 ms), although the whole file reads cold in 65-85 ms: scattered faults read it in small
  pieces.
- Linux readahead cap: MADV_WILLNEED (and readahead(2)) over a large range reads only about one
  readahead window (read_ahead_kb, 128 KiB here) and drops the rest. Measured (sync, in the
  revive path, cold touch afterwards): one call per run 220-230 ms (no gain), 2 MiB calls
  208-228 ms (no gain), 128 KiB calls 15-19 ms (+21-26 ms spent in the calls); readahead(2) in
  128 KiB calls the same; a plain pread of the whole file 15-17 ms (+47-50 ms, and a cached
  copy on every warm revive). Kept: madvise in 128 KiB calls on the worker thread (warm cost
  ~1 ms there, off the revive path; ponytail note on the fixed step in arena_os/linux.rs).
- Eviction on Linux: fsync, then posix_fadvise(POSIX_FADV_DONTNEED) on the closed-elsewhere
  file; proof as on Windows (whole-file read 36-43 -> 65-85 ms on NVMe).
- Reproduce (Linux VM): `bash scripts/linux-vm/run.sh <stream> 'SARKO_SNAP_BENCH_DIR=/mnt/nvme/
  sarko/coldtest cargo test -p sarko --release -- --ignored --nocapture --exact
  arena::tests::cold_revive_timings'`; Windows: the test exe with SARKO_SNAP_BENCH_DIR on E:.
- NTFS SSD (C:) not measured on purpose (owner: nothing on C:).

### Hazard record (for tasks/blitz-statics.md)

New process global: the `arena-prefetch` worker (a OnceLock'd channel sender, created under
`outside`) and its thread. It holds address ranges only, never arena memory; the thread runs
outside every arena, allocates nothing in one, and its job is a syscall hint that reads no
memory on our behalf. It does not run page code, so quiescence for snapshots is unaffected.

### Open (cold)

- The JS engine's revive hooks in a fresh process: 280-480 ms warm (above). The largest
  remaining cost of time to interactive in a new process, cold or warm.
- One prefetch queue for all slots: at session restore a background tab's prefetch can delay
  the active tab's (ponytail note in `map`). Restore the active tab first, or per-slot jobs
  with cancellation, if session restore shows it.

## Commits (branch snapshot-perf)

d5ac35c bench --sites; 719cede split arena.rs (1644 -> 719 lines + audit/snapshot/tests files);
16e65e3 snapshot_timings test; 4ec8852 v4 incremental in-place re-hibernate; 1ed2a80 release on
a background thread; 6ac896d one release worker, address space freed before files close;
c9f5661 keep the snapshot handle; d3078aa release race fix (counters); ced9794 bench idle
revive column; c20d340 keep the parsed table; 3f89a14 docs; 97b915f release worker moved to
arena_release.rs (arena.rs 731 lines). Gates below were rerun on 97b915f.

## Gates run (release, CARGO_TARGET_DIR=target-agents/snapshot, SARKO_DATA on E: exFAT)

- `cargo test -p sarko --release`: 39 passed, 0 failed (8 ignored: child sides, timings).
- `browser --selftest`: pass; cross-process restore pixel-identical for example.com and
  Wikipedia (HN differs by design).
- `browser --selftest --jstest`: 44 PASS, 0 FAIL on SpiderMonkey and on `SARKO_JS=quickjs`.
- `browser --selftest --media`: 16 passed, 0 failed. `--jsrevive`: JSREVIVE PASS.
- `sarko-host --selftest`: 0 failures.
- One SpiderMonkey jstest run against the default data dir (`%LOCALAPPDATA%\sarko-blitz`) failed
  with "corrupt footer" on revive after a 205 ms hibernate; not reproduced in 3 more runs there
  nor in 8 runs with a private SARKO_DATA. Most likely another process (an agent's selftest or
  browser) writing `slot-2.tmp`/`slot-2.snap` in the shared folder at the same time; unproven.
