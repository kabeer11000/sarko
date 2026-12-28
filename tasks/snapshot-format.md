# Snapshot format

## v6 (2026-12-28) -- page checksums
Arena header stays v5 (no version bump: a snapshot of another build is refused by build id).
Footer magic `SARKOv6T`. Table: `[u32 body length][u32 body checksum][body]`, body = runs, page
runs, one u32 per page of every stored chunk (run order), module list, padded to 32 bytes.
Code: src/arena_sums.rs (own hash; detects damage, not tampering).

- Every hibernate hashes what it writes; an in-place rewrite keeps the sums of pages it leaves
  alone. The background file rebase verifies a run before moving values in it, then re-sums.
- Verified only when it can have been damaged: the file was last written before this boot
  (mtime against OS uptime, 5 s margin), or the previous run left no clean exit
  (`arena::verify_all`, logging::watch_exit). Then: up to 8 threads after mapping, before
  anything is written to the view or runs; mismatch = InvalidData "damaged", and the tab
  reloads with its page state. Not covered: disk damage to a file written in this boot after
  a clean exit (it is served from the OS cache unless evicted).
- Tests: arena::tests::damaged_snapshot_rejected (data bit, table bit, after an in-place rewrite;
  the file's time set back as after a reboot).

Measured (bench --quick --only hib, C: NTFS SSD, medians of 19 alternating runs, base 1afcaf7f,
machine shared):

| page | hibernate (UI) | re-hibernate | full write on file | revive | child revive |
|---|---|---|---|---|---|
| table | 4.32 -> 3.96 | 3.64 -> 4.06 | 60.5 -> 71.6 | 1.13 -> 1.10 | 1.32 -> 1.38 |
| article | 2.98 -> 2.84 | 3.55 -> 3.20 | 28.5 -> 34.1 | 1.01 -> 1.01 | 1.17 -> 1.09 |
| cards | 3.70 -> 3.13 | 3.30 -> 3.68 | 28.9 -> 33.0 | 0.84 -> 0.96 | 1.21 -> 0.98 |
| example | 2.36 -> 2.93 | 2.76 -> 2.84 | 14.5 -> 18.9 | 0.82 -> 0.83 | 0.91 -> 0.97 |
| timers | 2.52 -> 2.33 | 2.85 -> 2.73 | 16.1 -> 18.2 | 0.79 -> 0.82 | 0.89 -> 0.99 |

Full-write sums are computed on the `arena-write` thread, so the UI hibernate is unchanged;
the file is complete 13-30% later (a revive inside that window waits for it). A check after a
reboot costs about 3-12 ms for 10-50 MB (first measurement of this round); not measured cold
or on HDD / exFAT.

## v5 (current, 2026-12-23) -- arena header v5: small blocks without a header
File layout unchanged from v4 (chunks, table, footer `SARKOv4T`); the arena `Header` at the
slot base (stored in file chunk 0) is version 5 and the allocator data inside the arena changed,
so v4 snapshots are refused: `Hibernated::open` returns InvalidData "not a sarko arena v5
snapshot (version 4)" before anything is mapped, and the tab reloads from its URL (the same
path as a snapshot from another build). Test: arena::tests::old_version_snapshot_rejected.

Allocator (src/arena.rs, caches stream; numbers in tasks/caches.md):
- Small blocks (<= 32 KiB, alignment up to 4 KiB) have no per-block header (was 16 bytes:
  [block size, offset]). Each size class is carved from runs: page multiples holding whole
  blocks with at most 1/8 left over (one page for most classes up to 1 KiB). A run is handed
  out through a per-class cursor (`run_next` / `run_end`), so untouched blocks stay zero
  and cost nothing in a snapshot; freed blocks go to the class free list as before.
- Page table: one byte per page of the slot from its base, class + 1 for run pages, 0
  otherwise (`Header::table`, `table_len`). free / `usable` / realloc read the class from it.
  The first table sits in the rest of the header's page (covers the first 13 MiB of the slot);
  past that it moves into an internal large block (doubling, not counted in `live`).
- Over-aligned small allocations use the smallest class that is a multiple of the alignment
  (blocks are run start + k * class size, run starts page aligned).
- Large blocks (> 32 KiB or alignment > 4 KiB) keep the 16-byte header, page granularity,
  the address-ordered merging free list and trimming back into the bump region.
- New Header fields (appended): `run_next[40]`, `run_end[40]`, `table`, `table_len`; the first
  bump allocation starts at the second page (`top = PAGE`).
- Arena::audit skips each class's unused run tail like free blocks.
- Tests: small_blocks_have_no_header, small_overaligned, page_table_grows (table moves past the
  header page and survives a revive), old_version_snapshot_rejected, alloc_throughput (ignored,
  timing).

