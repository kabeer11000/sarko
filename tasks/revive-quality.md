# Stream: revive-quality (hibernate lag, wake lag, breakage after revive)

Branch `revive-quality` (worktree C:/sarko-wt/revive-quality, from master 8dfc24d7, rebased
on e98b5382). Owner report: hibernating is "slightly laggy", a revived page is "slightly broken".
The benches said revive is 3-8 ms; the lag was elsewhere.

## Tool: `browser --selftest --revive-probe [url,...]` (src/revive_probe.rs)
Per site with the offscreen GPU renderer and async decode, like the windowed browser:
- same process: full hibernate (freeze hooks + snapshot) and the chrome update; "short" wake
  right after the hibernate; "long" wake after another tab painted for ~6 s, through `activate`
  like a click: click to first frame, the wake tick, frames until every image is drawn, then the
  loop turns for 2 s after the wake (input latency) and the decodes it took;
- cross process: `save_session`, a child restores, times wake + first frame + complete, and
  compares pixels and page state (scroll positions incl. nested scrollers, focus, selection,
  images, canvas sizes, animation count, media paused/readyState, fonts, visibility, timer and
  rAF liveness) with the parent's.
- PROBE_OUT=<dir> keeps before/after PNGs of frames that differ. Default sites: Wikipedia,
  GitHub, Reddit (serves us a bot check), YouTube watch page, Instagram public profile.

