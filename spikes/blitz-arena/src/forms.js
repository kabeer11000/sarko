// Forms, files and navigation (src/forms/): form submission and the submit event, implicit
// submission, validation, FormData, Blob / File / FileReader, <input type=file>, history
// (pushState / popstate / hashchange), location, window.open and target=_blank.
// Evaluated after platform.js and web.js as the body of function (N, OP): N = native
// dispatcher, OP = op table (src/forms/mod.rs). Rust events arrive through
// __sarko_forms(code, payload). Everything here lives in the tab's JS heap (arena).
'use strict';
const report = (e) => console.error(String(e) + (e && e.stack ? '\n' + e.stack : ''));
const Ev = globalThis.Event;
const mkEv = (name, extra) => {
  const C = class extends Ev {
    constructor(type, init) { super(type, init); for (const k of extra) this[k] = init && init[k] !== undefined ? init[k] : null; }
  };
  Object.defineProperty(C, 'name', { value: name });
  if (typeof globalThis[name] !== 'function') globalThis[name] = C;
  return globalThis[name];
};
const SubmitEvent = mkEv('SubmitEvent', ['submitter']);
const PopStateEvent = mkEv('PopStateEvent', ['state']);
const HashChangeEvent = mkEv('HashChangeEvent', ['oldURL', 'newURL']);
const ProgressEvent = mkEv('ProgressEvent', ['loaded', 'total']);
const fire = (t, type, init, C) => {
  const ev = new (C || Ev)(type, init || { bubbles: true });
  ev.isTrusted = true;
  return t.dispatchEvent(ev);
};
const def = (proto, name, get, set) => Object.defineProperty(proto, name, { get, set: set || undefined, configurable: true });
const attr = (el, k) => el.getAttribute(k);

// ---------------------------------------------------------------------------- binary data
const enc = new TextEncoder(), dec = new TextDecoder();
const latin1 = (b) => { let s = ''; for (let i = 0; i < b.length; i += 8192) s += String.fromCharCode.apply(null, b.subarray(i, i + 8192)); return s; };
const unlatin1 = (s) => { const b = new Uint8Array(s.length); for (let i = 0; i < s.length; i++) b[i] = s.charCodeAt(i) & 255; return b; };

class Blob {
  constructor(parts, opts) {
    const chunks = [];
    for (const p of parts || []) {
      if (p instanceof Blob) chunks.push(p._b);
      else if (p instanceof ArrayBuffer) chunks.push(new Uint8Array(p));
      else if (ArrayBuffer.isView(p)) chunks.push(new Uint8Array(p.buffer, p.byteOffset, p.byteLength));
      else chunks.push(enc.encode(String(p)));
    }
    let n = 0;
    for (const c of chunks) n += c.length;
    const b = new Uint8Array(n);
    let o = 0;
    for (const c of chunks) { b.set(c, o); o += c.length; }
    Object.defineProperty(this, '_b', { value: b });
    this.type = opts && opts.type ? String(opts.type).toLowerCase() : '';
  }
  get size() { return this._b.length; }
  // web.js / clone.js read Blob payloads as text through _t.
  get _t() { return dec.decode(this._b); }
  slice(start, end, type) {
    const n = this._b.length;
    const norm = (v, d) => (v === undefined ? d : v < 0 ? Math.max(n + v, 0) : Math.min(v, n));
    return new Blob([this._b.subarray(norm(start, 0), Math.max(norm(start, 0), norm(end, n)))], { type: type || '' });
  }
  text() { return Promise.resolve(dec.decode(this._b)); }
  arrayBuffer() { return Promise.resolve(this._b.slice().buffer); }
  bytes() { return Promise.resolve(this._b.slice()); }
  stream() {
    let done = false;
    const b = this._b;
    return { getReader: () => ({ read: () => Promise.resolve(done ? { done: true, value: undefined } : ((done = true), { done: false, value: b.slice() })), releaseLock() {}, cancel() { done = true; return Promise.resolve(); } }) };
  }
  get [Symbol.toStringTag]() { return 'Blob'; }
}
class File extends Blob {
  constructor(parts, name, opts) {
    super(parts, opts);
    this.name = String(name);
    this.lastModified = opts && opts.lastModified !== undefined ? Number(opts.lastModified) : Date.now();
    this.webkitRelativePath = '';
  }
  get [Symbol.toStringTag]() { return 'File'; }
}
class FileList {
  constructor(files) { this._f = files; files.forEach((f, i) => { this[i] = f; }); }
  get length() { return this._f.length; }
  item(i) { return this._f[i] || null; }
  [Symbol.iterator]() { return this._f[Symbol.iterator](); }
}

// Minimal event target with on<type> properties (FileReader).
class Emitter {
  constructor() { Object.defineProperty(this, '_l', { value: Object.create(null) }); }
  addEventListener(t, f) { if (f) (this._l[t] = this._l[t] || []).push(f); }
  removeEventListener(t, f) { const l = this._l[t]; if (l) this._l[t] = l.filter((x) => x !== f); }
  dispatchEvent(ev) {
    try { Object.defineProperty(ev, 'target', { value: this, configurable: true }); Object.defineProperty(ev, 'currentTarget', { value: this, configurable: true }); } catch (e) {}
    const call = (f) => { try { typeof f === 'function' ? f.call(this, ev) : f.handleEvent(ev); } catch (e) { report(e); } };
    if (typeof this['on' + ev.type] === 'function') call(this['on' + ev.type]);
    for (const f of (this._l[ev.type] || []).slice()) call(f);
    return !ev.defaultPrevented;
  }
}

class FileReader extends Emitter {
  constructor() { super(); this.readyState = 0; this.result = null; this.error = null; this._gen = 0; }
  _read(blob, how, label) {
    if (!(blob instanceof Blob)) throw new TypeError("FileReader: parameter 1 is not of type 'Blob'");
    const gen = ++this._gen;
    this.readyState = 1;
    this.result = null;
    const total = blob.size;
    setTimeout(() => {
      if (gen !== this._gen) return;
      const b = blob._b;
      this.dispatchEvent(new ProgressEvent('loadstart', { loaded: 0, total }));
      if (how === 'text') this.result = new TextDecoder(label).decode(b);
      else if (how === 'buffer') this.result = b.slice().buffer;
      else if (how === 'url') this.result = 'data:' + (blob.type || 'application/octet-stream') + ';base64,' + btoa(latin1(b));
      else this.result = latin1(b);
      this.readyState = 2;
      this.dispatchEvent(new ProgressEvent('progress', { loaded: total, total }));
      this.dispatchEvent(new ProgressEvent('load', { loaded: total, total }));
      this.dispatchEvent(new ProgressEvent('loadend', { loaded: total, total }));
    }, 0);
  }
  readAsText(b, label) { this._read(b, 'text', label); }
  readAsArrayBuffer(b) { this._read(b, 'buffer'); }
  readAsDataURL(b) { this._read(b, 'url'); }
  readAsBinaryString(b) { this._read(b, 'binary'); }
  abort() {
    if (this.readyState !== 1) return;
    this._gen++;
    this.readyState = 2;
    this.result = null;
    this.dispatchEvent(new ProgressEvent('abort', {}));
    this.dispatchEvent(new ProgressEvent('loadend', {}));
  }
}
FileReader.EMPTY = 0; FileReader.LOADING = 1; FileReader.DONE = 2;
Object.assign(globalThis, { Blob, File, FileList, FileReader });

