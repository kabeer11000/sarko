// Forms, files and navigation (src/forms/): form submission and the submit event, implicit
// submission, validation, FormData, Blob / File / FileReader, <input type=file>, history
// (pushState / popstate / hashchange), location, window.open and target=_blank.
// Evaluated after platform.js and web.js as the body of function (N, OP): N = native
// dispatcher, OP = op table (src/forms/mod.rs). Rust events arrive through
// __sarko_forms(code, payload). Everything here lives in the tab's JS heap (arena).
'use strict';
const report = globalThis.reportError;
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
const FormDataEvent = mkEv('FormDataEvent', ['formData']);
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
// Blob, File, FileList, FileReader, FormData and request bodies: webstd/blob.js (shared
// with workers). Its internals: unlatin1 for file inputs, the FormData-from-form hook.
const BI = globalThis.__sarko_blob;
delete globalThis.__sarko_blob;
const { Blob, File, FileList, FormData } = globalThis;
const unlatin1 = BI.unlatin1;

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
// Where the pointer pressed an image button that is submitting ([x, y] in its box).
const imagePoint = new WeakMap();
// "construct the entry list" of a form (FormData(form, submitter)); the class: webstd/blob.js.
BI.formEntries((fd, form, submitter) => {
  if (!(form instanceof globalThis.HTMLFormElement)) throw new TypeError("FormData: parameter 1 is not of type 'HTMLFormElement'");
  if (form.__constructing) throw new DOMException('The form is constructing its entry list.', 'InvalidStateError');
  const els = form.elements;
  const out = [];
  for (const [k, v] of JSON.parse(N(OP.entries, form.__sarko_id, submitter ? submitter.__sarko_id : -1))) {
    if (typeof v === 'string') out.push([k, v]);
    else if (v.empty) out.push([k, new File([], '', { type: 'application/octet-stream' })]);
    else { const input = els.find((e) => e.__sarko_id === v.node); out.push([k, input ? filesOf(input)[v.i] : new File([], '')]); }
  }
  // The `formdata` event: listeners add to (or change) the list.
  fd._e = out;
  fd._own = out.map((e) => e.slice()); // sendForm: did a listener change it?
  // An image button's selected coordinate. Set after the copy above, so sendForm sends this
  // list rather than the engine's own (which has 0,0).
  const at = submitter && imagePoint.get(submitter);
  if (at) {
    const name = attr(submitter, 'name');
    // Only the button's own pair (0,0 from the engine), not other fields of the same name.
    const [x, y] = ['x', 'y'].map((axis) => (name ? name + '.' + axis : axis));
    const i = out.findIndex((e, k) => e[0] === x && e[1] === '0' && out[k + 1]?.[0] === y && out[k + 1][1] === '0');
    if (i >= 0) { out[i][1] = String(at[0]); out[i + 1][1] = String(at[1]); }
  }
  form.__constructing = true;
  try { fire(form, 'formdata', { bubbles: true, formData: fd }, FormDataEvent); } finally { form.__constructing = false; }
  return fd._e;
});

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
const isDisabled = (el) => !!el && el.nodeType === 1 && (el.hasAttribute('disabled') || !!el.parentElement?.closest('fieldset[disabled]'));
function formOf(el) {
  // The form attribute counts only while the element is connected (HTML "reset the form owner").
  const id = attr(el, 'form');
  if (id !== null && el.isConnected) { const root = el.getRootNode(); const f = root.getElementById ? root.getElementById(id) : null; return f && f.localName === 'form' ? f : null; }
  for (let e = el.parentNode; e && e.nodeType === 1; e = e.parentNode) if (e.localName === 'form') return e;
  return null;
}
const LISTED = 'input,button,select,textarea,fieldset,output,object';

// Labelable elements, label.control and .labels (https://html.spec.whatwg.org/#category-label).
const labelable = (el) => {
  const n = el.localName;
  if (n === 'input') return typeOf(el) !== 'hidden';
  return n === 'button' || n === 'meter' || n === 'output' || n === 'progress' || n === 'select' || n === 'textarea' || (n.includes('-') && !!el.constructor.formAssociated);
};
def(globalThis.HTMLLabelElement.prototype, 'control', function () {
  const id = attr(this, 'for');
  if (id === null) return Array.prototype.find.call(this.querySelectorAll('*'), labelable) || null;
  const root = this.getRootNode();
  const t = root.getElementById ? root.getElementById(id) : root.querySelector('[id="' + CSS.escape(id) + '"]');
  return t && labelable(t) ? t : null;
});
for (const C of [Input, Button, Select, TextArea, globalThis.HTMLMeterElement, globalThis.HTMLOutputElement, globalThis.HTMLProgressElement]) {
  def(C.prototype, 'labels', function () {
    if (!labelable(this)) return null;
    const root = this.getRootNode();
    return root.querySelectorAll('label').filter((l) => l.control === this);
  });
}
def(globalThis.HTMLOutputElement.prototype, 'form', function () { return formOf(this); });

