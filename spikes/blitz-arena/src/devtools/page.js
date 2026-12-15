// CDP Runtime/DOM/CSS inside the page (src/devtools). The Rust side calls
// __sarko_cdp(callId, '{"m":method,"p":params}'); the answer goes back through native op 1120
// as '{"result":...}' or '{"error":"..."}'. Return value: 1 answered, 2 answered later
// (awaitPromise). Object handles and node ids live here, in the page's JS heap, so they
// survive hibernation and revive in another process with the rest of the page.
(function (N) {
  if (!N || globalThis.__sarko_cdp) return;
  const stringify = JSON.stringify, parse = JSON.parse, indirectEval = eval, Fn = Function, P = Promise;
  const objs = new Map(); // objectId -> value
  let nextObj = 1;
  const nodeIds = new Map(), nodes = new Map(); // node -> id, id -> node
  let nextNode = 1;
  const DEFER = {};
  const reply = (id, r) => N(1120, id, stringify(r));

  function nid(n) {
    let id = nodeIds.get(n);
    if (!id) { id = nextNode++; nodeIds.set(n, id); nodes.set(id, n); }
    return id;
  }
  function obj(id) {
    if (!objs.has(id)) throw new Error('Could not find object with given id');
    return objs.get(id);
  }
  function node(p) {
    let n;
    if (p.nodeId) n = nodes.get(p.nodeId);
    else if (p.backendNodeId) n = nodes.get(p.backendNodeId);
    else if (p.objectId) n = obj(p.objectId);
    if (!n || typeof n.nodeType !== 'number') throw new Error('Could not find node with given id');
    return n;
  }
  function isNode(v) {
    try { return typeof Node === 'function' && v instanceof Node; } catch (e) { return false; }
  }
  function unser(s) {
    if (s === 'NaN') return NaN;
    if (s === 'Infinity') return Infinity;
    if (s === '-Infinity') return -Infinity;
    if (s === '-0') return -0;
    if (/n$/.test(s)) return BigInt(s.slice(0, -1));
    return undefined;
  }
  function className(v) {
    try { return (v.constructor && v.constructor.name) || 'Object'; } catch (e) { return 'Object'; }
  }
  function remote(v, byValue) {
    const t = typeof v;
    if (v === undefined) return { type: 'undefined' };
    if (v === null) return { type: 'object', subtype: 'null', value: null };
    if (t === 'number') {
      if (!isFinite(v) || Object.is(v, -0)) return { type: 'number', unserializableValue: Object.is(v, -0) ? '-0' : String(v), description: String(v) };
      return { type: 'number', value: v, description: String(v) };
    }
    if (t === 'string' || t === 'boolean') return { type: t, value: v, description: String(v) };
    if (t === 'bigint') return { type: 'bigint', unserializableValue: v + 'n', description: v + 'n' };
    if (byValue && t !== 'symbol') {
      try { const s = stringify(v); return { type: t === 'function' ? 'function' : 'object', value: s === undefined ? undefined : parse(s) }; } catch (e) { /* cyclic: a handle */ }
    }
    const id = String(nextObj++);
    objs.set(id, v);
    if (t === 'symbol') return { type: 'symbol', description: String(v), objectId: id };
    if (t === 'function') return { type: 'function', className: 'Function', description: String(v).slice(0, 200), objectId: id };
    const r = { type: 'object', className: className(v), description: className(v), objectId: id };
    if (Array.isArray(v)) { r.subtype = 'array'; r.description = 'Array(' + v.length + ')'; }
    else if (isNode(v)) { r.subtype = 'node'; r.description = (v.nodeName || '').toLowerCase(); }
    else if (v instanceof Error) { r.subtype = 'error'; r.description = v.stack ? String(v) + '\n' + v.stack : String(v); }
    else if (v instanceof RegExp) { r.subtype = 'regexp'; r.description = String(v); }
    else if (v instanceof Date) { r.subtype = 'date'; r.description = String(v); }
    else if (v instanceof P) { r.subtype = 'promise'; }
    else if (v instanceof Map) { r.subtype = 'map'; r.description = 'Map(' + v.size + ')'; }
    else if (v instanceof Set) { r.subtype = 'set'; r.description = 'Set(' + v.size + ')'; }
    else if (v === globalThis) { r.className = 'Window'; r.description = 'Window'; }
    return r;
  }
  function exc(e) {
    const text = (e && e.message !== undefined) ? 'Uncaught ' + (e.name || 'Error') + ': ' + e.message : 'Uncaught ' + String(e);
    return { exceptionId: 1, text: 'Uncaught', lineNumber: 0, columnNumber: 0, exception: remote(e), description: text, stackTrace: { callFrames: [] } };
  }
  // A value (or a thrown error) as a Runtime result, awaiting it when asked.
  function settle(id, p, run) {
    let v;
    try { v = run(); } catch (e) { return { result: remote(e), exceptionDetails: exc(e) }; }
    if (p.awaitPromise && v && typeof v.then === 'function') {
      P.resolve(v).then((r) => reply(id, { result: { result: remote(r, p.returnByValue) } }),
        (e) => reply(id, { result: { result: remote(e), exceptionDetails: exc(e) } }));
      return DEFER;
    }
    return { result: remote(v, p.returnByValue) };
  }
  function arg(a) {
    if ('objectId' in a) return obj(a.objectId);
    if ('unserializableValue' in a) return unser(a.unserializableValue);
    return a.value;
  }
  function describe(n, depth) {
    const d = { nodeId: nid(n), backendNodeId: nid(n), nodeType: n.nodeType, nodeName: n.nodeName || '', localName: n.localName || '', nodeValue: n.nodeValue || '' };
    const kids = n.childNodes ? Array.from(n.childNodes) : [];
    d.childNodeCount = kids.length;
    if (n.nodeType === 1) {
      d.attributes = [];
      for (const a of n.getAttributeNames()) d.attributes.push(a, n.getAttribute(a) || '');
    } else if (n.nodeType === 9) {
      d.documentURL = String(location.href); d.baseURL = String(n.baseURI || location.href); d.xmlVersion = ''; d.compatibilityMode = 'NoQuirksMode';
    } else if (n.nodeType === 10) {
      d.publicId = n.publicId || ''; d.systemId = n.systemId || ''; d.nodeName = n.name || 'html';
    }
    if (depth !== 0 && kids.length) d.children = kids.map((c) => describe(c, depth - 1));
    return d;
  }
  function quad(el) {
    const r = el.getBoundingClientRect();
    return [r.left, r.top, r.right, r.top, r.right, r.bottom, r.left, r.bottom];
  }
  const props = ['display', 'position', 'width', 'height', 'color', 'background-color', 'font-family', 'font-size', 'font-weight', 'line-height', 'margin-top', 'margin-right', 'margin-bottom', 'margin-left', 'padding-top', 'padding-right', 'padding-bottom', 'padding-left', 'border-top-width', 'visibility', 'opacity', 'overflow', 'z-index', 'float', 'text-align', 'box-sizing', 'flex-direction', 'top', 'left', 'right', 'bottom'];

  const H = {
    'Runtime.evaluate': (p, id) => settle(id, p, () => indirectEval(String(p.expression))),
    'Runtime.callFunctionOn': (p, id) => settle(id, p, () => {
      const f = indirectEval('(' + p.functionDeclaration + ')');
      if (typeof f !== 'function') throw new TypeError('Given expression does not evaluate to a function');
      const self = p.objectId ? obj(p.objectId) : globalThis;
      return f.apply(self, (p.arguments || []).map(arg));
    }),
    'Runtime.awaitPromise': (p, id) => settle(id, { awaitPromise: true, returnByValue: p.returnByValue }, () => obj(p.promiseObjectId)),
    'Runtime.getProperties': (p) => {
      const o = obj(p.objectId), out = [];
      if (o !== null && (typeof o === 'object' || typeof o === 'function')) {
        for (const k of Reflect.ownKeys(o)) {
          if (typeof k === 'symbol') continue;
          const d = Object.getOwnPropertyDescriptor(o, k);
          let v;
          try { v = 'value' in d ? d.value : o[k]; } catch (e) { v = undefined; }
          out.push({ name: k, value: remote(v), configurable: !!d.configurable, enumerable: !!d.enumerable, writable: !!d.writable, isOwn: true });
        }
      }
      return { result: out };
    },
    'Runtime.releaseObject': (p) => { objs.delete(p.objectId); return {}; },
    'Runtime.releaseObjectGroup': () => { objs.clear(); return {}; },
    'DOM.getDocument': (p) => ({ root: describe(document, p.depth === undefined ? 2 : p.depth) }),
    'DOM.describeNode': (p) => ({ node: describe(node(p), p.depth === undefined ? 0 : p.depth) }),
    'DOM.requestChildNodes': () => ({}),
    'DOM.querySelector': (p) => { const r = node(p).querySelector(p.selector); return { nodeId: r ? nid(r) : 0 }; },
    'DOM.querySelectorAll': (p) => ({ nodeIds: Array.from(node(p).querySelectorAll(p.selector), nid) }),
    'DOM.resolveNode': (p) => ({ object: remote(node(p)) }),
    'DOM.requestNode': (p) => ({ nodeId: nid(obj(p.objectId)) }),
    'DOM.pushNodesByBackendIdsToFrontend': (p) => ({ nodeIds: p.backendNodeIds }),
    'DOM.getOuterHTML': (p) => {
      const n = node(p);
      if (n.nodeType === 9) return { outerHTML: (n.doctype ? '<!DOCTYPE ' + (n.doctype.name || 'html') + '>' : '') + n.documentElement.outerHTML };
      return { outerHTML: n.nodeType === 1 ? n.outerHTML : (n.nodeValue || '') };
    },
    'DOM.setOuterHTML': (p) => { node(p).outerHTML = p.outerHTML; return {}; },
    'DOM.setAttributeValue': (p) => { node(p).setAttribute(p.name, p.value); return {}; },
    'DOM.removeAttribute': (p) => { node(p).removeAttribute(p.name); return {}; },
    'DOM.setNodeValue': (p) => { node(p).nodeValue = p.value; return {}; },
    'DOM.removeNode': (p) => { const n = node(p); if (n.parentNode) n.parentNode.removeChild(n); return {}; },
    'DOM.focus': (p) => { const n = node(p); if (n.focus) n.focus(); return {}; },
    'DOM.scrollIntoViewIfNeeded': (p) => { const n = node(p); if (n.scrollIntoView) n.scrollIntoView(); return {}; },
    'DOM.getBoxModel': (p) => {
      const n = node(p), q = quad(n), r = n.getBoundingClientRect();
      return { model: { content: q, padding: q, border: q, margin: q, width: r.width, height: r.height } };
    },
    'DOM.getContentQuads': (p) => ({ quads: [quad(node(p))] }),
    'CSS.getComputedStyleForNode': (p) => {
      const cs = getComputedStyle(node(p)), out = [];
      const names = cs.length ? Array.from({ length: cs.length }, (_, i) => cs.item(i)) : props;
      for (const name of names) out.push({ name, value: String(cs.getPropertyValue(name)) });
      return { computedStyle: out };
    },
    'CSS.getInlineStylesForNode': (p) => {
      const s = node(p).style, out = [];
      for (let i = 0; s && i < s.length; i++) out.push({ name: s[i], value: s.getPropertyValue(s[i]) });
      return { inlineStyle: { cssProperties: out, shorthandEntries: [] } };
    },
  };

  Object.defineProperty(globalThis, '__sarko_cdp', {
    configurable: true,
    value: function (id, s) {
      let q;
      try { q = parse(s); } catch (e) { reply(id, { error: 'bad request' }); return 1; }
      const f = H[q.m];
      if (!f) { reply(id, { error: q.m + ' wasn\'t found' }); return 1; }
      try {
        const r = f(q.p || {}, id);
        if (r === DEFER) return 2;
        reply(id, { result: r });
      } catch (e) {
        reply(id, { error: String((e && e.message) || e) });
      }
      return 1;
    },
  });
  delete globalThis.__sarko_cdp_n;
})(globalThis.__sarko_cdp_n || globalThis.__n);
