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
  const node = (n, what, doctypeOk) => {
    if (!(n instanceof NodeC) || typeof n.__id !== 'number') throw new TypeError("Failed to execute '" + what + "': parameter is not of type 'Node'.");
    if (n.nodeType === 10 && !doctypeOk) throw new DOMException('The node is a doctype.', 'InvalidNodeTypeError');
    return n.__id;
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
  const gone = new FinalizationRegistry((id) => N(851, id));
  const rid = (r) => { const id = RID.get(r); if (id === undefined) throw new TypeError('Illegal invocation'); return id; };
  const fromSlot = (id) => { const r = Object.create(Range.prototype); RID.set(r, id); gone.register(r, id); N(868, id); return r; };
  const pts = (r) => N(852, rid(r));

  class AbstractRange {
    constructor() { throw new TypeError('Illegal constructor'); }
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
    get startContainer() { return this._s[0]; }
    get startOffset() { return this._s[1]; }
    get endContainer() { return this._s[2]; }
    get endOffset() { return this._s[3]; }
    get collapsed() { return this._s[0] === this._s[2] && this._s[1] === this._s[3]; }
  }

  class Range extends AbstractRange {
    constructor() { const o = Object.create(new.target.prototype); const id = N(850); RID.set(o, id); gone.register(o, id); return o; }
    get startContainer() { return wrap(pts(this)[0]); }
    get startOffset() { return pts(this)[1]; }
    get endContainer() { return wrap(pts(this)[2]); }
    get endOffset() { return pts(this)[3]; }
    get collapsed() { const p = pts(this); return p[0] === p[2] && p[1] === p[3]; }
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
      const other = rid(src);
      return chk(N(857, rid(this), u16(how), other));
    }
    comparePoint(n, o) {
      need(arguments, 2, 'comparePoint');
      if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'comparePoint': parameter 1 is not of type 'Node'.");
      if (n.nodeType === 10) throw new DOMException('doctype', 'InvalidNodeTypeError');
      return chk(N(858, rid(this), n.__id, u32(o)));
    }
    isPointInRange(n, o) {
      need(arguments, 2, 'isPointInRange');
      if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'isPointInRange': parameter 1 is not of type 'Node'.");
      if (n.nodeType === 10) throw new DOMException('doctype', 'InvalidNodeTypeError');
      return chk(N(859, rid(this), n.__id, u32(o))) === 1;
    }
    intersectsNode(n) {
      need(arguments, 1, 'intersectsNode');
      if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'intersectsNode': parameter 1 is not of type 'Node'.");
      return N(860, rid(this), n.__id);
    }
    deleteContents() { chk(N(862, rid(this))); bump(); }
    extractContents() { const f = wrap(chk(N(863, rid(this)))); bump(); return f; }
    cloneContents() { return wrap(chk(N(864, rid(this)))); }
    insertNode(n) { need(arguments, 1, 'insertNode'); if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'insertNode': parameter 1 is not of type 'Node'."); chk(N(865, rid(this), n.__id)); bump(); }
    surroundContents(n) { need(arguments, 1, 'surroundContents'); if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'surroundContents': parameter 1 is not of type 'Node'."); chk(N(866, rid(this), n.__id)); bump(); }
    cloneRange() { const id = N(867, rid(this)); const r = Object.create(Range.prototype); RID.set(r, id); gone.register(r, id); return r; }
    detach() {}
    toString() { return N(861, rid(this)); }
    createContextualFragment(html) { const t = document.createElement('template'); t.innerHTML = String(html); return t.content; }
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
  const cd = (t) => { if (!(t instanceof NodeC) || (t.nodeType !== 3 && t.nodeType !== 8 && t.nodeType !== 7)) throw new TypeError('Illegal invocation'); return t.__id; };
  // MutationObserver records (platform.js keeps the observer registry).
  const moQueue = globalThis.__sarko_mo_queue;
  delete globalThis.__sarko_mo_queue;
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
  TP.splitText = function (o) { need(arguments, 1, 'splitText'); const t = wrap(chk(N(871, cd(this), u32(o)))); bump(); return t; };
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
  NodeC.prototype.normalize = function () { N(872, this.__id); bump(); };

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
      const id = rid(r);
      if (N(873)[0] >= 0) return;
      N(874, id);
      if (N(873)[0] === id) cached = { id, obj: r };
      bump();
    }
    removeRange(r) { need(arguments, 1, 'removeRange'); done(N(875, rid(r))); }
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
    extend(n, o) { need(arguments, 1, 'extend'); done(N(878, node(n, 'extend'), u32(o))); }
    setBaseAndExtent(a, ao, f, fo) { need(arguments, 4, 'setBaseAndExtent'); done(N(879, node(a, 'setBaseAndExtent', true), u32(ao), node(f, 'setBaseAndExtent', true), u32(fo))); }
    selectAllChildren(n) { need(arguments, 1, 'selectAllChildren'); done(N(880, node(n, 'selectAllChildren'))); }
    deleteFromDocument() { done(N(881)); }
    containsNode(n, partial) {
      need(arguments, 1, 'containsNode');
      if (!(n instanceof NodeC)) throw new TypeError("Failed to execute 'containsNode': parameter 1 is not of type 'Node'.");
      return N(885, n.__id, partial ? 1 : 0);
    }
    modify(alter, dir, gran) { N(882, String(alter), String(dir), String(gran)); bump(); }
    toString() { return N(883); }
  }
  const selection = Object.create(Selection.prototype);
  globalThis.getSelection = () => selection;
  document.getSelection = () => selection;

  // ------------------------------------------------------------------ execCommand
  const ex = (op, cmd, v) => { const r = N(op, String(cmd), v === undefined ? '' : String(v)); return chk(r); };
  document.execCommand = function (cmd, showUI, value) {
    need(arguments, 1, 'execCommand');
    const r = ex(890, cmd, value);
    bump();
    return r;
  };
  document.queryCommandEnabled = function (cmd) { need(arguments, 1, 'queryCommandEnabled'); return ex(891, cmd); };
  document.queryCommandIndeterm = function (cmd) { need(arguments, 1, 'queryCommandIndeterm'); return ex(892, cmd); };
  document.queryCommandState = function (cmd) { need(arguments, 1, 'queryCommandState'); return ex(893, cmd); };
  document.queryCommandSupported = function (cmd) { need(arguments, 1, 'queryCommandSupported'); return ex(894, cmd); };
  document.queryCommandValue = function (cmd) { need(arguments, 1, 'queryCommandValue'); return ex(895, cmd); };

  document.createRange = () => new Range();

  // Documents made by DOMImplementation are native nodes here (an inert fragment root, see
  // platform.js inertDocument) dressed as Documents, so ranges and selections see them as
  // their own trees: setStart(foreignDoc, 0), root checks, compareBoundaryPoints.
  // ponytail: one native document per tab; ownerDocument of their nodes stays `document`.
  const impl = document.implementation;
  const origHTML = impl.createHTMLDocument, origXML = impl.createDocument;
  const docMethods = ['createElement', 'createElementNS', 'createTextNode', 'createComment', 'createDocumentFragment', 'importNode', 'adoptNode', 'createTreeWalker', 'getElementById', 'getElementsByTagName'];
  const asDocument = (d, contentType) => {
    const root = d.documentElement.parentNode;
    const el = (name) => () => { for (let c = root.firstChild; c; c = c.nextSibling) if (c.nodeType === 1) { if (!name) return c; for (let e = c.firstChild; e; e = e.nextSibling) if (e.localName === name) return e; } return null; };
    const props = {
      nodeType: { value: 9 }, nodeName: { value: '#document' }, ownerDocument: { value: null }, contentType: { value: contentType },
      documentElement: { get: el(null) }, head: { get: el('head') }, body: { get: el('body') },
      doctype: { get() { for (let c = root.firstChild; c; c = c.nextSibling) if (c.nodeType === 10) return c; return null; } },
      title: { value: d.title, writable: true }, defaultView: { value: null }, readyState: { value: 'complete' },
      createRange: { value: () => { const r = new Range(); r.setStart(root, 0); return r; } },
      createProcessingInstruction: { value: document.createProcessingInstruction },
      implementation: { get() { return this.__impl || (this.__impl = Object.create(Object.getPrototypeOf(impl), Object.getOwnPropertyDescriptors(impl))); } },
    };
    for (const k of docMethods) if (typeof d[k] === 'function') props[k] = { value: d[k], writable: true, configurable: true };
    Object.defineProperties(root, props);
    return root;
  };
  // https://dom.spec.whatwg.org/#dom-domimplementation-createhtmldocument: doctype, html,
  // head (with a title when one is given), body.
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
  impl.createDocument = function (ns, qname, doctype) {
    const d = asDocument(origXML.call(this, ''), 'application/xml');
    d.removeChild(d.documentElement);
    if (doctype) d.appendChild(doctype);
    if (qname) d.appendChild(d.createElementNS(ns, String(qname)));
    return d;
  };
  // https://dom.spec.whatwg.org/#dom-domimplementation-createdocumenttype (a comment natively:
  // no children, length 0, rejected as a range boundary by the nodeType check above).
  impl.createDocumentType = function (name, publicId, systemId) {
    need(arguments, 3, 'createDocumentType');
    const n = document.createComment('');
    Object.setPrototypeOf(n, globalThis.DocumentType.prototype);
    Object.defineProperties(n, { nodeType: { value: 10 }, nodeName: { value: String(name) }, name: { value: String(name) }, publicId: { value: String(publicId) }, systemId: { value: String(systemId) } });
    return n;
  };
  // The document's doctype: Blitz's parser drops it, so the document gets one as its first
  // child, as in browsers (document.childNodes is [doctype, html]; ranges count it).
  // ponytail: always "html", also for quirks-mode pages; upgrade path: a native doctype node
  // from the parser (vendor/blitz-html append_doctype_to_document).
  const docType = impl.createDocumentType('html', '', '');
  document.insertBefore(docType, document.firstChild);
  Object.defineProperty(document, 'doctype', { get: () => (docType.parentNode === document ? docType : null), configurable: true });
  Object.assign(globalThis, { AbstractRange, StaticRange, Range, Selection });
})(globalThis.__sarko_edit_native);
delete globalThis.__sarko_edit_native;