// https://html.spec.whatwg.org/#the-output-element: the default value is the text content until
// a value is set over it (default mode), then it is kept apart.
const outputDefault = new WeakMap();
const Output = globalThis.HTMLOutputElement.prototype;
def(Output, 'type', function () { return 'output'; });
def(Output, 'value', function () { return this.textContent; }, function (v) {
  if (!outputDefault.has(this)) outputDefault.set(this, this.textContent);
  this.textContent = String(v);
});
def(Output, 'defaultValue', function () { return outputDefault.get(this) ?? this.textContent; }, function (v) {
  if (outputDefault.has(this)) outputDefault.set(this, String(v));
  else this.textContent = String(v);
});
// https://html.spec.whatwg.org/#dom-progress-position
def(globalThis.HTMLProgressElement.prototype, 'position', function () { return this.hasAttribute('value') ? this.value / this.max : -1; });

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
  P.setCustomValidity = function (m) { this.__custom = String(m); statesStale(); };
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
  def(P, 'defaultValue', function () { return this.localName === 'textarea' ? this.textContent : attr(this, 'value') || ''; }, function (v) { if (this.localName === 'textarea') this.textContent = String(v); else this.setAttribute('value', v); });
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
// A script's click on a checkbox or radio, click() or dispatchEvent(new MouseEvent('click'))
// (HTML legacy-pre-activation behavior): the checkedness flips before the click is dispatched
// and is restored if it was cancelled, then input and change fire. Trusted events are user
// clicks: the engine toggles those itself (input/bridge.rs).
// Checkedness changes here, not through the checked setter: React's value tracker wraps that
// setter and must see the change as the user's.
const plainClick = Input.prototype.click;
Input.prototype.click = function click() {
  const t = typeOf(this);
  if (t !== 'checkbox' && t !== 'radio') return plainClick.call(this);
  if (isDisabled(this)) return;
  const C = globalThis.PointerEvent || globalThis.MouseEvent || Ev;
  this.dispatchEvent(new C('click', { bubbles: true, cancelable: true, composed: true, view: globalThis, detail: 1 }));
};
const plainDispatch = Input.prototype.dispatchEvent;
Input.prototype.dispatchEvent = function dispatchEvent(ev) {
  // A MouseEvent by shape, not instanceof: the event may come from another frame's realm.
  const t = ev && ev.type === 'click' && !ev.isTrusted && 'clientX' in ev && 'getModifierState' in ev && !isDisabled(this) ? typeOf(this) : '';
  if (t !== 'checkbox' && t !== 'radio') return plainDispatch.apply(this, arguments);
  const was = checkedOf(this);
  const prev = t === 'radio' ? radioGroup(this).find(checkedOf) || null : null;
  setCheckedness(this, t === 'checkbox' ? !was : true);
  const ok = plainDispatch.call(this, ev);
  if (!ok) {
    // Legacy-canceled-activation behavior.
    if (t === 'checkbox') setCheckedness(this, was);
    else if (!was) { setCheckedness(this, false); if (prev) setCheckedness(prev, true); }
    return false;
  }
  if (this.isConnected && (t === 'checkbox' || !was)) { fire(this, 'input', { bubbles: true, composed: true }); fire(this, 'change', { bubbles: true }); }
  return true;
};
def(Input.prototype, 'defaultChecked', function () { return this.hasAttribute('checked'); }, function (v) { this.toggleAttribute('checked', !!v); });
def(Input.prototype, 'indeterminate', function () { return !!this.__ind; }, function (v) { this.__ind = !!v; statesStale(); });
def(Input.prototype, 'files', function () { return typeOf(this) === 'file' ? filesOf(this) : null; }, function (v) {
  if (v === null || v === undefined || typeOf(this) !== 'file') return;
  if (!(v instanceof FileList)) throw new TypeError("Failed to set 'files': value is not a FileList");
  // The engine submits its own copy of the bytes.
  N(OP.setFiles, this.__sarko_id, BI.formParts({ _e: Array.from(v, (f) => ['', f]) }));
  fileCache.set(this.__sarko_id, v);
});
// stepUp / stepDown (src/html/forms.rs op 1194).
Input.prototype.stepUp = function stepUp(n) { asError(N(1194, this.__sarko_id, n === undefined ? 1 : Number(n) | 0, 0)); };
Input.prototype.stepDown = function stepDown(n) { asError(N(1194, this.__sarko_id, n === undefined ? 1 : Number(n) | 0, 1)); };

