# Startup stages "restore list" / "restore open" (investigated 2027-01-01, code read only)

Verdict: the two known causes are fixed by 07bfd6dd, first released in alpha-20270101-1 (not in
-20261231-2/-4/-5). No new code change until that build's telemetry says otherwise.

## Code path (HEAD; spikes/blitz-arena/src)
- bin/browser.rs:1398 -> chrome/commands.rs:223 -> session.rs:186 `restore_session_into`, on the
  window thread. The clock starts at session.rs:189.
- "restore list" (session.rs:258): read session.txt; `Tabs::restore_session` (ipc/tabs.rs:780:
  read session-proc.txt, one `exists()` per tab, old folders deleted on a thread); one `exists()`
  per tab with a slot snapshot (session.rs:215); close unused content tabs (delete off-thread).
- "restore open" (session.rs:267): "restore list" time plus `remove_orphan_snapshots`
  (session.rs:302, synchronous `read_dir` + `remove_file`). Window showing is subtracted.
- "wake tab" (session.rs:269-272) is separate.

## Causes in -20261231-2, -4, -5 (all read from the tagged sources)
1. Inside "restore list": ipc `restore_session` read each snapshot header (`old_engine`) and ran
   `spawn_old` for every distinct older engine, before the window showed. Process start is
   proven; that a virus scan of the kept exe makes it slow is the code comment's claim and my
   best guess. It applies to process-per-tab starts after an update.
2. Inside "restore open" only: `Hibernated::open` (header, footer, table) for every tab, serially.
   tasks/first-load.md measured 215 / 470 / 1493 ms for 6 tabs cold on a hard disk, 1 ms after.
- Likely split (guess): where "list" is about equal to "open" (360 ms median on -5), cause 1
  dominates; where "open" is much larger, cause 2. 13-16 s is probably both on a cold disk with
  scanning. Not reproduced (first-load.md also did not reproduce 8-16 s).
- Locks: none found on this path. The profile lock is taken before it ("lock wait" stage).

## Fixed since (07bfd6dd)
- `spawn_old` runs only when a tab of that engine wakes (`process_for`, ipc/tabs.rs:256).
- No snapshot is opened at restore (`Hibernated::deferred`, session.rs:215).
- Moved, not removed: after an update, the active tab's old-engine start (and any scan) is now in
  "wake tab" (ipc/tabs.rs:442, waits up to 30 s in `wait_ready`). Watch that stage.

## Still on the path (smallest fix only if measured)
- "restore orphans" has its own stage. If it is high (large stale files, a scanner holding them):
  list the names on this thread, delete on a helper thread. A new hibernation can reuse a slot
  name, so rename to a unique name before handing over. Not worth doing without numbers.
- `exists()` per tab and the two small file reads: a few disk seeks. Leave them.

## How to measure
1. Telemetry for alpha-20270101-1 and later: "restore list", "restore orphans", "restore open",
   "wake tab", split by first start after an update versus later starts. Expect list and open in
   single-digit ms on SSD. If list is still high, add per-step debug timings in session.rs.
2. Local: `python -I scripts/startup-measure.py <release browser.exe> --work <dir on E:>` (cold
   row). Line 127 prints only "restore open" and "wake tab"; add "restore list" and "restore
   orphans" to that list.
3. Update case (the script does not cover it): save a process-per-tab session with an older
   build, start the newer one on the same scratch profile (SARKO_PORTABLE=1, SARKO_DATA=scratch,
   SARKO_LOG=startup=debug), 5+ runs, before and after dropping the file cache.
