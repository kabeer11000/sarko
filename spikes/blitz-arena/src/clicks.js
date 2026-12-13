// Clicks stream (src/clicks): activation behaviour of el.click(), the checked IDL attribute,
// <details> toggle events, <dialog> modal state / close events, the popover API with
// popovertarget and light dismiss, document.elementFromPoint, Element.scrollIntoView.
// Evaluated after forms.js as the body of function (N, OP): N = native dispatcher, OP = op
// table (src/clicks/mod.rs). Real pointer clicks run Blitz's default actions (input.rs);
// window listeners here add what Blitz does not know (popovers, toggle events).
'use strict';
const report = (e) => console.error(String(e) + (e && e.stack ? '\n' + e.stack : ''));
const has = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
// The prototype in an element's chain that owns `k` (platform.js builds per-tag classes).
const owner = (el, k) => { for (let p = Object.getPrototypeOf(el); p; p = Object.getPrototypeOf(p)) if (has(p, k)) return p; return null; };
const desc = (el, k) => { const p = owner(el, k); return p ? Object.getOwnPropertyDescriptor(p, k) : null; };
const fire = (t, type, init, C) => {
  const ev = new (C || Event)(type, Object.assign({ bubbles: false, cancelable: false }, init));
  if (init) for (const k in init) if (!(k in ev)) ev[k] = init[k];
  try { ev.isTrusted = true; } catch (e) {}
  return t.dispatchEvent(ev);
};
const later = (f) => setTimeout(() => { try { f(); } catch (e) { report(e); } }, 0);

// Node id -> wrapper (prelude's wrap() is private): a private bubbling event caught at window.
let grabbed = null;
addEventListener('__sarko_cgrab', (e) => { grabbed = e.target; });
const wrapId = (id) => { grabbed = null; if (id >= 0) globalThis.__sarko_event(id, '__sarko_cgrab'); return grabbed; };

const isCheckable = (el) => el.localName === 'input' && (el.type === 'checkbox' || el.type === 'radio');
const radioGroup = (el) => (el.name ? document.querySelectorAll('input[type=radio]').filter((o) => o.name === el.name && o.form === el.form) : [el]);
const disabled = (el) => ['button', 'input', 'select', 'textarea'].includes(el.localName) && el.hasAttribute('disabled');

// ------------------------------------------------------------------------- checked
// The IDL attribute sets checkedness (and :checked), not the content attribute.
{
  const input = document.createElement('input');
  const p = owner(input, 'checked'), d = p && Object.getOwnPropertyDescriptor(p, 'checked');
  if (d && d.get) Object.defineProperty(p, 'checked', { configurable: true, get: d.get, set(v) {
    v = !!v;
    const prev = N(OP.setChecked, this.__id, v ? 1 : 0);
    if (prev === null || prev === undefined) { if (d.set) d.set.call(this, v); return; }
    if (v && this.type === 'radio') for (const o of radioGroup(this)) if (o !== this) N(OP.setChecked, o.__id, 0);
  } });
}

// ------------------------------------------------------------------------- details
// `toggle` fires (async, coalesced) whenever `open` changes: by summary clicks (Blitz) or JS.
const detailsSeen = new WeakMap();
const watchDetails = (d) => {
  if (!detailsSeen.has(d)) detailsSeen.set(d, d.hasAttribute('open'));
  later(() => {
    const now = d.hasAttribute('open');
    if (now === detailsSeen.get(d)) return;
    detailsSeen.set(d, now);
    fire(d, 'toggle', { oldState: now ? 'closed' : 'open', newState: now ? 'open' : 'closed' });
  });
};
{
  const det = document.createElement('details');
  const p = owner(det, 'open'), d = p && Object.getOwnPropertyDescriptor(p, 'open');
  if (d && d.set && p !== owner(document.createElement('dialog'), 'open')) Object.defineProperty(p, 'open', { configurable: true, get: d.get, set(v) { watchDetails(this); d.set.call(this, v); } });
}
const firstSummary = (s) => s.localName === 'summary' && s.parentNode && s.parentNode.localName === 'details' && s.parentNode.querySelector(':scope > summary') === s;