## v4 (2026-12-14) -- incremental in-place re-hibernate
Code: src/arena_snapshot.rs (module docs hold the layout). Measurements and the ranked list of
what was tried: tasks/snapshot-perf.md.

    [64 KiB chunks; file chunk 0 holds address chunk 0 (the Header)]
    [table: u32 n_runs, (u32 first_chunk, u32 count, u32 file_chunk)*,
            u32 n_page_runs, (u32 first_page, u32 count, u32 state)*]
    [zero padding][footer: u64 table_offset, u64 "SARKOv4T"]

Changes from v3:
- Each run records its first file chunk, so runs are no longer contiguous in the file: chunks
  stored by an earlier hibernate keep their place, new chunks are appended, dropped chunks are
  garbage until a full rewrite (when garbage would exceed the live data).
- Header: `platform` (os << 16 | arch, 1/1 = windows/x86_64) and `page_size`, checked on open
  (tasks/platform-ports.md section D; the neutral page-state encoding, 16-byte build id and
  pack hash of that plan are not done yet).
- Page states store write-copy forms as their private forms (fewer page runs).
- Re-hibernating an arena revived from file F into F writes in place: only pages written since
  the revive (a copy-on-write view page reports PAGE_READWRITE / PAGE_EXECUTE_READWRITE once
  written, never a write-copy form again: arena::tests::v4_written_view_pages_are_dirty), copied
  through a writable view of F; then new chunks, table, footer. The footer is zeroed first, so
  a crash part-way leaves a file that fails to open and the tab reloads from its URL. Files are
  never truncated (a mapped file must not shrink); a shorter table is zero-padded.
- Any other target (first hibernate, another path, `hibernate_to`, compaction) writes the whole
  file (tmp + rename), straight from arena memory in <= 1 MiB write calls.
- The snapshot file handle (read, write, execute) stays open in the `Hibernated` and is reused
  by the next revive of the same path (no open: no antivirus scan, no exFAT close).
- Revive queues a prefetch of every stored chunk (PrefetchVirtualMemory on the
  `arena-prefetch` thread): from disk, faulting pages in one by one was 1.2-4x slower to
  interactive (tasks/snapshot-perf.md, "Cold revive"). No format change.
- Memory is released on the `arena-release` thread; mapping the slot again waits until its
  address space is free (arena.rs `wait_released`).
- v3 files fail the version check and the tab reloads from its URL.
- Tests: v4_incremental_in_place (3 rounds in place, revived in a child process),
  v4_compacts_when_garbage_dominates, v4_written_view_pages_are_dirty, plus the v3 tests.

## v3 (2026-12-13) -- filesystem-agnostic, exFAT-friendly
Layout (src/arena.rs, "Snapshot format v3"):

    [stored 64 KiB chunks in address order; chunk 0 (Header) always first]
    [table: u32 n_runs, (u32 first_chunk, u32 count)*,
            u32 n_page_runs, (u32 first_page, u32 count, u32 state)*]
    [footer: u64 table_offset, u64 "SARKOv3T"]

- Hibernate walks the slot with VirtualQuery. A chunk is stored only if it has a readable,
  non-zero page outside free large blocks. Skipped: never-committed reservations (JS engine
  cages), zero chunks, freed memory. Works on exFAT (no sparse files) because skipped data is
  simply never written.
- Page state per 4 KiB page: 0 = uncommitted, else protection; reapplied on revive
  (write-copy forms on file views, private forms in reserved gaps).
- Revive: one copy-on-write view per stored run (opened GENERIC_READ|GENERIC_EXECUTE, mapping
  PAGE_EXECUTE_WRITECOPY, view FILE_MAP_COPY|FILE_MAP_EXECUTE, so JIT code pages run), gaps
  reserved and committed only where pages were committed. Lazy paging unchanged.
- Tests: arena::tests::v3_skips_zero_and_free_chunks (40 MB arena -> < 4 MB file),
  v3_protections_and_exec_in_child (RX code page runs after revive in another process,
  READONLY / NOACCESS preserved).
- Measured: example.com tab arena 5.1 MB -> 2.36 MB file.

## Future (not started)
- Incremental hibernate: done in v4 (dirty pages from the view protections, in place, append,
  compact). Not done: incremental for a never-hibernated arena (GetWriteWatch would need
  MEM_WRITE_WATCH on the slot reservation; there is no earlier file to be incremental against).
- NTFS: sparse files (FSCTL_SET_SPARSE + FSCTL_SET_ZERO_DATA) would allow address == file
  offset (single view per arena, fewer mappings); block cloning on ReFS (FSCTL_DUPLICATE_EXTENTS)
  for cheap incremental copies.
- macOS APFS: clonefile() for copy-on-write snapshot generations; F_PUNCHHOLE for sparse.
- Linux btrfs/XFS/ZFS: reflink (FICLONE / copy_file_range) for generations; fallocate
  PUNCH_HOLE for sparse; mmap MAP_PRIVATE|MAP_FIXED_NOREPLACE for revive.
- Optional compression for cold tabs (breaks lazy mmap; only for tabs unlikely to revive soon).
- Antivirus: freshly written .snap files can be scanned on first map (seen as 0.5 s outliers);
  document a Defender exclusion for the snapshot folder or pre-open files at write time.
