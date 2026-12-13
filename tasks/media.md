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