// An attribute as HTML "rules for parsing floating-point number values" reads it, or null.
const fl = (el, a) => { const v = attr(el, a); if (v === null) return null; const m = /^[\t\n\f\r ]*([+-]?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?)/.exec(v); const x = m ? Number(m[1]) : NaN; return Number.isFinite(x) ? x : null; };

// <progress> (https://html.spec.whatwg.org/#the-progress-element): max above 0 (else 1), value
// within [0, max].
const progressMax = (el) => { const m = fl(el, 'max'); return m > 0 ? m : 1; };
for (const [k, read] of [['max', progressMax], ['value', (el) => Math.min(Math.max(fl(el, 'value') ?? 0, 0), progressMax(el))]]) {
  def(globalThis.HTMLProgressElement.prototype, k, function () { return read(this); }, function (v) {
    v = Number(v);
    if (!Number.isFinite(v)) throw new TypeError("Failed to set the '" + k + "' property on 'HTMLProgressElement': The provided double value is non-finite.");
    if (k === 'value' || v > 0) this.setAttribute(k, String(v));
  });
}

// <meter> (https://html.spec.whatwg.org/#the-meter-element): the boundaries and actual value.
const Meter = globalThis.HTMLMeterElement;
if (Meter) {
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

// <select> / <option>: `selected` attributes are the default selectedness; the current one is
// kept beside them (blitz-dom sarko_set_selectedness).
const pick = (o, on, dirty) => N(OP.setSelected, o.__sarko_id, on, dirty ? 1 : 0);
// selectedIndex / value setters: only the chosen option becomes dirty. With none chosen a
// drop-down stays empty.
const choose = (s, i) => {
  const list = optionsOf(s);
  list.forEach((o, j) => pick(o, j === i ? 1 : 0, j === i));
  if (!(i >= 0 && i < list.length) && !s.multiple) N(OP.selectNone, s.__sarko_id);
};
const optionsOf = (s) => s.querySelectorAll('option');
def(Select.prototype, 'length', function () { return optionsOf(this).length; }, function (n) { this.options.length = n; });
Select.prototype.namedItem = function (n) { return this.options.namedItem(n); };
Object.defineProperty(Select.prototype, '__sarko_chosen', { value() { return new Set(N(OP.selected, this.__sarko_id)); } });
def(Select.prototype, 'selectedIndex', function () {
  const ids = N(OP.selected, this.__sarko_id);
  return optionsOf(this).findIndex((o) => ids.includes(o.__sarko_id));
}, function (i) { choose(this, i | 0); });
def(Select.prototype, 'value', function () { const s = this.selectedOptions[0]; return s ? s.value : ''; }, function (v) {
  v = String(v);
  choose(this, Array.prototype.findIndex.call(optionsOf(this), (o) => o.value === v));
});
def(Select.prototype, 'multiple', function () { return this.hasAttribute('multiple'); }, function (v) { this.toggleAttribute('multiple', !!v); });
def(Select.prototype, 'required', function () { return this.hasAttribute('required'); }, function (v) { this.toggleAttribute('required', !!v); });
Select.prototype.add = function (opt, before) { const b = typeof before === 'number' ? optionsOf(this)[before] : before; if (b) b.parentNode.insertBefore(opt, b); else this.appendChild(opt); };
Select.prototype.remove = function (i) { if (i === undefined) { Element.prototype.remove.call(this); return; } const o = optionsOf(this)[i]; if (o) o.remove(); };
Select.prototype.item = function (i) { return optionsOf(this)[i] || null; };
def(Option.prototype, 'value', function () { const v = attr(this, 'value'); return v !== null ? v : this.text; }, function (v) { this.setAttribute('value', v); });
def(Option.prototype, 'text', function () { return this.textContent.replace(/\s+/g, ' ').trim(); }, function (v) { this.textContent = v; });
def(Option.prototype, 'label', function () { return attr(this, 'label') ?? this.text; }, function (v) { this.setAttribute('label', v); });
def(Option.prototype, 'selected', function () {
  const s = this.closest('select');
  return s ? N(OP.selected, s.__sarko_id).includes(this.__sarko_id) : N(OP.checked, this.__sarko_id);
}, function (v) {
  const s = this.closest('select');
  if (v && s && !s.multiple) for (const o of optionsOf(s)) if (o !== this) pick(o, 0, false);
  pick(this, v ? 1 : 0, true);
});
def(Option.prototype, 'defaultSelected', function () { return this.hasAttribute('selected'); }, function (v) { this.toggleAttribute('selected', !!v); });
def(Option.prototype, 'index', function () { const s = this.closest('select'); return s ? optionsOf(s).indexOf(this) : 0; });
def(Option.prototype, 'disabled', function () { return this.hasAttribute('disabled'); }, function (v) { this.toggleAttribute('disabled', !!v); });

// ---------------------------------------------------------------------------- validation
function willValidate(el) {
  if (!['input', 'select', 'textarea', 'button'].includes(el.localName) || isDisabled(el)) return false;
  if (el.localName === 'input' && (['hidden', 'reset', 'button'].includes(typeOf(el)) || el.hasAttribute('readonly'))) return false;
  if (el.localName === 'button' && typeOf(el) !== 'submit') return false;
  for (let e = el.parentNode; e && e.nodeType === 1; e = e.parentNode) if (e.localName === 'datalist') return false;
  return true;
}
const EMAIL = /^[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*$/;
// valueMissing needs a mutable control.
const mutable = (el) => !isDisabled(el) && !el.hasAttribute('readonly');
// date/time values compare as strings once every number in them has one width.
const TIMES = { date: /^\d{4,}-\d\d-\d\d$/, month: /^\d{4,}-\d\d$/, week: /^\d{4,}-W\d\d$/, time: /^\d\d:\d\d(:\d\d(\.\d{1,3})?)?$/, 'datetime-local': /^\d{4,}-\d\d-\d\d[T ]\d\d:\d\d(:\d\d(\.\d{1,3})?)?$/ };
const timeKey = (s) => s.replace(' ', 'T').replace(/^\d+/, (y) => y.padStart(8, '0'));
function validity(el) {
  const v = { valueMissing: false, typeMismatch: false, patternMismatch: false, tooLong: false, tooShort: false, rangeUnderflow: false, rangeOverflow: false, stepMismatch: false, badInput: false, customError: !!el.__custom, valid: true };
  // The states apply to barred (disabled, readonly) controls too; barring only affects
  // willValidate, checkValidity and validationMessage.
  if (['input', 'select', 'textarea'].includes(el.localName) && !['hidden', 'reset', 'button', 'submit', 'image'].includes(el.localName === 'input' ? typeOf(el) : '')) {
    const t = typeOf(el);
    const val = el.value;
    const req = el.hasAttribute('required');
    if (t === 'checkbox') v.valueMissing = req && !el.checked;
    else if (t === 'radio') {
      const f = el.form;
      const group = el.name ? Array.from(el.getRootNode().querySelectorAll('input[type=radio]')).filter((o) => o.name === el.name && o.form === f) : [];
      v.valueMissing = group.some((o) => o.hasAttribute('required')) && !group.some((o) => o.checked);
    } else if (t === 'file') v.valueMissing = req && el.files.length === 0;
    else if (el.localName === 'select') {
      const sel = el.selectedOptions;
      v.valueMissing = req && (sel.length === 0 || (!el.multiple && sel[0].value === '' && sel[0].index === 0));
    } else {
      v.valueMissing = req && val === '';
      if (t === 'number' && val === '' && N(1184, el.__sarko_id) & 1) v.badInput = true; // src/html/forms.rs
      if (val !== '' && RANGED.includes(t)) v.stepMismatch = !!(N(1184, el.__sarko_id) & 2);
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
          }
        }
        if (TIMES[t]) {
          const bound = (k) => { const b = attr(el, k); return b !== null && TIMES[t].test(b) ? timeKey(b) : null; };
          const n = timeKey(val), min = bound('min'), max = bound('max');
          // A time range may wrap past midnight (min > max): outside is between the two.
          if (t === 'time' && min !== null && max !== null && min > max) v.rangeUnderflow = v.rangeOverflow = n < min && n > max;
          else { v.rangeUnderflow = min !== null && n < min; v.rangeOverflow = max !== null && n > max; }
        }
        const pat = attr(el, 'pattern');
        if (pat !== null && el.localName === 'input' && ['text', 'search', 'url', 'tel', 'email', 'password'].includes(t)) {
          // Compiled alone first: "a)(b" must not become valid inside the anchors.
          try {
            new RegExp(pat, 'v');
            const re = new RegExp('^(?:' + pat + ')$', 'v');
            v.patternMismatch = (t === 'email' && el.multiple ? val.split(',') : [val]).some((s) => !re.test(s));
          } catch (e) {}
        }
        // https://html.spec.whatwg.org/#setting-minimum-input-length-requirements: only a
        // value the user edited (op 1193) suffers from being too long / too short.
        const maxL = parseInt(attr(el, 'maxlength'), 10), minL = parseInt(attr(el, 'minlength'), 10);
        // Only for a value the user last edited (HTML constraint validation), not script's.
        const edited = (!isNaN(maxL) || !isNaN(minL)) && N(OP.userEdited, el.__sarko_id);
        v.tooLong = edited && !isNaN(maxL) && val.length > maxL;
        v.tooShort = edited && !isNaN(minL) && val.length < minL && val.length > 0;
      }
    }
  }
  if (!mutable(el) && !['checkbox', 'radio', 'file'].includes(typeOf(el)) && el.localName !== 'select') v.valueMissing = false;
  v.valid = !Object.keys(v).some((k) => k !== 'valid' && v[k]);
  return v;
}
function message(el, v) {
  if (v.valid || !willValidate(el)) return '';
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

// ---------------------------------------------------------------------------- validity states
// :valid and friends live in the elements' style state (op 1199, html/mod.rs). Rust asks for a
// sync before a selector or computed style that can see them and before painting.
// ponytail: recomputes every control per sync; per-control invalidation if a page with
// thousands of controls shows up in a profile.
const userValid = new WeakSet();
const RANGED = ['number', 'range', 'date', 'month', 'week', 'time', 'datetime-local'];
function stateBits(el) {
  const tag = el.localName;
  if (tag === 'progress') return el.hasAttribute('value') ? 0 : 64;
  const t = typeOf(el);
  let bits = 0;
  if (el.hasAttribute('placeholder') && (tag === 'textarea' || (tag === 'input' && ['text', 'search', 'url', 'tel', 'email', 'password', 'number'].includes(t))) && el.value === '') bits |= 128;
  if (tag === 'input' && t === 'checkbox' && el.indeterminate && !el.hasAttribute('switch')) bits |= 64;
  if (tag === 'input' && t === 'radio') {
    const f = el.form, name = attr(el, 'name');
    const group = name ? Array.from(el.getRootNode().querySelectorAll('input[type=radio]')).filter((o) => attr(o, 'name') === name && o.form === f) : [el];
    if (!group.some((o) => o.checked)) bits |= 64;
  }
  if (!willValidate(el)) return bits;
  const v = validity(el);
  bits |= v.valid ? 1 : 2;
  if (userValid.has(el)) bits |= v.valid ? 4 : 8;
  if (tag === 'input' && RANGED.includes(t) && (t === 'range' || el.hasAttribute('min') || el.hasAttribute('max'))) bits |= v.rangeUnderflow || v.rangeOverflow ? 32 : 16;
  return bits;
}
const CONTROLS = 'input,select,textarea,button,fieldset';
const STATEFUL = CONTROLS + ',form,progress';
// A form or fieldset is :invalid when one of its controls is: one pass over the controls marks
// the owners. Asking each form for its elements instead costs forms x controls (seconds on a
// page with hundreds of controls).
function syncStates(els) {
  const invalid = new Set(), groups = [];
  for (const el of els) {
    const tag = el.localName;
    if (tag === 'form' || tag === 'fieldset') { groups.push(el); continue; }
    const bits = stateBits(el);
    N(1199, el.__sarko_id, bits);
    if (!(bits & 2)) continue;
    if (!(tag === 'input' && typeOf(el) === 'image')) invalid.add(el.form);
    for (let e = el.parentNode; e && e.nodeType === 1; e = e.parentNode) if (e.localName === 'fieldset') invalid.add(e);
  }
  for (const el of groups) N(1199, el.__sarko_id, invalid.has(el) ? 2 : 1);
}
const statesStale = () => N(1199);
globalThis.__sarko_states = (from) => {
  syncStates(document.querySelectorAll(STATEFUL));
  if (from && !from.isConnected) {
    const top = from.getRootNode();
    const els = top.querySelectorAll ? Array.from(top.querySelectorAll(STATEFUL)) : [];
    if (top.matches && top.matches(STATEFUL)) els.unshift(top);
    syncStates(els);
  }
};
// "User validity": a value the user committed, or a submission attempt.
document.addEventListener('change', (e) => { if (e.isTrusted && e.target && e.target.localName) { userValid.add(e.target); statesStale(); } }, true);

// ---------------------------------------------------------------------------- forms
def(Form.prototype, 'length', function () { return this.elements.length; });
def(Form.prototype, 'action', function () { const a = attr(this, 'action'); return a ? new URL(a, document.baseURI).href : location.href; }, function (v) { this.setAttribute('action', v); });
def(Form.prototype, 'method', function () { const m = (attr(this, 'method') || '').toLowerCase(); return m === 'post' || m === 'dialog' ? m : 'get'; }, function (v) { this.setAttribute('method', v); });
for (const k of ['enctype', 'encoding']) def(Form.prototype, k, function () { const e = (attr(this, 'enctype') || '').toLowerCase(); return e === 'multipart/form-data' || e === 'text/plain' ? e : 'application/x-www-form-urlencoded'; }, function (v) { this.setAttribute('enctype', v); });
for (const k of ['target', 'name', 'acceptCharset', 'autocomplete']) def(Form.prototype, k, function () { return attr(this, k === 'acceptCharset' ? 'accept-charset' : k) || ''; }, function (v) { this.setAttribute(k === 'acceptCharset' ? 'accept-charset' : k, v); });
def(Form.prototype, 'noValidate', function () { return this.hasAttribute('novalidate'); }, function (v) { this.toggleAttribute('novalidate', !!v); });
Form.prototype.checkValidity = function () { return check(this, false); };
Form.prototype.reportValidity = function () { return check(this, true); };
// The entry list, then the request (op submit). The engine builds the list again itself unless a
// `formdata` listener changed it.
function sendForm(form, submitter) {
  if (form.__constructing || !form.isConnected) return;
  const method = (submitter && attr(submitter, 'formmethod')) || attr(form, 'method') || '';
  if (method.toLowerCase() === 'dialog') {
    // HTML "submit dialog": close the nearest open dialog, no navigation.
    const d = form.closest('dialog');
    if (!d || !d.open) return;
    const result = submitter && submitter.localName === 'input' && typeOf(submitter) === 'image' ? (imagePoint.get(submitter) || [0, 0]).join(',') : submitter && attr(submitter, 'value');
    d.close(result ?? undefined);
    return;
  }
  const fd = new FormData(form, submitter);
  const node = submitter ? submitter.__sarko_id : -1;
  const own = fd._own, list = [...fd];
  // By identity: a file replaced under the same name is a change too.
  const same = own.length === list.length && own.every(([k, v], i) => k === list[i][0] && v === list[i][1]);
  N(OP.submit, form.__sarko_id, node, same ? '' : BI.formParts(fd));
}
// form.submit(): no submit event, no validation.
Form.prototype.submit = function () { sendForm(this, null); };
Form.prototype.requestSubmit = function (submitter) {
  if (submitter != null && (!isSubmitter(submitter) || submitter.form !== this)) throw new (globalThis.DOMException || Error)('The specified element is not a submit button of this form', 'NotFoundError');
  submitForm(this, submitter || null);
};
Form.prototype.reset = function () {
  if (!fire(this, 'reset', { bubbles: true, cancelable: true })) return;
  // https://html.spec.whatwg.org/#concept-form-reset-control (src/html/forms.rs op 1188).
  for (const c of this.elements) {
    userValid.delete(c);
    statesStale();
    if (c.localName === 'select') for (const o of optionsOf(c)) pick(o, -1);
    else if (c.localName === 'input' && typeOf(c) === 'file') c.value = '';
    else if (c.localName === 'input' || c.localName === 'textarea') N(1188, c.__sarko_id);
    else if (c.localName === 'output' && outputDefault.has(c)) { c.textContent = outputDefault.get(c); outputDefault.delete(c); }
  }
};
def(Fieldset.prototype, 'elements', function () { return this.querySelectorAll(LISTED); });
try { Object.defineProperty(document, 'forms', { get: () => { const f = document.querySelectorAll('form'); for (const x of f) { const n = attr(x, 'name') || attr(x, 'id'); if (n && !(n in f)) f[n] = x; } return f; }, configurable: true }); } catch (e) {}

// The HTML form submission algorithm up to the request: validation, `submit` event, then the
// engine builds the entry list and navigates (op submit).
function submitForm(form, submitter) {
  if (form.__submitting || form.__constructing || !form.isConnected) return;
  const noValidate = form.hasAttribute('novalidate') || (submitter && submitter.hasAttribute('formnovalidate'));
  for (const c of form.elements) userValid.add(c);
  statesStale();
  if (!noValidate && !check(form, true)) return;
  form.__submitting = true;
  let go;
  try { go = fire(form, 'submit', { bubbles: true, cancelable: true, composed: true, submitter }, SubmitEvent); } finally { form.__submitting = false; }
  if (go) sendForm(form, submitter);
}

// ---------------------------------------------------------------------------- default actions
// Window listeners that run after the page's own (re-appended whenever the page adds one):
// if nothing prevented the event, they perform the browser's default action and prevent
// Blitz's (which knows no submit event, history or targets).
function onClick(ev) {
  if (ev.defaultPrevented || (ev.button && ev.button !== 0)) return;
  // closest(): Blitz renders parts of some controls (file inputs) as child elements.
  const t = ev.__origin || ev.target; // shadow-dom: the un-retargeted target
  // A checkbox or radio has nothing to do here (its toggle is in Input's dispatchEvent).
  if (t && t.localName === 'input') { const ty = typeOf(t); if (ty === 'checkbox' || ty === 'radio') return; }
  // https://html.spec.whatwg.org/#the-label-element activation behaviour for script clicks
  // (real ones are Blitz's): nothing from inside interactive content, else click the control.
  if (!ev.isTrusted && t && t.nodeType === 1 && typeof t.closest === 'function') {
    const hit = t.closest(INTERACTIVE);
    if (hit && hit.localName === 'label' && hit.namespaceURI === 'http://www.w3.org/1999/xhtml') {
      const c = hit.control;
      // (no control: the label is inert, and a link around it is followed)
      if (c) return void c.click();
    }
  }
  let el = t && t.nodeType === 1 && typeof t.closest === 'function' ? t.closest('a,area,button,input,summary') : null;
  if (!el) return;
  // <summary> activation for script clicks (summary.click()); Blitz toggles on real ones.
  if (el.localName === 'summary') {
    const d = el.parentElement;
    if (!ev.isTrusted && d && d.localName === 'details' && d.querySelector(':scope > summary') === el) d.toggleAttribute('open');
    return;
  }
  const outer = el.parentNode && el.parentNode.nodeType === 1 ? el.parentNode.closest('input') : null;
  if (outer) el = outer;
  if (el.localName === 'a' || el.localName === 'area') return anchor(el, ev);
  control(el, ev);
  // A control inside a link that did nothing follows the link, as other engines do
  // (https://github.com/whatwg/html/issues/10032).
  const link = !ev.isTrusted && !ev.defaultPrevented && el.parentElement && el.parentElement.closest('a[href],area[href]');
  if (link && !['checkbox', 'radio'].includes(typeOf(el)) && !el.hasAttribute('popovertarget') && !el.hasAttribute('commandfor')) anchor(link, ev);
}
// https://html.spec.whatwg.org/#interactive-content
const INTERACTIVE = 'a[href],audio[controls],button,details,embed,iframe,img[usemap],input:not([type=hidden i]),label,select,textarea,video[controls]';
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
    if (isSubmitter(el)) {
      ev.preventDefault();
      // A pointer's click (detail > 0) has a position; keyboard and click() give 0,0.
      if (t === 'image') imagePoint.set(el, ev.detail > 0 ? [Math.max(0, Math.round(ev.offsetX)) || 0, Math.max(0, Math.round(ev.offsetY)) || 0] : [0, 0]);
      submitForm(form, el);
      imagePoint.delete(el); // a later requestSubmit(el) has no coordinate
      return;
    }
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
  try { url = new URL(h, document.baseURI).href; } catch (e) { return; }
  if (a.hasAttribute('download')) { ev.preventDefault(); N(OP.download, url, 0, ''); return; }
  const target = (attr(a, 'target') || baseTarget()).trim().toLowerCase();
  if (target && !['_self', '_top', '_parent'].includes(target)) {
    ev.preventDefault();
    const rel = (attr(a, 'rel') || '').toLowerCase().split(/\s+/);
    // target=_blank implies noopener unless rel=opener (HTML "get an element's noopener").
    const noopener = rel.includes('noopener') || rel.includes('noreferrer') || (target === '_blank' && !rel.includes('opener'));
    window.open(url, target, noopener ? 'noopener' : ''); // iframes: a frame name targets that frame
    return;
  }
  const strip = (u) => u.replace(/#.*$/, '');
  if (url.includes('#') && strip(url) === strip(document.baseURI)) { ev.preventDefault(); location.assign(url); }
}
function onKey(ev) {
  if (ev.defaultPrevented || ev.key !== 'Enter' || ev.isComposing || ev.ctrlKey || ev.altKey || ev.metaKey) return;
  const t = ev.__origin || ev.target; // shadow-dom: the un-retargeted target
  // A checkbox or radio has nothing to do here (its toggle is in Input's dispatchEvent).
  if (t && t.localName === 'input') { const ty = typeOf(t); if (ty === 'checkbox' || ty === 'radio') return; }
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
// pushState / replaceState act on their `this`: a page may borrow them from another window
// (YouTube calls a fresh iframe's history.pushState on window.history).
const CHANGE = Symbol.for('sarko.history');
// HTML 7.2.5 History: members on History.prototype, acting on their `this` through the slot
// each window's history object carries.
const illegal = () => { throw new TypeError('Illegal invocation'); };
const slot = (h) => h?.[CHANGE] || illegal();
let restoration = 'auto';
const windowHistory = {
  change: changeState,
  length: () => N(OP.histInfo)[1],
  state: () => stateVal,
  go: (n) => N(OP.go, n),
  restoration: (v) => (v === undefined ? restoration : v === 'auto' || v === 'manual' ? (restoration = v) : restoration),
};
class History {
  constructor() { throw new TypeError('Illegal constructor'); }
  get length() { return slot(this).length(); }
  get state() { return slot(this).state(); }
  get scrollRestoration() { return slot(this).restoration(); }
  set scrollRestoration(v) { slot(this).restoration(String(v)); }
  pushState(state, _title, url = undefined) { slot(this).change(state, url, false); }
  replaceState(state, _title, url = undefined) { slot(this).change(state, url, true); }
  back() { slot(this).go(-1); }
  forward() { slot(this).go(1); }
  go(n = undefined) { slot(this).go(Number(n) | 0); }
}
for (const k of Object.getOwnPropertyNames(History.prototype)) if (k !== 'constructor') Object.defineProperty(History.prototype, k, { enumerable: true });
globalThis.History = History;
const history = Object.create(History.prototype, { [CHANGE]: { value: windowHistory } });
try { Object.defineProperty(globalThis, 'history', { get: () => history, set() {}, configurable: true }); } catch (e) { globalThis.history = history; }

// ---------------------------------------------------------------------------- location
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
// The Location object is prelude.js's (document.location returns it too), given its real
// members here. They are [LegacyUnforgeable]: own properties of the instance, which
// conform-last.js makes non-configurable.
const location = globalThis.location;
for (const [k, d] of Object.entries(Object.getOwnPropertyDescriptors({
  get href() { return here(); },
  set href(v) { go(v, false); },
  assign(v) { go(v, false); },
  replace(v) { go(v, true); },
  reload() { N(OP.go, 0); },
  toString() { return here(); },
  get ancestorOrigins() { return []; },
}))) Object.defineProperty(location, k, d);
Object.defineProperty(location, 'valueOf', { value: Object.prototype.valueOf, configurable: true });
Object.defineProperty(location, Symbol.toPrimitive, { value: undefined, configurable: true });
globalThis.Location = function Location() { throw new TypeError('Illegal constructor'); };
Object.setPrototypeOf(location, globalThis.Location.prototype);
for (const k of ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin']) {
  Object.defineProperty(location, k, {
    // about:blank and srcdoc have the origin of the document that made them.
    get() { const u = parts(); return k === 'origin' ? (u.protocol === 'file:' ? 'null' : u.protocol === 'about:' ? N(OP.origin) : u.origin) : u[k]; },
    set(v) {
      if (k === 'origin') return;
      const u = parts();
      u[k] = String(v); // Location setters are the URL setters on a copy of the URL (HTML 7.2.4)
      if (k === 'hash' && u.protocol === 'about:') return go(document.baseURI.replace(/#.*$/, '') + u.hash, false);
      if (k === 'hash' && u.href === here()) return; // the same fragment: no navigation, no scroll
      go(u.href, false);
    },
    enumerable: true,
  });
}
Object.defineProperty(globalThis, 'location', { get: () => location, set: (v) => go(v, false), configurable: true });
const fireWin = (ev) => { ev.isTrusted = true; globalThis.dispatchEvent(ev); };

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