// URLSearchParams: webstd/dom.js (the URL Standard one, shared with URL.searchParams).
const URLSearchParams = globalThis.URLSearchParams;

// ---------------------------------------------------------------------------- file inputs
const fileCache = new Map(); // input id -> FileList (rebuilt when the choice changes)
const pickers = new Map(); // input id -> element waiting for the dialog
function filesOf(el) {
  let fl = fileCache.get(el.__sarko_id);
  if (!fl) {
    const meta = JSON.parse(N(OP.files, el.__sarko_id));
    fl = new FileList(meta.map((m, i) => {
      // A File whose bytes are copied from the arena on first use.
      const f = Object.create(File.prototype);
      let bytes = null;
      Object.defineProperty(f, '_b', { get: () => bytes || (bytes = unlatin1(N(OP.fileBytes, el.__sarko_id, i))) });
      Object.defineProperty(f, 'size', { value: m.size });
      Object.assign(f, { name: m.name, type: m.type, lastModified: m.lastModified, webkitRelativePath: '' });
      return f;
    }));
    fileCache.set(el.__sarko_id, fl);
  }
  return fl;
}

// ---------------------------------------------------------------------------- FormData
function entryValue(v, filename) {
  if (v instanceof Blob) {
    if (v instanceof File && filename === undefined) return v;
    return new File([v], filename !== undefined ? String(filename) : v instanceof File ? v.name : 'blob', { type: v.type });
  }
  return String(v);
}
class FormData {
  constructor(form, submitter) {
    this._e = [];
    if (form === undefined || form === null) return;
    if (!(form instanceof globalThis.HTMLFormElement)) throw new TypeError("FormData: parameter 1 is not of type 'HTMLFormElement'");
    const els = form.elements;
    for (const [k, v] of JSON.parse(N(OP.entries, form.__sarko_id, submitter ? submitter.__sarko_id : -1))) {
      if (typeof v === 'string') this._e.push([k, v]);
      else if (v.empty) this._e.push([k, new File([], '', { type: 'application/octet-stream' })]);
      else { const input = els.find((e) => e.__sarko_id === v.node); this._e.push([k, input ? filesOf(input)[v.i] : new File([], '')]); }
    }
  }
  append(k, v, fn) { this._e.push([String(k), entryValue(v, fn)]); }
  set(k, v, fn) {
    k = String(k);
    const val = entryValue(v, fn);
    const i = this._e.findIndex((e) => e[0] === k);
    if (i < 0) { this._e.push([k, val]); return; }
    this._e[i][1] = val;
    this._e = this._e.filter((e, j) => j <= i || e[0] !== k);
  }
  get(k) { const e = this._e.find((x) => x[0] === String(k)); return e ? e[1] : null; }
  getAll(k) { return this._e.filter((x) => x[0] === String(k)).map((x) => x[1]); }
  has(k) { return this._e.some((x) => x[0] === String(k)); }
  delete(k) { this._e = this._e.filter((x) => x[0] !== String(k)); }
  forEach(fn, self) { this._e.forEach(([k, v]) => fn.call(self, v, k, this)); }
  [Symbol.iterator]() { return this._e.map((x) => x.slice())[Symbol.iterator](); }
  entries() { return this[Symbol.iterator](); }
  keys() { return this._e.map((x) => x[0])[Symbol.iterator](); }
  values() { return this._e.map((x) => x[1])[Symbol.iterator](); }
}
globalThis.FormData = FormData;

// Request bodies for fetch / XHR (platform.js): [text, 1 if binary string, content type].
globalThis.__sarko_body = (body) => {
  if (body === undefined || body === null) return ['', 0, ''];
  if (typeof body === 'string') return [body, 0, 'text/plain;charset=UTF-8'];
  if (body instanceof URLSearchParams) return [body.toString(), 0, 'application/x-www-form-urlencoded;charset=UTF-8'];
  if (body instanceof FormData) {
    const parts = body._e.map(([k, v]) => [k, typeof v === 'string' ? v : { name: v.name, type: v.type, data: latin1(v._b) }]);
    const out = N(OP.encode, JSON.stringify(parts), 'multipart/form-data');
    const i = out.indexOf('\n');
    return [out.slice(i + 1), 1, out.slice(0, i)];
  }
  if (body instanceof Blob) return [latin1(body._b), 1, body.type];
  if (body instanceof ArrayBuffer) return [latin1(new Uint8Array(body)), 1, ''];
  if (ArrayBuffer.isView(body)) return [latin1(new Uint8Array(body.buffer, body.byteOffset, body.byteLength)), 1, ''];
  return [String(body), 0, 'text/plain;charset=UTF-8'];
};

// ---------------------------------------------------------------------------- controls
const Form = globalThis.HTMLFormElement, Input = globalThis.HTMLInputElement, Button = globalThis.HTMLButtonElement;
const Select = globalThis.HTMLSelectElement, Option = globalThis.HTMLOptionElement, TextArea = globalThis.HTMLTextAreaElement;
const Fieldset = globalThis.HTMLFieldSetElement;
const INPUT_TYPES = ['hidden', 'text', 'search', 'tel', 'url', 'email', 'password', 'date', 'month', 'week', 'time', 'datetime-local', 'number', 'range', 'color', 'checkbox', 'radio', 'file', 'submit', 'image', 'reset', 'button'];
const TEXTY = ['text', 'search', 'url', 'tel', 'email', 'password', 'date', 'month', 'week', 'time', 'datetime-local', 'number'];
const typeOf = (el) => {
  const t = (attr(el, 'type') || '').trim().toLowerCase();
  // https://html.spec.whatwg.org/#attr-button-type: the Auto state is a submit button unless
  // command/commandfor is present (then "button").
  if (el.localName === 'button') return t === 'reset' || t === 'button' || t === 'submit' ? t : el.hasAttribute('command') || el.hasAttribute('commandfor') ? 'button' : 'submit';
  if (el.localName === 'input') return INPUT_TYPES.includes(t) ? t : 'text';
  return el.localName === 'select' ? (el.hasAttribute('multiple') ? 'select-multiple' : 'select-one') : el.localName;
};
const isSubmitter = (el) => (el.localName === 'button' && typeOf(el) === 'submit') || (el.localName === 'input' && (typeOf(el) === 'submit' || typeOf(el) === 'image'));
const isDisabled = (el) => { for (let e = el; e && e.nodeType === 1; e = e.parentNode) if (e.hasAttribute('disabled') && (e === el || e.localName === 'fieldset')) return true; return false; };
function formOf(el) {
  const id = attr(el, 'form');
  if (id !== null) { const f = document.getElementById(id); return f && f.localName === 'form' ? f : null; }
  for (let e = el.parentNode; e && e.nodeType === 1; e = e.parentNode) if (e.localName === 'form') return e;
  return null;
}
const LISTED = 'input,button,select,textarea,fieldset,output,object';

