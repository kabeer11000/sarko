# Large-block free/reuse and the jQuery slowdown (2027-01-01, code reading only, nothing run)

## Path from free to reuse
- `arena_free` (src/arena.rs:460): blocks over 32 KiB (`MAX_SMALL`, :40) go to `free_large` (:364).
- `free_large` walks the address-ordered free list and merges neighbours (:366-390). A block ending
  at the top calls `os::recommit` over all of it and returns to the bump region (:394-397).
  Otherwise its whole interior 64 KiB chunks are decommitted (:405-408).
- `alloc_large` (:322) -> `take_large` (:331): first fit, then `os::recommit` (:339).
- Windows `recommit` (src/arena_os/windows.rs:194) and `decommit` (:175) call `VirtualQuery` first.
  Linux/macOS `recommit` does nothing (arena_os/unix.rs:100).
- SpiderMonkey `js_malloc`/`js_free` take the same path (js_sm/hooks.rs:57-88). GC chunks do not:
  they are carved with `reserve_in` and have their own VirtualQuery loop (hooks/windows.rs:108-177).

## Proven from code
- `SARKO_ARENA_DECOMMIT=0` changes one thing: the `os::decommit` at arena.rs:408 is skipped
  (common.rs:428). Block addresses, list walks and the number of `recommit` calls stay the same.
- `recommit` queries the OS on every large reuse and every top trim, even if nothing was decommitted.

## Most likely cause (guess, not measured)
`VirtualQuery` returns the size of the whole run of same-state pages starting at the address, not
just the `len` asked about, and its cost grows with that run. With decommit on, holes cut the runs
short. With it off, the arena is one long committed run (peak 436 -> 541 MB), so each call scans far.
That fits: less page-fault work, yet jQuery 675 -> 2700 ms per iteration.

So this is probably not "keeping memory is slow" but "asking Windows about memory is slow".
It does NOT show that this explains Edge's 3.8x. The default setting pays the same calls over
shorter runs, plus refaulting decommitted pages; that share is unknown.

## Proposed change (about 10 lines, arena_os/windows.rs only)
In `recommit`, first call `VirtualAlloc(addr, len, MEM_COMMIT, PAGE_READWRITE)` directly (not
`commit`, whose `stall` retries for 1 s). On success return true; on failure run today's loop.
On private memory it keeps contents, restores no-access pages to read-write, and costs by `len`.
In `decommit`, likewise try `VirtualFree(MEM_DECOMMIT)` first and fall back to the loop.

Not proposed yet: keeping freed blocks committed (cache or size threshold). It costs memory, and
the numbers above cannot say whether it would pay until the query cost is removed.

## Risk
- Snapshot size and format: none intended. The same pages end up committed or decommitted.
- Revived tabs: copy-on-write view pages cannot be committed or decommitted this way. The plan
  assumes both calls fail there and fall back. Unverified; if either succeeds on a view, reuse or
  snapshot state could be wrong. Gates: `recommit_restores_committed_no_access_pages` and
  `freed_pages_decommitted_and_reused` (arena_tests.rs:109, :127), which revives, then reuses.
  A range spanning a view and private memory must also take the fallback.
- A top trim stays O(block size); it no longer depends on what lies after the block.
- The GC hook loop is left alone; change it only if the profile shows it.

## The one measurement that confirms it
CPU sample (WPR/ETW, needs admin) of the jQuery suite on the existing build, default vs
`SARKO_ARENA_DECOMMIT=0` (command line in C:/sarko-build/speedo-exp/split.ps1; no rebuild needed
if `run/bench.exe` is still there, not checked). Confirmed if `NtQueryVirtualMemory` under
`recommit` takes most of the extra time. Refuted if it is small: then look at commit-charge or
working-set effects instead. The default run also gives the most the fix can gain today.

## Done (2027-01-02)
Built with a stricter guard than proposed: each slot records where its highest snapshot view ends
(`VIEW_END`), and only addresses above it (`all_private`) skip the query loop. Views therefore never
reach the direct calls, and a failed call still falls back to the loop. The GC hook has the same
shortcut. Keeping freed blocks committed is still not done.
