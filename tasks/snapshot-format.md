# Snapshot format

## v3 (current, 2026-12-13) -- filesystem-agnostic, exFAT-friendly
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
- Incremental hibernate: a revived arena's unmodified pages are still file-backed; rewrite
  only dirty chunks (QueryWorkingSetEx shared bit / GetWriteWatch on private regions) and
  append, compacting occasionally.
- NTFS: sparse files (FSCTL_SET_SPARSE + FSCTL_SET_ZERO_DATA) would allow address == file
  offset (single view per arena, fewer mappings); block cloning on ReFS (FSCTL_DUPLICATE_EXTENTS)
  for cheap incremental copies.
- macOS APFS: clonefile() for copy-on-write snapshot generations; F_PUNCHHOLE for sparse.
- Linux btrfs/XFS/ZFS: reflink (FICLONE / copy_file_range) for generations; fallocate
  PUNCH_HOLE for sparse; mmap MAP_PRIVATE|MAP_FIXED_NOREPLACE for revive.
- Optional compression for cold tabs (breaks lazy mmap; only for tabs unlikely to revive soon).
- Antivirus: freshly written .snap files can be scanned on first map (seen as 0.5 s outliers);
  document a Defender exclusion for the snapshot folder or pre-open files at write time.
