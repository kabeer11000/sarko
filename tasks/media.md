# Media playback (stream: media, target YouTube)

Status 2026-12-13: progressive MP4/WebM, HTMLMediaElement JS API, MSE (fMP4), native controls,
hibernate/revive in place. See "Numbers" and "Gaps".

## Design
- `spikes/blitz-arena/src/media/` (outside arenas, invariant 4):
  - `player.rs`: one decode thread per element. Media Foundation source reader (D3D11 device +
    DXGI manager + advanced video processing = hardware decode and GPU colour conversion to
    BGRA; software video processing if no device or `SARKO_MEDIA_HW=0`), copied into opaque
    RGBA (alpha forced to 255: RGB32 leaves it undefined and hardware ARGB32 surfaces can carry
    0, which showed as frames flashing dark). Float PCM to a WASAPI shared-mode client
    (AUTOCONVERTPCM). Clock = audio device position while audio plays at rate 1, else wall
    clock. Late frames are dropped. Paused: the thread blocks on its command channel (no idle
    wakeups). Playing: exits if not polled for 6 s (page gone without freeze).
  - `mse.rs`: SourceBuffer bytes (`Feed`), buffered ranges parsed from fMP4 boxes (mdhd
    timescale, tfdt + trun durations), blocking IMFByteStream (BeginRead finishes on its own
    thread). One reader per SourceBuffer, opened via the source resolver with an `.mp4` hint.
  - `mod.rs`: player registry (system heap), native ops 200-299, canPlayType table. Op 212
    (new document in a slot, and freeze) drops the slot's posters and leftover players.
  - `paint.rs`: during each paint the frame (or poster) is lent to the <video> element as its
    raster image (`SpecialElementData::Image`), so blitz-paint draws it in paint order with
    object-fit/object-position and ancestor clips (overflow, border-radius), under later
    content; the element's data is restored right after painting (nothing outside stays
    referenced from the arena). Only `<video>` elements in the document get frames (stale
    node ids from another document are ignored). Native controls are an overlay drawn after
    the scene. Posters: fetched and decoded off-thread with the `image` crate; shown until
    playback starts; preload="none" shows only the poster until play().
  - Build: feature `media-wip` (default on); `src/media/stub.rs` otherwise (media.js detects
    the stub and does nothing).
  - `selftest.rs`: `browser --selftest --media` (progressive, WebM, MSE, compositing, controls,
    cross-process revive of currentTime/paused/playing).
- `src/media.js` (tab JS heap): HTMLMediaElement/HTMLVideoElement, MediaSource, SourceBuffer,
  TimeRanges, URL.createObjectURL(MediaSource). Element state lives on the element (`__m`),
  so it hibernates with the page. Polls native state when the next frame is due while playing
  (8-50 ms; each poll repaints), 50 ms while loading/seeking, never while paused and ready.
  Binary appendBuffer data crosses as a latin-1 string.
- IntersectionObserver (in media.js, replacing platform.js's always-visible stub): real
  intersection of layout rects with the viewport or `root` (rootMargin in px, thresholds),
  entries only on threshold/visibility changes. The engine fires no scroll events, so targets
  are re-checked on a 250 ms timer while any observer has targets (ponytail: switch to an
  engine scroll/layout notification). Pages like panes.kabeers.network gate playback on it.
- Hibernation: on `freeze` media.js pauses playing elements (fires `pause`), remembers
  `wasPlaying`, releases native players. On `resume` it recreates them, seeks to the saved
  currentTime and plays only if it was playing and `!document.hidden`. No engine.rs change.

## Hooks in files owned by others (one line each)
- `jsdom.rs` `native()`: `200..=299 => crate::media::native(p, op, a),`
- `jsdom.rs` `ensure_ctx`: `js::eval(ctx, include_str!("media.js"), "sarko:media");` and the
  boot line also keeps `__n` as `__sarko_media_native` (prelude/platform delete theirs).
- `render.rs` `paint_document`: `media::lend_frames` before and `media::return_frames` after
  painting, `media::controls` after `blitz_paint::paint_scene` (GPU and CPU branches);
  `Mirror::blob` passes blobs that are already outside every arena through uncopied (video
  frames would otherwise be copied and kept 300 frames).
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