// ------------------------------------------------------------------------- dialog
{
  const dlg = document.createElement('dialog');
  const p = owner(dlg, 'showModal') || owner(dlg, 'getAttribute');
  if (!has(p, 'returnValue')) Object.defineProperty(p, 'returnValue', { configurable: true, writable: true, value: '' });
  p.show = function () { if (!this.hasAttribute('open')) this.setAttribute('open', ''); };
  p.showModal = function () {
    if (this.hasAttribute('open')) return;
    this.setAttribute('open', '');
    N(OP.setState, this.__id, 'modal', 1);
    const f = this.querySelector('[autofocus]') || this.querySelector('button,input,select,textarea,a[href],[tabindex]');
    if (f && typeof f.focus === 'function') f.focus();
  };
  p.close = function (rv) {
    if (!this.hasAttribute('open')) return;
    this.removeAttribute('open');
    N(OP.setState, this.__id, 'modal', 0);
    if (rv !== undefined) this.returnValue = String(rv);
    later(() => fire(this, 'close'));
  };
  p.requestClose = function (rv) { if (this.hasAttribute('open') && fire(this, 'cancel', { cancelable: true })) this.close(rv); };
}

// ------------------------------------------------------------------------- popover
const openPopovers = new Set();
const popoverState = (el) => (el.getAttribute('popover') || 'auto').toLowerCase() === 'manual' ? 'manual' : 'auto';
const ToggleEvent = typeof globalThis.ToggleEvent === 'function' ? globalThis.ToggleEvent : (globalThis.ToggleEvent = class ToggleEvent extends Event {
  constructor(t, i) { super(t, i); this.oldState = (i && i.oldState) || ''; this.newState = (i && i.newState) || ''; }
});
function setPopover(el, open) {
  if (!el.hasAttribute('popover') || openPopovers.has(el) === open) return false;
  const [o, n] = open ? ['closed', 'open'] : ['open', 'closed'];
  if (open && !fire(el, 'beforetoggle', { cancelable: true, oldState: o, newState: n }, ToggleEvent)) return false;
  if (!open) fire(el, 'beforetoggle', { oldState: o, newState: n }, ToggleEvent);
  if (open && popoverState(el) === 'auto') for (const q of [...openPopovers]) if (popoverState(q) === 'auto' && !q.contains(el)) setPopover(q, false);
  open ? openPopovers.add(el) : openPopovers.delete(el);
  N(OP.setState, el.__id, 'popover', open ? 1 : 0);
  later(() => fire(el, 'toggle', { oldState: o, newState: n }, ToggleEvent));
  return true;
}
{
  const p = owner(document.createElement('div'), 'getAttribute');
  p.showPopover = function () { setPopover(this, true); };
  p.hidePopover = function () { setPopover(this, false); };
  p.togglePopover = function (force) { const want = typeof force === 'boolean' ? force : !openPopovers.has(this); setPopover(this, want); return openPopovers.has(this); };
  if (!('popover' in p)) Object.defineProperty(p, 'popover', { configurable: true, get() { return this.hasAttribute('popover') ? popoverState(this) : null; }, set(v) { v === null ? this.removeAttribute('popover') : this.setAttribute('popover', String(v)); } });
}
const invokerOf = (t) => (t && t.nodeType === 1 && typeof t.closest === 'function' ? t.closest('[popovertarget]') : null);

