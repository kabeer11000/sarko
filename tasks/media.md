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
    (frame at the content box with object-fit; `fill` treated as `contain`), controls.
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
- `jsdom.rs` `ensure_ctx`: `js::eval(ctx, include_str!("media.js"), "sarko:media");`
- `render.rs` `paint_document`: `crate::media::paint(...)` after `blitz_paint::paint_scene`
  in the GPU and CPU branches (frames are outside blobs; they bypass `Mirror`).
- `lib.rs`: `pub mod media;`
- `bin/browser.rs` `selftest_run`: `--media` dispatch to `media::selftest::run`.
- `Cargo.toml`: `windows` 0.62 (already in the lock via fontique) with MF/Audio/D3D11 features.

## Statics audit (windows crate)
No lazy statics used on our paths; all COM objects are created and dropped on the decode thread
(and MF read threads), never inside an arena. `PLAYERS` is a const-initialised Mutex<Vec>
touched only under `arena::outside`. Handles embed the process id.

## Numbers
(see bottom, filled from measured runs)

## Gaps
- YouTube: segment fetches need binary fetch/XHR bodies (`fetch_done` passes `&str`); owned by
  the net/jsdom stream. Until then YouTube's MSE player cannot get real bytes.
- MSE bytes are not kept across hibernation (native); after revive the page must re-append.
- MSE seeking relies on later fragments being appended after earlier ones (linear byte stream).
- playbackRate != 1 mutes audio (no time-stretch). No EME/DRM. WebM not accepted by MSE.
- Zero-copy D3D11 -> wgpu texture sharing: frames are read back to system memory (BGRA).
- Media elements inserted via innerHTML after load are discovered only when JS touches them.
