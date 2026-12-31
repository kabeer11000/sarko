# Media playback (stream: media, target YouTube)

Status 2026-12-13: progressive MP4/WebM, HTMLMediaElement JS API, MSE (fMP4), native controls,
hibernate/revive in place. See "Numbers" and "Gaps".

## Design
- `spikes/blitz-arena/src/media/` (outside arenas, invariant 4):
  - `player.rs`: one decode thread per element. Media Foundation source reader (D3D11 device +
    DXGI manager + advanced video processing = hardware decode and GPU colour conversion to
    BGRA; software video processing if no device or `SARKO_MEDIA_HW=0`). Float PCM to a WASAPI
    shared-mode client (AUTOCONVERTPCM). Clock = audio device position while audio plays at
    rate 1, else wall clock. Late frames are dropped. Thread exits if not polled for 6 s
    (page gone without freeze: navigation, tab close).
  - `mse.rs`: SourceBuffer bytes (`Feed`), buffered ranges parsed from fMP4 boxes (mdhd
    timescale, tfdt + trun durations), blocking IMFByteStream (BeginRead finishes on its own
    thread). One reader per SourceBuffer, opened via the source resolver with an `.mp4` hint.
  - `mod.rs`: player registry (system heap), native ops 200-299, canPlayType table, painting
    (frame at the content box with object-fit; `fill` treated as `contain`), controls, posters
    (fetched and decoded off-thread with the `image` crate; shown until playback starts;
    preload="none" shows only the poster until play()).
  - Build: behind the `media-wip` feature until merged (`src/media/stub.rs` otherwise; media.js
    detects the stub and does nothing).
  - `selftest.rs`: `browser --selftest --media` (progressive, WebM, MSE, compositing, controls,
    cross-process revive of currentTime/paused/playing).
- `src/media.js` (tab JS heap): HTMLMediaElement/HTMLVideoElement, MediaSource, SourceBuffer,
  TimeRanges, URL.createObjectURL(MediaSource). Element state lives on the element (`__m`),
  so it hibernates with the page. Polls native state every 16 ms while playing (new frame ->
  `js.dirty` -> repaint), 50 ms while loading/seeking, 2 s while paused; nothing without
  players. Binary appendBuffer data crosses as a latin-1 string.
- Hibernation: on `freeze` media.js pauses playing elements (fires `pause`), remembers
  `wasPlaying`, releases native players. On `resume` it recreates them, seeks to the saved
  currentTime and plays only if it was playing and `!document.hidden`. No engine.rs change.

## Hooks in files owned by others (one line each)
- `jsdom.rs` `native()`: `200..=299 => crate::media::native(p, op, a),`
- `jsdom.rs` `ensure_ctx`: `js::eval(ctx, include_str!("media.js"), "sarko:media");` and the
  boot line also keeps `__n` as `__sarko_media_native` (prelude/platform delete theirs).
- `render.rs` `paint_document`: `crate::media::paint(...)` after `blitz_paint::paint_scene`
  in the GPU and CPU branches (frames are outside blobs; they bypass `Mirror`).
- `lib.rs`: `pub mod media;`
- `bin/browser.rs` `selftest_run`: `--media` dispatch to `media::selftest::run`.
- `Cargo.toml`: `windows` 0.62 + `windows-core` 0.62 (already in the lock via fontique) with
  MF/Audio/D3D11 features; `image` 0.25 (already built for blitz); feature `media-wip`.

## Statics audit (windows crate)
No lazy statics used on our paths; all COM objects are created and dropped on the decode thread
(and MF read threads), never inside an arena. `PLAYERS` is a const-initialised Mutex<Vec>
touched only under `arena::outside`. Handles embed the process id.

## Numbers (2026-12-13, fast profile, machine busy with other agents' builds)
`browser --selftest --media`: 13/13 (progressive MP4, WebM VP9/Opus, MSE fMP4 append + play +
ranges, frame composited at the element box, controls painted, pause/seek, poster with
preload="none" (no player), cross-process revive:
paused tab keeps currentTime 2.50 + paused; playing tab resumes from its saved time; `pause`
fired at hibernate).
`MEDIA_BENCH=<page> browser --selftest --media` (1080p30 H.264 into a 960x540 element, CPU
renderer, 5 s, muted):
- hardware decode (D3D11): 0-5 dropped, frame readback+convert 4.4 ms (was 14.6 ms with
  Lock2D before the persistent staging texture), process 65% of one core (most of it the CPU
  renderer scaling 1080p frames: 6.3 ms per repaint).