// ------------------------------------------------------------------------- window listeners
// Run after the page's own (re-appended like forms.js does), only for unprevented clicks.
function onClick(ev) {
  const t = ev.target;
  if (!t || t.nodeType !== 1) return;
  // Light dismiss: a click outside an open auto popover (and its invoker) closes it.
  const inv = invokerOf(t);
  for (const q of [...openPopovers]) if (popoverState(q) === 'auto' && !q.contains(t) && !(inv && inv.getAttribute('popovertarget') === q.id)) setPopover(q, false);
  if (ev.defaultPrevented || (ev.button && ev.button !== 0)) return;
  if (inv && !disabled(inv)) {
    const target = document.getElementById(inv.getAttribute('popovertarget'));
    const act = (inv.getAttribute('popovertargetaction') || 'toggle').toLowerCase();
    if (target) setPopover(target, act === 'show' ? true : act === 'hide' ? false : !openPopovers.has(target));
  }
  const s = typeof t.closest === 'function' ? t.closest('summary') : null;
  if (s && firstSummary(s)) watchDetails(s.parentNode);
}
function onKey(ev) {
  if (ev.key !== 'Escape' || ev.defaultPrevented) return;
  const autos = [...openPopovers].filter((q) => popoverState(q) === 'auto');
  if (autos.length) { setPopover(autos[autos.length - 1], false); return; }
  const modal = document.querySelectorAll('dialog[open]').filter((d) => d.matches(':modal')).pop();
  if (modal && fire(modal, 'cancel', { cancelable: true })) modal.close();
}
{
  const add = globalThis.addEventListener, remove = globalThis.removeEventListener;
  const mine = { click: onClick, keydown: onKey };
  add('click', onClick);
  add('keydown', onKey);
  const prev = globalThis.addEventListener;
  globalThis.addEventListener = function (t, fn, o) {
    prev.call(this, t, fn, o);
    if (mine[t] && fn !== mine[t]) { remove.call(this, t, mine[t]); add.call(this, t, mine[t]); }
  };
}

// ------------------------------------------------------------------------- el.click()
// HTML: fire a synthetic (untrusted) MouseEvent click, then run the activation behaviour.
// Checkboxes and radios toggle before dispatch and revert if the event is cancelled.
const clicking = new Set();
const activate = (el) => {
  for (let n = el; n && n.nodeType === 1; n = n.parentNode) {
    if (firstSummary(n)) { const d = n.parentNode; watchDetails(d); d.toggleAttribute('open'); return; }
    if (n.localName === 'label') {
      const c = n.htmlFor ? document.getElementById(n.htmlFor) : n.querySelector('input,button,select,textarea');
      if (c && c !== el && !c.contains(el)) c.click();
      return;
    }
    if ((n.localName === 'a' || n.localName === 'area') && n.hasAttribute('href')) {
      try { location.assign(new URL(n.getAttribute('href'), document.baseURI).href); } catch (e) { report(e); }
      return;
    }
    if (['button', 'input', 'select', 'textarea'].includes(n.localName)) return;
  }
};
owner(document.createElement('div'), 'click').click = function () {
  if (disabled(this) || clicking.has(this)) return;
  clicking.add(this);
  try {
    const box = isCheckable(this) ? this : null;
    const was = box && box.checked;
    const prevRadio = box && box.type === 'radio' ? radioGroup(box).find((o) => o.checked) : null;
    if (box) box.checked = box.type === 'checkbox' ? !was : true;
    const C = typeof globalThis.MouseEvent === 'function' ? globalThis.MouseEvent : Event;
    const ev = new C('click', { bubbles: true, cancelable: true, composed: true, view: window, detail: 0, button: 0, buttons: 0 });
    for (const [k, v] of Object.entries({ bubbles: true, cancelable: true, composed: true, view: window, detail: 0, button: 0, buttons: 0, clientX: 0, clientY: 0, screenX: 0, screenY: 0, pageX: 0, pageY: 0, offsetX: 0, offsetY: 0, ctrlKey: false, shiftKey: false, altKey: false, metaKey: false })) if (ev[k] === undefined) ev[k] = v;
    const ok = this.dispatchEvent(ev);
    if (box) {
      if (!ok) { if (box.type === 'checkbox') box.checked = was; else if (prevRadio) prevRadio.checked = true; else box.checked = false; }
      else if (box.checked !== was) { fire(box, 'input', { bubbles: true, composed: true }); fire(box, 'change', { bubbles: true }); }
      return;
    }
    if (ok) activate(this);
  } finally { clicking.delete(this); }
};

// ------------------------------------------------------------------------- geometry
document.elementFromPoint = (x, y) => wrapId(N(OP.fromPoint, Number(x) || 0, Number(y) || 0));
document.elementsFromPoint = (x, y) => { const e = document.elementFromPoint(x, y); const out = []; for (let n = e; n && n.nodeType === 1; n = n.parentNode) out.push(n); return out; };
owner(document.createElement('div'), 'scrollIntoView').scrollIntoView = function (arg) {
  const block = arg === false ? 'end' : arg && typeof arg === 'object' && arg.block ? String(arg.block) : 'start';
  N(OP.scrollIntoView, this.__id, block);
};
