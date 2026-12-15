// CSS Font Loading Module Level 3 (https://drafts.csswg.org/css-font-loading/): FontFace,
// FontFaceSet (document.fonts), FontFaceSetLoadEvent. The objects, their promises and the
// fetch of url() sources live here; decoding, validation and registration with the document's
// font context are native (webstd/fonts.rs, ops 1140..=1149). A face's data is registered once
// it is both loaded and in document.fonts, so text and canvas use it from then on.
// CSS-connected faces (@font-face rules) are not listed in the set; load()/check() see them
// through the families the document has registered (op 1141).
// ponytail: deleting a face from the set does not unregister its data (fontique cannot);
// unicode-range and the variant/feature/variation descriptors are kept but not applied.
(function (W) {
  const { N, task } = W.__sarko_webstd;
  const OP = { face: 1140, families: 1141 };
  const S = new WeakMap();
  const slot = (o) => { const s = S.get(o); if (s === undefined) throw new TypeError('Illegal invocation'); return s; };
  const idl = (C, names) => {
    for (const n of names) Object.defineProperty(C.prototype, n, { enumerable: true });
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
  };
  const DESCRIPTORS = { style: 'normal', weight: 'normal', stretch: 'normal', unicodeRange: 'U+0-10FFFF', variant: 'normal', featureSettings: 'normal', variationSettings: 'normal', display: 'auto', ascentOverride: 'normal', descentOverride: 'normal', lineGapOverride: 'normal' };
  const STRETCH = { 'ultra-condensed': 0.5, 'extra-condensed': 0.625, condensed: 0.75, 'semi-condensed': 0.875, normal: 1, 'semi-expanded': 1.125, expanded: 1.25, 'extra-expanded': 1.5, 'ultra-expanded': 2 };

  // Family names of a family list: unquoted, white space collapsed, lower case (CSS matches
  // family names case-insensitively).
  const families = (list) => {
    const out = [];
    for (const m of String(list).matchAll(/\s*("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|[^,]+)\s*(?:,|$)/g)) {
      let f = m[1].trim();
      if (/^["']/.test(f)) f = f.slice(1, -1).replace(/\\(.)/g, '$1');
      else f = f.replace(/\s+/g, ' ');
      if (f) out.push(f.toLowerCase());
    }
    return out;
  };
  // The family list of a CSS `font` shorthand ("bold 16px/2 'A', B"), null if it has no size.
  const fontFamilies = (font) => {
    const m = /(?:^|\s)(?:\d*\.?\d+(?:[a-z]+|%)?|xx-small|x-small|small|medium|large|x-large|xx-large|xxx-large|larger|smaller)(?:\s*\/\s*[^\s]+)?\s+(.+)$/i.exec(String(font).trim());
    return m ? families(m[1]) : null;
  };
  // Descriptor values as op 1140 takes them.
  const weightRange = (v) => {
    const w = String(v).trim().toLowerCase().split(/\s+/).map((t) => (t === 'bold' ? 700 : t === 'normal' ? 400 : +t)).filter((n) => n >= 1 && n <= 1000);
    return w.length ? [Math.min(...w), Math.max(...w)] : [400, 400];
  };
  const styleCode = (v) => (/^italic/i.test(v) ? 1 : /^oblique/i.test(v) ? 2 : 0);
  const stretchRatio = (v) => {
    const t = String(v).trim().toLowerCase().split(/\s+/)[0];
    return STRETCH[t] || (/%$/.test(t) && +t.slice(0, -1) > 0 ? +t.slice(0, -1) / 100 : 1);
  };
  // <font-src-list>: url() / local() entries; null if it does not parse.
  const parseSrc = (src) => {
    const out = [];
    const re = /\s*(?:url\(\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|([^)\s]*))\s*\)(?:\s*format\(\s*["']?([^"')]*)["']?\s*\))?(?:\s*tech\([^)]*\))?|local\(\s*(?:"[^"]*"|'[^']*'|[^)]*)\s*\))\s*(,|$)/gy;
    let m, end = false;
    while (!end && (m = re.exec(src))) {
      const url = m[1] ?? m[2] ?? m[3];
      if (url !== undefined) out.push({ url: url.replace(/\\(.)/g, '$1'), format: (m[4] || '').toLowerCase() });
      end = m[5] === '';
    }
    return end && out.length ? out : (end ? [] : null);
  };

  class FontFace {
    constructor(family, source, descriptors = {}) {
      if (arguments.length < 2) throw new TypeError(`Failed to construct 'FontFace': 2 arguments required, but only ${arguments.length} present.`);
      const s = { family: String(family), status: 'unloaded', data: null, applied: false, sets: new Set(), base: document.baseURI };
      for (const k in DESCRIPTORS) s[k] = descriptors && descriptors[k] !== undefined ? String(descriptors[k]) : DESCRIPTORS[k];
      s.loaded = new Promise((res, rej) => { s.res = res; s.rej = rej; });
      s.loaded.catch(() => {}); // an unobserved failure is not an unhandled rejection
      S.set(this, s);
      if (typeof source === 'string') {
        s.src = parseSrc(source);
        if (s.src === null) fail(this, new DOMException('Failed to construct \'FontFace\': The source provided (\'' + source + '\') could not be parsed as a value list.', 'SyntaxError'));
      } else if (ArrayBuffer.isView(source) || source instanceof ArrayBuffer) {
        // BinaryData: the face is loading at once and parses its data in a task.
        const bytes = ArrayBuffer.isView(source) ? new Uint8Array(source.buffer, source.byteOffset, source.byteLength).slice() : new Uint8Array(source.slice(0));
        s.status = 'loading';
        task(() => finish(this, bytes));
      } else {
        s.src = parseSrc(String(source));
        if (s.src === null) fail(this, new DOMException('The source provided could not be parsed as a value list.', 'SyntaxError'));
      }
    }
    get status() { return slot(this).status; }
    get loaded() { return slot(this).loaded; }
    load() {
      const s = slot(this);
      if (s.status !== 'unloaded') return s.loaded;
      s.status = 'loading';
      for (const set of s.sets) setLoading(set, this);
      fetchFirst(this, s.src.slice());
      return s.loaded;
    }
  }
  for (const k in DESCRIPTORS) {
    Object.defineProperty(FontFace.prototype, k, {
      get() { return slot(this)[k]; },
      set(v) { slot(this)[k] = String(v); },
      enumerable: true, configurable: true,
    });
  }
  Object.defineProperty(FontFace.prototype, 'family', {
    get() { return slot(this).family; },
    set(v) { slot(this).family = String(v); },
    enumerable: true, configurable: true,
  });
  idl(FontFace, ['status', 'loaded', 'load']);

  // Each url() in order until one yields usable data ("load a font face" steps 5-6).
  function fetchFirst(face, list) {
    const s = slot(face);
    const next = list.shift();
    if (!next) return fail(face, new DOMException('A network error occurred.', 'NetworkError'));
    let url;
    try { url = new URL(next.url, s.base).href; } catch (e) { return fetchFirst(face, list); }
    fetch(url, { mode: 'cors', credentials: 'same-origin' })
      .then((r) => (r.ok || r.status === 0 ? r.arrayBuffer() : null)) // status 0: file: pages
      .then((b) => (b ? finish(face, new Uint8Array(b), () => fetchFirst(face, list)) : fetchFirst(face, list)),
        () => fetchFirst(face, list));
  }
  // Font data arrived: loaded if it parses, else `bad()` (the next source) or an error.
  function finish(face, bytes, bad) {
    const s = slot(face);
    if (!N(OP.face, bytes, 0)) return bad ? bad() : fail(face, new DOMException('The font data could not be parsed.', 'SyntaxError'));
    s.data = bytes;
    s.status = 'loaded';
    if (s.sets.size) apply(face);
    s.res(face);
    for (const set of s.sets) settle(set, face, true);
  }
  function fail(face, err) {
    const s = slot(face);
    s.status = 'error';
    s.rej(err);
    for (const set of s.sets) settle(set, face, false);
  }
  // Register a loaded face that is in a set with the document (once).
  function apply(face) {
    const s = slot(face);
    if (s.applied || !s.data) return;
    s.applied = true;
    const [lo, hi] = weightRange(s.weight);
    N(OP.face, s.data, 1, s.family.trim().replace(/^(["'])(.*)\1$/, '$2'), lo, hi, styleCode(s.style), stretchRatio(s.stretch));
  }

  class FontFaceSetLoadEvent extends Event {
    constructor(type, init = {}) {
      super(type, init);
      const faces = init && init.fontfaces ? Array.from(init.fontfaces) : [];
      Object.defineProperty(this, '_faces', { value: Object.freeze(faces) });
    }
    get fontfaces() { return this._faces; }
  }
  idl(FontFaceSetLoadEvent, ['fontfaces']);

  // FontFaceSet: a set-like of FontFace with loading bookkeeping. `loading` holds the faces in
  // the set being loaded; `done`/`failed` collect them until the set is quiet again
  // ("switch the FontFaceSet to loaded").
  class FontFaceSet extends EventTarget {
    constructor(initialFaces) {
      super();
      const s = { faces: new Set(), loading: new Set(), done: [], failed: [], ready: null, res: null, handlers: {} };
      S.set(this, s);
      fresh(s);
      s.res(this);
      if (initialFaces) for (const f of initialFaces) this.add(f);
    }
    get size() { return slot(this).faces.size; }
    get status() { return slot(this).loading.size ? 'loading' : 'loaded'; }
    get ready() { return slot(this).ready; }
    add(font) {
      const s = slot(this), f = slot(font);
      if (s.faces.has(font)) return this;
      s.faces.add(font);
      f.sets.add(this);
      if (f.status === 'loaded') apply(font);
      else if (f.status === 'loading') setLoading(this, font);
      return this;
    }
    delete(font) {
      const s = slot(this);
      if (!s.faces.delete(font)) return false;
      slot(font).sets.delete(this);
      if (s.loading.delete(font)) quiet(this);
      return true;
    }
    clear() { for (const f of [...slot(this).faces]) this.delete(f); }
    has(font) { return slot(this).faces.has(font); }
    forEach(cb, thisArg) { for (const f of [...slot(this).faces]) cb.call(thisArg, f, f, this); }
    values() { return slot(this).faces.values(); }
    keys() { return slot(this).faces.values(); }
    entries() { return slot(this).faces.entries(); }
    [Symbol.iterator]() { return slot(this).faces.values(); }
    // "find the matching font faces" over the set plus CSS-connected faces the document has
    // registered; null when `font` does not parse.
    _match(font) {
      const fams = fontFamilies(font);
      if (!fams) return null;
      const faces = [...slot(this).faces].filter((f) => fams.includes(slot(f).family.trim().replace(/^["']|["']$/g, '').toLowerCase()));
      const css = N(OP.families).split('\n').filter(Boolean).map((f) => f.toLowerCase());
      for (const fam of fams) {
        if (css.includes(fam) && !faces.some((f) => slot(f).family.toLowerCase() === fam)) faces.push(cssFace(fam));
      }
      return faces;
    }
    load(font, text = ' ') {
      const faces = this._match(font);
      if (faces === null) return Promise.reject(new DOMException('Could not resolve \'' + font + '\' as a font.', 'SyntaxError'));
      return Promise.all(faces.map((f) => f.load()));
    }
    check(font, text = ' ') {
      const faces = this._match(font);
      if (faces === null) throw new DOMException('Could not resolve \'' + font + '\' as a font.', 'SyntaxError');
      return faces.every((f) => f.status === 'loaded');
    }
  }
  for (const t of ['loading', 'loadingdone', 'loadingerror']) {
    Object.defineProperty(FontFaceSet.prototype, 'on' + t, {
      get() { return slot(this).handlers[t] || null; },
      set(v) {
        const s = slot(this);
        if (s.handlers[t]) this.removeEventListener(t, s.handlers[t]);
        s.handlers[t] = typeof v === 'function' ? v : null;
        if (s.handlers[t]) this.addEventListener(t, s.handlers[t]);
      },
      enumerable: true, configurable: true,
    });
  }
  idl(FontFaceSet, ['size', 'status', 'ready', 'add', 'delete', 'clear', 'has', 'forEach', 'values', 'keys', 'entries', 'load', 'check']);
  Object.defineProperty(FontFaceSet.prototype, '_match', { enumerable: false });

  // A loaded stand-in for a CSS-connected face (its data is already registered).
  const cssFaces = new Map();
  function cssFace(fam) {
    let f = cssFaces.get(fam);
    if (!f) {
      f = Object.create(FontFace.prototype);
      const s = { family: fam, status: 'loaded', data: null, applied: true, sets: new Set() };
      for (const k in DESCRIPTORS) s[k] = DESCRIPTORS[k];
      s.loaded = Promise.resolve(f);
      S.set(f, s);
      cssFaces.set(fam, f);
    }
    return f;
  }

  function fresh(s) {
    s.ready = new Promise((res) => { s.res = res; });
  }
  // A face in `set` started loading: the set switches to loading (a new ready promise, a
  // `loading` event) unless it already was.
  function setLoading(set, face) {
    const s = slot(set);
    if (s.loading.has(face)) return;
    const was = s.loading.size;
    s.loading.add(face);
    if (!was) {
      fresh(s);
      task(() => set.dispatchEvent(new FontFaceSetLoadEvent('loading', { fontfaces: [] })));
    }
  }
  function settle(set, face, ok) {
    const s = slot(set);
    if (!s.loading.delete(face)) return;
    (ok ? s.done : s.failed).push(face);
    quiet(set);
  }
  // No face loading any more: fire loadingdone / loadingerror and resolve ready.
  function quiet(set) {
    const s = slot(set);
    if (s.loading.size) return;
    const done = s.done, failed = s.failed;
    s.done = []; s.failed = [];
    task(() => {
      set.dispatchEvent(new FontFaceSetLoadEvent('loadingdone', { fontfaces: done }));
      if (failed.length) set.dispatchEvent(new FontFaceSetLoadEvent('loadingerror', { fontfaces: failed }));
      s.res(set);
    });
  }

  let docFonts = null;
  Object.defineProperty(Object.getPrototypeOf(document), 'fonts', {
    get() {
      if (this !== document) return undefined;
      if (!docFonts) docFonts = new FontFaceSet([]);
      return docFonts;
    },
    enumerable: true, configurable: true,
  });
  for (const [k, v] of [['FontFace', FontFace], ['FontFaceSet', FontFaceSet], ['FontFaceSetLoadEvent', FontFaceSetLoadEvent]]) {
    Object.defineProperty(W, k, { value: v, writable: true, configurable: true });
  }
})(globalThis);