- software decode (`SARKO_MEDIA_HW=0`): 0 dropped, 4.1 ms convert, 187% of one core.
Panes site (https://panes.kabeers.network): all clips load, posters register, page JS plays
them (its IntersectionObserver reports every clip visible, so all play at once).

## YouTube status
Watch page probe (Big Buck Bunny): the player detects MSE (avc1 + mp4a supported, VP9/AV1 not),
creates a MediaSource, attaches it, adds an mp4a and an avc1 SourceBuffer, sets duration 635 and
calls play(); no media bytes are appended. Blockers outside this stream: binary fetch/XHR bodies
(`jsdom::fetch_done` passes `&str`, `Response.arrayBuffer()` re-encodes text) and streamed
response bodies (`response.body.getReader()`) which YouTube's SABR/UMP loader uses.

## Gaps
- MSE bytes are not kept across hibernation (native); after revive the page must re-append.
- MSE seeking relies on later fragments being appended after earlier ones (linear byte stream).
- playbackRate != 1 mutes audio (no time-stretch). No EME/DRM. WebM not accepted by MSE.
- Zero-copy D3D11 -> wgpu texture sharing: frames are read back to system memory (BGRA).
- Media elements inserted via innerHTML after load are discovered only when JS touches them.

## Video drawn by the render thread (2026-12-26)

Laptop report: YouTube lags and drifts. Cause: a new frame reached the screen only through the
page thread (media.js poll, then a page repaint), so video froze during every script while audio
ran on. Fix (`src/render/video.rs`): the video is its own retained-layer item in paint order (a
coverage mask, as backdrops are), the compositor samples the player's latest frame, and the render
thread redraws it on the player's wake. Overlays and controls stay above it. While the composite
holds the video the page is not repainted for new frames (only 4 times a second for the progress
bar). Late frames are replaced, never queued. The orphan timeout is 15 s (was 6), above the
script watchdog.

Measured (GTX 1070, 1080p30 H.264 file in a 960x540 element, release):

| | before | after |
|---|---|---|
| frames/s, 300 ms script block every 400 ms | 10 (gap p95 326 ms) | 30 (p95 47 ms) |
| frames/s inside one 5 s script | 0 | 30 |
| frame lag behind the audio clock at composite | the block length | p50 4 ms, p95 11 ms |

Per frame: DXVA decode (video decode engine 5% H.264, 3% VP9); convert + scale + readback on the
player thread 1.3 ms H.264, 2.1 ms VP9 at 960x540 (4.4 ms at full 1080p, 2026-12-13 number);
upload to wgpu 1.0 ms on the render thread; composite GPU time about 3-4 ms (whole page region).
AV1 has no DXVA decoder on this GPU (or on UHD 10th gen) and stays unoffered; the player's "hw"
flag only says the transform accepted the D3D11 device.

Check: `node scripts/gate/video-blocked.mjs <browser.exe>` (file and MSE; not in check.sh yet),
and "GPU video layer matches the CPU frame" in `--selftest --media`.

Not covered:
- CPU renderer (software adapter, GPU not yet open or disabled) and `SARKO_PROCESS=1`: as before
  (about 9 frames/s under the 300 ms blocks).
- Video under opacity, blend, mask, filter or rotation, and frames with a popup over the page
  (link status bubble, menus) or a composited animation: page-thread path.
- Zero copy: readback and upload remain. Needs the video processor's output as a shared NT handle
  opened in wgpu's D3D12 device (wgpu-hal), a shared fence, and both devices on one adapter.
- Composite dispatches over the whole page region per video frame; restrict to the video rect if
  Intel UHD shows it.
- Not run on Intel UHD or live YouTube. `bench --quick` not run.

## Zero-copy video (2026-12-26)

While the render thread composites a video (`Out::live`), the player's D3D11 video processor
converts and scales the decoder surface straight into a shared BGRA texture (pool of 6, NT handle)
and signals a shared fence; the D3D12 device opens both (`media/share.rs`,
`render/video_share.rs`). The decoder device is created on the renderer's adapter.
Not "NV12 sampled in our shader": decoder surfaces are slices of an unshareable array, so one GPU
pass into a shareable texture is needed anyway, and the video processor converts in that pass.

Pixels (readback) are still used for: a source's first frame, software decode, the CPU renderer,
video under opacity/blend/rotation, screenshots, suspend, and any sharing failure (other backend
or adapter, driver without shared fences).

Measured on a GTX 1070, 1080p30 H.264 shown at 960x540 (release):

| per frame                   | before       | after   |
|-----------------------------|--------------|---------|
| decoder thread              | 3.2 ms       | 0.27 ms |
| render thread upload/import | ~1.0 ms      | 0.03 ms |
| browser process CPU         | 13.4% of one core | 8.6% |

Checks: `--selftest --media` "zero-copy: a shared frame reaches the D3D12 device";
`scripts/gate/video-blocked.mjs` fails if frames are copied through the CPU.
Not measured: Intel UHD, hybrid-GPU laptop, live YouTube.

### Other hot paths: CPU copies left

Copy costs are a memcpy on this machine, not in-browser timings.

| path | copy | cost | verdict |
|------|------|------|---------|
| CPU renderer to window | frame into the window thread's buffer | 1.1 ms -> 0.3 ms at 1080p | buffer now reused; the copy stays (engine and WM_PAINT are asynchronous) |
| canvas 2D raster / putImageData | whole bitmap copied before mutation (`web/canvas.rs`) | 0.36-1.1 ms per update at 1080p | left: `Blob` cannot be mutated; needs the canvas to own its pixels |
| canvas, images to render thread | arena to system heap (`render_mirror.rs`), then atlas upload | same order, images once | required (hibernation) |
| IPC (`SARKO_PROCESS=1`, off by default) | content to section, section to tab, blit, window | 4 copies | left |
| scroll, layers | none (GPU textures) | - | - |

## Quality switch mid-stream (2026-12-26)

Laptop report: YouTube at low resolution crashed, lagged and looked broken. The MSE track took
the new picture size when the new init segment went in, but the decoder still held up to 40
frames of the old one: hardware frames were cropped wrong (source rect outside the texture),
software frames dropped. Each sample now carries its own size (mft.rs `SHOWN`, `LAYOUT`).
Check: `media::mft::tests::resolution_switch_keeps_each_frames_size`.

The crash itself did not reproduce on a GTX 1070 (switches, seeks, source swaps, resizes, 150 s);
not run on Intel UHD. "Skip ad" did not reproduce either: with YouTube's own player CSS the
button is hit and gets trusted pointer and click events over a playing video.

## WebM VP9 with alpha (2026-12-29)

`media/alpha.rs`. The source reader drops Matroska BlockAdditions, so a VP9 source (one ranged
64 KB read to check AlphaMode) with alpha is loaded whole and played from two feeds: colour
(hardware) and alpha (a sibling `Feed` in mse.rs, software VP9, luma into the alpha byte).
Opaque non-VP9 media is untouched. `render_compose.rs` draws video source-over by its alpha.

Measured (footer-flower.webm, 1080x1080 30 fps, release): convert + alpha per shown frame
3.6 ms at 500 px, 4.8 ms at 1080 px; 0 dropped; paused seek median 10-12 ms, max 18 ms.

Not covered: frames are CPU copies (no shared surface); Vorbis-audio files stay on the source
reader (opaque); content processes (`SARKO_PROCESS=1`) and MSE alpha not tested; no
alpha-specific cross-process revive check.

## White player before the first frame on YouTube (2026-12-31)

`playing` fired as soon as `play()` reached the native player, at readyState 0, and the clock
ran with no track open. YouTube drops its player's black background on `playing`, so the white
page showed until the first frame (about 400 ms; live smoke failed 5 of 7). Now the element
fires `playing` only from HAVE_FUTURE_DATA (media.js), the clock holds while playing with no
open track (player.rs `update_stall`), SourceBuffers open only once all have their init segment,
and a hidden tab still decodes its first frame. The poster was not involved (no `poster`
attribute there). Check: `--media` "MSE play() before data" (tests/media/mse-late.html). Live
smoke, YouTube only: 6 of 6 passed.

Left: `play()` with no data does not fire `waiting`; a video paused again at 0 shows its poster
again (HTML clears the show-poster flag for good on play).

Slow-frame log line: ends in `| why: name=ms` for input steps, wake, sleep steps and idle GC
(framelog.rs `Cause`); slow turns that paint nothing now log a `turn ... nothing painted` line.

## Whole window flashes white during playback (2026-12-31, open: not reproduced)

Owner's laptop (Intel UHD, DX12, 1920x1008). Not reproduced on a GTX 1070 or WARP with a local
page (progressive and MSE; loading bar, animation, scroll, video under opacity and rotation, menu
open, scales 1.0 and 1.5, tiny vello buffers, CPU renderer) or signed-out YouTube: no white frame
after load in PrintWindow samples (about 30 a second; on-screen-only faults such as overlay plane
flicker cannot show there). Fullscreen and maximize were not tried.

Added log lines to read from the laptop (warn and error ones also reach telemetry):
`window surface lost or outdated: reconfigured`, `window surface gave no image`,
`GPU device lost`, `layer without a texture left out of the page`, and (info, local log)
`window surface resized`. A flash with none of them points at the presentation path or driver;
next steps there: try `SARKO_DCOMP=1`, or sample the shown frame on the render side.

## data: and blob: videos (2027-01-01)

They failed with error 4 in both modes. The page's process reads the bytes (web::blob, net) and
the player opens them as a stream (`Src::Bytes`); a tab process sends them to the broker in
pieces (proxy.rs ops 231, 232). A file without one decodable picture is now an error instead of
an element that never gets ready: Windows decodes no H.264 under 48x48 (WPT's 20x20 pattern.mp4).
Not done: transparency for WebM from bytes; a blob URL revoked before hibernation does not play
again after a revive. Check: `--media` "blob: and data: URLs play".
