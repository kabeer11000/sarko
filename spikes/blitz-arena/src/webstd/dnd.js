// HTML drag and drop (dnd stream, tasks/dnd.md): DataTransfer, DataTransferItemList,
// DataTransferItem, DragEvent, the draggable IDL attribute, and the page's half of the
// drag-and-drop processing model (https://html.spec.whatwg.org/multipage/dnd.html), driven by
// src/dnd/mod.rs through __sarko_dnd(code, json): 1 start, 2 move, 3 drop, 4 cancel, 5 a drag
// from another application entered. Each returns the current drag operation (0 none, 1 copy,
// 2 move, 3 link; -1 no drag). __sarko_dnd_file(i, ArrayBuffer) hands over a dropped file.
// Native ops (src/dnd/mod.rs): 800 drag image, 801 drop text into a text control, 802 delete
// the text dragged out of a text control. Evaluated after forms.js (File, FileList).
(function (N) {
  const wrap = globalThis.__sarko_wrap;
  const { File, FileList, MouseEvent } = globalThis;
  const DOMEx = globalThis.DOMException;
  const fromPoint = (x, y) => { const l = N(65, x, y, 0); return l.length ? wrap(l[0]) : null; };
  const getAttr = Element.prototype.getAttribute, hasAttr = Element.prototype.hasAttribute;
  const lower = (s) => String(s).replace(/[A-Z]+/g, (c) => c.toLowerCase()); // ASCII only
  const ws = /^[\t\n\f\r ]+|[\t\n\f\r ]+$/g;

  // ------------------------------------------------------------------ drag data store
  // store: { items: [{ kind, type, data, file, removed }], mode: 'rw' | 'ro' | 'p',
  //          allowed: effectAllowed state, image: { el, x, y } | null, ver }
  const newStore = (mode, allowed) => ({ items: [], mode, allowed, image: null, ver: 0 });
  const S = new WeakMap(); // DataTransfer -> { store, list, effectAllowed, dropEffect, types, tv, files, objs }
  const L = new WeakMap(); // DataTransferItemList proxy -> DataTransfer
  const I = new WeakMap(); // DataTransferItem -> { rec, dt }
  const st = (dt) => { const s = S.get(dt); if (!s) throw new TypeError('Illegal invocation'); return s; };
  const changed = (store) => { store.ver++; };
  const drop = (store, rec) => { rec.removed = true; store.items.splice(store.items.indexOf(rec), 1); changed(store); };
  const fmt = (f) => {
    const t = lower(String(f).replace(ws, ''));
    return t === 'text' ? ['text/plain', false] : t === 'url' ? ['text/uri-list', true] : [t, false];
  };
  const effects = ['none', 'copy', 'copyLink', 'copyMove', 'link', 'linkMove', 'move', 'all', 'uninitialized'];

  class DataTransfer {
    constructor() { init(this, newStore('rw', 'none'), 'none'); }
    get dropEffect() { return st(this).dropEffect; }
    set dropEffect(v) { v = String(v); if (['none', 'copy', 'link', 'move'].includes(v)) st(this).dropEffect = v; }
    get effectAllowed() { return st(this).effectAllowed; }
    set effectAllowed(v) { const s = st(this); v = String(v); if (s.store && s.store.mode === 'rw' && effects.includes(v)) s.effectAllowed = v; }
    get items() { return st(this).list; }
    setDragImage(image, x, y) {
      const s = st(this);
      if (!s.store || s.store.mode !== 'rw') return;
      if (!(image instanceof Element)) throw new TypeError("Failed to execute 'setDragImage' on 'DataTransfer': parameter 1 is not of type 'Element'.");
      s.store.image = { el: image, x: Number(x) || 0, y: Number(y) || 0 };
    }
    get types() {
      const s = st(this), ver = s.store ? s.store.ver : -1;
      if (s.tv !== ver) {
        const out = [];
        let files = false;
        if (s.store) for (const r of s.store.items) { if (r.kind === 'string') out.push(r.type); else files = true; }
        if (files) out.push('Files');
        s.types = Object.freeze(out);
        s.tv = ver;
      }
      return s.types;
    }
    getData(format) {
      const store = st(this).store;
      if (!store || store.mode === 'p') return '';
      const [f, url] = fmt(format);
      let r = store.items.find((x) => x.kind === 'string' && x.type === f);
      if (!r && f.includes(';')) { const e = f.slice(0, f.indexOf(';')).replace(ws, ''); r = store.items.find((x) => x.kind === 'string' && x.type === e); }
      if (!r) return '';
      if (!url) return r.data;
      // The first URL of a text/uri-list (RFC 2483: '#' lines are comments).
      return r.data.split(/\r\n|\n|\r/).find((l) => l !== '' && l[0] !== '#') || '';
    }
    setData(format, data) {
      const store = st(this).store;
      if (!store || store.mode !== 'rw') return;
      const [f] = fmt(format);
      const old = store.items.find((x) => x.kind === 'string' && x.type === f);
      if (old) old.removed = true, store.items.splice(store.items.indexOf(old), 1);
      store.items.push({ kind: 'string', type: f, data: String(data), removed: false });
      changed(store);
    }
    clearData(format) {
      const store = st(this).store;
      if (!store || store.mode !== 'rw') return;
      const f = format === undefined ? null : fmt(format)[0];
      for (const r of store.items.slice()) if (r.kind === 'string' && (f === null || r.type === f)) drop(store, r);
    }
    get files() {
      const s = st(this);
      const list = s.store && s.store.mode !== 'p' ? s.store.items.filter((r) => r.kind === 'file' && r.file).map((r) => r.file) : [];
      // Live: the same FileList, refreshed (File objects are the store's own).
      const fl = s.files || (s.files = new FileList([]));
      for (let i = list.length; i in fl; i++) delete fl[i];
      fl._f = list;
      list.forEach((f, i) => { fl[i] = f; });
      return fl;
    }
    get [Symbol.toStringTag]() { return 'DataTransfer'; }
  }

  const isIndex = (k) => typeof k === 'string' && /^(0|[1-9][0-9]*)$/.test(k) && Number(k) < 4294967295;
  const recs = (dt) => { const s = st(dt); return s.store ? s.store.items : []; };
  const itemOf = (dt, rec) => {
    const s = st(dt);
    let o = s.objs.get(rec);
    if (!o) { o = Object.create(DataTransferItem.prototype); I.set(o, { rec, dt }); s.objs.set(rec, o); }
    return o;
  };

  class DataTransferItemList {
    constructor() { throw new TypeError('Illegal constructor'); }
    get length() { return recs(L.get(this) || fail()).length; }
    add(data, type) {
      const dt = L.get(this) || fail();
      const store = st(dt).store;
      if (!store || store.mode !== 'rw') return null;
      let rec;
      if (data instanceof File) rec = { kind: 'file', type: lower(data.type), file: data, removed: false };
      else {
        if (arguments.length < 2) throw new TypeError("Failed to execute 'add' on 'DataTransferItemList': parameter 1 is not of type 'File'.");
        const t = lower(String(type));
        if (store.items.some((x) => x.kind === 'string' && x.type === t)) throw new DOMEx("An item already exists for type '" + t + "'.", 'NotSupportedError');
        rec = { kind: 'string', type: t, data: String(data), removed: false };
      }
      store.items.push(rec);
      changed(store);
      return itemOf(dt, rec);
    }
    remove(i) {
      const dt = L.get(this) || fail();
      const store = st(dt).store;
      if (!store || store.mode !== 'rw') throw new DOMEx('The list is not in read/write mode.', 'InvalidStateError');
      const r = store.items[Number(i) >>> 0];
      if (r) drop(store, r);
    }
    clear() {
      const store = st(L.get(this) || fail()).store;
      if (!store || store.mode !== 'rw' || !store.items.length) return;
      for (const r of store.items) r.removed = true;
      store.items.length = 0;
      changed(store);
    }
  }
  function fail() { throw new TypeError('Illegal invocation'); }
  // The list exposes its items as indexed properties (read-only, enumerable, configurable).
  const listHandler = {
    get(t, k, r) { if (isIndex(k)) { const dt = L.get(r), rec = recs(dt)[+k]; return rec ? itemOf(dt, rec) : undefined; } return Reflect.get(t, k, r); },
    has(t, k) { return isIndex(k) ? +k < recs(L.get(t)).length : Reflect.has(t, k); },
    getOwnPropertyDescriptor(t, k) {
      if (!isIndex(k)) return Reflect.getOwnPropertyDescriptor(t, k);
      const dt = L.get(t), rec = recs(dt)[+k];
      return rec ? { value: itemOf(dt, rec), writable: false, enumerable: true, configurable: true } : undefined;
    },
    ownKeys(t) { return recs(L.get(t)).map((_, i) => String(i)).concat(Reflect.ownKeys(t)); },
    set(t, k, v, r) { return isIndex(k) ? false : Reflect.set(t, k, v, r); },
    defineProperty(t, k, d) { return isIndex(k) ? false : Reflect.defineProperty(t, k, d); },
    deleteProperty(t, k) { return isIndex(k) ? !(+k < recs(L.get(t)).length) : Reflect.deleteProperty(t, k); },
  };
  function newList(dt) {
    const t = Object.create(DataTransferItemList.prototype);
    const p = new Proxy(t, listHandler);
    L.set(p, dt);
    L.set(t, dt); // the traps that get no receiver
    return p;
  }

  class DataTransferItem {
    constructor() { throw new TypeError('Illegal constructor'); }
    get kind() { const i = I.get(this) || fail(); return off(i) ? '' : i.rec.kind; }
    get type() { const i = I.get(this) || fail(); return off(i) ? '' : i.rec.type; }
    getAsString(cb) {
      const i = I.get(this) || fail();
      if (typeof cb !== 'function' || off(i) || i.rec.kind !== 'string') return;
      const store = st(i.dt).store;
      if (store.mode === 'p') return;
      const data = i.rec.data;
      setTimeout(() => cb(data), 0);
    }
    getAsFile() {
      const i = I.get(this) || fail();
      if (off(i) || i.rec.kind !== 'file' || st(i.dt).store.mode === 'p') return null;
      return i.rec.file || null;
    }
  }
  // Disabled mode: the item left the store, or its DataTransfer was cut off after its event.
  const off = (i) => i.rec.removed || !st(i.dt).store;

  function init(dt, store, dropEffect) {
    S.set(dt, { store, list: null, effectAllowed: store.allowed, dropEffect, types: null, tv: -2, files: null, objs: new Map() });
    S.get(dt).list = newList(dt);
  }
  function forStore(store) { const dt = Object.create(DataTransfer.prototype); init(dt, store, 'none'); return dt; }

  class DragEvent extends MouseEvent {
    constructor(type, init) {
      const d = init && init.dataTransfer;
      if (d !== undefined && d !== null && !S.has(d)) throw new TypeError("Failed to construct 'DragEvent': member dataTransfer is not of type DataTransfer.");
      super(type, init);
      this[Symbol.for('sarko.ev')].dataTransfer = d || null;
    }
    get dataTransfer() { return this[Symbol.for('sarko.ev')].dataTransfer; }
  }

  // draggable (HTML 6.11.6): true/false keywords (ASCII case-insensitive), else auto: images
  // and links with an href are draggable.
  const draggable = (el) => {
    const v = getAttr.call(el, 'draggable');
    const k = v === null ? '' : lower(v);
    if (k === 'true') return true;
    if (k === 'false') return false;
    return el.localName === 'img' || (el.localName === 'a' && hasAttr.call(el, 'href'));
  };
  Object.defineProperty(globalThis.HTMLElement.prototype, 'draggable', {
    get() { return draggable(this); },
    set(v) { this.setAttribute('draggable', v ? 'true' : 'false'); },
    configurable: true, enumerable: true,
  });

  // ------------------------------------------------------------------ processing model
  const OPS = ['none', 'copy', 'move', 'link'];
  const textTypes = ['text', 'search', 'url', 'tel', 'email', 'password'];
  // Hit testing descends into same-origin iframes: (realm window, frame offset) per element.
  const frameOf = new WeakMap();
  const docOf = (el) => (frameOf.has(el) ? frameOf.get(el).win.document : document);
  function deepFromPoint(x, y) {
    let el = fromPoint(x, y), fr = null;
    for (let depth = 0; el && el.localName === 'iframe' && depth < 8; depth++) {
      let win = null;
      try { win = el.contentDocument && el.contentWindow; } catch (e) { win = null; }
      if (!win) break;
      const r = el.getBoundingClientRect();
      const ox = (fr ? fr.x : 0) + r.left + (el.clientLeft || 0), oy = (fr ? fr.y : 0) + r.top + (el.clientTop || 0);
      const inner = win.document.elementFromPoint(x - ox, y - oy);
      if (!inner) break;
      fr = { win, x: ox, y: oy };
      el = inner;
    }
    if (el && fr) frameOf.set(el, fr);
    return el;
  }
  const isTextControl = (el) => {
    // ponytail: text drops into iframes are not inserted (ops 801/802 act on this document).
    if (frameOf.has(el)) return false;
    if (!el || el.nodeType !== 1 || hasAttr.call(el, 'disabled') || hasAttr.call(el, 'readonly')) return false;
    if (el.localName === 'textarea') return true;
    return el.localName === 'input' && textTypes.includes(lower(getAttr.call(el, 'type') || 'text'));
  };
  let drag = null; // { source, store, op, target, imm, x, y, mods, fromInput, kind }
  const hasText = () => drag.store.items.some((r) => r.kind === 'string' && r.type === 'text/plain');

  // dropEffect a dragenter / dragover starts with (HTML "fire a DND event" table); where it
  // offers alternatives, Windows conventions: Ctrl copy, Shift move, Ctrl+Shift link.
  function initialEffect() {
    const m = drag.mods;
    const pick = (o) => (m.ctrl && m.shift && o.includes('link') ? 'link' : m.ctrl && o.includes('copy') ? 'copy' : m.shift && o.includes('move') ? 'move' : o[0]);
    switch (drag.store.allowed) {
      case 'none': case 'copy': case 'link': case 'move': return drag.store.allowed;
      case 'copyLink': return pick(['copy', 'link']);
      case 'copyMove': return pick(['copy', 'move']);
      case 'linkMove': return pick(['link', 'move']);
      case 'all': return pick(['copy', 'link', 'move']);
      default: return pick(drag.fromInput ? ['move', 'copy'] : drag.kind === 'selection' ? ['copy', 'move'] : drag.kind === 'link' ? ['link', 'copy'] : ['copy', 'link']);
    }
  }
  // The operation a cancelled dragover / drop asked for, if effectAllowed permits it.
  function opFor(effect) {
    const a = drag.store.allowed;
    const ok = { copy: 'uninitialized copy copyLink copyMove all', link: 'uninitialized link copyLink linkMove all', move: 'uninitialized move copyMove linkMove all' }[effect];
    return ok && ok.split(' ').includes(a) ? effect : 'none';
  }

  // "Fire a DND event": a new DataTransfer on the drag data store for each event, cut off
  // after it. Returns [cancelled, dropEffect after dispatch].
  function fire(type, target, related) {
    const store = drag.store;
    store.mode = type === 'dragstart' ? 'rw' : type === 'drop' ? 'ro' : 'p';
    const dt = forStore(store), s = st(dt);
    s.dropEffect = type === 'dragstart' || type === 'drag' || type === 'dragleave' ? 'none' : type === 'drop' || type === 'dragend' ? drag.op : initialEffect();
    const m = drag.mods;
    // A target inside a same-origin iframe gets its realm's DragEvent and frame-relative
    // coordinates (the frame's own DragEvent does not know this realm's DataTransfer).
    const fr = frameOf.get(target) || { win: window, x: 0, y: 0 };
    const E = fr.win === window ? DragEvent : fr.win.DragEvent || DragEvent;
    const ev = new E(type, {
      bubbles: true, cancelable: type !== 'dragleave' && type !== 'dragend', composed: true, view: fr.win, detail: 0,
      screenX: drag.x, screenY: drag.y, clientX: drag.x - fr.x, clientY: drag.y - fr.y, button: 0, buttons: drag.source ? 1 : 0,
      ctrlKey: m.ctrl, shiftKey: m.shift, altKey: m.alt, metaKey: false, relatedTarget: related || null,
    });
    ev[Symbol.for('sarko.ev')].dataTransfer = dt;
    ev.isTrusted = true;
    let ok = true;
    try { ok = target.dispatchEvent(ev); } catch (e) { console.error(String(e)); }
    if (type === 'dragstart') store.allowed = s.effectAllowed;
    store.mode = 'p';
    const effect = s.dropEffect;
    s.store = null;
    return [!ok, effect];
  }

  // Source of a drag from client point (x, y): the selection pressed in, else the nearest
  // draggable element (not crossing a form control).
  function start(d) {
    const at = fromPoint(d.x, d.y);
    let source = null, kind = 'element';
    if (typeof d.sel === 'string' && d.sel !== '') { source = d.input ? wrap(d.input) : at; kind = 'selection'; }
    else for (let e = at; e && e.nodeType === 1; e = e.parentNode) {
      if (['input', 'textarea', 'select', 'button'].includes(e.localName)) break;
      if (draggable(e)) { source = e; break; }
    }
    if (!source) return 0;
    const store = newStore('rw', 'uninitialized');
    const add = (type, data) => store.items.push({ kind: 'string', type, data, removed: false });
    if (kind === 'selection') add('text/plain', d.sel);
    else if (source.localName === 'a') { kind = 'link'; add('text/uri-list', source.href); add('text/plain', source.href); }
    else if (source.localName === 'img' && source.src) { add('text/uri-list', source.src); add('text/plain', source.src); }
    drag = { source, store, op: 'none', target: null, imm: undefined, x: d.cx, y: d.cy, mods: d, fromInput: !!d.input, kind };
    if (fire('dragstart', source)[0]) { drag = null; return 0; }
    const img = store.image;
    if (img) N(800, img.el.__sarko_id || 0, img.x, img.y);
    else if (kind !== 'selection') { const r = source.getBoundingClientRect(); N(800, source.__sarko_id, d.x - r.left, d.y - r.top); }
    return 1;
  }

  // One iteration of the processing model at the pointer's new position.
  function move(d) {
    drag.x = d.x; drag.y = d.y; drag.mods = d;
    if (drag.source && fire('drag', drag.source)[0]) { drag.op = 'none'; return; }
    const imm = d.y < 0 ? null : deepFromPoint(d.x, d.y);
    if (imm !== drag.imm) {
      drag.imm = imm;
      const prev = drag.target;
      if (!imm) drag.target = null;
      else if (fire('dragenter', imm, prev)[0] || (isTextControl(imm) && hasText())) drag.target = imm;
      else if (imm !== docOf(imm).body) { const b = docOf(imm).body || docOf(imm); if (frameOf.has(imm)) frameOf.set(b, frameOf.get(imm)); fire('dragenter', b, prev); drag.target = b; }
      if (prev && prev !== drag.target && prev.isConnected) fire('dragleave', prev, drag.target);
    }
    if (!drag.target) { drag.op = 'none'; return; }
    const [cancelled, effect] = fire('dragover', drag.target);
    drag.op = cancelled ? opFor(effect) : isTextControl(drag.target) && hasText() ? (drag.fromInput && !drag.mods.ctrl ? 'move' : 'copy') : 'none';
  }

  function finish(dropped) {
    if (!dropped || drag.op === 'none' || !drag.target) {
      if (drag.target) fire('dragleave', drag.target, null);
      drag.op = 'none';
    } else {
      const t = drag.target;
      const [cancelled, effect] = fire('drop', t);
      if (cancelled) drag.op = OPS.includes(effect) ? effect : 'none';
      else if (isTextControl(t) && hasText()) insert(t);
      else drag.op = 'none';
    }
    return dragEnd();
  }
  function dragEnd() {
    if (drag.source) {
      fire('dragend', drag.source);
      if (drag.op === 'move' && drag.fromInput && N(802)) inputEvent(drag.source, 'deleteByDrag', null);
    }
    const op = drag.op;
    drag = null;
    return OPS.indexOf(op);
  }

  // The pointer left the window: leave the current target and offer the data to other
  // applications (op 803; DROPEFFECT bits: 1 copy, 2 move, 4 link).
  const bits = { none: 0, copy: 1, move: 2, link: 4, copyMove: 3, copyLink: 5, linkMove: 6, all: 7, uninitialized: 7 };
  function leaveWindow() {
    if (!drag.source) return 0;
    if (drag.target) fire('dragleave', drag.target, null);
    drag.target = null; drag.imm = undefined; drag.op = 'none';
    const str = (t) => { const r = drag.store.items.find((x) => x.kind === 'string' && x.type === t); return r ? r.data : ''; };
    const url = str('text/uri-list').split(/\r\n|\n|\r/).find((l) => l !== '' && l[0] !== '#') || '';
    N(803, str('text/plain'), url, bits[drag.store.allowed] || 0);
    return 1;
  }

  // Drop's default action on a text control: beforeinput, the text at the drop point, input.
  function insert(t) {
    const text = drag.store.items.find((r) => r.kind === 'string' && r.type === 'text/plain').data;
    const ev = new globalThis.InputEvent('beforeinput', { bubbles: true, cancelable: true, composed: true, inputType: 'insertFromDrop', data: text });
    ev.isTrusted = true;
    if (!t.dispatchEvent(ev) || !N(801, t.__sarko_id, drag.x, drag.y, text)) { drag.op = 'none'; return; }
    inputEvent(t, 'insertFromDrop', text);
  }
  function inputEvent(t, inputType, data) {
    if (Object.prototype.hasOwnProperty.call(t, '__v')) t.__v = undefined; // input.rs live value
    const ev = new globalThis.InputEvent('input', { bubbles: true, composed: true, inputType, data });
    ev.isTrusted = true;
    t.dispatchEvent(ev);
  }

  const staged = [];
  globalThis.__sarko_dnd_file = (i, buf) => { staged[i] = buf; return 0; };
  globalThis.__sarko_dnd = (code, json) => {
    const d = JSON.parse(json || '{}');
    if (code === 1) return start(d);
    if (code === 5) {
      const store = newStore('p', 'all');
      for (const f of d.files || []) store.items.push({ kind: 'file', type: f.type, name: f.name, mtime: f.mtime, file: null, removed: false });
      if (typeof d.text === 'string') store.items.push({ kind: 'string', type: 'text/plain', data: d.text, removed: false });
      drag = { source: null, store, op: 'none', target: null, imm: undefined, x: 0, y: 0, mods: {}, fromInput: false, kind: 'os' };
      staged.length = 0;
      return 0;
    }
    if (!drag) return -1;
    if (code === 2) { move(d); return OPS.indexOf(drag.op); }
    if (code === 3) {
      drag.x = d.x; drag.y = d.y;
      let i = 0;
      for (const r of drag.store.items) if (r.kind === 'file') { r.file = new File([staged[i] || new ArrayBuffer(0)], r.name, { type: r.type, lastModified: r.mtime }); i++; }
      staged.length = 0;
      return finish(true);
    }
    if (code === 4) return finish(false);
    if (code === 6) return leaveWindow();
    if (code === 7) { drag.op = OPS[d.op] || 'none'; return dragEnd(); }
    return -1;
  };

  Object.assign(globalThis, { DataTransfer, DataTransferItemList, DataTransferItem, DragEvent });
})(globalThis.__sarko_dnd_native);
delete globalThis.__sarko_dnd_native;