for (const P of [Input, Button, Select, TextArea, Fieldset, globalThis.HTMLObjectElement].filter(Boolean).map((C) => C.prototype)) {
  def(P, 'form', function () { return formOf(this); });
  def(P, 'name', function () { return attr(this, 'name') || ''; }, function (v) { this.setAttribute('name', v); });
  def(P, 'type', function () { return typeOf(this); }, function (v) { this.setAttribute('type', v); });
  def(P, 'disabled', function () { return this.hasAttribute('disabled'); }, function (v) { this.toggleAttribute('disabled', !!v); });
  def(P, 'willValidate', function () { return willValidate(this); });
  def(P, 'validity', function () { return validity(this); });
  def(P, 'validationMessage', function () { return message(this, validity(this)); });
  P.checkValidity = function () { return check(this, false); };
  P.reportValidity = function () { return check(this, true); };
  P.setCustomValidity = function (m) { this.__custom = String(m); };
}
for (const P of [Input.prototype, TextArea.prototype]) {
  // The HTML value model (value modes, dirty value flag, sanitization; src/html/forms.rs ops
  // 1182/1183) over the control's Blitz editor (forms/textsel.rs); filename mode stays here.
  def(P, 'value', function () {
    const v = N(1182, this.__sarko_id);
    if (v !== null) return v;
    const f = filesOf(this);
    return f.length ? 'C:\\fakepath\\' + f[0].name : '';
  }, function (v) {
    v = v === null ? '' : String(v);
    if (N(1183, this.__sarko_id, v)) return;
    if (v !== '') throw new DOMException('This input element accepts a filename, which may only be programmatically set to the empty string.', 'InvalidStateError');
    N(OP.clearFiles, this.__sarko_id);
    fileCache.delete(this.__sarko_id);
  });
  def(P, 'defaultValue', function () { return this.localName === 'textarea' ? this.textContent : attr(this, 'value') || ''; }, function (v) { if (this.localName === 'textarea') this.textContent = v; else this.setAttribute('value', v); });
  for (const k of ['placeholder', 'pattern', 'min', 'max', 'step', 'accept', 'autocomplete', 'inputMode', 'dirName']) {
    def(P, k, function () { return attr(this, k.toLowerCase()) || ''; }, function (v) { this.setAttribute(k.toLowerCase(), v); });
  }
  for (const k of ['required', 'readOnly', 'multiple', 'autofocus', 'formNoValidate']) {
    def(P, k, function () { return this.hasAttribute(k.toLowerCase()); }, function (v) { this.toggleAttribute(k.toLowerCase(), !!v); });
  }
  for (const k of ['maxLength', 'minLength', 'size', 'rows', 'cols']) {
    def(P, k, function () { const v = parseInt(attr(this, k.toLowerCase()), 10); return isNaN(v) ? (k.endsWith('Length') ? -1 : 0) : v; }, function (v) { this.setAttribute(k.toLowerCase(), String(v)); });
  }
  // Text control selection (forms/textsel.rs): the editor holds value and selection.
  P.select = function () { if (selApplies(this)) setSel(this, 0, 0xFFFFFFFF, false); };
  P.setSelectionRange = function (start, end, dir) {
    if (arguments.length < 2) throw new TypeError("setSelectionRange: 2 arguments required, but only " + arguments.length + " present");
    if (!selApplies(this)) throw notApplicable(this);
    setSel(this, u32(start), u32(end), dir === 'backward');
  };
  P.setRangeText = function (repl, start, end, mode) {
    const n = arguments.length;
    if (n === 0 || n === 2) throw new TypeError('setRangeText: invalid number of arguments (' + n + ')');
    if (!selApplies(this)) throw notApplicable(this);
    repl = String(repl);
    let a = -1, b = -1, m = 0;
    if (n > 1) {
      a = u32(start); b = u32(end);
      m = mode === undefined ? 0 : MODES.indexOf(String(mode));
      if (m < 0) throw new TypeError("setRangeText: '" + mode + "' is not a valid value for enumeration SelectionMode");
      if (a > b) throw new DOMException('The start offset is after the end offset', 'IndexSizeError');
    }
    if (N(OP.rangeText, this.__sarko_id, repl, a, b, m)) selChanged(this);
  };
  def(P, 'selectionStart', function () { return selApplies(this) ? selOf(this)[0] : null; }, function (v) {
    if (!selApplies(this)) throw notApplicable(this);
    const s = selOf(this);
    v = u32(v);
    setSel(this, v, Math.max(s[1], v), s[2]);
  });
  def(P, 'selectionEnd', function () { return selApplies(this) ? selOf(this)[1] : null; }, function (v) {
    if (!selApplies(this)) throw notApplicable(this);
    const s = selOf(this);
    setSel(this, s[0], u32(v), s[2]);
  });
  def(P, 'selectionDirection', function () { return selApplies(this) ? (selOf(this)[2] ? 'backward' : 'forward') : null; }, function (v) {
    if (!selApplies(this)) throw notApplicable(this);
    const s = selOf(this);
    setSel(this, s[0], s[1], String(v) === 'backward');
  });
  def(P, 'labels', function () { const id = this.id; return document.querySelectorAll('label').filter((l) => (id && attr(l, 'for') === id) || l.contains(this)); });
}
// The selection API applies to textarea and these input types.
const SEL_TYPES = ['text', 'search', 'url', 'tel', 'password'];
const MODES = ['preserve', 'select', 'start', 'end'];
function selApplies(el) { return el.localName === 'textarea' || SEL_TYPES.includes(typeOf(el)); }
function notApplicable(el) { return new DOMException("The input element's type ('" + typeOf(el) + "') does not support selection", 'InvalidStateError'); }
// WebIDL unsigned long (null -> 0).
function u32(v) { return Number(v) >>> 0; }
// [start, end, backward] in UTF-16 units.
function selOf(el) { return N(OP.selection, el.__sarko_id) || [0, 0, 0]; }
function setSel(el, a, b, back) { if (N(OP.setSelection, el.__sarko_id, a, b, back ? 1 : 0)) selChanged(el); }
// A selection change queues `select` and schedules one coalesced `selectionchange` at the
// element (HTML "set the selection range", "schedule a selectionchange event").
// `select` = false for changes that are not a selection (edits, caret moves).
const selScheduled = new WeakSet();
const lastSel = new WeakMap(); // element -> its selection as last reported
function selChanged(el, select = true) {
  lastSel.set(el, String(selOf(el)));
  if (select) setTimeout(() => fire(el, 'select', { bubbles: true }), 0);
  if (selScheduled.has(el)) return;
  selScheduled.add(el);
  setTimeout(() => { selScheduled.delete(el); fire(el, 'selectionchange', { bubbles: true }); }, 0);
}
// The user's changes (Blitz's editor: clicks, drags, caret keys, typing, IME), seen after the
// event that made them: selectionchange, plus select for a new non-empty selection.
function userSel(ev) {
  const t = ev.target;
  if (!t || (t.localName !== 'input' && t.localName !== 'textarea') || !selApplies(t)) return;
  const s = selOf(t), k = String(s), was = lastSel.get(t);
  lastSel.set(t, k);
  if (ev.type !== 'focus' && was !== undefined && was !== k) selChanged(t, s[0] !== s[1]);
}
for (const type of ['focus', 'keyup', 'mouseup', 'input']) window.addEventListener(type, userSel, true);