## What the lag was (GPU probe, NTFS, before the fixes)
| site | hibernate (UI thread) | wake after 6 s, click to first frame | fresh process, click to frame |
|---|---|---|---|
| YouTube | 190-460 ms (snapshot 170-350) | 448-625 ms (534 ms AVIF re-decode) | 394-685 ms (resume hook 167-194 ms, decodes) |
| Instagram | 86-102 ms | 54-128 ms (12 JPEG re-decodes) | 40-46 ms |
| GitHub | 66 ms | 31 ms | 170 ms |
| Reddit (bot check page) | 78 ms | 108 ms | 95 ms |
| Wikipedia | 31 ms | 20 ms | 381 ms (child's first GPU frame) |

Causes, largest first:
1. The first hibernate of a big tab wrote its whole snapshot on the UI thread (~1 ms/MB).
2. Images decoded again in the first frame of a woken tab: the lazy pixel cache drops images not
   drawn for 5 s, and AVIF through WIC costs 10-300 ms per image (the first after a pause the
   most; caching the WIC factory or a warm decoder did not help: measured, reverted).
3. media.js rebuilt every frozen player inside the wake (10 ms; ~190 ms in a fresh process:
   Media Foundation start-up).
4. Timers due together after a wake ran in one turn (YouTube: 37 ms timers + 22 ms rAF).
Not causes: the revive map itself (1-9 ms), the chrome update (2.6-4.8 ms), restyle (resolve
0.0-1.3 ms on wake: nothing is restyled), glyph/font caches (scene build unchanged).

## Fixes (commits on revive-quality)
- 1fa0ea62 fix(session): snapshot stamp (arena user word 6) in session.txt; restore revives a
  snapshot only if the stamp matches (else loads the URL); atomic session.txt; orphan snapshots
  deleted at restore; save/restore moved to session.rs. Selftest: swapped snapshot files load
  from their URLs. (Lead priority: one tab's page inside another after a crash.)
- 8dc14e07 perf(images): a pixel-cache miss reuses natively decoded pixels from DECODED.
- 49795942 perf(media): players rebuilt after the woken page's first frame (rAF, then a task).
- 94bac209 perf(images): decodes in paint calls only within a 4 ms frame budget (small
  PNG/JPEG/GIF/WebP), the rest on decode workers; prefetch band (one viewport above/below);
  test/bench modes decode in the paint call (SARKO_SYNC_DECODE=1). vendor/blitz-dom:
  absolute_position / offset walk stop at a stale containing-block id (was a panic).
- 493f800d perf(wake): a hibernated tab's last frame (vello scene outside arenas, 4 kept) is
  shown in the frame after the click, before the revive; the next tick wakes it, live paint
  once its visible images are decoded (max 300 ms). render/last.rs.
- ec8e6b38 perf(timers): due timers run in 8 ms slices per loop turn.
- ada98585 perf(images): CSS background images in the prefetch band.
- 9b023432 perf(hibernate): full snapshots written on the arena-write thread
  (Arena::hibernate_later); revive/user_word/wait_written wait for it, fail if it failed.
- 27057419 feat(session): session.txt checkpoint every 30 s when it changed (crash recovery).

## Numbers after (single probe runs unless noted; machine shared with another agent's builds)
- Click to first frame, wake after 6 s, same process: YouTube 11-13 ms, Instagram 12-13 ms,
  GitHub 16 ms, Wikipedia 20 ms (the last frame; identical to the frame before hibernation on
  Instagram and GitHub). To complete (all images): YouTube 110-165, Instagram 60-90,
  Wikipedia/GitHub ~58 ms.
- Fresh process (restore), click to first frame / complete: YouTube 136-142 / 261-271 ms,
  Instagram 50 / 75 ms, Wikipedia 48 / 61 ms, GitHub 34 / 56 ms.
- Post-wake input latency (max loop turn in the 2 s after): Instagram 22 ms; YouTube 27-250 ms
  (single long YouTube callbacks; slicing cannot split page code).
- Probe hibernate on the UI thread is now plan + freeze hooks only; bench below.

### bench --quick --only hib, medians of 3 alternating runs (base 8dfc24d7 vs 9b023432), CPU renderer
"E" = .verify/bench/data/snaps junctioned to E:\sarko-scratch (exFAT; the report says NTFS
because it reads the junction's volume), "C" = %TEMP% (NTFS SSD). Load 1% at start.
| page | disk | hibernate (UI) | on file (new) | revive right after | 1st paint after | child 1st paint |
|---|---|---|---|---|---|---|
| table 48 MB | E | 26.2 -> 2.10 | 31.6 | 2.83 -> 0.56 | 11.9 -> 11.1 | 31.3 -> 30.6 |
| table | C | 36.8 -> 3.26 | 43.8 | 3.10 -> 0.86 | 10.8 -> 11.2 | 34.4 -> 34.3 |
| article 22 MB | E | 13.4 -> 1.74 | 17.8 | 1.48 -> 0.39 | 4.58 -> 4.63 | 21.8 -> 22.9 |
| article | C | 17.8 -> 2.08 | 22.1 | 1.58 -> 0.70 | 4.62 -> 4.69 | 23.7 -> 26.3 |
| cards 19 MB | E | 10.1 -> 1.42 | 13.6 | 1.40 -> 0.35 | 16.0 -> 16.2 | 29.4 -> 30.1 |
| example 9 MB | E | 5.81 -> 1.21 | 7.60 | 0.95 -> 0.27 | 2.59 -> 2.73 | 15.4 -> 14.9 |
| example | C | 8.80 -> 1.71 | 10.4 | 1.14 -> 0.50 | 2.72 -> 2.73 | 15.4 -> 14.9 |
Snapshot size, re-hibernate, revive 200 ms later, child revive: unchanged. The total until
the snapshot is on file is 15-25% above the old synchronous hibernate (thread hand-off; the
bench's revive waits for it): over the +20% hibernate budget on paper, but the UI thread waits
5-12x less, which is what the owner feels. "revive right after" is lower because the bench now
waits for the write (and the unmap) before reviving.

### Scroll (bench --only scroll, async decode, main p50 ms)
bing-images 4.08 -> 4.15 (4 alternating runs each, live page noise +-30%), cards 3.26 -> 1.6,
article 2.16 -> 1.1, others within noise.

## Breakage found after cross-process revive (probe, 5 sites)
- YouTube video readyState dropped to 0 (players rebuilt synchronously at resume, poll saw the
  new player at 0): fixed by 49795942 (stays 4). Its pixel diff is the playing video.
- Wikipedia 24 px box differs: the pulsing onboarding dot next to the watch star, a running CSS
  animation captured at another moment. Not a revive bug.
- visibilityState "hidden" on a restored active tab: probe artifact (state read before the
  first tick after activation; the browser ticks before it paints).
- Scroll positions, nested scrollers, focus, selection, images, canvas sizes, fonts, media
  paused state, timers and rAF: identical / running after revive on all five sites. YouTube's
  animation count 4 -> 0 after 1 s and Instagram's +2 nodes are page code after resume.
- Panics fixed on the way: blitz-dom absolute_position / offsetTop walk on a stale
  containing-block id (Wikipedia, YouTube; crashed the async scroll bench).

## Gates (on 27057419)
--selftest pass (cross-process identical, swap check, checkpoint check), --jstest 104 PASS /
0 FAIL (new: async decode, last frame on wake), --jsrevive PASS (failed once in 5 runs on
9b023432 with the child OK; the jsrevive parent does not hibernate before save_session, so it
does not use the new write path; known flake), --interaction 0 failed, --process PASS,
--chrome 50/0, --cache 22/0, --forms 44/0, --iframes 9/0, --media 20/0 (= base), --anim 31/0
(= base), cargo test -p sarko 33 passed.

## Dropped / measured and reverted
- Scaled JPEG decode (zune-jpeg 0.5.17 reduced IDCT): no difference on Guardian/Bing (their
  images are drawn at level 0); reverted, no dependency bump.
- Cached WIC factory / warm AVIF decoder: AV1 decode time unchanged; reverted.

## Checkpoint stalls (2027-01-02)
Laptop telemetry: "slow checkpoint" median 2067 ms (alpha-20270101-1, 2 samples). The
checkpoint captures no page memory; on the UI thread it read the stamp (8 bytes) from every
kept snapshot file and did create + fsync + rename of session.txt. While a 64 MB snapshot was
being flushed on E: (exFAT HDD), median/max ms: read 580/1212, create+write 23/3346, fsync
192/265, rename 0.2/2614 (C: SSD: all under 15). Fix: `user_word` answers from the header
words kept at hibernate (no read); session.txt and session-proc.txt are written by
`session::Writer` threads, which exit waits for. Read + write on the UI thread vs spawning the
writer under the same load: E: 1054 (max 1990) -> 0.09 ms, C: 3.8 (max 34) -> 0.11 ms.

"slow sleep" (627-930 ms) is not fixed. A slow turn whose sleep steps total 100 ms or more now
also sends them as "session: stage <step>": sleep_shot, sleep_freeze, sleep_write (plan and
thread hand-off), sleep_file (open / create / mark the snapshot file; in process mode create
and hand to the tab process), sleep_commit (process mode: wait for the process, rename),
idle_gc. Under the same load on E:, whichever file operation came first took the stall
(median 200-600, max 1450 ms), a plain open of an existing file too, so pre-creating the
.tmp does not help. A fix has to move all of sleep's file work off the UI thread: in-process,
`hibernate_inner` opens the file before planning and `Kept` holds the handle; process mode
needs `ask_hibernate` and `commit_snapshot` (child wait, rename) off the UI thread. Wait for
the laptop's split first.
Profile flush (localStorage, IndexedDB, cookies.txt; every 2 s from the loop) wrote on the UI
thread under the profile lock. Now `store::flush_later` builds the text under the lock and a
`profile-write` thread writes it, one at a time; `store::flush` (exit, clear browsing data) waits.
1 MB area + cookie on E: under a 64 MB fsync loop, 30 rounds, median/max: 1.90/2464.8 ms inline,
0.78/0.9 ms with the thread. `--selftest --forms` checks that data written just before exit is
there in the next process. Process-mode sleep (`commit_snapshot`) is unchanged: after the child
exits, its pipe reports "disconnected" and a tab without process or snapshot reloads, so moving
the rename off-thread needs a "committing" tab state across `ipc/tabs.rs`.

## Open
- No last frame across processes (restore after restart pays the full first paint); could
  persist a compressed frame next to the snapshot.
- YouTube's own long callbacks (100+ ms) still block input after a wake.
- Process mode (SARKO_PROCESS=1) revive 330-480 ms (tasks/handoff.md) not looked at.
- Per-feature --jsrevive checks for WebSockets/EventSource/in-flight fetch streams/WebGL/IO/RO
  were not added this round; the real-site probe found no breakage there.
- `browser --probe <url>` hangs on base and new builds (no output in 60-120 s).
