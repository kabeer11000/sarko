// HTMLMediaElement, MediaSource and SourceBuffer over the native media ops 200-299
// (src/media/mod.rs documents them). Element state (src, currentTime, paused, volume, ...)
// lives on the element in the tab's JS heap, so it hibernates with the page; decoders, audio
// and frames are native and outside the arena. On `freeze` (before hibernation) playing
// elements pause and every native player is released; on `resume` (after revive, possibly in
// another process) players are recreated at the saved position, and resume playing only if
// they were playing and the page is visible.
(function () {
  // The native dispatcher, kept for us by jsdom.rs's boot line (prelude/platform hide theirs).
  const N = globalThis.__sarko_media_native;
  delete globalThis.__sarko_media_native;
  const Media = globalThis.HTMLMediaElement;
  if (typeof N !== 'function' || !Media || !globalThis.HTMLVideoElement) return;
  try { N(212); } catch (e) { return; } // native media not built in (stub); else: new document, drop old posters
  const poster = (el) => { const p = el.getAttribute && el.getAttribute('poster'); if (p) N(211, el.__sarko_id, p); };
  const P = Media.prototype;
  const live = new Set(); // elements with a native player
  const sources = new Map(); // blob URL -> MediaSource
  let blobId = 0;

  const fire = (t, type) => { t.dispatchEvent(new Event(type)); };
  const domError = (name, msg) => (typeof DOMException === 'function' ? new DOMException(msg, name) : Object.assign(new Error(msg), { name }));

  class TimeRanges {
    constructor(r) { this._r = r || []; }
    get length() { return this._r.length; }
    start(i) { if (i >= this._r.length) throw domError('IndexSizeError', 'index'); return this._r[i][0]; }
    end(i) { if (i >= this._r.length) throw domError('IndexSizeError', 'index'); return this._r[i][1]; }
  }
  globalThis.TimeRanges = TimeRanges;
  const pairs = (l) => { const r = []; for (let i = 0; i + 1 < l.length; i += 2) r.push([l[i], l[i + 1]]); return r; };

  function st(el) {
    return el.__m || (el.__m = {
      h: 0, url: '', paused: true, time: 0, duration: NaN, ready: 0, ended: false, volume: 1, muted: el.hasAttribute('muted'),
      rate: 1, error: null, seeking: false, w: 0, ht: 0, playing: false, pending: [], timer: 0, lastTU: 0, ms: null, autoplayed: false,
    });
  }

  function sourceUrl(el) {
    const a = el.getAttribute('src');
    if (a) return a;
    for (const c of el.children || []) {
      if (c.tagName !== 'SOURCE' || !c.getAttribute('src')) continue;
      const type = c.getAttribute('type'), media = c.getAttribute('media');
      // A `media` condition that does not match skips the source (HTML resource selection).
      if ((!type || N(208, type)) && (!media || matchMedia(media).matches)) return c.getAttribute('src');
    }
    return '';
  }

  function release(el) {
    const s = st(el);
    if (s.h) N(207, s.h);
    s.h = 0;
    live.delete(el);
    if (s.timer) { clearTimeout(s.timer); s.timer = 0; }
  }

  function settle(s, ok, err) {
    const p = s.pending;
    s.pending = [];
    for (const [res, rej] of p) ok ? res() : rej(err);
  }

  function applyOutput(s) {
    if (!s.h) return;
    N(205, s.h, s.muted ? 0 : s.volume);
    if (s.rate !== 1) N(206, s.h, s.rate);
  }

  // The media element load algorithm (HTML 4.8.11.5), then a native player for el's current
  // source. `keep` resumes at s.time (revive) and skips the reset.
  function load(el, keep) {
    const s = st(el);
    const had = !!(s.h || s.url);
    release(el);
    if (!keep) {
      if (s.ms) { s.ms._detach(); s.ms = null; }
      if (had) { fire(el, 'abort'); fire(el, 'emptied'); }
      // A playing element stops: pending play() promises reject, the page calls play() again.
      if (!s.paused) { s.paused = true; s.playing = false; settle(s, false, domError('AbortError', 'The play() request was interrupted by a new load request.')); }
      s.error = null; s.ended = false; s.ready = 0; s.loaded = false; s.seeking = false; s.time = 0; s.duration = NaN; s.w = s.ht = 0; s.autoplayed = false;
    }
    s.url = sourceUrl(el);
    if (!s.url) return;
    const ms = sources.get(s.url);
    if (ms) {
      s.ms = ms;
      s.h = N(220, el.__sarko_id);
      ms._attach(el, s.h);
    } else {
      s.ms = null;
      s.h = N(200, el.__sarko_id, s.url);
    }
    if (!keep) fire(el, 'loadstart');
    if (!s.h) { fail(el, 4); return; }
    live.add(el);
    applyOutput(s);
    if (keep && s.time > 0) { s.seeking = true; N(204, s.h, s.time); }
    poll(el);
  }

  function fail(el, code) {
    const s = st(el);
    s.error = { code, message: code === 4 ? 'MEDIA_ERR_SRC_NOT_SUPPORTED' : 'MEDIA_ERR_DECODE', MEDIA_ERR_ABORTED: 1, MEDIA_ERR_NETWORK: 2, MEDIA_ERR_DECODE: 3, MEDIA_ERR_SRC_NOT_SUPPORTED: 4 };
    settle(s, false, domError('NotSupportedError', 'The element has no supported sources.'));
    fire(el, 'error');
  }

  // Native state -> element state + events. Polls fast while playing (a new frame marks the
  // page dirty so it repaints), slowly otherwise; nothing runs for elements without players.
  function poll(el) {
    const s = st(el);
    s.timer = 0;
    if (!s.h) return;
    const v = N(201, s.h);
    if (!v) { s.h = 0; live.delete(el); return; }
    const [ready, pos, dur, playing, ended, err, w, h, seeking, , due] = v;
    if (err && !s.error) { fail(el, err); return; }
    if (!s.ms && !(dur === s.duration || (isNaN(dur) && isNaN(s.duration)))) { s.duration = dur; if (s.ready >= 1) fire(el, 'durationchange'); }
    if (ready >= 1 && s.ready < 1) {
      s.ready = 1; s.w = w; s.ht = h;
      fire(el, 'durationchange'); fire(el, 'loadedmetadata');
    }
    // Video dimensions known later (MSE: the audio track can open first) or changed.
    if (s.ready >= 1 && w && h && (w !== s.w || h !== s.ht)) { s.w = w; s.ht = h; fire(el, 'resize'); }
    // Data at the current time ran out (MSE underrun or a seek past what was appended).
    if (ready >= 1 && ready < s.ready && s.ready >= 3) { s.ready = ready; fire(el, 'timeupdate'); fire(el, 'waiting'); }
    // MSE: a decodable frame is HAVE_FUTURE_DATA; HAVE_ENOUGH_DATA (canplaythrough) once 10 s
    // ahead are buffered or endOfStream() said the rest will not come (checked only on the way up).
    // ponytail: a fixed lookahead, not Chromium's download-rate estimate.
    let want = ready;
    if (want >= 4 && s.ready < 4 && s.ms && s.ms.readyState !== 'ended') {
      const r = s.ms._buffered()._r.find(([a, b]) => a - 0.1 <= pos && pos < b);
      if (!r || r[1] - pos < 10) want = 3;
    }
    if (want >= 3 && s.ready < 3) {
      const again = s.loaded;
      s.ready = 3; s.loaded = true;
      if (!again) fire(el, 'loadeddata');
      fire(el, 'canplay');
      if (again && !s.paused) fire(el, 'playing');
      // Autoplay once playable (Chromium starts MSE autoplay before canplaythrough too).
      if (el.hasAttribute('autoplay') && s.paused && !s.autoplayed) { s.autoplayed = true; el.play().catch(() => {}); }
    }
    if (want >= 4 && s.ready < 4) {
      s.ready = 4;
      fire(el, 'canplaythrough');
    }
    if (!s.seeking || !seeking) s.time = pos;
    if (s.seeking && !seeking) { s.seeking = false; fire(el, 'seeked'); fire(el, 'timeupdate'); }
    // The native player counts as playing from play() on; the element only once it has a frame
    // (HAVE_FUTURE_DATA). Sites uncover the video on `playing` (YouTube showed the page through).
    const running = !!playing && (s.playing || s.ready >= 3);
    if (running && !s.playing && !s.paused) { s.playing = true; fire(el, 'playing'); settle(s, true); }
    s.playing = running;
    const now = Date.now();
    if (s.playing && now - s.lastTU >= 250) { s.lastTU = now; fire(el, 'timeupdate'); }
    if (ended && !s.ended && !s.paused) {
      if (el.hasAttribute('loop')) { el.currentTime = 0; N(202, s.h); }
      else { s.ended = true; s.paused = true; fire(el, 'timeupdate'); fire(el, 'pause'); fire(el, 'ended'); }
    }
    // Playing: poll when the next frame is due (each poll repaints the page), 8-50 ms.
    const next = due > pos ? ((due - pos) * 1000) / (s.rate || 1) : 16;
    if (s.h && !s.timer) s.timer = setTimeout(() => poll(el), s.playing ? Math.min(50, Math.max(8, next)) : s.ready < 4 || s.seeking || !s.paused ? 50 : 2000);
  }

  const desc = (o) => Object.assign({ configurable: true, enumerable: true }, o);
  Object.defineProperties(P, {
    play: desc({ writable: true, value: function () {
      const s = st(this);
      if (!s.h && sourceUrl(this)) load(this);
      if (s.error) return Promise.reject(domError('NotSupportedError', 'The element has no supported sources.'));
      const pr = new Promise((res, rej) => s.pending.push([res, rej]));
      if (s.paused) {
        s.paused = false;
        if (s.ended) { s.ended = false; s.time = 0; }
        fire(this, 'play');
        if (s.h) { N(202, s.h); if (s.timer) clearTimeout(s.timer); poll(this); }
      } else if (s.playing) settle(s, true);
      return pr;
    } }),
    pause: desc({ writable: true, value: function () {
      const s = st(this);
      if (s.paused) return;
      s.paused = true;
      s.playing = false;
      if (s.h) N(203, s.h);
      settle(s, false, domError('AbortError', 'The play() request was interrupted by a call to pause().'));
      fire(this, 'timeupdate');
      fire(this, 'pause');
    } }),
    load: desc({ writable: true, value: function () { st(this).paused = true; load(this); } }),
    canPlayType: desc({ writable: true, value: (t) => N(208, String(t)) }),
    src: desc({ get() { const a = this.getAttribute('src'); return a ? new URL(a, document.baseURI || location.href).href : ''; }, set(v) { this.setAttribute('src', String(v)); } }), // setAttribute loads
    currentSrc: desc({ get() { const u = st(this).url; return u ? new URL(u, document.baseURI || location.href).href : ''; } }),
    currentTime: desc({
      get() { return st(this).time; },
      set(v) {
        const s = st(this);
        v = Math.max(0, Number(v) || 0);
        s.time = v;
        s.ended = false;
        if (!s.h) return;
        s.seeking = true;
        fire(this, 'seeking');
        N(204, s.h, v);
        if (s.timer) clearTimeout(s.timer);
        s.timer = setTimeout(() => poll(this), 16);
      },
    }),
    fastSeek: desc({ writable: true, value: function (t) { this.currentTime = t; } }),
    duration: desc({ get() { const s = st(this); return s.ms ? s.ms.duration : s.duration; } }),
    paused: desc({ get() { return st(this).paused; } }),
    ended: desc({ get() { return st(this).ended; } }),
    seeking: desc({ get() { return st(this).seeking; } }),
    readyState: desc({ get() { return st(this).ready; } }),
    networkState: desc({ get() { const s = st(this); return !s.url ? 3 : s.ready >= 4 ? 1 : 2; } }),
    error: desc({ get() { return st(this).error; } }),
    volume: desc({
      get() { return st(this).volume; },
      set(v) {
        v = Number(v);
        if (!(v >= 0 && v <= 1)) throw domError('IndexSizeError', 'volume out of range');
        const s = st(this); s.volume = v; applyOutput(s); fire(this, 'volumechange');
      },
    }),
    muted: desc({ get() { return st(this).muted; }, set(v) { const s = st(this); s.muted = !!v; applyOutput(s); fire(this, 'volumechange'); } }),
    defaultMuted: desc({ get() { return this.hasAttribute('muted'); }, set(v) { v ? this.setAttribute('muted', '') : this.removeAttribute('muted'); } }),
    playbackRate: desc({ get() { return st(this).rate; }, set(v) { const s = st(this); s.rate = Number(v) || 1; if (s.h) N(206, s.h, s.rate); fire(this, 'ratechange'); } }),
    defaultPlaybackRate: desc({ get() { return 1; }, set(v) {} }),
    preservesPitch: desc({ get() { return true; }, set(v) {} }),
    buffered: desc({ get() {
      const s = st(this);
      if (s.ms) return s.ms._buffered();
      return new TimeRanges(s.ready >= 1 && s.duration > 0 ? [[0, s.duration]] : []);
    } }),
    seekable: desc({ get() { const d = this.duration; return new TimeRanges(d > 0 ? [[0, d === Infinity ? this.buffered.length ? this.buffered.end(this.buffered.length - 1) : 0 : d]] : []); } }),
    played: desc({ get() { return new TimeRanges([]); } }),
    textTracks: desc({ get() { return Object.assign([], { addEventListener() {}, removeEventListener() {}, getTrackById() { return null; } }); } }),
    audioTracks: desc({ get() { return []; } }),
    videoTracks: desc({ get() { return []; } }),
    addTextTrack: desc({ writable: true, value: () => ({ mode: 'disabled', cues: [], addCue() {}, removeCue() {} }) }),
    setMediaKeys: desc({ writable: true, value: () => Promise.reject(domError('NotSupportedError', 'EME is not supported')) }),
    mediaKeys: desc({ get() { return null; } }),
    srcObject: desc({ get() { return null; }, set(v) {} }),
    crossOrigin: desc({ get() { return this.getAttribute('crossorigin'); }, set(v) { v == null ? this.removeAttribute('crossorigin') : this.setAttribute('crossorigin', v); } }),
  });
  for (const a of ['autoplay', 'loop', 'controls', 'playsInline']) {
    const attr = a.toLowerCase();
    Object.defineProperty(P, a, desc({ get() { return this.hasAttribute(attr); }, set(v) { v ? this.setAttribute(attr, '') : this.removeAttribute(attr); } }));
  }
  Object.defineProperty(P, 'preload', desc({ get() { return this.getAttribute('preload') || 'auto'; }, set(v) { this.setAttribute('preload', v); } }));
  const consts = { NETWORK_EMPTY: 0, NETWORK_IDLE: 1, NETWORK_LOADING: 2, NETWORK_NO_SOURCE: 3, HAVE_NOTHING: 0, HAVE_METADATA: 1, HAVE_CURRENT_DATA: 2, HAVE_FUTURE_DATA: 3, HAVE_ENOUGH_DATA: 4 };
  for (const [k, v] of Object.entries(consts)) { Media[k] = v; Object.defineProperty(P, k, { value: v }); }
  const V = globalThis.HTMLVideoElement.prototype;
  Object.defineProperties(V, {
    videoWidth: desc({ get() { return st(this).w; } }),
    videoHeight: desc({ get() { return st(this).ht; } }),
    poster: desc({ get() { return this.getAttribute('poster') || ''; }, set(v) { this.setAttribute('poster', v); poster(this); } }),
    getVideoPlaybackQuality: desc({ writable: true, value: function () {
      const v = st(this).h ? N(209, st(this).h) : null;
      return { totalVideoFrames: v ? v[0] + v[1] : 0, droppedVideoFrames: v ? v[1] : 0, corruptedVideoFrames: 0, creationTime: Date.now() };
    } }),
  });
  globalThis.Audio = Object.hasOwn(globalThis, 'Audio') ? globalThis.Audio : function Audio(src) { const a = document.createElement('audio'); if (src !== undefined) a.src = src; return a; };

  // Setting `src` via setAttribute (frameworks) loads too.
  const setAttr = Element.prototype.setAttribute;
  P.setAttribute = function (k, v) {
    setAttr.call(this, k, v);
    const n = String(k).toLowerCase();
    if (n === 'src') load(this);
    else if (n === 'poster') poster(this);
  };

  // --- Media Source Extensions -------------------------------------------------------------
  class SourceBuffer extends EventTarget {
    constructor(ms, mime) {
      super();
      this._ms = ms; this._mime = mime; this._i = -1; this._q = [];
      this.updating = false; this.mode = 'segments'; this.timestampOffset = 0; this.appendWindowStart = 0; this.appendWindowEnd = Infinity;
      this.onupdatestart = this.onupdate = this.onupdateend = this.onerror = this.onabort = null;
    }
    get buffered() { return new TimeRanges(this._ms._h && this._i >= 0 ? pairs(N(223, this._ms._h, this._i)) : []); }
    _bind() { if (this._i < 0 && this._ms._h) this._i = N(221, this._ms._h, this._mime); }
    _event(type) { const e = new Event(type); fire(this, type); const f = this['on' + type]; if (typeof f === 'function') f.call(this, e); }
    _op(run) {
      if (this._ms.sourceBuffers.indexOf(this) < 0) throw domError('InvalidStateError', 'SourceBuffer was removed');
      if (this.updating) throw domError('InvalidStateError', 'SourceBuffer is updating');
      if (this._ms.readyState === 'ended') { this._ms.readyState = 'open'; this._ms._event('sourceopen'); }
      this.updating = true;
      this._event('updatestart');
      this._t = setTimeout(() => {
        this._t = 0;
        try { run(); this.updating = false; this._event('update'); }
        catch (e) { this.updating = false; this._event('error'); }
        this._event('updateend');
      }, 0);
    }
    appendBuffer(data) {
      if (!(data instanceof ArrayBuffer) && !ArrayBuffer.isView(data)) throw new TypeError("Failed to execute 'appendBuffer' on 'SourceBuffer': not a BufferSource.");
      // Copied now (the page may reuse its buffer); the native side copies again off the arena.
      const u8 = data instanceof ArrayBuffer ? new Uint8Array(data.slice(0)) : new Uint8Array(data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength));
      const tso = this.timestampOffset;
      this._op(() => {
        this._bind();
        if (this._i < 0) { if (this._ms._h) throw new Error('unsupported'); this._q.push([u8, tso]); return; }
        N(222, this._ms._h, this._i, u8, tso);
      });
    }
    remove(start, end) {
      if (!(start >= 0) || !(end > start)) throw new TypeError("Failed to execute 'remove' on 'SourceBuffer': invalid range.");
      this._op(() => { if (this._i >= 0) N(224, this._ms._h, this._i, start, end); });
    }
    abort() {
      if (this._ms.readyState !== 'open') throw domError('InvalidStateError', 'MediaSource is not open');
      if (this.updating) { clearTimeout(this._t); this._t = 0; this.updating = false; this._event('abort'); this._event('updateend'); }
      if (this._i >= 0) N(228, this._ms._h, this._i);
      this.appendWindowStart = 0; this.appendWindowEnd = Infinity;
    }
    changeType(mime) { this._mime = mime; }
  }

  class MediaSource extends EventTarget {
    constructor() {
      super();
      this.sourceBuffers = []; this.activeSourceBuffers = this.sourceBuffers;
      this.readyState = 'closed'; this._d = NaN; this._h = 0; this._el = null;
      this.onsourceopen = this.onsourceended = this.onsourceclose = null;
    }
    static isTypeSupported(t) { return N(208, String(t), 1) === 'probably'; }
    get duration() { return this._d; }
    set duration(v) { this._d = Number(v); if (this._h) N(226, this._h, this._d); if (this._el) fire(this._el, 'durationchange'); }
    _event(type) { fire(this, type); const f = this['on' + type]; if (typeof f === 'function') f.call(this, new Event(type)); }
    _attach(el, h) {
      this._el = el; this._h = h;
      if (!isNaN(this._d)) N(226, h, this._d);
      for (const sb of this.sourceBuffers) { sb._bind(); for (const [q, tso] of sb._q.splice(0)) N(222, h, sb._i, q, tso); }
      if (this.readyState === 'ended') N(225, h); // re-attached after a revive
      if (this.readyState === 'closed') { this.readyState = 'open'; setTimeout(() => this._event('sourceopen'), 0); }
    }
    // The element loaded another source: this MediaSource closes (MSE "detaching").
    _detach() {
      if (this.readyState === 'closed') return;
      this.readyState = 'closed'; this._h = 0; this._el = null;
      for (const sb of this.sourceBuffers) { sb._i = -1; sb._q = []; }
      this._event('sourceclose');
    }
    _buffered() {
      const lists = this.sourceBuffers.map((b) => b.buffered._r);
      if (!lists.length) return new TimeRanges([]);
      // Intersection of every SourceBuffer's ranges.
      let acc = lists[0];
      for (const l of lists.slice(1)) {
        const out = [];
        for (const [a0, a1] of acc) for (const [b0, b1] of l) { const s = Math.max(a0, b0), e = Math.min(a1, b1); if (e > s) out.push([s, e]); }
        acc = out;
      }
      return new TimeRanges(acc);
    }
    addSourceBuffer(mime) {
      if (!MediaSource.isTypeSupported(mime)) throw domError('NotSupportedError', 'Unsupported type: ' + mime);
      if (this.readyState !== 'open') throw domError('InvalidStateError', 'MediaSource is not open');
      const sb = new SourceBuffer(this, mime);
      sb._bind();
      this.sourceBuffers.push(sb);
      return sb;
    }
    removeSourceBuffer(sb) { const i = this.sourceBuffers.indexOf(sb); if (i >= 0) this.sourceBuffers.splice(i, 1); }
    endOfStream(err = undefined) {
      if (this._h) N(225, this._h);
      this.readyState = 'ended';
      if (isNaN(this._d) || this._d === Infinity) {
        const b = this._buffered();
        if (b.length) this.duration = b.end(b.length - 1);
      }
      this._event('sourceended');
    }
    setLiveSeekableRange() {}
    clearLiveSeekableRange() {}
  }
  globalThis.MediaSource = MediaSource;
  globalThis.ManagedMediaSource = undefined;
  globalThis.SourceBuffer = SourceBuffer;
  globalThis.SourceBufferList = Array;

  const create = URL.createObjectURL;
  const revoke = URL.revokeObjectURL;
  URL.createObjectURL = function (o) {
    if (o instanceof MediaSource) { const u = 'blob:' + location.origin + '/mse-' + ++blobId; sources.set(u, o); return u; }
    return create ? create.call(URL, o) : 'blob:' + location.origin + '/' + ++blobId;
  };
  URL.revokeObjectURL = function (u) { if (!sources.delete(u) && revoke) revoke.call(URL, u); };

  // --- Native controls: clicks on the bar the renderer paints (geometry in media/mod.rs) ----
  document.addEventListener('click', (e) => {
    const el = e.target;
    if (!(el instanceof Media) || !el.hasAttribute('controls')) return;
    const r = el.getBoundingClientRect();
    const hit = N(210, r.width, r.height, (e.clientX || 0) - r.left, (e.clientY || 0) - r.top);
    if (hit === -2) el.paused ? el.play().catch(() => {}) : el.pause();
    else if (hit >= 0 && el.duration > 0) el.currentTime = hit * el.duration;
  }, true);

  // --- Discovery and hibernation -------------------------------------------------------------
  // preload="none" shows only the poster until play() (unless autoplay).
  const scan = () => {
    for (const el of document.querySelectorAll('video, audio')) {
      poster(el);
      const s = st(el);
      if (!s.h && !s.error && sourceUrl(el) && (el.getAttribute('preload') !== 'none' || el.hasAttribute('autoplay'))) load(el);
    }
  };
  document.addEventListener('DOMContentLoaded', scan);
  window.addEventListener('load', scan);

  let frozen = [];
  document.addEventListener('freeze', () => {
    // Elements a revive has not reloaded yet (`resume` defers that) stay frozen as they are.
    const waiting = frozen, players = [...live];
    frozen = [...players, ...waiting.filter((el) => !live.has(el))];
    for (const el of players) {
      const s = st(el);
      s.wasPlaying = !s.paused;
      if (!s.paused) el.pause();
      // MSE: the appended bytes are native (they die with the player); keep them in the tab
      // so resume re-appends them (MediaSource._attach replays SourceBuffer._q).
      if (s.ms && s.h) {
        for (const sb of s.ms.sourceBuffers) {
          if (sb._i >= 0) sb._q = [[N(227, s.h, sb._i), 0]];
          sb._i = -1;
        }
      }
      release(el);
    }
  });
  // Players are rebuilt after the revived page's first frame (an animation frame, then a task
  // after the paint): 10 ms per player here, ~190 ms in a fresh process (Media Foundation
  // start-up), which the user would wait for before seeing the page (tasks/revive-quality.md).
  // A hidden tab has no frame to wait for.
  const reloadFrozen = () => {
    for (const el of frozen.splice(0)) {
      const s = st(el);
      if (s.h || s.error || !s.url) continue;
      load(el, true);
      if (s.wasPlaying && !document.hidden) { s.wasPlaying = false; el.play().catch(() => {}); }
    }
  };
  document.addEventListener('resume', () => {
    for (const el of document.querySelectorAll('video')) poster(el);
    if (!frozen.length) return;
    if (document.hidden) reloadFrozen();
    else requestAnimationFrame(() => setTimeout(reloadFrozen, 0));
  });
  // A tab revived while hidden resumes its playback once shown (Page Visibility).
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) return;
    for (const el of document.querySelectorAll('video, audio')) {
      const s = st(el);
      if (s.wasPlaying) { s.wasPlaying = false; el.play().catch(() => {}); }
    }
  });
})();