// execCommand in a focused text control (webstd/selection.js asks here first): the editing
// commands act on the control's editor (forms/textsel.rs, one undo step each), formatting
// commands are disabled. undefined: not a text control command (styleWithCSS and the other
// document settings keep the document path).
const TC_TYPES = SEL_TYPES.concat(['email', 'number']);
const TC_DOC = ['stylewithcss', 'usecss', 'defaultparagraphseparator', 'contentreadonly'];
const TC_INPUT = { delete: 'deleteContentBackward', forwarddelete: 'deleteContentForward', inserttext: 'insertText', inserthtml: 'insertText', insertlinebreak: 'insertLineBreak', insertparagraph: 'insertParagraph', undo: 'historyUndo', redo: 'historyRedo' };
// A control that stopped being rendered (display:none on it or an ancestor) has no editor to
// act on, as in browsers, which blur it.
function tcActive() {
  const a = document.activeElement;
  return a && (a.localName === 'textarea' || (a.localName === 'input' && TC_TYPES.includes(typeOf(a)))) && rendered(a) ? a : null;
}
function rendered(el) {
  const r = el.getBoundingClientRect();
  return r.width > 0 || r.height > 0;
}
function tcEnabled(el, c) {
  if (TC_DOC.includes(c)) return undefined;
  const editable = !el.readOnly && !isDisabled(el);
  const s = selOf(el);
  switch (c) {
    case 'copy': return s[0] !== s[1];
    case 'cut': return editable && s[0] !== s[1];
    case 'selectall': return true;
    case 'paste': case 'delete': case 'forwarddelete': case 'inserttext': case 'inserthtml': return editable;
    case 'insertlinebreak': case 'insertparagraph': return editable && el.localName === 'textarea';
    case 'undo': case 'redo': return editable && N(OP.tcCan, el.__sarko_id, c === 'redo' ? 1 : 0);
    default: return false;
  }
}
// One edit: input (no beforeinput, as for every execCommand) when the value changed.
function tcEdit(el, cmd, text, inputType, data) {
  const r = N(OP.tcEdit, el.__sarko_id, cmd, text);
  if (!r) return true;
  if (r[0]) selChanged(el, false);
  fire(el, 'input', { bubbles: true, composed: true, inputType, data, dataTransfer: null }, globalThis.InputEvent);
  return true;
}
// copy / cut / paste: the clipboard event at the control, then its default action
// (https://w3c.github.io/clipboard-apis/#clipboard-actions; ops 896/897 as in selection.js).
function tcClip(el, c) {
  const s = selOf(el);
  const dt = new globalThis.DataTransfer();
  if (c === 'paste') {
    const t = N(896, 1, location.origin);
    if (typeof t !== 'string') return false;
    dt.setData('text/plain', t);
  }
  if (!fire(el, c, { bubbles: true, cancelable: true, composed: true, clipboardData: dt }, globalThis.ClipboardEvent)) {
    if (c !== 'paste' && dt.types.length) N(897, 1, location.origin, dt.getData('text/plain'));
    return true;
  }
  if (c === 'paste') return tcEdit(el, 'insert', dt.getData('text/plain'), 'insertFromPaste', dt.getData('text/plain'));
  N(897, 1, location.origin, el.value.slice(s[0], s[1]));
  return c === 'cut' ? tcEdit(el, 'delete', '', 'deleteByCut', null) : true;
}
function tcExec(el, c, v) {
  const on = tcEnabled(el, c);
  if (on !== true) return on;
  if (c === 'selectall') { setSel(el, 0, 0xFFFFFFFF, false); return true; }
  if (c === 'copy' || c === 'cut' || c === 'paste') return tcClip(el, c);
  let text = '';
  if (c === 'inserttext') text = String(v);
  else if (c === 'inserthtml') { const t = document.createElement('template'); t.innerHTML = String(v); text = t.content.textContent; }
  else if (c === 'insertlinebreak' || c === 'insertparagraph') text = '\n';
  const cmd = c === 'delete' || c === 'forwarddelete' || c === 'undo' || c === 'redo' ? c : 'insert';
  return tcEdit(el, cmd, text, TC_INPUT[c], c === 'inserttext' || c === 'inserthtml' ? text : null);
}
globalThis.__sarko_textctl = { active: tcActive, exec: tcExec, enabled: tcEnabled };
// Checkedness with the dirty checkedness flag (src/html/forms.rs op 1189); the content
// attribute stays the default. A radio group's other members are unchecked without
// touching their dirty flag.
const checkedOf = (el) => !!N(OP.checked, el.__sarko_id);
const radioGroup = (el) => { const f = el.form; return el.name ? document.querySelectorAll('input[type=radio]').filter((o) => o !== el && o.name === el.name && o.form === f) : []; };
function setCheckedness(el, v) {
  if (v && typeOf(el) === 'radio') for (const o of radioGroup(el)) N(1189, o.__sarko_id, 0, 0);
  N(1189, el.__sarko_id, v ? 1 : 0, 1);
}
def(Input.prototype, 'checked', function () { return checkedOf(this); }, function (v) { setCheckedness(this, !!v); });
// click() on a checkbox or radio (HTML legacy-pre-activation behavior): the checkedness flips
// before the click is dispatched and is restored if it was cancelled, then input and change
// fire. The plain click() only dispatched the event, so scripted clicks never toggled.
// Checkedness changes here, not through the checked setter: React's value tracker wraps that
// setter and must see the change as the user's.
const plainClick = Input.prototype.click;
Input.prototype.click = function click() {
  const t = typeOf(this);
  if (t !== 'checkbox' && t !== 'radio') return plainClick.call(this);
  if (isDisabled(this)) return;
  const was = checkedOf(this);
  const prev = t === 'radio' ? radioGroup(this).find(checkedOf) || null : null;
  setCheckedness(this, t === 'checkbox' ? !was : true);
  const C = globalThis.PointerEvent || globalThis.MouseEvent || Ev;
  const ok = this.dispatchEvent(new C('click', { bubbles: true, cancelable: true, composed: true, view: globalThis, detail: 1 }));
  if (!ok) {
    // Legacy-canceled-activation behavior.
    if (t === 'checkbox') setCheckedness(this, was);
    else if (!was) { if (prev) setCheckedness(prev, true); else setCheckedness(this, false); }
    return;
  }
  if (this.isConnected && (t === 'checkbox' || !was)) { fire(this, 'input', { bubbles: true, composed: true }); fire(this, 'change', { bubbles: true }); }
};
def(Input.prototype, 'defaultChecked', function () { return this.hasAttribute('checked'); }, function (v) { this.toggleAttribute('checked', !!v); });
def(Input.prototype, 'indeterminate', function () { return !!this.__ind; }, function (v) { this.__ind = !!v; });
def(Input.prototype, 'files', function () { return typeOf(this) === 'file' ? filesOf(this) : null; }, function () {});
// stepUp / stepDown (src/html/forms.rs op 1194).
Input.prototype.stepUp = function stepUp(n) { asError(N(1194, this.__sarko_id, n === undefined ? 1 : Number(n) | 0, 0)); };
Input.prototype.stepDown = function stepDown(n) { asError(N(1194, this.__sarko_id, n === undefined ? 1 : Number(n) | 0, 1)); };

