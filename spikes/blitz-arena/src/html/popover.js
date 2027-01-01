// HTML popover attribute, <dialog>, invoker buttons (popovertarget, commandfor), close
// watchers and light dismiss (stream wpt-html, tasks/wpt-html.md). Written as the spec's
// steps (https://html.spec.whatwg.org/multipage/popover.html,
// https://html.spec.whatwg.org/multipage/interactive-elements.html#the-dialog-element,
// https://html.spec.whatwg.org/multipage/form-elements.html#the-button-element).
// Engine side (src/html/mod.rs, ops 1180-1181): the :popover-open / :modal state bits, and
// the DOM hooks that call __sarko_html_hook (removing steps, attribute change steps).
// Boot script after webstd/fonts.js (needs __sarko_webstd); forms.js takes __sarko_html.
(function () {
  'use strict';
  const W = globalThis;
  if (!W.document || !W.HTMLElement || !W.__sarko_webstd) return;
  const { N, wrap, dispatch } = W.__sarko_webstd;
  const doc = W.document;
  const HE = W.HTMLElement, EP = W.Element.prototype;
  const HTML_NS = 'http://www.w3.org/1999/xhtml';
  const getA = (el, a) => EP.getAttribute.call(el, a);
  const hasA = (el, a) => EP.hasAttribute.call(el, a);
  const setA = (el, a, v) => EP.setAttribute.call(el, a, v);
  const delA = (el, a) => EP.removeAttribute.call(el, a);
  const lower = (s) => s.replace(/[A-Z]/g, (c) => c.toLowerCase());
  const err = (name, msg) => new DOMException(msg, name);
  const isHTML = (n) => n && n.nodeType === 1 && n.namespaceURI === HTML_NS;
  const report = (e) => { try { W.reportError(e); } catch (x) {} };

  // ------------------------------------------------------------------ events
  // ToggleEvent / CommandEvent: readonly attributes as prototype getters over private state.
  const evData = new WeakMap();
  const getter = (C, k) => Object.defineProperty(C.prototype, k, { get() { const d = evData.get(this); return d ? d[k] : undefined; }, enumerable: true, configurable: true });
  class ToggleEvent extends W.Event {
    constructor(type, init) {
      if (arguments.length < 1) throw new TypeError("Failed to construct 'ToggleEvent': 1 argument required, but only 0 present.");
      super(type, init);
      init = init || {};
      evData.set(this, {
        oldState: init.oldState === undefined ? '' : String(init.oldState),
        newState: init.newState === undefined ? '' : String(init.newState),
        source: init.source === undefined ? null : init.source,
      });
    }
  }
  for (const k of ['oldState', 'newState', 'source']) getter(ToggleEvent, k);
  class CommandEvent extends W.Event {
    constructor(type, init) {
      if (arguments.length < 1) throw new TypeError("Failed to construct 'CommandEvent': 1 argument required, but only 0 present.");
      super(type, init);
      init = init || {};
      if (init.source !== undefined && init.source !== null && !(init.source instanceof W.Element)) throw new TypeError("Failed to construct 'CommandEvent': member source is not of type Element.");
      evData.set(this, { command: init.command === undefined ? '' : String(init.command), source: init.source === undefined ? null : init.source });
    }
  }
  for (const k of ['command', 'source']) getter(CommandEvent, k);
  const ctor = (C) => Object.defineProperty(W, C.name, { value: C, writable: true, configurable: true });
  ctor(ToggleEvent);
  ctor(CommandEvent);

  // A trusted event the UA fires; returns false when it was canceled.
  const fire = (target, ev) => { ev.isTrusted = true; return dispatch(target, ev); };
  const fireToggle = (el, type, oldState, newState, source, cancelable) =>
    fire(el, new ToggleEvent(type, { cancelable: !!cancelable, oldState, newState, source: source || null }));

  // A toggle task tracker (https://html.spec.whatwg.org/#toggle-task-tracker): toggle events
  // queued for one element coalesce into one, keeping the first oldState.
  function queueToggle(s, key, el, oldState, newState, source) {
    const prev = s[key];
    if (prev) { oldState = prev.oldState; prev.dead = true; s[key] = null; }
    const t = { oldState, dead: false };
    s[key] = t;
    setTimeout(() => {
      if (t.dead) return;
      s[key] = null;
      fireToggle(el, 'toggle', oldState, newState, source, false);
    }, 0);
  }

  // ------------------------------------------------------------------ element state
  const states = new WeakMap();
  const st = (el) => {
    let s = states.get(el);
    if (!s) states.set(el, s = { vis: 'hidden', trigger: null, hiding: false, tracker: null, watcher: null, mode: null, prevFocus: null, shownType: null,
      // dialog
      returnValue: '', modal: false, dtracker: null, dwatcher: null, rcValue: null, rcSource: null, rcEnable: false, xtracker: null });
    return s;
  };
  // The Document's popover/dialog state (this realm's document; elements of other documents
  // are not fully active here and fail the validity checks).
  const D = { showing: false, hidingCount: 0, hintParent: null, popoverDown: null, dialogDown: null, top: [], openDialogs: [] };
  const watched = new Set();
  // Open dialogs removed from the document: their insertion steps run the setup steps again.
  const detachedDialogs = new Set();
  const syncWatched = () => {
    watched.clear();
    for (const e of D.top) watched.add(e);
    for (const e of D.openDialogs) watched.add(e);
    for (const e of detachedDialogs) watched.add(e);
    N(1181, watched.size);
  };
  const setBit = (el, which, on) => { if (typeof el.__sarko_id === 'number') N(1180, el.__sarko_id, which, on ? 1 : 0); };
  const setVis = (el, vis) => { st(el).vis = vis; setBit(el, 0, vis === 'showing'); };
  const addTop = (el) => { const i = D.top.indexOf(el); if (i >= 0) D.top.splice(i, 1); D.top.push(el); syncWatched(); };
  const removeTop = (el) => { const i = D.top.indexOf(el); if (i >= 0) { D.top.splice(i, 1); syncWatched(); } };
  const fullyActive = (el) => el.ownerDocument === doc;
  const connected = (el) => el.isConnected;

  // https://html.spec.whatwg.org/#attr-popover: missing = no popover, "" = auto, invalid = manual.
  function popoverState(el) {
    const v = getA(el, 'popover');
    if (v === null) return 'none';
    const l = lower(v);
    return l === '' || l === 'auto' ? 'auto' : l === 'hint' ? 'hint' : 'manual';
  }

  // Flat tree parent: slot of a slotted node, host of a shadow root.
  function flatParent(n) {
    const slot = n.nodeType === 1 || n.nodeType === 3 ? n.assignedSlot : null;
    if (slot) return slot;
    const p = n.parentNode;
    return p && p.nodeType === 11 && p.host ? p.host : p;
  }
  const flatDescendant = (n, of) => { for (let p = n && flatParent(n); p; p = flatParent(p)) if (p === of) return true; return false; };
  // Shadow-including inclusive descendant.
  function shadowIncludingInclusiveDescendant(n, of) {
    for (let p = n; p; p = p.parentNode || (p.nodeType === 11 ? p.host : null)) if (p === of) return true;
    return false;
  }

  // ------------------------------------------------------------------ close watchers
  // https://html.spec.whatwg.org/#close-watchers, one group per watcher.
  // ponytail: history-action user activation is approximated by "a trusted pointerdown or
  // keydown since the last cancel"; the per-window group limit is not modelled.
  const watchers = [];
  let historyActivation = false;

  // https://html.spec.whatwg.org/#user-activation-data-model: sticky and transient activation
  // from trusted activation-triggering input events (keydown other than Escape, mousedown,
  // pointerdown, pointerup of non-mouse pointers, touchend). Transient activation lasts 5 s.
  const ACTIVATION_MS = 5000;
  let lastActivation = -Infinity, hasBeenActive = false;
  const isActive = () => performance.now() - lastActivation < ACTIVATION_MS;
  const consumeActivation = () => { lastActivation = -Infinity; };
  const activationEvent = (ev) => {
    if (!ev.isTrusted) return;
    if (ev.type === 'keydown' && (ev.key === 'Escape' || ev.key === 'Shift' || ev.key === 'Control' || ev.key === 'Alt' || ev.key === 'Meta')) return;
    if (ev.type === 'pointerup' && ev.pointerType === 'mouse') return;
    lastActivation = performance.now();
    hasBeenActive = true;
  };
  for (const t of ['keydown', 'mousedown', 'pointerdown', 'pointerup', 'touchend']) W.addEventListener(t, activationEvent, true);
  class UserActivation {
    get hasBeenActive() { return hasBeenActive; }
    get isActive() { return isActive(); }
  }
  ctor(UserActivation);
  if (W.navigator && !('userActivation' in W.navigator)) {
    const ua = Object.create(UserActivation.prototype);
    Object.defineProperty(W.navigator, 'userActivation', { get: () => ua, configurable: true, enumerable: true });
  }
  function establishWatcher(cancelAction, closeAction, enabled) {
    const w = { cancelAction, closeAction, enabled, active: true, running: false };
    watchers.push(w);
    return w;
  }
  function destroyWatcher(w) {
    if (!w) return;
    w.active = false;
    const i = watchers.indexOf(w);
    if (i >= 0) watchers.splice(i, 1);
  }
  function closeWatcher(w) {
    if (!w.active) return;
    destroyWatcher(w);
    w.closeAction();
  }
  // https://html.spec.whatwg.org/#close-watcher-request-close
  function requestCloseWatcher(w, requireHistoryActivation) {
    if (!w.active || w.running) return true;
    const canPreventClose = !requireHistoryActivation || historyActivation;
    w.running = true;
    let shouldContinue;
    try { shouldContinue = w.cancelAction(canPreventClose); } finally { w.running = false; }
    if (!shouldContinue) { historyActivation = false; return false; }
    if (!w.active) return true;
    closeWatcher(w);
    return true;
  }
  // https://html.spec.whatwg.org/#process-close-watchers: a close request (Escape).
  // Only the topmost watcher (the last group) is asked; a disabled one (closedby=none)
  // swallows the request.
  function processCloseWatchers() {
    const w = watchers[watchers.length - 1];
    if (!w || !w.enabled()) return false;
    requestCloseWatcher(w, true);
    return true;
  }

  // ------------------------------------------------------------------ focus
  const focusEl = (el) => { try { HE.prototype.focus.call(el); } catch (e) {} };
  const active = () => doc.activeElement;
  // Focusing steps that may find `el` not focusable: true when focus moved to it.
  const tryFocus = (el) => { focusEl(el); return active() === el; };
  // https://html.spec.whatwg.org/#autofocus-delegate (focusability is checked by focusing).
  function focusAutofocusDelegate(subject) {
    for (const e of subject.querySelectorAll('[autofocus]')) if (tryFocus(e)) return true;
    return false;
  }
  // https://html.spec.whatwg.org/#focus-delegate: the autofocus delegate, else the first
  // focusable descendant. ponytail: tree order of the light tree, not the flat tree.
  function focusDelegate(subject) {
    if (focusAutofocusDelegate(subject)) return true;
    for (const e of subject.querySelectorAll('*')) if (tryFocus(e)) return true;
    return false;
  }
  // Focus `prev` again (closing a popover/dialog); when it cannot take focus the viewport does.
  function restoreFocus(prev) {
    if (tryFocus(prev)) return;
    const a = active();
    if (a && a !== doc.body && a !== doc.documentElement) try { HE.prototype.blur.call(a); } catch (e) {}
  }

  // ------------------------------------------------------------------ popover algorithms
  const showingList = (mode) => D.top.filter((e) => { const s = st(e); return s.mode === mode && s.vis === 'showing'; });

  // https://html.spec.whatwg.org/#check-popover-validity
  function checkValidity(el, expectShowing, expectedDoc) {
    const s = st(el);
    // A showing popover whose attribute was removed can still be hidden.
    if (popoverState(el) === 'none' && !(expectShowing && s.vis === 'showing')) throw err('NotSupportedError', 'Not supported on elements that do not have a valid value for the \'popover\' attribute.');
    if ((expectShowing && s.vis !== 'showing') || (!expectShowing && s.vis !== 'hidden')) return false;
    if ((!expectShowing && !connected(el)) || (!expectShowing && !fullyActive(el)) || (expectedDoc && el.ownerDocument !== expectedDoc) ||
        (el.localName === 'dialog' && s.modal)) {
      throw err('InvalidStateError', 'Invalid on popover elements which aren\'t connected, are modal dialogs, or are being shown or hidden.');
    }
    return true;
  }
  const validity = (el, expectShowing, expectedDoc) => { try { return checkValidity(el, expectShowing, expectedDoc); } catch (e) { return e; } };
  const fail = (v, throwEx) => { if (throwEx && v instanceof DOMException) throw v; };

  // https://html.spec.whatwg.org/#topmost-popover-ancestor
  function topmostPopoverAncestor(node, source, isPopover) {
    const combined = showingList('auto').concat(showingList('hint'));
    let popoverIndex = -1, sourceIndex = -1;
    combined.forEach((p, i) => {
      if (flatDescendant(node, p)) popoverIndex = i;
      if (source && flatDescendant(source, p)) sourceIndex = i;
    });
    const i = Math.max(popoverIndex, sourceIndex);
    return i < 0 ? null : combined[i];
  }

  // https://html.spec.whatwg.org/#topmost-auto-popover
  const topmostAutoOrHint = () => { const h = showingList('hint'); if (h.length) return h[h.length - 1]; const a = showingList('auto'); return a.length ? a[a.length - 1] : null; };

  // https://html.spec.whatwg.org/#hide-popover-stack-until
  function hideStackUntil(endpoint, type, focusPrev, fireEvents) {
    const list = showingList(type);
    const k = list.indexOf(endpoint);
    const last = k < 0 ? 0 : k + 1;
    const toHide = list.slice(last).reverse(), toRemain = list.slice(0, last);
    for (const p of toHide) hidePopover(p, focusPrev, fireEvents, false, null);
    for (const p of showingList(type).reverse()) {
      if (toRemain.includes(p)) continue;
      hidePopover(p, focusPrev, false, false, null);
    }
  }

  // https://html.spec.whatwg.org/#hide-all-popovers-until
  function hidePopoversUntil(endpoint, focusPrev, fireEvents) {
    const endpointIsHint = showingList('hint').includes(endpoint);
    hideStackUntil(endpoint, 'hint', focusPrev, fireEvents);
    hideStackUntil(endpointIsHint ? D.hintParent : endpoint, 'auto', focusPrev, fireEvents);
  }

  // https://html.spec.whatwg.org/#show-popover
  function showPopover(el, throwEx, source) {
    if (D.showing || D.hidingCount !== 0) {
      if (throwEx) throw err('InvalidStateError', 'Cannot show a popover while another popover is being shown or hidden.');
      return;
    }
    let v = validity(el, false, null);
    if (v !== true) return fail(v, throwEx);
    const s = st(el);
    D.showing = true;
    const cleanup = () => { D.showing = false; };
    const originalType = popoverState(el);
    if (!fireToggle(el, 'beforetoggle', 'closed', 'open', source, true)) return cleanup();
    v = validity(el, false, doc);
    if (v !== true) { cleanup(); return fail(v, throwEx); }
    // A handler that changed the popover type cancels the show.
    if (popoverState(el) !== originalType) return cleanup();
    let shouldRestoreFocus = false;
    let effectiveType = originalType;
    let ancestor = null;
    if (originalType === 'auto' || originalType === 'hint') {
      ancestor = topmostPopoverAncestor(el, source, true);
      if (ancestor && st(ancestor).mode === 'hint' && effectiveType === 'auto') effectiveType = 'hint';
      hideStackUntil(ancestor, 'hint', shouldRestoreFocus, true);
      if (effectiveType === 'auto') hideStackUntil(ancestor, 'auto', shouldRestoreFocus, true);
      if (originalType !== popoverState(el)) {
        cleanup();
        if (throwEx) throw err('InvalidStateError', 'The popover attribute changed while showing the popover.');
        return;
      }
      v = validity(el, false, doc);
      if (v !== true) { cleanup(); return fail(v, throwEx); }
      if (topmostAutoOrHint() === null) shouldRestoreFocus = true;
      s.mode = effectiveType;
      s.watcher = establishWatcher(() => true, () => hidePopover(el, true, true, false, null), () => true);
    }
    s.prevFocus = null;
    const originallyFocused = active();
    addTop(el);
    if (effectiveType === 'hint' && ancestor && st(ancestor).mode === 'auto') D.hintParent = ancestor;
    s.shownType = originalType;
    setVis(el, 'showing');
    s.trigger = source || null;
    popoverFocusingSteps(el);
    if (shouldRestoreFocus && popoverState(el) !== 'none') s.prevFocus = originallyFocused;
    cleanup();
    queueToggle(s, 'tracker', el, 'closed', 'open', source);
  }

  // https://html.spec.whatwg.org/#popover-focusing-steps
  function popoverFocusingSteps(subject) {
    if (subject.localName === 'dialog') return dialogFocusingSteps(subject);
    if (hasA(subject, 'autofocus')) focusEl(subject);
    else focusAutofocusDelegate(subject);
  }

  // https://html.spec.whatwg.org/#hide-popover-algorithm
  function hidePopover(el, focusPrev, fireEvents, throwEx, source) {
    let v = validity(el, true, null);
    if (v !== true) return fail(v, throwEx);
    const s = st(el);
    const nestedHide = s.hiding;
    s.hiding = true;
    if (nestedHide) fireEvents = false;
    D.hidingCount++;
    const cleanup = () => { if (!nestedHide) s.hiding = false; D.hidingCount--; };
    try {
      const inAuto = showingList('auto').includes(el), inHint = showingList('hint').includes(el);
      if (s.mode === 'auto' || s.mode === 'hint') {
        if (inHint) hideStackUntil(el, 'hint', focusPrev, fireEvents);
        if (el === D.hintParent) hideStackUntil(null, 'hint', focusPrev, fireEvents);
        if (inAuto) hideStackUntil(el, 'auto', focusPrev, fireEvents);
        v = validity(el, true, doc);
        if (v !== true) return fail(v, throwEx);
      }
      if (fireEvents) {
        fireToggle(el, 'beforetoggle', 'open', 'closed', source, false);
        v = validity(el, true, doc);
        if (v !== true) return fail(v, throwEx);
      }
      removeTop(el);
      s.trigger = null;
      s.mode = null;
      s.shownType = null;
      setVis(el, 'hidden');
      if (el === D.hintParent || showingList('hint').length === 0) D.hintParent = null;
      if (fireEvents) queueToggle(s, 'tracker', el, 'open', 'closed', source);
      const prev = s.prevFocus;
      if (prev) {
        s.prevFocus = null;
        const a = active();
        if (focusPrev && a && shadowIncludingInclusiveDescendant(a, el)) restoreFocus(prev);
      }
      if (s.watcher) { destroyWatcher(s.watcher); s.watcher = null; }
    } finally {
      cleanup();
    }
  }

  // ------------------------------------------------------------------ popover IDL
  const def = (P, name, d) => Object.defineProperty(P, name, Object.assign({ configurable: true, enumerable: true }, d));
  const method = (P, name, fn) => Object.defineProperty(P, name, { value: fn, writable: true, configurable: true, enumerable: true });
  def(HE.prototype, 'popover', {
    get() { const s = popoverState(this); return s === 'none' ? null : s; },
    set(v) { if (v === null || v === undefined) delA(this, 'popover'); else setA(this, 'popover', String(v)); },
  });
  method(HE.prototype, 'showPopover', function showPopover_(options = undefined) {
    const source = options && options.source !== undefined ? options.source : null;
    showPopover(this, true, source);
  });
  method(HE.prototype, 'hidePopover', function hidePopover_() { hidePopover(this, true, true, true, null); });
  method(HE.prototype, 'togglePopover', function togglePopover(options = undefined) {
    let force = null, source = null;
    if (typeof options === 'boolean') force = options;
    else if (options && typeof options === 'object') {
      if (options.force !== undefined) force = !!options.force;
      if (options.source !== undefined) source = options.source;
    }
    const s = st(this);
    if (s.vis === 'showing' && (force === null || force === false)) hidePopover(this, true, true, true, null);
    else if (force === null || force === true) showPopover(this, true, source);
    else checkValidity(this, s.vis === 'showing', null);
    return st(this).vis === 'showing';
  });

  // ------------------------------------------------------------------ invokers
  // Element reflection (https://html.spec.whatwg.org/#reflecting-content-attributes-in-idl-attributes,
  // Element?): an explicitly set element counts while the attribute still holds the "" it
  // wrote, and only when it is in the element's tree or a shadow-including ancestor tree.
  const explicit = new WeakMap(); // element -> { attr -> element }
  function attrAssociated(el, a) {
    const v = getA(el, a);
    if (v === null) return null;
    const ex = explicit.get(el);
    const target = ex && ex[a];
    if (target && v === '') {
      const troot = target.getRootNode();
      for (let r = el.getRootNode(); r; r = r.host ? r.host.getRootNode() : null) if (r === troot) return target;
      return null;
    }
    if (v === '') return null;
    const root = el.getRootNode();
    if (root === doc) return doc.getElementById(v);
    if (root.nodeType !== 1 && root.nodeType !== 11) return null;
    for (const e of root.querySelectorAll('[id]')) if (getA(e, 'id') === v) return e;
    return null;
  }
  function reflectElement(P, name, a) {
    def(P, name, {
      get() { return attrAssociated(this, a); },
      set(v) {
        let ex = explicit.get(this);
        if (v === null || v === undefined) { if (ex) delete ex[a]; delA(this, a); return; }
        if (!(v instanceof W.Element)) throw new TypeError(`Failed to set the '${name}' property: The provided value is not of type 'Element'.`);
        if (!ex) explicit.set(this, ex = {});
        ex[a] = v;
        setA(this, a, '');
      },
    });
  }
  const enumGetter = (a, kws, dflt) => function () { const v = getA(this, a); if (v === null) return dflt; const l = lower(v); return kws.includes(l) ? l : dflt; };
  for (const C of [W.HTMLButtonElement, W.HTMLInputElement]) {
    if (!C) continue;
    reflectElement(C.prototype, 'popoverTargetElement', 'popovertarget');
    def(C.prototype, 'popoverTargetAction', { get: enumGetter('popovertargetaction', ['toggle', 'show', 'hide'], 'toggle'), set(v) { setA(this, 'popovertargetaction', String(v)); } });
  }
  const COMMANDS = ['toggle-popover', 'show-popover', 'hide-popover', 'close', 'request-close', 'show-modal'];
  // https://html.spec.whatwg.org/#attr-button-command: a keyword, a custom "--x" command, or unknown.
  function commandOf(el) {
    const v = getA(el, 'command');
    if (v === null) return '';
    if (v.startsWith('--')) return v;
    const l = lower(v);
    return COMMANDS.includes(l) ? l : '';
  }
  if (W.HTMLButtonElement) {
    const P = W.HTMLButtonElement.prototype;
    reflectElement(P, 'commandForElement', 'commandfor');
    def(P, 'command', { get() { return commandOf(this); }, set(v) { setA(this, 'command', String(v)); } });
  }

  // Helpers from forms.js (form owner, disabled, submit button), set by init().
  let F = null;
  const isButtonish = (n) => isHTML(n) && (n.localName === 'button' || (n.localName === 'input' && ['submit', 'reset', 'button', 'image'].includes(lower(getA(n, 'type') || ''))));

  // https://html.spec.whatwg.org/#popover-target-element
  function popoverTargetElement(node) {
    if (!isButtonish(node) || !F) return null;
    if (F.isDisabled(node)) return null;
    if (F.formOf(node) && F.isSubmitter(node)) return null;
    const p = attrAssociated(node, 'popovertarget');
    if (!p || !isHTML(p) || popoverState(p) === 'none') return null;
    return p;
  }

  // https://html.spec.whatwg.org/#popover-target-attribute-activation-behavior
  function popoverTargetActivation(node, eventTarget) {
    const popover = popoverTargetElement(node);
    if (!popover) return;
    if (eventTarget && shadowIncludingInclusiveDescendant(eventTarget, popover) && popover !== node && shadowIncludingInclusiveDescendant(popover, node)) return;
    const action = node.popoverTargetAction;
    const s = st(popover);
    if (action === 'show' && s.vis === 'showing') return;
    if (action === 'hide' && s.vis === 'hidden') return;
    if (s.vis === 'showing') hidePopover(popover, true, true, false, node);
    else if (validity(popover, false, null) === true) showPopover(popover, false, node);
  }

  // https://html.spec.whatwg.org/#determine-if-a-command-is-valid
  function commandValid(command, target) {
    if (command === '') return false;
    if (command.startsWith('--')) return true;
    if (!isHTML(target)) return false;
    if (command === 'toggle-popover' || command === 'show-popover' || command === 'hide-popover') return true;
    if (target.localName === 'dialog') return command === 'close' || command === 'request-close' || command === 'show-modal';
    return false;
  }
  const optionalValue = (el) => getA(el, 'value');

  // The button activation behavior after the form owner steps (forms.js runs those):
  // https://html.spec.whatwg.org/#the-button-element:activation-behaviour
  function activate(el, ev) {
    const target = el.localName === 'button' ? attrAssociated(el, 'commandfor') : null;
    if (!target) return popoverTargetActivation(el, ev ? ev.target : null);
    const command = commandOf(el);
    if (!commandValid(command, target)) return;
    if (!fire(target, new CommandEvent('command', { command, source: el, cancelable: true }))) return;
    if (!connected(target)) return;
    if (command.startsWith('--')) return;
    if (command === 'hide-popover') {
      if (validity(target, true, null) === true) hidePopover(target, true, true, false, el);
    } else if (command === 'toggle-popover') {
      if (validity(target, false, null) === true) showPopover(target, false, el);
      else if (validity(target, true, null) === true) hidePopover(target, true, true, false, el);
    } else if (command === 'show-popover') {
      if (validity(target, false, null) === true) showPopover(target, false, el);
    } else if (target.localName === 'dialog') {
      // https://html.spec.whatwg.org/#the-dialog-element: command steps
      if (st(target).vis === 'showing') return;
      if (command === 'close' && hasA(target, 'open')) closeDialog(target, optionalValue(el), el);
      else if (command === 'request-close' && hasA(target, 'open')) requestCloseDialog(target, optionalValue(el), el);
      else if (command === 'show-modal' && !hasA(target, 'open')) showModal(target, el);
    }
  }

  // ------------------------------------------------------------------ dialog
  const DialogP = W.HTMLDialogElement && W.HTMLDialogElement.prototype;
  const CLOSEDBY = ['any', 'closerequest', 'none'];
  // https://html.spec.whatwg.org/#computed-closed-by-state
  function closedBy(d) {
    const v = getA(d, 'closedby'), l = v === null ? '' : lower(v);
    if (CLOSEDBY.includes(l)) return l;
    return st(d).modal ? 'closerequest' : 'none';
  }
  const setModal = (d, on) => { st(d).modal = on; setBit(d, 1, on); };

  // https://html.spec.whatwg.org/#dialog-focusing-steps
  function dialogFocusingSteps(subject) {
    N(1173); // no page autofocus after a dialog was shown
    if (hasA(subject, 'autofocus') && tryFocus(subject)) return;
    if (focusDelegate(subject)) return;
    tryFocus(subject);
  }

  // https://html.spec.whatwg.org/#set-the-dialog-close-watcher
  function setDialogWatcher(d) {
    const s = st(d);
    s.dwatcher = establishWatcher(
      (canPreventClose) => fire(d, new W.Event('cancel', { cancelable: canPreventClose })),
      () => closeDialog(d, s.rcValue, s.rcSource),
      () => s.rcEnable || closedBy(d) !== 'none');
  }
  // https://html.spec.whatwg.org/#dialog-setup-steps
  function dialogSetup(d) {
    if (!D.openDialogs.includes(d)) { D.openDialogs.push(d); syncWatched(); }
    if (!st(d).dwatcher) setDialogWatcher(d);
  }
  // https://html.spec.whatwg.org/#dialog-cleanup-steps
  function dialogCleanup(d) {
    const i = D.openDialogs.indexOf(d);
    if (i >= 0) { D.openDialogs.splice(i, 1); syncWatched(); }
    const s = st(d);
    if (s.dwatcher) { destroyWatcher(s.dwatcher); s.dwatcher = null; }
  }

  // https://html.spec.whatwg.org/#dom-dialog-show
  function show(d) {
    const s = st(d);
    if (hasA(d, 'open') && !s.modal) return;
    if (hasA(d, 'open')) throw err('InvalidStateError', 'The dialog is already open as a modal dialog, and therefore cannot be opened as a non-modal dialog.');
    if (!fireToggle(d, 'beforetoggle', 'closed', 'open', null, true)) return;
    if (hasA(d, 'open')) return;
    queueToggle(s, 'dtracker', d, 'closed', 'open', null);
    setA(d, 'open', '');
    s.prevFocus = active();
    hidePopoversUntil(topmostPopoverAncestor(d, null, false), false, true);
    dialogFocusingSteps(d);
  }

  // https://html.spec.whatwg.org/#show-a-modal-dialog
  function showModal(d, source) {
    const s = st(d);
    if (hasA(d, 'open') && s.modal) return;
    if (hasA(d, 'open')) throw err('InvalidStateError', 'The dialog is already open as a non-modal dialog, and therefore cannot be opened as a modal dialog.');
    if (!fullyActive(d)) throw err('InvalidStateError', 'The dialog\'s document is not fully active.');
    if (!connected(d)) throw err('InvalidStateError', 'The dialog is not connected.');
    if (s.vis === 'showing') throw err('InvalidStateError', 'The dialog is already open as a popover.');
    if (!fireToggle(d, 'beforetoggle', 'closed', 'open', source, true)) return;
    if (hasA(d, 'open') || !connected(d) || s.vis === 'showing') return;
    queueToggle(s, 'dtracker', d, 'closed', 'open', source);
    setA(d, 'open', '');
    if (!s.dwatcher) dialogSetup(d); // the attribute change steps did it unless hooks are off
    setModal(d, true);
    // The rest of the document is now inert (BaseDocument::sarko_blocked_by_modal: hit
    // testing and focus); the focused element outside the dialog is blurred below.
    if (!D.top.includes(d)) addTop(d);
    s.prevFocus = active();
    hidePopoversUntil(topmostPopoverAncestor(d, null, false), false, true);
    dialogFocusingSteps(d);
    const a = active();
    if (a && a !== doc.body && !shadowIncludingInclusiveDescendant(a, d)) try { HE.prototype.blur.call(a); } catch (e) {}
  }

  // https://html.spec.whatwg.org/#close-the-dialog
  function closeDialog(d, result, source) {
    const s = st(d);
    if (!hasA(d, 'open')) return;
    fireToggle(d, 'beforetoggle', 'open', 'closed', source, false);
    if (!hasA(d, 'open')) return;
    queueToggle(s, 'dtracker', d, 'open', 'closed', source);
    delA(d, 'open');
    if (s.dwatcher || D.openDialogs.includes(d)) dialogCleanup(d); // attribute change steps (hooks off)
    if (s.modal) removeTop(d);
    const wasModal = s.modal;
    setModal(d, false);
    if (result !== null && result !== undefined) s.returnValue = String(result);
    s.rcValue = null;
    s.rcSource = null;
    if (s.prevFocus) {
      const el = s.prevFocus;
      s.prevFocus = null;
      const a = active();
      if ((a && shadowIncludingInclusiveDescendant(a, d)) || wasModal) restoreFocus(el);
    }
    setTimeout(() => fire(d, new W.Event('close')), 0);
  }

  // https://html.spec.whatwg.org/#dialog-request-close
  function requestCloseDialog(d, returnValue, source) {
    const s = st(d);
    if (!hasA(d, 'open')) return;
    if (!connected(d) || !fullyActive(d)) return;
    if (!s.dwatcher) dialogSetup(d);
    s.rcEnable = true;
    s.rcValue = returnValue;
    s.rcSource = source;
    try { requestCloseWatcher(s.dwatcher, false); } finally { s.rcEnable = false; }
  }

  if (DialogP) {
    def(DialogP, 'open', { get() { return hasA(this, 'open'); }, set(v) { if (v) setA(this, 'open', ''); else delA(this, 'open'); } });
    def(DialogP, 'returnValue', { get() { return st(this).returnValue; }, set(v) { st(this).returnValue = String(v); } });
    def(DialogP, 'closedBy', { get() { return closedBy(this); }, set(v) { setA(this, 'closedby', String(v)); } });
    method(DialogP, 'show', function show_() { show(this); });
    method(DialogP, 'showModal', function showModal_() { showModal(this, null); });
    method(DialogP, 'close', function close(returnValue) { closeDialog(this, returnValue === undefined ? null : String(returnValue), null); });
    method(DialogP, 'requestClose', function requestClose(returnValue) { requestCloseDialog(this, returnValue === undefined ? null : String(returnValue), null); });
  }

  // ------------------------------------------------------------------ light dismiss
  // https://html.spec.whatwg.org/#nearest-inclusive-open-popover
  function nearestOpenPopover(node) {
    for (let n = node; n; n = flatParent(n)) { const s = isHTML(n) ? states.get(n) : null; if (s && (s.mode === 'auto' || s.mode === 'hint') && s.vis === 'showing') return n; }
    return null;
  }
  // https://html.spec.whatwg.org/#popover-target
  function targetPopover(node) {
    if (!isHTML(node)) return null;
    if (node.localName !== 'button') return popoverTargetElement(node);
    if (F && F.isDisabled(node)) return null;
    const target = attrAssociated(node, 'commandfor');
    if (!target) return popoverTargetElement(node);
    if (F && F.formOf(node)) {
      if (F.isSubmitter(node)) return null;
      const t = lower(getA(node, 'type') || '');
      if (t === 'reset' || (t !== 'submit' && t !== 'button')) return null;
    }
    const c = commandOf(node);
    if (c !== 'toggle-popover' && c !== 'hide-popover' && c !== 'show-popover') return null;
    if (!isHTML(target) || popoverState(target) === 'none') return null;
    return target;
  }
  function nearestTargetPopover(node) {
    for (let n = node; n; n = flatParent(n)) {
      const t = targetPopover(n);
      if (t) { const s = st(t); const ps = popoverState(t); if ((ps === 'auto' || ps === 'hint') && s.vis === 'showing') return t; }
    }
    return null;
  }
  function stackPosition(p) {
    if (!p) return 0;
    const hint = showingList('hint'), auto = showingList('auto');
    if (hint.includes(p)) return hint.indexOf(p) + auto.length + 1;
    if (auto.includes(p)) return auto.indexOf(p) + 1;
    return 0;
  }
  // https://html.spec.whatwg.org/#topmost-clicked-popover
  function topmostClickedPopover(node) {
    const clicked = nearestOpenPopover(node), target = nearestTargetPopover(node);
    return stackPosition(clicked) > stackPosition(target) ? clicked : target;
  }
  // https://html.spec.whatwg.org/#popover-light-dismiss
  function lightDismissPopovers(ev, target) {
    if (topmostAutoOrHint() === null) return;
    if (ev.type === 'pointerdown') { D.popoverDown = topmostClickedPopover(target); return; }
    const ancestor = topmostClickedPopover(target);
    const same = ancestor === D.popoverDown;
    D.popoverDown = null;
    if (!same) return;
    hidePopoversUntil(ancestor, false, true);
  }
  // https://html.spec.whatwg.org/#nearest-clicked-dialog
  function nearestClickedDialog(ev, target) {
    if (isHTML(target) && target.localName === 'dialog' && hasA(target, 'open') && st(target).modal) {
      const r = target.getBoundingClientRect();
      if (ev.clientX < r.left || ev.clientX > r.right || ev.clientY < r.top || ev.clientY > r.bottom) return null;
    }
    for (let n = target; n; n = flatParent(n)) if (isHTML(n) && n.localName === 'dialog' && hasA(n, 'open')) return n;
    return null;
  }
  // https://html.spec.whatwg.org/#light-dismiss-open-dialogs
  function lightDismissDialogs(ev, target) {
    if (!D.openDialogs.length) return;
    const ancestor = nearestClickedDialog(ev, target);
    if (ev.type === 'pointerdown') { D.dialogDown = ancestor; return; }
    const same = ancestor === D.dialogDown;
    D.dialogDown = null;
    if (!same) return;
    const top = D.openDialogs[D.openDialogs.length - 1];
    if (ancestor === top || closedBy(top) !== 'any') return;
    if (st(top).dwatcher) requestCloseWatcher(st(top).dwatcher, false);
  }
  function onPointer(ev) {
    if (!ev.isTrusted) return;
    historyActivation = true;
    // The un-retargeted target (shadow-dom keeps it as __origin).
    const target = ev.__origin || ev.target;
    if (!target || target.nodeType === undefined) return;
    try { lightDismissPopovers(ev, target); lightDismissDialogs(ev, target); } catch (e) { report(e); }
  }
  W.addEventListener('pointerdown', onPointer, true);
  W.addEventListener('pointerup', onPointer, true);
  // A close request: Escape that the page did not cancel (checked once the dispatch is over).
  W.addEventListener('keydown', (ev) => {
    if (!ev.isTrusted) return;
    if (ev.key !== 'Escape') { historyActivation = true; return; }
    queueMicrotask(() => { if (!ev.defaultPrevented) try { processCloseWatchers(); } catch (e) { report(e); } });
  }, true);

  // ------------------------------------------------------------------ details
  // https://html.spec.whatwg.org/#the-details-element: details name groups (exclusive
  // accordions) and the coalesced toggle event.
  function detailsGroup(el) {
    const name = getA(el, 'name');
    if (!name) return [];
    const root = el.getRootNode();
    if (!root.querySelectorAll) return [];
    const out = [];
    for (const d of root.querySelectorAll('details[name]')) if (d !== el && getA(d, 'name') === name) out.push(d);
    return out;
  }
  function detailsAttributeChanged(el, attr, had, now) {
    if (attr === 'name') {
      // Ensure details exclusivity by closing the given element if needed.
      if (hasA(el, 'open') && detailsGroup(el).some((d) => hasA(d, 'open'))) delA(el, 'open');
      return;
    }
    if (had === now) return;
    queueToggle(st(el), 'xtracker', el, had ? 'open' : 'closed', now ? 'open' : 'closed', null);
    // Ensure details exclusivity by closing other elements.
    if (now) for (const d of detailsGroup(el)) if (hasA(d, 'open')) delA(d, 'open');
  }

  // ------------------------------------------------------------------ DOM hooks
  // Called by src/html/mod.rs: (0) after a removal while elements are watched; (id, name)
  // after the popover attribute of a watched element or the open attribute of a dialog changed.
  W.__sarko_html_hook = (id, name) => {
    try {
      if (name === 'states') { if (W.__sarko_states) W.__sarko_states(id < 0 ? null : wrap(id)); return; }
      if (!name) {
        for (const d of [...detachedDialogs]) {
          if (!connected(d)) continue;
          // dialog insertion steps
          detachedDialogs.delete(d);
          syncWatched();
          if (hasA(d, 'open') && fullyActive(d)) dialogSetup(d);
        }
        for (const el of [...watched]) {
          if (connected(el) || detachedDialogs.has(el)) continue;
          // https://html.spec.whatwg.org/#the-popover-attribute: removing steps
          if (popoverState(el) !== 'none' && st(el).vis === 'showing') hidePopover(el, false, false, false, null);
          // dialog removing steps
          if (el.localName === 'dialog') {
            if (hasA(el, 'open')) { dialogCleanup(el); detachedDialogs.add(el); syncWatched(); }
            removeTop(el);
            setModal(el, false);
          }
          removeTop(el);
        }
        return;
      }
      const [attr, hadFlag] = name.split(':');
      const had = hadFlag === '1';
      if (attr === 'popover') {
        for (const el of watched) {
          if (el.__sarko_id !== id) continue;
          // popover attribute change steps: a state change hides a showing popover.
          const s = st(el);
          if (s.vis === 'showing' && s.shownType !== null && popoverState(el) !== s.shownType) hidePopover(el, true, true, false, null);
          return;
        }
        return;
      }
      const el = wrap(id);
      if (!el) return;
      const now = hasA(el, attr);
      if (el.localName === 'dialog' && attr === 'open') {
        // https://html.spec.whatwg.org/#the-dialog-element: attribute change steps
        if (!now && had) { dialogCleanup(el); if (detachedDialogs.delete(el)) syncWatched(); }
        if (now && !had && connected(el) && fullyActive(el)) dialogSetup(el);
      } else if (el.localName === 'details') {
        detailsAttributeChanged(el, attr, had, now);
      }
    } catch (e) {
      report(e);
    }
  };

  // forms.js: the button/input activation behavior after its form owner steps.
  W.__sarko_html = { activate, init(f) { F = f; }, isActive, consumeActivation };
})();
