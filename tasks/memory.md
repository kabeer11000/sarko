# Memory against Edge

Goal: less memory than Edge on every site. Plan and ranking: tasks/chromium-gap.md. Sheet:
tasks/datasheet-vs-edge.md.

## Done 2026-12-25: growth that stayed after scrolling

Attribution on panes, after scroll (commit / private working set, MB):

| run | MB |
|---|---|
| as is | 1670-1835 / 709-766 |
| videos removed (SARKO_PRELOAD_JS) | 619-628 / 170-262 |
| SARKO_LAYERS=0 | 1671 / 768 (no effect) |
| SARKO_MEDIA_HW=0 | 2077 / 1380 (worse: software decode) |

So panes is video: 7 files of 1440x810, each with its own D3D11 device, decoder surfaces and
full-size frame, all kept while the element lived. On github, guardian and youtube most of the
"growth after scroll" was the gate's screenshot, not the scroll.

Changes:
- media/player.rs: a player not seen and not heard for 3 s (paused in view: 15 s) is suspended:
  readers, transforms, surfaces, WASAPI and device reference go; frame and clock stay; it reopens
  at the same time when wanted. A seek out of view only moves the clock (looping videos).
- media/player.rs: one D3D11 device for all players, dropped with the last user.
- media/player.rs, vp.rs: file sources are converted at the element's size (MSE already was); a
  suspended player's frame is halved to under twice the element.
- vendor/vello_encoding image_cache.rs: the atlas no longer holds each image's pixels; unused
  entries leave every 256 resolves and a mostly empty atlas halves.
- devtools/domains.rs: the screenshot renderer is dropped after each capture (+80 MB until the
  session ended, now +4). Users never hit this; every gate number after the screenshot did.

Gate (run.mjs, one run each, other builds running, commit / private working set):

| site | idle before | idle after | scroll before | scroll after | Edge idle / scroll (sheet, ws) |
|---|---|---|---|---|---|
| panes | 974 / 390 | 881 / 304 | 1998 / 874 | 1307 / 473 | 302 / 317 |
| youtube | 648 / 374 | 657 / 346 | 726 / 419 | 661 / 350 | 298 / 289 |
| github | 473 / 254 | 493 / 269 | 584 / 333 | 579 / 262 | 268 / 277 |
| guardian | 547 / 260 | 521 / 247 | 744 / 417 | 613 / 297 | 346 / 321 |

panes, probe with 10 s settle after the scroll: 1835 / 757 -> 1104 / 355.
panes scroll p95 82 -> 20 ms, late 98 -> 4 % (baseline run was on a busier machine; do not claim).
All 11 archived sites, 10 s after scroll: private ws at or below idle except panes (298 -> 355).

Checks: --selftest, --jstest (117 PASS), --media (20), --cdp (67), image_cache tests (8). Gate
"over budget" on all four is the pre-existing viewport mismatch (780 vs 762.4, so no visual score)
and panes idle CPU (405 ms/s vs Edge 189; before: 519).

Reproduce: C:/sarko-build/lead-scratch/mem/probe.mjs <site> <exe> <label> [settle_ms] writes a
region map per phase (vmmap.py). The exe needs its .map beside it.

## Still open
- panes after scroll is 473 MB at once / 355 MB after 10 s against Edge's 317; youtube is 346-379
  idle against 298 (not scroll; not attributed).
- Panes: six 21.1 MB private read-write blocks appear once a hardware-decoded player has played
  and survive suspend (Flush made no difference). Not identified.
- Panes commit: several hundred MB of write-combined upload heaps (0x404) after video painting.
- One baseline run of the old binary died with 0xC0000005 during the panes gate; not seen again
  in three later runs.
- Suspend delay on resume is not measured (URL sources reopen over HTTP).
- chromium-gap item 4 (repeated shrinking GC) not started.