// <meter> (https://html.spec.whatwg.org/#the-meter-element): the boundaries and actual value.
const Meter = globalThis.HTMLMeterElement;
if (Meter) {
  const fl = (el, a) => { const v = attr(el, a); if (v === null) return null; const m = /^[\t\n\f\r ]*(-?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?)/.exec(v); const x = m ? Number(m[1]) : NaN; return Number.isFinite(x) ? x : null; };
  const bounds = (el) => {
    const min = fl(el, 'min') ?? 0;
    const max = Math.max(fl(el, 'max') ?? 1, min);
    const value = Math.min(Math.max(fl(el, 'value') ?? 0, min), max);
    const low = Math.min(Math.max(fl(el, 'low') ?? min, min), max);
    const high = Math.max(Math.min(fl(el, 'high') ?? max, max), low);
    const optimum = Math.min(Math.max(fl(el, 'optimum') ?? (min + max) / 2, min), max);
    return { min, max, value, low, high, optimum };
  };
  for (const k of ['value', 'min', 'max', 'low', 'high', 'optimum']) {
    def(Meter.prototype, k, function () { return bounds(this)[k]; }, function (v) {
      v = Number(v);
      if (!Number.isFinite(v)) throw new TypeError("Failed to set the '" + k + "' property on 'HTMLMeterElement': The provided double value is non-finite.");
      this.setAttribute(k, String(v));
    });
  }
}

// valueAsNumber / valueAsDate (src/html/forms.rs ops 1190-1192).
const asError = (r) => {
  if (r === 'InvalidStateError') throw new DOMException('This input element does not support this value.', 'InvalidStateError');
  if (r === 'TypeError') throw new TypeError('The value provided is not finite.');
};
def(Input.prototype, 'valueAsNumber', function () { return N(1190, this.__sarko_id); }, function (v) { asError(N(1191, this.__sarko_id, Number(v), 0)); });
def(Input.prototype, 'valueAsDate', function () { const ms = N(1192, this.__sarko_id); return Number.isNaN(ms) ? null : new Date(ms); }, function (v) {
  if (v !== null && !(v instanceof Date)) throw new TypeError('Failed to set valueAsDate: the provided value is not of type Date.');
  asError(N(1191, this.__sarko_id, v === null ? NaN : v.getTime(), 1));
});
for (const k of ['formAction', 'formMethod', 'formEnctype', 'formTarget']) {
  for (const P of [Input.prototype, Button.prototype]) def(P, k, function () { return attr(this, k.toLowerCase()) || ''; }, function (v) { this.setAttribute(k.toLowerCase(), v); });
}
def(Button.prototype, 'value', function () { return attr(this, 'value') || ''; }, function (v) { this.setAttribute('value', v); });
def(TextArea.prototype, 'textLength', function () { return this.value.length; });

// <select> / <option>: selectedness lives in `selected` attributes (Blitz has no select state).
const optionsOf = (s) => s.querySelectorAll('option');
def(Select.prototype, 'options', function () { const o = optionsOf(this); o.item = (i) => o[i] || null; o.namedItem = (n) => o.find((x) => x.id === n || x.getAttribute('name') === n) || null; o.add = (opt, before) => this.add(opt, before); o.remove = (i) => this.remove(i); return o; });
def(Select.prototype, 'length', function () { return optionsOf(this).length; });
def(Select.prototype, 'selectedOptions', function () { const ids = N(OP.selected, this.__sarko_id); return optionsOf(this).filter((o) => ids.includes(o.__sarko_id)); });
def(Select.prototype, 'selectedIndex', function () {
  const ids = N(OP.selected, this.__sarko_id);
  return optionsOf(this).findIndex((o) => ids.includes(o.__sarko_id));
}, function (i) { optionsOf(this).forEach((o, j) => o.toggleAttribute('selected', j === Number(i))); });
def(Select.prototype, 'value', function () { const s = this.selectedOptions[0]; return s ? s.value : ''; }, function (v) {
  v = String(v);
  let hit = false;
  for (const o of optionsOf(this)) { const on = !hit && o.value === v; o.toggleAttribute('selected', on); hit = hit || on; }
});
def(Select.prototype, 'multiple', function () { return this.hasAttribute('multiple'); }, function (v) { this.toggleAttribute('multiple', !!v); });
def(Select.prototype, 'required', function () { return this.hasAttribute('required'); }, function (v) { this.toggleAttribute('required', !!v); });
Select.prototype.add = function (opt, before) { const b = typeof before === 'number' ? optionsOf(this)[before] : before; if (b) b.parentNode.insertBefore(opt, b); else this.appendChild(opt); };
Select.prototype.remove = function (i) { if (i === undefined) { Element.prototype.remove.call(this); return; } const o = optionsOf(this)[i]; if (o) o.remove(); };
Select.prototype.item = function (i) { return optionsOf(this)[i] || null; };
def(Option.prototype, 'value', function () { const v = attr(this, 'value'); return v !== null ? v : this.text; }, function (v) { this.setAttribute('value', v); });
def(Option.prototype, 'text', function () { return this.textContent.replace(/\s+/g, ' ').trim(); }, function (v) { this.textContent = v; });
def(Option.prototype, 'label', function () { return attr(this, 'label') || this.text; });
def(Option.prototype, 'selected', function () {
  const s = this.closest('select');
  return s ? N(OP.selected, s.__sarko_id).includes(this.__sarko_id) : this.hasAttribute('selected');
}, function (v) {
  const s = this.closest('select');
  if (v && s && !s.multiple) for (const o of optionsOf(s)) if (o !== this) o.toggleAttribute('selected', false);
  this.toggleAttribute('selected', !!v);
});
def(Option.prototype, 'defaultSelected', function () { return this.hasAttribute('selected'); }, function (v) { this.toggleAttribute('selected', !!v); });
def(Option.prototype, 'index', function () { const s = this.closest('select'); return s ? optionsOf(s).indexOf(this) : 0; });
def(Option.prototype, 'disabled', function () { return this.hasAttribute('disabled'); }, function (v) { this.toggleAttribute('disabled', !!v); });

