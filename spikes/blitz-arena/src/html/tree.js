// HTML table DOM (https://html.spec.whatwg.org/multipage/tables.html: HTMLTableElement,
// HTMLTableSectionElement, HTMLTableRowElement, HTMLTableCellElement.cellIndex) and the
// insert-adjacent family (https://dom.spec.whatwg.org/#dom-element-insertadjacentelement,
// https://html.spec.whatwg.org/multipage/dynamic-markup-insertion.html#dom-element-insertadjacenthtml).
// Written as the spec's steps over the native tree members (insertBefore, removeChild, element
// siblings), so MutationObserver records and custom element reactions come from their hooks.
// Reflected attributes (colSpan, rowSpan, align, ...) come from bindings/reflect.js.
// Boot script after html/popover.js (needs __sarko_webstd.collection from platform.js).
(function () {
  'use strict';
  const W = globalThis;
  if (!W.document || !W.HTMLElement || !W.__sarko_webstd) return;
  const collection = W.__sarko_webstd.collection;
  const HE = W.HTMLElement;
  const HTML_NS = 'http://www.w3.org/1999/xhtml';
  const lower = (s) => s.replace(/[A-Z]/g, (c) => c.toLowerCase());
  const err = (name, msg) => new DOMException(msg, name);
  const isNode = (n) => n !== null && typeof n === 'object' && n.__sarko_id !== undefined;
  const is = (n, name) => n !== null && n.namespaceURI === HTML_NS && n.localName === name;
  const isSection = (n) => is(n, 'tbody') || is(n, 'thead') || is(n, 'tfoot');
  // WebIDL `long` (ToInt32); an optional one defaults to -1 here.
  const long = (v) => (v === undefined ? -1 : Number(v) | 0);
  const need = (args, n, op, iface) => {
    if (args.length < n) throw new TypeError(`Failed to execute '${op}' on '${iface}': ${n} argument required, but only ${args.length} present.`);
  };
  const sizeErr = (i, n) => err('IndexSizeError', `The index provided (${i}) is outside the range [-1, ${n}].`);
  // "create an element given this's node document, name and the HTML namespace".
  const create = (el, name) => (el.ownerDocument || W.document).createElementNS(HTML_NS, name);
  const methods = (C, o) => {
    for (const k of Object.getOwnPropertyNames(o)) Object.defineProperty(C.prototype, k, Object.assign(Object.getOwnPropertyDescriptor(o, k), { enumerable: true }));
  };
  // [SameObject] live collections, one per (element, attribute).
  const cache = new WeakMap();
  const same = (el, key, query) => {
    let m = cache.get(el);
    if (!m) cache.set(el, (m = Object.create(null)));
    return m[key] || (m[key] = collection(query));
  };

  // Element children (native sibling steps: no child list is built or kept).
  const kids = (el, test) => {
    const out = [];
    for (let c = el.firstElementChild; c; c = c.nextElementSibling) if (test(c)) out.push(c);
    return out;
  };
  const firstKid = (el, test) => { for (let c = el.firstElementChild; c; c = c.nextElementSibling) if (test(c)) return c; return null; };
  const lastKid = (el, test) => { for (let c = el.lastElementChild; c; c = c.previousElementSibling) if (test(c)) return c; return null; };
  const isRow = (n) => is(n, 'tr');
  const isCell = (n) => is(n, 'td') || is(n, 'th');
  // https://html.spec.whatwg.org/multipage/tables.html#dom-table-rows: the rows of thead
  // children, then of the table itself and its tbody children (tree order), then of tfoot children.
  const tableRows = (t) => {
    const out = [];
    for (let c = t.firstElementChild; c; c = c.nextElementSibling) if (is(c, 'thead')) for (let r = c.firstElementChild; r; r = r.nextElementSibling) if (isRow(r)) out.push(r);
    for (let c = t.firstElementChild; c; c = c.nextElementSibling) {
      if (isRow(c)) out.push(c);
      else if (is(c, 'tbody')) for (let r = c.firstElementChild; r; r = r.nextElementSibling) if (isRow(r)) out.push(r);
    }
    for (let c = t.firstElementChild; c; c = c.nextElementSibling) if (is(c, 'tfoot')) for (let r = c.firstElementChild; r; r = r.nextElementSibling) if (isRow(r)) out.push(r);
    return out;
  };
  const remove = (n) => { if (n) n.parentNode.removeChild(n); };
  // A nullable attribute of an interface type: TypeError for anything else (WebIDL).
  const nullableEl = (v, test, iface) => {
    if (v === null || v === undefined) return null;
    if (!isNode(v) || v.nodeType !== 1 || !test(v)) throw new TypeError(`Failed to set the property: The provided value is not of type '${iface}'.`);
    return v;
  };

  // https://html.spec.whatwg.org/multipage/tables.html#htmltableelement
  const T = W.HTMLTableElement;
  const isCaption = (n) => is(n, 'caption');
  const isHead = (n) => is(n, 'thead');
  const isFoot = (n) => is(n, 'tfoot');
  const isBody = (n) => is(n, 'tbody');
  // tHead / createTHead: before the first element child that is neither caption nor colgroup.
  const headSpot = (t) => firstKid(t, (c) => !is(c, 'caption') && !is(c, 'colgroup'));
  if (T) {
    Object.defineProperties(T.prototype, {
      caption: {
        get() { return firstKid(this, isCaption); },
        set(v) {
          v = nullableEl(v, isCaption, 'HTMLTableCaptionElement');
          remove(firstKid(this, isCaption));
          if (v) this.insertBefore(v, this.firstChild);
        },
        enumerable: true, configurable: true,
      },
      tHead: {
        get() { return firstKid(this, isHead); },
        set(v) {
          v = nullableEl(v, isSection, 'HTMLTableSectionElement');
          if (v && !isHead(v)) throw err('HierarchyRequestError', "Failed to set the 'tHead' property on 'HTMLTableElement': Not a thead element.");
          remove(firstKid(this, isHead));
          if (v) this.insertBefore(v, headSpot(this));
        },
        enumerable: true, configurable: true,
      },
      tFoot: {
        get() { return firstKid(this, isFoot); },
        set(v) {
          v = nullableEl(v, isSection, 'HTMLTableSectionElement');
          if (v && !isFoot(v)) throw err('HierarchyRequestError', "Failed to set the 'tFoot' property on 'HTMLTableElement': Not a tfoot element.");
          remove(firstKid(this, isFoot));
          if (v) this.appendChild(v);
        },
        enumerable: true, configurable: true,
      },
      tBodies: { get() { return same(this, 'tBodies', () => kids(this, isBody)); }, enumerable: true, configurable: true },
      rows: { get() { return same(this, 'rows', () => tableRows(this)); }, enumerable: true, configurable: true },
    });
    methods(T, {
      createCaption() {
        let c = firstKid(this, isCaption);
        if (!c) this.insertBefore((c = create(this, 'caption')), this.firstChild);
        return c;
      },
      deleteCaption() { remove(firstKid(this, isCaption)); },
      createTHead() {
        let h = firstKid(this, isHead);
        if (!h) this.insertBefore((h = create(this, 'thead')), headSpot(this));
        return h;
      },
      deleteTHead() { remove(firstKid(this, isHead)); },
      createTFoot() {
        let f = firstKid(this, isFoot);
        if (!f) this.appendChild((f = create(this, 'tfoot')));
        return f;
      },
      deleteTFoot() { remove(firstKid(this, isFoot)); },
      createTBody() {
        const b = create(this, 'tbody'), last = lastKid(this, isBody);
        return this.insertBefore(b, last ? last.nextSibling : null);
      },
      insertRow(index) {
        const i = long(index), rows = tableRows(this), n = rows.length;
        if (i < -1 || i > n) throw sizeErr(i, n);
        const tr = create(this, 'tr');
        if (n === 0) {
          const body = lastKid(this, isBody);
          if (body) body.appendChild(tr);
          else { const b = create(this, 'tbody'); b.appendChild(tr); this.appendChild(b); }
        } else if (i === -1 || i === n) rows[n - 1].parentNode.appendChild(tr);
        else rows[i].parentNode.insertBefore(tr, rows[i]);
        return tr;
      },
      deleteRow(index) {
        need(arguments, 1, 'deleteRow', 'HTMLTableElement');
        const i = long(index), rows = tableRows(this), n = rows.length;
        if (i === -1) { if (n) remove(rows[n - 1]); return; }
        if (i < -1 || i >= n) throw sizeErr(i, n);
        remove(rows[i]);
      },
    });
  }

  // https://html.spec.whatwg.org/multipage/tables.html#htmltablesectionelement
  const S = { HTMLTableSectionElement: class extends HE {} }.HTMLTableSectionElement;
  Object.defineProperty(W, 'HTMLTableSectionElement', { value: S, writable: true, configurable: true });
  const tags = W.__sarko_tagClass;
  if (tags) for (const t of ['thead', 'tbody', 'tfoot']) tags[t] = S;
  Object.defineProperty(S.prototype, 'rows', { get() { return same(this, 'rows', () => kids(this, isRow)); }, enumerable: true, configurable: true });
  // Shared by sections (rows: tr children) and rows (cells: td/th children; the new one is a td).
  const insertKid = (el, index, test, name) => {
    const i = long(index), list = kids(el, test), n = list.length;
    if (i < -1 || i > n) throw sizeErr(i, n);
    const k = create(el, name);
    return el.insertBefore(k, i === -1 || i === n ? null : list[i]);
  };
  const deleteKid = (el, index, test) => {
    const i = Number(index) | 0, list = kids(el, test), n = list.length;
    if (i < -1 || i >= n) throw sizeErr(i, n);
    if (i === -1) { if (n) remove(list[n - 1]); return; }
    remove(list[i]);
  };
  methods(S, {
    insertRow(index) { return insertKid(this, index, isRow, 'tr'); },
    deleteRow(index) { need(arguments, 1, 'deleteRow', 'HTMLTableSectionElement'); deleteKid(this, index, isRow); },
  });

  // https://html.spec.whatwg.org/multipage/tables.html#htmltablerowelement
  const R = W.HTMLTableRowElement;
  if (R) {
    Object.defineProperties(R.prototype, {
      rowIndex: {
        get() {
          const p = this.parentNode;
          if (!p || p.nodeType !== 1) return -1;
          const t = is(p, 'table') ? p : isSection(p) && p.parentNode && is(p.parentNode, 'table') ? p.parentNode : null;
          return t ? tableRows(t).indexOf(this) : -1;
        },
        enumerable: true, configurable: true,
      },
      sectionRowIndex: {
        get() {
          const p = this.parentNode;
          if (!p || p.nodeType !== 1) return -1;
          if (is(p, 'table')) return tableRows(p).indexOf(this);
          return isSection(p) ? kids(p, isRow).indexOf(this) : -1;
        },
        enumerable: true, configurable: true,
      },
      cells: { get() { return same(this, 'cells', () => kids(this, isCell)); }, enumerable: true, configurable: true },
    });
    methods(R, {
      insertCell(index) { return insertKid(this, index, isCell, 'td'); },
      deleteCell(index) { need(arguments, 1, 'deleteCell', 'HTMLTableRowElement'); deleteKid(this, index, isCell); },
    });
  }

  // https://html.spec.whatwg.org/multipage/tables.html#dom-tdth-cellindex
  const C = W.HTMLTableCellElement;
  if (C) {
    Object.defineProperty(C.prototype, 'cellIndex', {
      get() { const p = this.parentNode; return p && p.nodeType === 1 && isRow(p) ? kids(p, isCell).indexOf(this) : -1; },
      enumerable: true, configurable: true,
    });
  }

  // https://dom.spec.whatwg.org/#insert-adjacent
  const adjacent = (el, where, node) => {
    switch (lower(where)) {
      case 'beforebegin': { const p = el.parentNode; return p ? p.insertBefore(node, el) : null; }
      case 'afterbegin': return el.insertBefore(node, el.firstChild);
      case 'beforeend': return el.insertBefore(node, null);
      case 'afterend': { const p = el.parentNode; return p ? p.insertBefore(node, el.nextSibling) : null; }
      default: throw err('SyntaxError', `Failed to execute 'insertAdjacent' on 'Element': The value provided ('${where}') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'.`);
    }
  };
  methods(W.Element, {
    insertAdjacentElement(where, element) {
      need(arguments, 2, 'insertAdjacentElement', 'Element');
      where = String(where);
      if (!isNode(element) || element.nodeType !== 1) throw new TypeError("Failed to execute 'insertAdjacentElement' on 'Element': parameter 2 is not of type 'Element'.");
      return adjacent(this, where, element);
    },
    insertAdjacentText(where, data) {
      need(arguments, 2, 'insertAdjacentText', 'Element');
      where = String(where);
      adjacent(this, where, (this.ownerDocument || W.document).createTextNode(String(data)));
    },
    // https://html.spec.whatwg.org/multipage/dynamic-markup-insertion.html#dom-element-insertadjacenthtml
    insertAdjacentHTML(position, string) {
      need(arguments, 2, 'insertAdjacentHTML', 'Element');
      position = String(position);
      string = String(string);
      let context;
      const pos = lower(position);
      if (pos === 'beforebegin' || pos === 'afterend') {
        context = this.parentNode;
        if (!context || context.nodeType === 9) throw err('NoModificationAllowedError', "Failed to execute 'insertAdjacentHTML' on 'Element': The element has no parent.");
      } else if (pos === 'afterbegin' || pos === 'beforeend') context = this;
      else throw err('SyntaxError', `Failed to execute 'insertAdjacentHTML' on 'Element': The value provided ('${position}') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'.`);
      const doc = this.ownerDocument || W.document;
      // Not an element, or an HTML <html>: a body context. The fragment is parsed in a fresh
      // element of the context's name and namespace (innerHTML parses with its element as the
      // context); a custom element name parses like any unknown HTML element (no constructor runs).
      let ns = HTML_NS, name = 'body';
      if (context.nodeType === 1 && !is(context, 'html')) {
        ns = context.namespaceURI;
        name = ns === HTML_NS && context.localName.includes('-') ? 'div' : context.localName;
      }
      const tmp = doc.createElementNS(ns, name);
      tmp.innerHTML = string;
      const src = is(tmp, 'template') ? tmp.content : tmp;
      const frag = doc.createDocumentFragment();
      while (src.firstChild) frag.appendChild(src.firstChild);
      adjacent(this, position, frag);
    },
  });
})();
