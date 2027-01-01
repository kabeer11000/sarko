// Editing stream (src/editing, tasks/editing.md): thin bindings for the native DOM Range
// (live ranges updated on every mutation), StaticRange, the Selection API, CharacterData
// data methods, Text.splitText, Node.normalize and document.execCommand / queryCommand*.
// Every algorithm is native (ops 850..=899, listed in src/editing/mod.rs); this file only
// converts arguments (WebIDL) and maps error codes to DOMExceptions.
(function (N) {
  const wrap = globalThis.__sarko_wrap;
  const NodeC = globalThis.Node;
  const ERR = { '-101': 'IndexSizeError', '-102': 'InvalidNodeTypeError', '-103': 'WrongDocumentError', '-104': 'HierarchyRequestError', '-105': 'NotFoundError', '-106': 'InvalidStateError', '-107': 'NotSupportedError', '-108': 'InvalidAccessError', '-109': 'SyntaxError' };
  const chk = (v) => {
    if (typeof v === 'number' && v <= -100) throw new DOMException('The operation is not valid (' + ERR[v] + ').', ERR[v]);
    return v;
  };
  const need = (args, n, what) => { if (args.length < n) throw new TypeError("Failed to execute '" + what + "': " + n + ' argument(s) required, but only ' + args.length + ' present.'); };
  // A node of another document's realm (an iframe): outside every tree native ranges see.
  const FOREIGN = { foreign: true };
  const node = (n, what, doctypeOk) => {
    if (!(n instanceof NodeC) && n !== null && typeof n === 'object' && typeof n.__sarko_id === 'number' && typeof n.nodeType === 'number') throw FOREIGN;
    if (!(n instanceof NodeC) || typeof n.__sarko_id !== 'number') throw new TypeError("Failed to execute '" + what + "': parameter is not of type 'Node'.");
    if (n.nodeType === 10 && !doctypeOk) throw new DOMException('The node is a doctype.', 'InvalidNodeTypeError');
    return n.__sarko_id;
  };
  const u32 = (v) => { v = Number(v); return Number.isFinite(v) ? ((Math.trunc(v) % 4294967296) + 4294967296) % 4294967296 : 0; };
  const u16 = (v) => u32(v) % 65536;

  // selectionchange: queued (once) whenever the selection's version moved.
  // https://w3c.github.io/selection-api/#scheduling-selectionchange-event
  let seen = 0, queued = false;
  const bump = () => {
    const v = N(873)[2];
    if (v === seen) return;
    seen = v;
    if (queued) return;
    queued = true;
    setTimeout(() => { queued = false; document.dispatchEvent(new Event('selectionchange', { bubbles: false, cancelable: false })); }, 0);
  };

  // ------------------------------------------------------------------ ranges
  const RID = new WeakMap(); // Range -> native slot
  const MOVED = new WeakMap(); // Range -> the other realm's range it was re-rooted as
  const HOME = Symbol.for('sarko.range'); // the range that holds this one's boundaries
  const parseFragment = globalThis.__sarko_parse_fragment; // webstd/shadow.js
  delete globalThis.__sarko_parse_fragment;
  const gone = new FinalizationRegistry((id) => N(851, id));
  const rid = (r) => { const id = RID.get(r); if (id === undefined) throw new TypeError('Illegal invocation'); return id; };
  const fromSlot = (id) => { const r = Object.create(Range.prototype); RID.set(r, id); gone.register(r, id); N(868, id); return r; };
  const pts = (r) => N(852, rid(r));

  // A StaticRange keeps its own boundary points (_s); a live Range's are native.
  class AbstractRange {
    constructor() { throw new TypeError('Illegal constructor'); }
    get startContainer() { return this._s ? this._s[0] : wrap(pts(this)[0]); }
    get startOffset() { return this._s ? this._s[1] : pts(this)[1]; }
    get endContainer() { return this._s ? this._s[2] : wrap(pts(this)[2]); }
    get endOffset() { return this._s ? this._s[3] : pts(this)[3]; }
    get collapsed() { const s = this._s; if (s) return s[0] === s[2] && s[1] === s[3]; const p = pts(this); return p[0] === p[2] && p[1] === p[3]; }
  }
  class StaticRange extends AbstractRange {
    constructor(init) {
      if (arguments.length < 1 || init == null || typeof init !== 'object') throw new TypeError("Failed to construct 'StaticRange': 1 argument required.");
      for (const k of ['startContainer', 'startOffset', 'endContainer', 'endOffset']) if (init[k] === undefined) throw new TypeError("Failed to construct 'StaticRange': required member " + k + ' is undefined.');
      const sc = init.startContainer, ec = init.endContainer;
      for (const n of [sc, ec]) {
        if (!(n instanceof NodeC)) throw new TypeError("Failed to construct 'StaticRange': container is not a Node.");
        if (n.nodeType === 10 || n.nodeType === 2) throw new DOMException('Invalid container.', 'InvalidNodeTypeError');
      }
      const o = Object.create(new.target.prototype);
      Object.defineProperties(o, { _s: { value: [sc, u32(init.startOffset), ec, u32(init.endOffset)] } });
      return o;
    }
  }

  class Range extends AbstractRange {
    constructor() { const o = Object.create(new.target.prototype); const id = N(850); RID.set(o, id); gone.register(o, id); return o; }
    get commonAncestorContainer() {
      const p = pts(this);
      let a = wrap(p[0]);
      const b = wrap(p[2]);
      while (a && !a.contains(b)) a = a.parentNode;
      return a;
    }
    setStart(n, o) { need(arguments, 2, 'setStart'); chk(N(853, rid(this), 0, node(n, 'setStart'), u32(o))); }
    setEnd(n, o) { need(arguments, 2, 'setEnd'); chk(N(853, rid(this), 1, node(n, 'setEnd'), u32(o))); }
    setStartBefore(n) { need(arguments, 1, 'setStartBefore'); chk(N(854, rid(this), 0, node(n, 'setStartBefore'))); }
    setStartAfter(n) { need(arguments, 1, 'setStartAfter'); chk(N(854, rid(this), 1, node(n, 'setStartAfter'))); }
    setEndBefore(n) { need(arguments, 1, 'setEndBefore'); chk(N(854, rid(this), 2, node(n, 'setEndBefore'))); }
    setEndAfter(n) { need(arguments, 1, 'setEndAfter'); chk(N(854, rid(this), 3, node(n, 'setEndAfter'))); }
    collapse(toStart) { N(855, rid(this), toStart ? 1 : 0); }
    selectNode(n) { need(arguments, 1, 'selectNode'); chk(N(856, rid(this), node(n, 'selectNode'), 0)); }
    selectNodeContents(n) { need(arguments, 1, 'selectNodeContents'); chk(N(856, rid(this), node(n, 'selectNodeContents'), 1)); }
    compareBoundaryPoints(how, src) {
      need(arguments, 2, 'compareBoundaryPoints');
      // A range rooted in another document: a different tree.
      if (MOVED.has(src)) throw new DOMException('The ranges are in different trees.', 'WrongDocumentError');
      const other = rid(src);
      return chk(N(857, rid(this), u16(how), other));
    }
    comparePoint(n, o) {
      need(arguments, 2, 'comparePoint');
      if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'comparePoint': parameter 1 is not of type 'Node'.");
      if (n.nodeType === 10) throw new DOMException('doctype', 'InvalidNodeTypeError');
      return chk(N(858, rid(this), n.__sarko_id, u32(o)));
    }
    isPointInRange(n, o) {
      need(arguments, 2, 'isPointInRange');
      if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'isPointInRange': parameter 1 is not of type 'Node'.");
      if (n.nodeType === 10) throw new DOMException('doctype', 'InvalidNodeTypeError');
      return chk(N(859, rid(this), n.__sarko_id, u32(o))) === 1;
    }
    intersectsNode(n) {
      need(arguments, 1, 'intersectsNode');
      if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'intersectsNode': parameter 1 is not of type 'Node'.");
      return N(860, rid(this), n.__sarko_id);
    }
    deleteContents() { const id = rid(this); logged(() => chk(N(862, id))); bump(); }
    extractContents() { const id = rid(this); const f = wrap(logged(() => chk(N(863, id)))); bump(); return f; }
    cloneContents() { return wrap(chk(N(864, rid(this)))); }
    insertNode(n) { need(arguments, 1, 'insertNode'); if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'insertNode': parameter 1 is not of type 'Node'."); const id = rid(this); logged(() => chk(N(865, id, n.__sarko_id))); bump(); }
    surroundContents(n) { need(arguments, 1, 'surroundContents'); if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'surroundContents': parameter 1 is not of type 'Node'."); const id = rid(this); logged(() => chk(N(866, id, n.__sarko_id))); bump(); }
    cloneRange() { const id = N(867, rid(this)); const r = Object.create(Range.prototype); RID.set(r, id); gone.register(r, id); return r; }
    detach() {}
    toString() { return N(861, rid(this)); }
    // https://html.spec.whatwg.org/multipage/dynamic-markup-insertion.html#dom-range-createcontextualfragment
    // (webstd/shadow.js parses; the fragment's scripts run when it is inserted).
    createContextualFragment(html) {
      need(arguments, 1, 'createContextualFragment');
      const n = this.startContainer;
      return parseFragment(n.nodeType === 1 ? n : n.parentElement, String(html), true, n.ownerDocument || n);
    }
    getClientRects() { const r = this.getBoundingClientRect(); return r.width || r.height ? [r] : []; }
    getBoundingClientRect() {
      // ponytail: the box of the innermost element holding the range, not the text's glyph
      // boxes; needs inline layout positions from Blitz.
      let n = this.commonAncestorContainer;
      while (n && n.nodeType !== 1) n = n.parentNode;
      return n ? n.getBoundingClientRect() : new DOMRect(0, 0, 0, 0);
    }
  }
  for (const o of [Range, Range.prototype]) Object.assign(o, { START_TO_START: 0, START_TO_END: 1, END_TO_END: 2, END_TO_START: 3 });

  // ------------------------------------------------------------------ CharacterData, Text
  const CD = globalThis.CharacterData.prototype;
  const cd = (t) => { if (!(t instanceof NodeC) || (t.nodeType !== 3 && t.nodeType !== 8 && t.nodeType !== 7)) throw new TypeError('Illegal invocation'); return t.__sarko_id; };
  // MutationObserver records (platform.js keeps the observer registry).
  const moQueue = globalThis.__sarko_mo_queue;
  delete globalThis.__sarko_mo_queue;
  // Native edits (execCommand, Range mutators) change the tree without the wrapped DOM
  // members: log them natively and queue their records.
  const logged = (run) => {
    if (!moQueue?.observing()) return run();
    N(898, 0);
    try { return run(); } finally {
      const v = N(898, 1);
      for (let i = 0; i < v.length; i += 5) {
        const [kind, t, n, prev, next] = v.slice(i, i + 5), k = i / 5;
        const at = (id) => (id < 0 ? null : wrap(id));
        if (kind < 2) moQueue('childList', wrap(t), { [kind ? 'addedNodes' : 'removedNodes']: [wrap(n)], previousSibling: at(prev), nextSibling: at(next) }, (o) => o.childList);
        else if (kind === 2) moQueue('characterData', wrap(t), { oldValue: N(898, 2, k) }, (o) => o.characterData);
        else {
          const name = N(898, 3, k);
          moQueue('attributes', wrap(t), { attributeName: name, oldValue: N(898, 2, k) }, (o) => o.attributes && (!o.attributeFilter || o.attributeFilter.includes(name)));
        }
      }
      N(898, 4);
    }
  };
  const cdChange = (t, op) => {
    const old = moQueue ? t.data : null;
    chk(op());
    if (moQueue) moQueue('characterData', t, { oldValue: old }, (o) => o.characterData);
    bump();
  };
  // substringData stays in JS: the data is a JS string and may split surrogate pairs.
  CD.substringData = function (o, c) {
    need(arguments, 2, 'substringData');
    cd(this);
    const d = this.data;
    o = u32(o);
    if (o > d.length) throw new DOMException('The offset is greater than the length.', 'IndexSizeError');
    return d.substring(o, o + u32(c));
  };
  CD.appendData = function (s) { need(arguments, 1, 'appendData'); const id = cd(this); cdChange(this, () => N(870, id, this.length, 0, String(s))); };
  CD.insertData = function (o, s) { need(arguments, 2, 'insertData'); const id = cd(this); cdChange(this, () => N(870, id, u32(o), 0, String(s))); };
  CD.deleteData = function (o, c) { need(arguments, 2, 'deleteData'); const id = cd(this); cdChange(this, () => N(870, id, u32(o), u32(c), '')); };
  CD.replaceData = function (o, c, s) { need(arguments, 3, 'replaceData'); const id = cd(this); cdChange(this, () => N(870, id, u32(o), u32(c), String(s))); };
  Object.defineProperty(CD, 'length', { get() { return this.data.length; }, configurable: true });
  const TP = globalThis.Text.prototype;
  TP.splitText = function (o) { need(arguments, 1, 'splitText'); const id = cd(this); const t = wrap(chk(logged(() => N(871, id, u32(o))))); bump(); return t; };
  Object.defineProperty(TP, 'wholeText', {
    get() {
      let a = this;
      while (a.previousSibling && a.previousSibling.nodeType === 3) a = a.previousSibling;
      let s = '';
      for (let n = a; n && n.nodeType === 3; n = n.nextSibling) s += n.data;
      return s;
    },
    configurable: true,
  });
  NodeC.prototype.normalize = function () { const id = this.__sarko_id; logged(() => N(872, id)); bump(); };

  // ------------------------------------------------------------------ Selection
  let cached = { id: -1, obj: null };
  const selRange = () => {
    const id = N(873)[0];
    if (id < 0) return null;
    if (cached.id !== id) cached = { id, obj: fromSlot(id) };
    return cached.obj;
  };
  const sp = () => { const r = selRange(); return r ? { p: pts(r), dir: N(873)[1] } : null; };
  const done = (v) => { chk(v); bump(); };
  class Selection {
    constructor() { throw new TypeError('Illegal constructor'); }
    get anchorNode() { const s = sp(); return s ? wrap(s.dir === 2 ? s.p[2] : s.p[0]) : null; }
    get anchorOffset() { const s = sp(); return s ? (s.dir === 2 ? s.p[3] : s.p[1]) : 0; }
    get focusNode() { const s = sp(); return s ? wrap(s.dir === 2 ? s.p[0] : s.p[2]) : null; }
    get focusOffset() { const s = sp(); return s ? (s.dir === 2 ? s.p[1] : s.p[3]) : 0; }
    get isCollapsed() { const s = sp(); return !s || (s.p[0] === s.p[2] && s.p[1] === s.p[3]); }
    get rangeCount() { return N(873)[0] < 0 ? 0 : 1; }
    get type() { const s = sp(); return !s ? 'None' : s.p[0] === s.p[2] && s.p[1] === s.p[3] ? 'Caret' : 'Range'; }
    get direction() { const s = sp(); return !s || (s.p[0] === s.p[2] && s.p[1] === s.p[3]) ? 'none' : s.dir === 2 ? 'backward' : s.dir === 1 ? 'forward' : 'none'; }
    getRangeAt(i) {
      need(arguments, 1, 'getRangeAt');
      const r = selRange();
      if (!r || u32(i) !== 0) throw new DOMException('The index is not in the allowed range.', 'IndexSizeError');
      return r;
    }
    getComposedRanges() {
      const r = selRange();
      return r ? [new StaticRange({ startContainer: r.startContainer, startOffset: r.startOffset, endContainer: r.endContainer, endOffset: r.endOffset })] : [];
    }
    addRange(r) {
      need(arguments, 1, 'addRange');
      r = r?.[HOME]?.() ?? r;
      // Another realm's range: rooted in another document, so it is not added.
      if (!RID.has(r) && typeof r?.[HOME] === 'function') return;
      const id = rid(r);
      if (N(873)[0] >= 0) return;
      N(874, id);
      if (N(873)[0] === id) cached = { id, obj: r };
      bump();
    }
    removeRange(r) { need(arguments, 1, 'removeRange'); r = r?.[HOME]?.() ?? r; done(N(875, rid(r))); }
    removeAllRanges() { N(876); bump(); }
    empty() { this.removeAllRanges(); }
    collapse(n, o) {
      need(arguments, 1, 'collapse');
      if (n === null) { N(876); bump(); return; }
      done(N(877, node(n, 'collapse'), u32(o)));
    }
    setPosition(n, o) { need(arguments, 1, 'setPosition'); return this.collapse(n, o); }
    collapseToStart() { done(N(884, 0)); }
    collapseToEnd() { done(N(884, 1)); }
    extend(n, o) {
      need(arguments, 1, 'extend');
      const id = node(n, 'extend', true);
      // Outside this document: nothing happens (checked before the doctype rule).
      if (n.nodeType === 10 && n.getRootNode() === document) throw new DOMException('The node is a doctype.', 'InvalidNodeTypeError');
      done(N(878, id, u32(o)));
    }
    setBaseAndExtent(a, ao, f, fo) { need(arguments, 4, 'setBaseAndExtent'); done(N(879, node(a, 'setBaseAndExtent', true), u32(ao), node(f, 'setBaseAndExtent', true), u32(fo))); }
    selectAllChildren(n) { need(arguments, 1, 'selectAllChildren'); done(N(880, node(n, 'selectAllChildren'))); }
    deleteFromDocument() { done(logged(() => N(881))); }
    containsNode(n, partial) {
      need(arguments, 1, 'containsNode');
      if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'containsNode': parameter 1 is not of type 'Node'.");
      return N(885, n.__sarko_id, partial ? 1 : 0);
    }
    modify(alter, dir, gran) { N(882, String(alter), String(dir), String(gran)); bump(); }
    toString() { return N(883); }
  }
  // Another realm's node (an iframe): native ranges hold one document's nodes, so a range
  // given one is rooted there instead, as a range of that realm which this one forwards to.
  const foreignSafe = (proto, names, onForeign) => {
    for (const k of names) {
      const f = proto[k];
      const safe = { [k](...a) { try { return f.apply(this, a); } catch (e) { if (e !== FOREIGN) throw e; return onForeign(this, k, a); } } }[k];
      proto[k] = Object.defineProperty(safe, 'length', { value: f.length });
    }
  };
  foreignSafe(Range.prototype, ['setStart', 'setEnd', 'setStartBefore', 'setStartAfter', 'setEndBefore', 'setEndAfter', 'selectNode', 'selectNodeContents'],
    (r, k, a) => {
      rid(r);
      const to = (a[0].ownerDocument || a[0]).createRange();
      to[k](...a);
      if (selRange() === r) { N(876); bump(); }
      MOVED.set(r, to);
    });
  // AbstractRange's too: startContainer and friends are a moved range's.
  for (const proto of [AbstractRange.prototype, Range.prototype]) {
    for (const k of Object.getOwnPropertyNames(proto)) {
      if (k === 'constructor') continue;
      const d = Object.getOwnPropertyDescriptor(proto, k);
      // Accessor and method shorthands keep the interface's function names; lengths are copied.
      if (d.get) {
        const { get } = Object.getOwnPropertyDescriptor({ get [k]() { const to = MOVED.get(this); return to ? to[k] : d.get.call(this); } }, k);
        Object.defineProperty(proto, k, { ...d, get });
      } else if (typeof d.value === 'function') {
        const f = d.value;
        const forward = { [k](...a) { const to = MOVED.get(this); return to ? to[k](...a) : f.apply(this, a); } }[k];
        Object.defineProperty(proto, k, { ...d, value: Object.defineProperty(forward, 'length', { value: f.length }) });
      }
    }
  }
  Object.defineProperty(Range.prototype, HOME, { value() { return MOVED.get(this)?.[HOME]() ?? this; } });
  foreignSafe(Selection.prototype, ['collapse', 'setPosition', 'extend', 'setBaseAndExtent', 'selectAllChildren'], () => undefined);
  const selection = Object.create(Selection.prototype);
  globalThis.getSelection = () => selection;
  document.getSelection = () => selection;
  // Chrome's ShadowRoot.getSelection (DevTools reads every caret through it): the document's.
  if (globalThis.ShadowRoot) globalThis.ShadowRoot.prototype.getSelection = () => selection;

  // ------------------------------------------------------------------ execCommand
  // The native side needs designMode too (navigator.js keeps the value and runs first).
  const design = Object.getOwnPropertyDescriptor(document, 'designMode');
  if (design?.set) Object.defineProperty(document, 'designMode', { get: design.get, set(v) { design.set.call(this, v); N(899, this.designMode === 'on' ? 1 : 0); }, enumerable: design.enumerable, configurable: true });
  const ex = (op, cmd, v) => { const r = N(op, String(cmd), v === undefined ? '' : String(v)); return chk(r); };
  // The editing host of n: the outermost contenteditable ancestor below a "false" one.
  const ceState = (e) => {
    const v = e.getAttribute('contenteditable');
    return v === null || /^inherit$/i.test(v) ? null : !/^false$/i.test(v) && (v === '' || /^(true|plaintext-only)$/i.test(v));
  };
  const hostOf = (n) => {
    let host = null;
    for (let e = n && (n.nodeType === 1 ? n : n.parentNode); e && e.nodeType === 1; e = e.parentNode) {
      const v = ceState(e);
      if (v === false) break;
      if (v === true) host = e;
    }
    return host || (document.designMode === 'on' && document.body) || null;
  };
  const fire = (t, type, C, init) => {
    const ev = new C(type, Object.assign({ bubbles: true, composed: true }, init));
    ev.isTrusted = true;
    return t.dispatchEvent(ev);
  };
  // Input Events Level 2 inputType of each command (as browsers fire it for execCommand).
  const INPUT_TYPE = {
    bold: 'formatBold', italic: 'formatItalic', underline: 'formatUnderline', strikethrough: 'formatStrikeThrough',
    superscript: 'formatSuperscript', subscript: 'formatSubscript', backcolor: 'formatBackColor', hilitecolor: 'formatBackColor',
    forecolor: 'formatFontColor', fontname: 'formatFontName', fontsize: 'formatFontSize', justifycenter: 'formatJustifyCenter',
    justifyfull: 'formatJustifyFull', justifyright: 'formatJustifyRight', justifyleft: 'formatJustifyLeft', removeformat: 'formatRemove',
    indent: 'formatIndent', outdent: 'formatOutdent', formatblock: 'formatBlock', inserttext: 'insertText', inserthtml: 'insertHTML',
    insertorderedlist: 'insertOrderedList', insertunorderedlist: 'insertUnorderedList', insertlinebreak: 'insertLineBreak',
    insertparagraph: 'insertParagraph', inserthorizontalrule: 'insertHorizontalRule', insertimage: 'insertImage', createlink: 'insertLink',
    unlink: '', delete: 'deleteContentBackward', forwarddelete: 'deleteContentForward', undo: 'historyUndo', redo: 'historyRedo',
  };
  const COLOR_KEYWORDS = /^(inherit|initial|reset|currentcolor|unset|revert)$/i;
  const colorData = (v) => {
    if (COLOR_KEYWORDS.test(v)) return v.toLowerCase();
    // An invalid value leaves the probe with its parent's (unlikely) color: kept as given.
    const outer = document.createElement('span'), probe = document.createElement('span');
    outer.style.color = 'rgb(1, 2, 3)';
    probe.style.color = v;
    outer.appendChild(probe);
    (document.body || document.documentElement).appendChild(outer);
    const c = getComputedStyle(probe).color;
    outer.remove();
    return c === 'rgb(1, 2, 3)' ? v : c;
  };
  const inputData = (c, value) => {
    if (c === 'inserttext' || c === 'inserthtml' || c === 'createlink' || c === 'fontname') return value;
    if (c === 'forecolor' || c === 'backcolor' || c === 'hilitecolor') return colorData(value);
    return null;
  };

  // copy / cut / paste: the clipboard event, then its default action.
  // https://w3c.github.io/clipboard-apis/#clipboard-actions
  // source 0: the user (keys), 1: script (execCommand; reading asks the embedder's policy).
  const clipAction = (type, source) => {
    const t = hostOf(selection.anchorNode) || (selection.anchorNode && selection.anchorNode.parentElement) || document.activeElement || document.body;
    const dt = new globalThis.DataTransfer();
    if (type === 'paste') {
      const s = N(896, source, location.origin);
      if (typeof s !== 'string') return false;
      dt.setData('text/plain', s);
    }
    if (!fire(t, type, globalThis.ClipboardEvent, { cancelable: true, clipboardData: dt })) {
      if (type !== 'paste' && dt.types.length) N(897, source, location.origin, dt.getData('text/plain'));
      return true;
    }
    // execCommand (source 1) fires input only, as for every command.
    const noBefore = source === 1;
    if (type === 'paste') return userEdit('insertFromPaste', 'inserttext', dt.getData('text/plain'), dt, null, noBefore), true;
    if (selection.isCollapsed) return true;
    N(897, source, location.origin, String(selection));
    if (type === 'cut' && hostOf(selection.anchorNode)) userEdit('deleteByCut', 'delete', null, null, null, noBefore);
    return true;
  };

  // A focused <input>/<textarea> takes the command first (forms.js `__sarko_textctl`);
  // undefined: not a text control command.
  const TC = globalThis.__sarko_textctl;
  delete globalThis.__sarko_textctl;
  const inControl = (f, cmd, v) => { const el = TC && TC.active(); return el ? f(el, String(cmd).toLowerCase(), v) : undefined; };
  document.execCommand = function (cmd, showUI, value) {
    need(arguments, 1, 'execCommand');
    const c = String(cmd).toLowerCase();
    const t = TC && inControl(TC.exec, c, value);
    if (t !== undefined) return t;
    // Text controls have no rich text settings to change.
    const control = TC?.active();
    if ((c === 'stylewithcss' || c === 'defaultparagraphseparator') && control && !hostOf(control.parentNode)) return false;
    if (c === 'copy' || c === 'cut' || c === 'paste') return clipAction(c, 1);
    const host = hostOf(selection.anchorNode);
    // Browsers fire input for an enabled command even when its value was rejected.
    const enabled = host && c in INPUT_TYPE && N(891, String(cmd), '') === true;
    const r = logged(() => ex(890, cmd, value));
    bump();
    // (A history step that no longer applies changed nothing.)
    if ((r || (enabled && c !== 'undo' && c !== 'redo')) && host && c in INPUT_TYPE) fire(host, 'input', globalThis.InputEvent, { inputType: INPUT_TYPE[c], data: inputData(c, String(value)), dataTransfer: null });
    return r;
  };

  // ------------------------------------------------------------------ user editing
  // Keys in the focused editing host (src/input/keyboard.rs edit_key): beforeinput
  // (cancelable), the command, input. https://w3c.github.io/input-events/
  // The ranges an edit will change (InputEvent.getTargetRanges()): the selection, or for a
  // deletion at a collapsed caret what the deletion removes (`gran`: character / word).
  const staticOf = (r) => new StaticRange({ startContainer: r.startContainer, startOffset: r.startOffset, endContainer: r.endContainer, endOffset: r.endOffset });
  // Target ranges of a deletion (getTargetRanges()), as Blink computes them (WPT
  // input-events/*-get-target-ranges-*): the removed content, plus the collapsible white-space
  // that a block join or a removed line break would make visible.
  const WS = /^[ \t\n\r\f]*$/;
  const isText = (n) => n.nodeType === 3;
  const indexOf = (n) => { let i = 0; while ((n = n.previousSibling)) i++; return i; };
  const lengthOf = (n) => (n.nodeType === 1 ? n.childNodes.length : n.data.length);
  const isPre = (t) => /^(pre|pre-wrap|break-spaces|pre-line)$/.test(getComputedStyle(t.parentNode).whiteSpace);
  const isBlockEl = (n) => n.nodeType === 1 && !/^(inline|contents|ruby|none)/.test(getComputedStyle(n).display);
  const isAtom = (n) => n.nodeType === 1 && (/^(br|img|hr|input|select|textarea|video|audio|canvas|iframe|object|embed|svg)$/i.test(n.localName) || ceState(n) === false);
  const trimmedEnd = (t) => (isPre(t) ? t.data.length : t.data.replace(/[ \t\n\r\f]+$/, '').length);
  const leadingWs = (t) => (isPre(t) ? 0 : /^[ \t\n\r\f]*/.exec(t.data)[0].length);
  // A <br> with nothing after it in its block paints no line.
  const paddingBr = (br, host) => {
    for (let n = br; n !== host && !isBlockEl(n); n = n.parentNode) {
      for (let x = n.nextSibling; x; x = x.nextSibling) {
        if (isText(x) ? !WS.test(x.data) : x.nodeType === 1) return isBlockEl(x);
      }
    }
    return true;
  };
  // The next thing a caret at (n, o) would delete going `back` or forward: a character of a
  // text node or an atom, and whether a block boundary lies between.
  function nextContent(host, n, o, back) {
    let crossed = false, lineEnd = null;
    for (;;) {
      if (isText(n)) {
        const rest = back ? n.data.slice(0, o) : n.data.slice(o);
        // White-space at the edge of a block is not rendered.
        if (rest && !(WS.test(rest) && !isPre(n) && (crossed || atEdge(host, n, back)))) return { n, o, crossed, lineEnd };
      } else if (back ? o > 0 : o < n.childNodes.length) {
        const c = n.childNodes[back ? o - 1 : o];
        if (isAtom(c)) {
          if (c.localName === 'br' && paddingBr(c, host) && !(back && crossed)) {
            if (!back) lineEnd = lineEnd || [n, o];
            o += back ? -1 : 1;
            continue;
          }
          return { atom: c, crossed, lineEnd };
        }
        if (c.nodeType === 1 || isText(c)) {
          if (isBlockEl(c)) crossed = true;
          n = c;
          o = back ? lengthOf(c) : 0;
        } else o += back ? -1 : 1;
        continue;
      }
      if (n === host || !n.parentNode) return null;
      if (isBlockEl(n)) crossed = true;
      o = indexOf(n) + (back ? 0 : 1);
      n = n.parentNode;
    }
  }
  // Nothing rendered lies between text node t and its block's start (back) / end.
  function atEdge(host, t, back) {
    for (let n = t; n !== host && !isBlockEl(n); n = n.parentNode) {
      const s = back ? n.previousSibling : n.nextSibling;
      if (s) return isBlockEl(s) || (s.nodeType === 1 && (s.localName === 'br' || s.localName === 'hr'));
    }
    return true;
  }
  function deletionRange(host, n, o, back) {
    const caret = [n, o];
    // Backspace in the empty only item of a list removes the list.
    const item = isText(n) ? n.parentNode : n;
    if (back && /^li$/.test(item.localName) && !item.textContent && item.childNodes.length <= 1) {
      const list = item.parentNode;
      if (list !== host && /^(ul|ol)$/.test(list.localName) && list.children.length === 1) {
        const i = indexOf(list);
        return [[list.parentNode, i], [list.parentNode, i + 1]];
      }
    }
    const hit = nextContent(host, n, o, back);
    if (!hit) return [caret, caret];
    const { atom, crossed } = hit;
    let { lineEnd } = hit;
    // Between two sibling blocks the join starts at the caret, not before the line's <br>.
    if (lineEnd) {
      const block = (x) => { while (!isBlockEl(x) && x !== host) x = x.parentNode; return x; };
      const a = block(lineEnd[0]), b = block((atom || hit.n).parentNode);
      if (!a.contains(b) && !b.contains(a)) lineEnd = null;
    }
    // A deletion does not reach from outside a table into it, or from cell to cell.
    const cell = (x) => { while (x && !(x.nodeType === 1 && /^(td|th|caption)$/.test(x.localName))) x = x.parentNode; return x; };
    if (cell(n) !== cell(atom || hit.n)) return [caret, caret];
    // Where the caret's own side of the range ends: past the white-space that would show.
    const near = () => {
      // Forward over a line-ending <br>: the range starts before it.
      if (lineEnd) return lineEnd;
      if (!isText(n)) return caret;
      if (back) { const w = leadingWs(n); return [n, WS.test(n.data.slice(0, o)) ? w : o]; }
      return [n, WS.test(n.data.slice(o)) ? trimmedEnd(n) : o];
    };
    if (atom) {
      const p = atom.parentNode;
      let i = indexOf(atom);
      // In a list item every trailing <br> goes with the join.
      if (crossed && back && /^(li|dt|dd)$/.test(p.localName)) while (i && p.childNodes[i - 1].localName === 'br') i--;
      let start = lineEnd || [p, i], end = [p, i + 1];
      if (atom.localName === 'br' || (atom.localName === 'hr' && back)) {
        const prev = atom.previousSibling, next = atom.nextSibling;
        if (atom.localName === 'hr') {
          if (prev && isText(prev) && trimmedEnd(prev) < prev.data.length) start = [prev, trimmedEnd(prev)];
          else if (prev && prev.localName === 'br') start = [p, i - 1];
        }
        if (next && isText(next) && leadingWs(next)) end = [next, leadingWs(next)];
      }
      if (!crossed) return [start, end];
      // Joining blocks: from the atom to the caret (or the other way round).
      return back ? [atom.localName === 'br' && paddingBr(atom, host) ? [p, i] : [p, i + 1], near()] : [near(), [p, i]];
    }
    const t = hit.n;
    if (crossed) {
      // White-space before a preformatted block stays visible after the join.
      return back ? [[t, isText(n) && isPre(n) ? hit.o : Math.min(trimmedEnd(t), hit.o)], near()] : [near(), [t, Math.max(leadingWs(t), hit.o)]];
    }
    let from = hit.o, to = hit.o;
    if (back) from -= from > 1 && /[\udc00-\udfff]/.test(t.data[from - 1]) ? 2 : 1;
    else to += /[\ud800-\udbff]/.test(t.data[to]) ? 2 : 1;
    // Removing a text node's last character removes the inline elements it leaves empty.
    if (to - from === t.data.length) {
      let e = t;
      while (e.parentNode !== host && !isBlockEl(e.parentNode) && e.parentNode.childNodes.length === 1) e = e.parentNode;
      if (e !== t) {
        const p = e.parentNode, i = indexOf(e);
        const inside = e.contains(caret[0]);
        return back ? [[p, i], inside ? [p, i + 1] : caret] : [inside ? [p, i] : caret, [p, i + 1]];
      }
    }
    return [[t, from], [t, to]];
  }
  // A selection being deleted: white-space a block join would expose is part of it.
  function selectionDeletionRange(r) {
    let { startContainer: a, startOffset: ao, endContainer: b, endOffset: bo } = r;
    if (a === b && a.nodeType === 1) {
      const f = a.childNodes[ao], l = a.childNodes[bo - 1];
      if (f && l && isText(f) && isText(l) && !WS.test(f.data) && !WS.test(l.data)) { a = f; ao = 0; b = l; bo = l.data.length; }
      // Selecting the last item (or nested list) of a list deletes its text, not the item.
      else if (f && bo - ao === 1 && ao === a.childNodes.length - 1 && /^(li|ul|ol)$/.test(f.localName)) {
        let t = f;
        while (t.nodeType === 1 && t.childNodes.length === 1) t = t.firstChild;
        if (isText(t)) { a = b = t; ao = 0; bo = t.data.length; }
      }
    }
    const block = (n) => { while (n && !isBlockEl(n)) n = n.parentNode; return n; };
    if (a === b && a.nodeType === 1 && bo - ao === 1 && a.childNodes[ao]?.localName === 'hr') {
      const prev = a.childNodes[ao - 1], next = a.childNodes[bo];
      if (prev && isText(prev) && trimmedEnd(prev) < prev.data.length) { a = prev; ao = trimmedEnd(prev); }
      if (next && isText(next) && leadingWs(next)) { b = next; bo = leadingWs(next); }
    } else if (block(a) !== block(b) || r.cloneContents().querySelector('hr')) {
      if (isText(a) && ao && WS.test(a.data.slice(ao))) ao = Math.min(ao, trimmedEnd(a));
      if (isText(b) && WS.test(b.data.slice(0, bo))) bo = Math.max(bo, leadingWs(b));
    }
    return new StaticRange({ startContainer: a, startOffset: ao, endContainer: b, endOffset: bo });
  }
  function targetRanges(inputType, gran) {
    // History steps report no target ranges.
    if (!selection.rangeCount || inputType.startsWith('history')) return [];
    const del = inputType.startsWith('delete'), back = inputType.endsWith('Backward');
    if (!selection.isCollapsed || !del) {
      const out = [];
      for (let i = 0; i < selection.rangeCount; i++) {
        const r = selection.getRangeAt(i);
        out.push(del && !r.collapsed ? selectionDeletionRange(r) : staticOf(r));
      }
      return out;
    }
    const n = selection.anchorNode, o = selection.anchorOffset;
    if (gran === 'word') {
      selection.modify('extend', back ? 'backward' : 'forward', gran);
      const r = staticOf(selection.getRangeAt(0));
      selection.collapse(n, o);
      return [r];
    }
    const [[a, ao], [b, bo]] = deletionRange(hostOf(n), n, o, back);
    return [new StaticRange({ startContainer: a, startOffset: ao, endContainer: b, endOffset: bo })];
  }
  function userEdit(inputType, cmd, data, dt, before, noBefore, gran) {
    const host = hostOf(selection.anchorNode);
    if (!host) return 0;
    // In an editing host the pasted/dropped content travels in dataTransfer and data is null.
    const init = { inputType, data: dt ? null : data, dataTransfer: dt || null };
    const ranges = noBefore ? [] : targetRanges(inputType, gran);
    if (!noBefore && !fire(host, 'beforeinput', globalThis.InputEvent, Object.assign({ cancelable: true, targetRanges: ranges }, init))) return 1;
    if (before) before();
    // A deletion that changes nothing (at an edge, of non-editable content) fires no input event.
    let watch = null;
    if (inputType.startsWith('delete') && host.firstChild) {
      watch = new globalThis.MutationObserver(() => {});
      watch.observe(host, { subtree: true, childList: true, characterData: true, attributes: true });
    }
    logged(() => N(890, cmd, data === null ? '' : String(data), 1));
    bump();
    // ponytail: input fires also when the command changed nothing (Chromium skips it then,
    // except in an empty host); needs the editing commands to report whether they acted.
    const idle = watch && !watch.takeRecords().length;
    watch?.disconnect();
    if (!idle) fire(host, 'input', globalThis.InputEvent, init);
    return 1;
  }
  // Ctrl deletes a word, unless there is a selection to delete.
  const deleteKey = (cmd, ctrl, back) => {
    const word = !!ctrl && selection.isCollapsed;
    return userEdit('delete' + (word ? 'Word' : 'Content') + (back ? 'Backward' : 'Forward'), cmd, null, null, () => { if (word) selection.modify('extend', back ? 'backward' : 'forward', 'word'); }, false, word ? 'word' : 'character');
  };
  // Home / End. ponytail: the line is the run of text between <br>s in the caret's block,
  // not the laid-out line.
  function lineEdge(end, extend) {
    let n = selection.focusNode;
    if (!n) return 0;
    let block = n;
    while (block.parentNode && !isBlockEl(block)) block = block.parentNode;
    const walk = document.createTreeWalker(block, 5);
    walk.currentNode = n.nodeType === 1 ? n.childNodes[selection.focusOffset] || n : n;
    let edge = walk.currentNode.nodeType === 3 ? walk.currentNode : null;
    for (let x; (x = end ? walk.nextNode() : walk.previousNode()) && x.localName !== 'br' && !(x !== block && isBlockEl(x));) if (x.nodeType === 3 && block.contains(x)) edge = x;
    if (!edge) return 0;
    selection[extend ? 'extend' : 'collapse'](edge, end ? edge.length : 0);
    return 1;
  }
  globalThis.__sarko_edit_key = (bits, key) => {
    const ctrl = bits & 1, shift = bits & 2, alt = bits & 4;
    if (ctrl && !alt) {
      switch (key.toLowerCase()) {
        case 'b': return userEdit('formatBold', 'bold', null);
        case 'i': return userEdit('formatItalic', 'italic', null);
        case 'u': return userEdit('formatUnderline', 'underline', null);
        case 'z': case 'y': {
          const redo = shift || key.toLowerCase() === 'y';
          // Nothing to step: no events.
          return N(891, redo ? 'redo' : 'undo', '') === true ? userEdit(redo ? 'historyRedo' : 'historyUndo', redo ? 'redo' : 'undo', null) : 0;
        }
        case 'c': case 'x': case 'v': return clipAction({ c: 'copy', x: 'cut', v: 'paste' }[key.toLowerCase()], 0) ? 1 : 0;
        case 'a': { const h = hostOf(selection.anchorNode); if (h) selection.selectAllChildren(h); return h ? 1 : 0; }
      }
    }
    switch (key) {
      case 'ArrowLeft': case 'ArrowRight': {
        const fwd = key === 'ArrowRight';
        if (!shift && !selection.isCollapsed) { if (fwd) selection.collapseToEnd(); else selection.collapseToStart(); }
        else selection.modify(shift ? 'extend' : 'move', fwd ? 'forward' : 'backward', ctrl ? 'word' : 'character');
        return 1;
      }
      case 'Backspace': return deleteKey('delete', ctrl, true);
      case 'Delete': return deleteKey('forwarddelete', ctrl, false);
      // A plaintext-only host has no paragraphs: Enter inserts a line break (HTML 6.8.1).
      case 'Enter': return shift || (document.designMode !== 'on' && /^plaintext-only$/i.test((hostOf(selection.anchorNode) || document.body).getAttribute('contenteditable') || '')) ? userEdit('insertLineBreak', 'insertlinebreak', null) : userEdit('insertParagraph', 'insertparagraph', null);
    }
    if (key === 'Home' || key === 'End') return lineEdge(key === 'End', shift);
    // ponytail: ArrowUp/Down are not handled (they need line layout).
    if (!ctrl && !alt && [...key].length === 1) return userEdit('insertText', 'inserttext', key);
    return 0;
  };
  globalThis.__sarko_sel_bump = () => { bump(); return 0; };

  // Focusing an editing host puts the caret in it (at its start) unless the selection is
  // there (called by focus() in src/input/bridge.rs).
  globalThis.__sarko_focus_host = (el) => {
    if (el.nodeType === 1 && ceState(el) === true && hostOf(el) === el && hostOf(selection.anchorNode) !== el) selection.collapse(...firstPosition(el));
  };
  // Where browsers put that caret: before the first visible character or replaced element,
  // else at the start of the host.
  const firstPosition = (host) => {
    const find = (node) => {
      let i = 0;
      for (let c = node.firstChild; c; c = c.nextSibling, i++) {
        if (c.nodeType === 3) {
          if (/^pre|^break-spaces/.test(getComputedStyle(node).whiteSpace)) { if (c.data) return [c, 0]; }
          const at = c.data.search(/[^\t\n\f\r ]/);
          if (at >= 0) return [c, at];
        } else if (c.nodeType === 1) {
          if (/^(br|img|input|textarea|select|video|canvas|iframe|hr)$/.test(c.localName)) return [node, i];
          if (ceState(c) === false) return [host, 0];
          const found = find(c);
          if (found) return found;
        }
      }
      return null;
    };
    return find(host) || [host, 0];
  };
  // Wraps prelude's focus() (op 1170, synchronous).
  for (let p = Object.getPrototypeOf(document.documentElement || document); p; p = Object.getPrototypeOf(p)) {
    if (!Object.prototype.hasOwnProperty.call(p, 'focus')) continue;
    const focus0 = p.focus;
    p.focus = function focus(...args) {
      const to = globalThis.__sarko_delegate?.(this); // shadow.js: delegatesFocus
      if (to === null) return;
      const el = to || this, r = focus0.apply(el, args);
      globalThis.__sarko_focus_host(el);
      return r;
    };
    break;
  }

  // Async Clipboard API (text): reading asks the embedder's policy (src/api/policy.rs,
  // "clipboard-read", default deny); writing is allowed unless the policy denies "clipboard-write".
  // ponytail: text only; read()/write() with ClipboardItem come with other formats.
  class Clipboard extends EventTarget {
    constructor() { throw new TypeError('Illegal constructor'); }
    readText() {
      const s = N(896, 1, location.origin);
      return typeof s === 'string' ? Promise.resolve(s) : Promise.reject(new DOMException('Read permission denied.', 'NotAllowedError'));
    }
    writeText(text) {
      need(arguments, 1, 'writeText');
      return N(897, 1, location.origin, String(text)) ? Promise.resolve() : Promise.reject(new DOMException('Write permission denied.', 'NotAllowedError'));
    }
  }
  const clipboard = Object.create(Clipboard.prototype);
  Object.defineProperty(Object.getPrototypeOf(navigator), 'clipboard', { get() { return clipboard; }, configurable: true, enumerable: true });
  globalThis.Clipboard = Clipboard;
  document.queryCommandEnabled = function (cmd) {
    need(arguments, 1, 'queryCommandEnabled');
    const t = TC && inControl(TC.enabled, cmd);
    return t !== undefined ? !!t : ex(891, cmd);
  };
  document.queryCommandIndeterm = function (cmd) { need(arguments, 1, 'queryCommandIndeterm'); return ex(892, cmd); };
  document.queryCommandState = function (cmd) { need(arguments, 1, 'queryCommandState'); return ex(893, cmd); };
  // The clipboard and history commands are supported too (they act in text controls).
  document.queryCommandSupported = function (cmd) { need(arguments, 1, 'queryCommandSupported'); return /^(cut|copy|paste|undo|redo)$/i.test(String(cmd)) || ex(894, cmd); };
  document.queryCommandValue = function (cmd) { need(arguments, 1, 'queryCommandValue'); return ex(895, cmd); };

  document.createRange = () => new Range();

  // Documents made by DOMImplementation are native nodes here (an inert fragment root, see
  // platform.js inertDocument) dressed as Documents, so ranges and selections see them as
  // their own trees: setStart(foreignDoc, 0), root checks, compareBoundaryPoints.
  // ponytail: one native document per tab; ownerDocument of their nodes stays `document`.
  const impl = document.implementation;
  const origHTML = impl.createHTMLDocument, origXML = impl.createDocument;
  const docMethods = ['createElement', 'createElementNS', 'createTextNode', 'createComment', 'createDocumentFragment', 'importNode', 'adoptNode', 'createTreeWalker', 'createNodeIterator', 'getElementById', 'getElementsByTagName'];
  const owner = globalThis.__sarko_owner;
  delete globalThis.__sarko_owner;
  const childRules = new WeakMap(); // made document -> its checks
  // Once per call: replaceChild and prepend go through insertBefore, mid-way.
  let inside = false;
  const guarded = (k, plain) => function (...a) {
    const rules = !inside && childRules.get(this);
    if (!rules) return plain().apply(this, a);
    rules[k](...a);
    inside = true;
    try { return plain().apply(this, a); } finally { inside = false; }
  };
  const asDocument = (d, contentType, url = 'about:blank') => {
    const root = d.root;
    const HTML = 'http://www.w3.org/1999/xhtml';
    const docEl = () => { for (let c = root.firstChild; c; c = c.nextSibling) if (c.nodeType === 1) return c; return null; };
    // https://html.spec.whatwg.org/multipage/dom.html#the-body-element-2 (and the head element):
    // the first matching HTML child of the html root element.
    const child = (...names) => () => {
      const h = docEl();
      if (h && h.localName === 'html' && h.namespaceURI === HTML) for (let e = h.firstChild; e; e = e.nextSibling) if (e.nodeType === 1 && e.namespaceURI === HTML && names.includes(e.localName)) return e;
      return null;
    };
    const bodyOf = child('body', 'frameset');
    // https://html.spec.whatwg.org/multipage/dom.html#dom-document-body (setter).
    const setBody = (v) => {
      if (!v || v.nodeType !== 1 || v.namespaceURI !== HTML || (v.localName !== 'body' && v.localName !== 'frameset')) throw new DOMException('The new body must be a body or frameset element.', 'HierarchyRequestError');
      const b = bodyOf();
      if (v === b) return;
      if (b) return void b.parentNode.replaceChild(v, b);
      const de = docEl();
      if (!de) throw new DOMException('There is no document element.', 'HierarchyRequestError');
      de.appendChild(v);
    };
    const props = {
      nodeType: { value: 9 }, nodeName: { value: '#document' }, ownerDocument: { value: null }, contentType: { value: contentType },
      documentElement: { get: docEl }, head: { get: child('head') }, body: { get: bodyOf, set: setBody },
      doctype: { get() { for (let c = root.firstChild; c; c = c.nextSibling) if (c.nodeType === 10) return c; return null; } },
      title: {
        get() { const t = root.querySelector('title'); return t ? t.textContent.replace(/[\t\n\f\r ]+/g, ' ').trim() : ''; },
        set(v) {
          let t = root.querySelector('title');
          const h = child('head')();
          if (!t && h) h.appendChild((t = d.createElement('title')));
          if (t) t.textContent = v;
        },
      },
      location: { value: null }, URL: { value: url }, documentURI: { value: url }, compatMode: { value: d.compatMode }, characterSet: { value: 'UTF-8' }, charset: { value: 'UTF-8' }, inputEncoding: { value: 'UTF-8' },
      defaultView: { value: null }, readyState: { value: 'complete' },
      createRange: { value: () => { const r = new Range(); r.setStart(root, 0); return r; } },
      createProcessingInstruction: { value: document.createProcessingInstruction },
      implementation: { get() { return this.__impl || (this.__impl = Object.create(Object.getPrototypeOf(impl), { ...Object.getOwnPropertyDescriptors(impl), __doc: { value: this } })); } },
    };
    // Nodes these make (or take) have this as their node document.
    const made = (f) => (...a) => { const n = f.apply(d, a); if (n) owner.set(n, root); return n; };
    for (const k of docMethods) if (typeof d[k] === 'function') props[k] = { value: /^(create(Element|TextNode|Comment|DocumentFragment)|importNode|adoptNode)/.test(k) ? made(d[k]) : d[k], writable: true, configurable: true };
    props.createAttribute = { value: document.createAttribute, writable: true, configurable: true };
    props.createEvent = { value: (type) => document.createEvent(type), writable: true, configurable: true };
    // https://dom.spec.whatwg.org/#concept-node-ensure-pre-insertion-validity, the document
    // parent's child rules (natively the root is a plain node). The rest is the native check.
    const validate = (nodes, child, replaced) => {
      if (child && child.parentNode !== root) return;
      const fail = () => { throw new DOMException('A document takes one element and one doctype, the doctype first.', 'HierarchyRequestError'); };
      const kids = Array.from(root.childNodes).filter((c) => c !== replaced && !nodes.includes(c)); // (a move)
      let elements = kids.filter((c) => c.nodeType === 1).length, doctypes = kids.filter((c) => c.nodeType === 10).length;
      let doctypeAfter = false;
      for (let c = replaced ? child.nextSibling : child; c && !doctypeAfter; c = c.nextSibling) doctypeAfter = c.nodeType === 10;
      let elementBefore = false;
      for (let c = child ? child.previousSibling : root.lastChild; c && !elementBefore; c = c.previousSibling) elementBefore = c.nodeType === 1;
      for (const node of nodes) {
        if (!isNode(node)) continue;
        const list = node.nodeType === 11 ? Array.from(node.childNodes) : [node];
        for (const n of list) {
          const t = n.nodeType;
          if (t === 9 || t === 3 || t === 4 || t === 11) fail();
          if (t === 1 && (elements++ || doctypeAfter)) fail();
          if (t === 10 && (doctypes++ || elementBefore)) fail();
        }
      }
    };
    // (by shape: a frame's nodes have their own Node)
    const isNode = (n) => !!n && typeof n.nodeType === 'number';
    const asNode = (n) => (isNode(n) ? n : d.createTextNode(String(n)));
    const check = {
      insertBefore: (node, child) => validate([node], child),
      appendChild: (node) => validate([node], null),
      replaceChild: (node, child) => { if (child && child.parentNode === root) validate([node], child, child); },
      append: (...nodes) => validate(nodes.map(asNode), null),
      prepend: (...nodes) => validate(nodes.map(asNode), root.firstChild),
      replaceChildren: (...nodes) => {
        const list = nodes.flatMap((n) => (!isNode(n) ? [asNode(n)] : n.nodeType === 11 ? Array.from(n.childNodes) : [n]));
        const types = list.map((n) => n.nodeType);
        const at = types.indexOf(10), el = types.indexOf(1);
        if (types.some((t) => t === 9 || t === 3 || t === 4) || types.filter((t) => t === 1).length > 1 || types.filter((t) => t === 10).length > 1 || (el >= 0 && at > el)) throw new DOMException('A document takes one element and one doctype, the doctype first.', 'HierarchyRequestError');
      },
    };
    childRules.set(root, check);
    for (const k in check) {
      const plain = root[k];
      if (typeof plain === 'function') props[k] = { value: guarded(k, () => plain), writable: true, configurable: true };
    }
    Object.defineProperties(root, props);
    return root;
  };
  // https://dom.spec.whatwg.org/#dom-domimplementation-createhtmldocument: doctype, html,
  // head (with a title when one is given), body.
  globalThis.__sarko_as_document = asDocument;
  delete globalThis.__sarko_as_document;
  impl.createHTMLDocument = function (title) {
    const d = asDocument(origHTML.call(this, title), 'text/html');
    d.insertBefore(impl.createDocumentType('html', '', ''), d.firstChild);
    if (title !== undefined) {
      const t = d.createElement('title');
      t.appendChild(d.createTextNode(String(title)));
      d.head.appendChild(t);
    }
    return d;
  };
  const XMLDocument = class XMLDocument extends globalThis.Document {};
  // ParentNode members: a made document is a fragment natively, so they come from there.
  for (const k of ['querySelector', 'querySelectorAll', 'append', 'prepend', 'replaceChildren', 'children', 'firstElementChild', 'lastElementChild', 'childElementCount', 'getElementsByClassName', 'getElementsByTagNameNS']) {
    let P = globalThis.DocumentFragment.prototype, p;
    while (P && !(p = Object.getOwnPropertyDescriptor(P, k))) P = Object.getPrototypeOf(P);
    if (p && !(k in XMLDocument.prototype)) Object.defineProperty(XMLDocument.prototype, k, p);
  }
  // XML documents inherit these members (WebIDL), so the child rules sit on their prototype.
  const RULED = ['insertBefore', 'appendChild', 'replaceChild', 'append', 'prepend', 'replaceChildren'];
  for (const k of RULED) {
    const own = Object.getOwnPropertyDescriptor(XMLDocument.prototype, k)?.value;
    Object.defineProperty(XMLDocument.prototype, k, { value: guarded(k, own ? () => own : () => globalThis.Document.prototype[k]), writable: true, enumerable: true, configurable: true });
  }
  Object.defineProperty(globalThis, 'XMLDocument', { value: XMLDocument, writable: true, configurable: true });
  // DOMParser's documents are Documents (webstd/shadow.js). Not by prototype: Document.prototype
  // holds members of the window's own document (baseURI, ...).
  const parsedDocs = new WeakSet();
  const DocumentC = globalThis.Document;
  Object.defineProperty(DocumentC, Symbol.hasInstance, {
    value(v) { return Function.prototype[Symbol.hasInstance].call(this, v) || (this === DocumentC && parsedDocs.has(v)); },
    configurable: true,
  });
  asDocument.parsed = (d) => { parsedDocs.add(d); return d; };
  impl.createDocument = function (ns, qname, doctype = null) {
    need(arguments, 2, 'createDocument');
    if (doctype !== null && !(doctype instanceof globalThis.DocumentType)) throw new TypeError("Failed to execute 'createDocument' on 'DOMImplementation': parameter 3 is not of type 'DocumentType'.");
    ns = ns === undefined || ns === '' ? null : ns === null ? null : String(ns);
    qname = qname === null ? '' : String(qname);
    // Its type follows the namespace, and only HTML ones make HTML elements; names keep their case.
    const kind = { 'http://www.w3.org/1999/xhtml': 'application/xhtml+xml', 'http://www.w3.org/2000/svg': 'image/svg+xml' }[ns] || 'application/xml';
    const d = asDocument(origXML.call(this, ''), kind);
    Object.setPrototypeOf(d, XMLDocument.prototype);
    // These are inherited from here on; an own copy would shadow the interface's.
    delete d.createAttribute; delete d.createEvent; delete d.createNodeIterator;
    for (const k of RULED) delete d[k];
    const create = d.createElement, createNS = d.createElementNS;
    // ponytail: a name with a colon takes the HTML path (createElement does not split it).
    d.createElement = (name) => (String(name).includes(':') ? create(name) : createNS(kind === 'application/xhtml+xml' ? ns : null, name));
    d.removeChild(d.documentElement);
    if (doctype) {
      Object.defineProperty(doctype, 'ownerDocument', { value: d, configurable: true });
      d.appendChild(doctype);
    }
    if (qname) d.appendChild(d.createElementNS(ns, qname));
    return d;
  };
  // https://dom.spec.whatwg.org/#dom-domimplementation-createdocumenttype (a comment natively:
  // no children, length 0, rejected as a range boundary by the nodeType check above).
  impl.createDocumentType = function (name, publicId, systemId) {
    need(arguments, 3, 'createDocumentType');
    name = String(name);
    if (/[\t\n\f\r \0>]/.test(name)) throw new DOMException("Failed to execute 'createDocumentType' on 'DOMImplementation': '" + name + "' is not a valid doctype name.", 'InvalidCharacterError');
    const n = document.createComment('');
    Object.setPrototypeOf(n, globalThis.DocumentType.prototype);
    Object.defineProperties(n, { nodeType: { value: 10 }, nodeName: { value: String(name) }, __dt: { value: [name, String(publicId), String(systemId)] } });
    // Only another document's doctype needs its own: the page's inherits Node's getter.
    if (this.__doc) Object.defineProperty(n, 'ownerDocument', { value: this.__doc, configurable: true });
    // A doctype has no children: https://dom.spec.whatwg.org/#concept-node-ensure-pre-insertion-validity
    for (const k of ['insertBefore', 'appendChild', 'replaceChild']) {
      Object.defineProperty(n, k, { value: function (c) {
        if (!(c instanceof NodeC)) throw new TypeError("Failed to execute '" + k + "' on 'Node': parameter 1 is not of type 'Node'.");
        throw new DOMException('A doctype cannot have children.', 'HierarchyRequestError');
      }, writable: true, configurable: true });
    }
    return n;
  };
  // Cloning and importing a doctype (natively a comment) keeps its names.
  globalThis.DocumentType.prototype.cloneNode = function () { return impl.createDocumentType(this.name, this.publicId, this.systemId); };
  const importAny = document.importNode;
  document.importNode = (n, deep) => (n && n.nodeType === 10 ? n.cloneNode() : importAny(n, deep));
  // The members belong to the DOMImplementation interface, not to the one object.
  function DOMImplementation() { throw new TypeError('Illegal constructor'); }
  for (const k of Object.getOwnPropertyNames(impl)) {
    Object.defineProperty(DOMImplementation.prototype, k, Object.getOwnPropertyDescriptor(impl, k));
    delete impl[k];
  }
  Object.setPrototypeOf(impl, DOMImplementation.prototype);
  Object.defineProperty(globalThis, 'DOMImplementation', { value: DOMImplementation, writable: true, configurable: true });
  // The document's doctype: Blitz's parser drops it, so the document gets one as its first
  // child, as in browsers (document.childNodes is [doctype, html]; ranges count it).
  // ponytail: always "html", also for quirks-mode pages; upgrade path: a native doctype node
  // from the parser (vendor/blitz-html append_doctype_to_document).
  let docType;
  // Called again when a document arrives for scripts set up ahead of it (src/preboot.rs).
  (globalThis.__sarko_doctype = () => {
    docType = impl.createDocumentType('html', '', '');
    document.insertBefore(docType, document.firstChild);
  })();
  Object.defineProperty(document, 'doctype', { get: () => (docType.parentNode === document ? docType : null), configurable: true });
  Object.assign(globalThis, { AbstractRange, StaticRange, Range, Selection });
})(globalThis.__sarko_edit_native);
delete globalThis.__sarko_edit_native;