// ---------------------------------------------------------------------------- validation
function willValidate(el) {
  if (!['input', 'select', 'textarea'].includes(el.localName) || isDisabled(el)) return false;
  if (el.localName === 'input' && (['hidden', 'reset', 'button', 'submit', 'image'].includes(typeOf(el)) || el.hasAttribute('readonly'))) return false;
  for (let e = el.parentNode; e && e.nodeType === 1; e = e.parentNode) if (e.localName === 'datalist') return false;
  return true;
}
const EMAIL = /^[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*$/;
function validity(el) {
  const v = { valueMissing: false, typeMismatch: false, patternMismatch: false, tooLong: false, tooShort: false, rangeUnderflow: false, rangeOverflow: false, stepMismatch: false, badInput: false, customError: !!el.__custom, valid: true };
  if (willValidate(el)) {
    const t = typeOf(el);
    const val = el.value;
    const req = el.hasAttribute('required');
    if (t === 'checkbox') v.valueMissing = req && !el.checked;
    else if (t === 'radio') {
      const f = el.form;
      const group = el.name ? document.querySelectorAll('input[type=radio]').filter((o) => o.name === el.name && o.form === f) : [el];
      v.valueMissing = group.some((o) => o.hasAttribute('required')) && !group.some((o) => o.checked);
    } else if (t === 'file') v.valueMissing = req && el.files.length === 0;
    else if (el.localName === 'select') {
      const sel = el.selectedOptions;
      v.valueMissing = req && (sel.length === 0 || (!el.multiple && sel[0].value === '' && sel[0].index === 0));
    } else {
      v.valueMissing = req && val === '';
      if (t === 'number' && val === '' && N(1184, el.__sarko_id)) v.badInput = true; // src/html/forms.rs
      if (val !== '') {
        if (t === 'email') v.typeMismatch = !(el.multiple ? val.split(',').map((s) => s.trim()) : [val]).every((s) => EMAIL.test(s));
        if (t === 'url') { try { new URL(val); v.typeMismatch = !/^[a-z][a-z0-9+.-]*:/i.test(val); } catch (e) { v.typeMismatch = true; } }
        if (t === 'number' || t === 'range') {
          const n = Number(val);
          if (val.trim() === '' || isNaN(n)) v.badInput = true;
          else {
            const min = parseFloat(attr(el, 'min')), max = parseFloat(attr(el, 'max'));
            v.rangeUnderflow = !isNaN(min) && n < min;
            v.rangeOverflow = !isNaN(max) && n > max;
            const stepA = (attr(el, 'step') || '').toLowerCase();
            const step = stepA === 'any' ? NaN : parseFloat(stepA) || 1;
            if (!isNaN(step) && step > 0) { const q = (n - (isNaN(min) ? 0 : min)) / step; v.stepMismatch = Math.abs(q - Math.round(q)) > 1e-7; }
          }
        }
        const pat = attr(el, 'pattern');
        if (pat !== null && el.localName === 'input') { try { v.patternMismatch = !new RegExp('^(?:' + pat + ')$', 'u').test(val); } catch (e) {} }
        // https://html.spec.whatwg.org/#setting-minimum-input-length-requirements: only a
        // value the user edited (op 1193) suffers from being too long / too short.
        const maxL = parseInt(attr(el, 'maxlength'), 10), minL = parseInt(attr(el, 'minlength'), 10);
        // Only for a value the user last edited (HTML constraint validation), not script's.
        const edited = (!isNaN(maxL) || !isNaN(minL)) && N(OP.userEdited, el.__sarko_id);
        v.tooLong = edited && !isNaN(maxL) && val.length > maxL;
        v.tooShort = edited && !isNaN(minL) && val.length < minL && val.length > 0;
      }
    }
    v.valid = !Object.keys(v).some((k) => k !== 'valid' && v[k]);
  }
  return v;
}
function message(el, v) {
  if (v.valid) return '';
  if (v.customError) return el.__custom;
  if (v.valueMissing) return typeOf(el) === 'checkbox' ? 'Please check this box if you want to proceed.' : typeOf(el) === 'radio' ? 'Please select one of these options.' : el.localName === 'select' ? 'Please select an item in the list.' : 'Please fill out this field.';
  if (v.typeMismatch) return typeOf(el) === 'email' ? "Please include an '@' in the email address." : 'Please enter a URL.';
  if (v.badInput) return 'Please enter a number.';
  if (v.patternMismatch) return 'Please match the requested format.';
  if (v.rangeUnderflow) return 'Value must be greater than or equal to ' + attr(el, 'min') + '.';
  if (v.rangeOverflow) return 'Value must be less than or equal to ' + attr(el, 'max') + '.';
  if (v.stepMismatch) return 'Please enter a valid value.';
  if (v.tooLong) return 'Please shorten this text.';
  return 'Please lengthen this text.';
}
// Fire `invalid` at each invalid control; report: focus the first and log its message.
function check(el, report) {
  const list = el.localName === 'form' || el.localName === 'fieldset' ? el.elements : [el];
  const bad = list.filter((c) => willValidate(c) && !validity(c).valid);
  let first = null;
  for (const c of bad) if (fire(c, 'invalid', { bubbles: false, cancelable: true }) && !first) first = c;
  if (report && first) {
    console.warn('[form validation] ' + (first.name || first.id || first.localName) + ': ' + message(first, validity(first)));
    if (typeof first.focus === 'function') first.focus();
  }
  return bad.length === 0;
}

// ---------------------------------------------------------------------------- forms
def(Form.prototype, 'elements', function () {
  const els = document.querySelectorAll(LISTED).filter((e) => e.form === this);
  for (const e of els) { const n = attr(e, 'name') || attr(e, 'id'); if (n && !(n in els)) els[n] = e; }
  els.namedItem = (n) => els[n] || null;
  els.item = (i) => els[i] || null;
  return els;
});
def(Form.prototype, 'length', function () { return this.elements.length; });
def(Form.prototype, 'action', function () { const a = attr(this, 'action'); return a ? new URL(a, document.baseURI).href : location.href; }, function (v) { this.setAttribute('action', v); });
def(Form.prototype, 'method', function () { const m = (attr(this, 'method') || '').toLowerCase(); return m === 'post' || m === 'dialog' ? m : 'get'; }, function (v) { this.setAttribute('method', v); });
for (const k of ['enctype', 'encoding']) def(Form.prototype, k, function () { const e = (attr(this, 'enctype') || '').toLowerCase(); return e === 'multipart/form-data' || e === 'text/plain' ? e : 'application/x-www-form-urlencoded'; }, function (v) { this.setAttribute('enctype', v); });
for (const k of ['target', 'name', 'acceptCharset', 'autocomplete']) def(Form.prototype, k, function () { return attr(this, k === 'acceptCharset' ? 'accept-charset' : k) || ''; }, function (v) { this.setAttribute(k === 'acceptCharset' ? 'accept-charset' : k, v); });
def(Form.prototype, 'noValidate', function () { return this.hasAttribute('novalidate'); }, function (v) { this.toggleAttribute('novalidate', !!v); });
Form.prototype.checkValidity = function () { return check(this, false); };
Form.prototype.reportValidity = function () { return check(this, true); };
// form.submit(): no submit event, no validation.
Form.prototype.submit = function () { N(OP.submit, this.__sarko_id, -1); };
Form.prototype.requestSubmit = function (submitter) {
  if (submitter != null && (!isSubmitter(submitter) || submitter.form !== this)) throw new (globalThis.DOMException || Error)('The specified element is not a submit button of this form', 'NotFoundError');
  submitForm(this, submitter || null);
};
Form.prototype.reset = function () {
  if (!fire(this, 'reset', { bubbles: true, cancelable: true })) return;
  // https://html.spec.whatwg.org/#concept-form-reset-control (src/html/forms.rs op 1188).
  for (const c of this.elements) {
    if (c.localName === 'input' && typeOf(c) === 'file') c.value = '';
    else if (c.localName === 'input' || c.localName === 'textarea') N(1188, c.__sarko_id);
  }
};
def(Fieldset.prototype, 'elements', function () { return this.querySelectorAll(LISTED); });
try { Object.defineProperty(document, 'forms', { get: () => { const f = document.querySelectorAll('form'); for (const x of f) { const n = attr(x, 'name') || attr(x, 'id'); if (n && !(n in f)) f[n] = x; } return f; }, configurable: true }); } catch (e) {}

// The HTML form submission algorithm up to the request: validation, `submit` event, then the
// engine builds the entry list and navigates (op submit).
function submitForm(form, submitter) {
  if (form.__submitting) return;
  const noValidate = form.hasAttribute('novalidate') || (submitter && submitter.hasAttribute('formnovalidate'));
  if (!noValidate && !check(form, true)) return;
  form.__submitting = true;
  let go;
  try { go = fire(form, 'submit', { bubbles: true, cancelable: true, submitter }, SubmitEvent); } finally { form.__submitting = false; }
  if (go) N(OP.submit, form.__sarko_id, submitter ? submitter.__sarko_id : -1);
}

// ---------------------------------------------------------------------------- default actions
// Window listeners that run after the page's own (re-appended whenever the page adds one):
// if nothing prevented the event, they perform the browser's default action and prevent
// Blitz's (which knows no submit event, history or targets).
function onClick(ev) {
  if (ev.defaultPrevented || (ev.button && ev.button !== 0)) return;
  // closest(): Blitz renders parts of some controls (file inputs) as child elements.
  const t = ev.__origin || ev.target; // shadow-dom: the un-retargeted target
  let el = t && t.nodeType === 1 && typeof t.closest === 'function' ? t.closest('a,area,button,input') : null;
  if (!el) return;
  const outer = el.parentNode && el.parentNode.nodeType === 1 ? el.parentNode.closest('input') : null;
  if (outer) el = outer;
  if (el.localName === 'a' || el.localName === 'area') return anchor(el, ev);
  return control(el, ev);
}
function control(el, ev) {
  if (isDisabled(el)) return;
  const t = typeOf(el);
  if (el.localName === 'input' && t === 'file') {
    ev.preventDefault();
    pickers.set(el.__sarko_id, el);
    N(OP.pickFiles, el.__sarko_id, el.hasAttribute('multiple') ? 1 : 0);
    return;
  }
  const form = el.form;
  if (form) {
    if (isSubmitter(el)) { ev.preventDefault(); submitForm(form, el); return; }
    if (t === 'reset') { ev.preventDefault(); form.reset(); return; }
    // A <button> in the Auto type state does nothing more when it has a form owner.
    if (el.localName === 'button' && !['submit', 'reset', 'button'].includes((attr(el, 'type') || '').trim().toLowerCase())) return;
  }
  // wpt-html (src/html/popover.js): commandfor / popovertarget.
  if (htmlActivation && (el.localName === 'button' || ['submit', 'reset', 'button', 'image'].includes(t))) htmlActivation.activate(el, ev);
}
const htmlActivation = globalThis.__sarko_html;
delete globalThis.__sarko_html;
if (htmlActivation) htmlActivation.init({ isDisabled, isSubmitter, formOf });

// https://html.spec.whatwg.org/#dom-input-showpicker (input and select).
// ponytail: no picker UI is shown (the file chooser opens on click, as before).
const READONLY_APPLIES = ['text', 'search', 'url', 'tel', 'email', 'password', 'date', 'month', 'week', 'time', 'datetime-local', 'number'];
for (const P of [Input.prototype, Select.prototype]) {
  P.showPicker = function showPicker() {
    const readonly = this.localName === 'input' && READONLY_APPLIES.includes(typeOf(this)) && this.hasAttribute('readonly');
    if (isDisabled(this) || readonly) throw new DOMException('The element is not mutable.', 'InvalidStateError');
    if (!htmlActivation || !htmlActivation.isActive()) throw new DOMException('showPicker() requires a user gesture.', 'NotAllowedError');
    htmlActivation.consumeActivation();
  };
}
function baseTarget() { const b = document.querySelector('base[target]'); return b ? attr(b, 'target') : ''; }
function anchor(a, ev) {
  const href = attr(a, 'href');
  if (href === null || ev.ctrlKey || ev.metaKey || ev.shiftKey) return;
  const h = href.trim();
  if (/^javascript:/i.test(h)) {
    ev.preventDefault();
    try { (0, eval)(decodeURIComponent(h.slice(11))); } catch (e) { report(e); }
    return;
  }
  let url;
  try { url = new URL(h, location.href).href; } catch (e) { return; }
  if (a.hasAttribute('download')) { ev.preventDefault(); N(OP.download, url, 0, ''); return; }
  const target = (attr(a, 'target') || baseTarget()).trim().toLowerCase();
  if (target && !['_self', '_top', '_parent'].includes(target)) {
    ev.preventDefault();
    const rel = (attr(a, 'rel') || '').toLowerCase();
    window.open(url, target, /noopener|noreferrer/.test(rel) ? 'noopener' : ''); // iframes: a frame name targets that frame
    return;
  }
  const strip = (u) => u.replace(/#.*$/, '');
  if (url.includes('#') && strip(url) === strip(location.href)) { ev.preventDefault(); location.assign(url); }
}
function onKey(ev) {
  if (ev.defaultPrevented || ev.key !== 'Enter' || ev.isComposing || ev.ctrlKey || ev.altKey || ev.metaKey) return;
  const t = ev.__origin || ev.target; // shadow-dom: the un-retargeted target
  if (!t || t.localName !== 'input' || !TEXTY.includes(typeOf(t))) return;
  const form = t.form;
  if (!form) return;
  // Implicit submission: click the default button, else submit if at most one field blocks it.
  ev.preventDefault();
  const els = form.elements;
  const def0 = els.find(isSubmitter);
  if (def0) { if (!isDisabled(def0)) def0.click(); return; }
  if (els.filter((e) => e.localName === 'input' && TEXTY.includes(typeOf(e))).length <= 1) submitForm(form, null);
}
const winAdd = globalThis.addEventListener, winRemove = globalThis.removeEventListener;
const mine = { click: onClick, keydown: onKey };
winAdd('click', onClick);
winAdd('keydown', onKey);
globalThis.addEventListener = function (t, fn, o) {
  winAdd.call(this, t, fn, o);
  if (mine[t] && fn !== mine[t]) { winRemove.call(this, t, mine[t]); winAdd.call(this, t, mine[t]); }
};

// ---------------------------------------------------------------------------- history
const states = new Map(); // tab history index -> state
let stateVal = null;
const cloneState = (s) => { if (s === undefined || s === null) return null; try { return structuredClone(s); } catch (e) { throw new (globalThis.DOMException || Error)('The object could not be cloned.', 'DataCloneError'); } };
function changeState(state, url, replace) {
  const s = cloneState(state);
  let i;
  try { i = N(OP.pushState, url === undefined || url === null ? '' : String(url), replace ? 1 : 0); }
  catch (e) { throw new (globalThis.DOMException || Error)(String(e.message || e).replace(/^SecurityError: /, ''), 'SecurityError'); }
  if (!replace) for (const k of [...states.keys()]) if (k >= i) states.delete(k);
  states.set(i, s);
  stateVal = s;
}
const history = {
  get length() { return N(OP.histInfo)[1]; },
  get state() { return stateVal; },
  scrollRestoration: 'auto',
  pushState(state, _title, url) { changeState(state, url, false); },
  replaceState(state, _title, url) { changeState(state, url, true); },
  back() { N(OP.go, -1); },
  forward() { N(OP.go, 1); },
  go(n) { N(OP.go, Number(n) | 0); },
};
globalThis.History = Object.hasOwn(globalThis, 'History') ? globalThis.History : function History() {};
Object.setPrototypeOf(history, globalThis.History.prototype);
try { Object.defineProperty(globalThis, 'history', { get: () => history, set() {}, configurable: true }); } catch (e) { globalThis.history = history; }

// ---------------------------------------------------------------------------- location
const oldLoc = globalThis.location;
const here = () => N(OP.location);
// After a fragment navigation (HTML "update document for history step application"):
// popstate now, hashchange as a task. Hash routers (React Router's HashRouter) listen to
// popstate only.
function fragmentEvents(d) {
  if (d.old === d.new) return;
  fireWin(new PopStateEvent('popstate', { state: stateVal }));
  setTimeout(() => fireWin(new HashChangeEvent('hashchange', { oldURL: d.old, newURL: d.new })), 0);
}
function go(url, replace) {
  url = String(url);
  if (/^\s*javascript:/i.test(url)) { try { (0, eval)(decodeURIComponent(url.trim().slice(11))); } catch (e) { report(e); } return; }
  // Location href/assign/replace: an unparsable URL throws a SyntaxError (HTML 7.2.4).
  try { new URL(url, document.baseURI); } catch (e) { throw new DOMException("Failed to set the 'href' property on 'Location': Invalid URL '" + url + "'", 'SyntaxError'); }
  const r = N(OP.navigate, url, replace ? 1 : 0, '');
  if (r) {
    // Same-document fragment navigation (already scrolled).
    const d = JSON.parse(r);
    if (d.push) { for (const k of [...states.keys()]) if (k >= d.i) states.delete(k); stateVal = null; }
    fragmentEvents(d);
  }
}
const parts = () => new URL(here());
const location = {
  get href() { return here(); },
  set href(v) { go(v, false); },
  assign(v) { go(v, false); },
  replace(v) { go(v, true); },
  reload() { N(OP.go, 0); },
  toString() { return here(); },
  valueOf() { return this; },
  get ancestorOrigins() { return []; },
};
for (const k of ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin']) {
  Object.defineProperty(location, k, {
    get() { const u = parts(); return k === 'origin' ? (u.protocol === 'file:' ? 'null' : u.origin) : u[k]; },
    set(v) {
      if (k === 'origin') return;
      const u = parts();
      u[k] = String(v); // Location setters are the URL setters on a copy of the URL (HTML 7.2.4)
      go(u.href, false);
    },
    enumerable: true,
  });
}
Object.defineProperty(globalThis, 'location', { get: () => location, set: (v) => go(v, false), configurable: true });
// document.location keeps prelude's object: route its methods here too.
if (oldLoc && oldLoc !== location) {
  for (const k of ['assign', 'replace', 'reload', 'toString']) oldLoc[k] = location[k];
  try { Object.defineProperty(oldLoc, 'href', { get: () => here(), set: (v) => go(v, false), configurable: true }); } catch (e) {}
}
const fireWin = (ev) => { ev.isTrusted = true; globalThis.dispatchEvent(ev); };

// ---------------------------------------------------------------------------- windows
const openerStub = { closed: false, postMessage() {}, focus() {}, blur() {}, close() {}, location: {} };
try { Object.defineProperty(globalThis, 'opener', { get: () => (N(OP.opener) ? openerStub : null), set() {}, configurable: true }); } catch (e) {}
globalThis.open = function (url, target, features) {
  url = url === undefined || url === null || url === '' ? 'about:blank' : String(url);
  target = target ? String(target) : '_blank';
  // window.open steps: an unparsable URL throws a SyntaxError.
  try { new URL(url, document.baseURI); } catch (e) { throw new DOMException("Failed to execute 'open' on 'Window': Invalid URL '" + url + "'", 'SyntaxError'); }
  if (['_self', '_top', '_parent'].includes(target.toLowerCase())) { location.assign(url); return globalThis; }
  const noopener = /(^|[,\s])(noopener|noreferrer)(\s*=\s*(1|yes|true))?\s*(,|$)/i.test(features || '');
  N(OP.open, url, noopener ? 1 : 0);
  if (noopener) return null;
  return { closed: false, opener: globalThis, close() { this.closed = true; }, focus() {}, blur() {}, postMessage() {}, location: { href: url }, document: null };
};

// ---------------------------------------------------------------------------- engine events
globalThis.__sarko_forms = (code, s) => {
  try {
    if (code === 1) {
      // History traversal to an entry of this document.
      const d = JSON.parse(s);
      stateVal = states.has(d.i) ? states.get(d.i) : null;
      fireWin(new PopStateEvent('popstate', { state: stateVal }));
      if (d.hash) setTimeout(() => fireWin(new HashChangeEvent('hashchange', { oldURL: d.old, newURL: d.new })), 0);
    } else if (code === 2 || code === 4) {
      // File dialog result (2: files chosen, 4: cancelled).
      const id = Number(s);
      const el = pickers.get(id);
      pickers.delete(id);
      fileCache.delete(id);
      if (!el) return 0;
      if (code === 2) { fire(el, 'input', { bubbles: true }); fire(el, 'change', { bubbles: true }); }
      else fire(el, 'cancel', { bubbles: false });
    } else if (code === 3) {
      // Fragment navigation started by the engine (address bar, embedder).
      const d = JSON.parse(s);
      if (d.push) { const i = N(OP.histInfo)[0]; for (const k of [...states.keys()]) if (k >= i) states.delete(k); stateVal = null; }
      fragmentEvents(d);
    }
  } catch (e) { report(e); }
  return 0;
};
