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
  // Events the current command sends before its reply; `sentKids`: nodes whose children the
  // front end has (DOM.setChildNodes), the only ones it wants mutations of.
  let events = [], observer = null, channel = 0;
  const sentKids = new Set();
  const emit = (method, params) => events.push([method, params]);
  // Whitespace-only text nodes are not shown (as Chrome).
  const shown = (c) => c.nodeType !== 3 || c.nodeValue.trim() !== '';
  const kids = (n) => (n.childNodes ? Array.from(n.childNodes).filter(shown) : []);
  const attrs = (n) => { const out = []; for (const a of n.getAttributeNames()) out.push(a, n.getAttribute(a) || ''); return out; };
  function pushKids(n, depth) {
    sentKids.add(n);
    emit('DOM.setChildNodes', { parentId: nid(n), nodes: kids(n).map((c) => fresh(c, depth - 1)) });
  }
  // A node the front end receives anew: whatever it had below is gone there.
  const fresh = (n, depth) => { sentKids.delete(n); return describe(n, depth); };
  // Make `n` known to the front end: its ancestors' children, top down.
  function reveal(n) {
    const path = [];
    for (let p = n.parentNode; p; p = p.parentNode) path.unshift(p);
    for (const p of path) if (!sentKids.has(p)) pushKids(p, 1);
    return nid(n);
  }
  // Mutations reach the front end as net changes, in batches. The front end runs on this same
  // thread (Chrome gives it its own process) and redraws a long list in up to a second, so a
  // busy page must not send it every step: a timer that comes back late after a batch measures
  // that cost, and the next batch waits three times as long.
  // (Looked up when used: timers are installed after this file runs.)
  const later = (f, ms) => setTimeout(f, ms), clock = () => performance.now();
  let queued = [], waiting = false;
  function mutated(records) {
    for (const r of records) {
      queued.push(r);
      // A rewritten <style> keeps its rule count: forget its index.
      const t = r.target, style = t.nodeName === 'STYLE' ? t : t.parentNode && t.parentNode.nodeName === 'STYLE' ? t.parentNode : null;
      if (style && style.sheet) indexes.delete(style.sheet);
    }
    if (!waiting) flush();
  }
  function release() { waiting = false; if (queued.length) flush(); }
  function flush() {
    // Set up before sending, so the timer covers the front end's work on this batch.
    waiting = true;
    const t0 = clock();
    later(() => { const late = clock() - t0 - 100; if (late > 30) later(release, 3 * late); else release(); }, 100);
    const attrs = new Map(), texts = new Set(), counted = new Set(), lists = new Map(); // parent -> children touched
    for (const r of queued.splice(0)) {
      const t = r.target;
      if (!nodeIds.has(t)) continue;
      if (r.type === 'attributes') {
        if (!attrs.has(t)) attrs.set(t, new Set());
        attrs.get(t).add(r.attributeName);
      } else if (r.type === 'characterData') {
        texts.add(t);
      } else if (sentKids.has(t)) {
        if (!lists.has(t)) lists.set(t, new Set());
        const touched = lists.get(t);
        for (const n of Array.from(r.removedNodes)) touched.add(n);
        for (const n of Array.from(r.addedNodes)) touched.add(n);
      } else {
        counted.add(t);
      }
    }
    // As Chrome: an event per removed or inserted child (not the whole list again). Removals
    // first, then insertions in tree order, so every previous sibling is already there.
    for (const [t, touched] of lists) {
      if (touched.size > 200) { pushKids(t, 1); continue; }
      const id = nid(t);
      for (const n of touched) if (nodeIds.has(n)) emit('DOM.childNodeRemoved', { parentNodeId: id, nodeId: nid(n) });
      const added = Array.from(touched).filter((n) => n.parentNode === t && shown(n)).sort((x, y) => (x.compareDocumentPosition(y) & 4 ? -1 : 1));
      for (const n of added) {
        let prev = n.previousSibling;
        while (prev && !shown(prev)) prev = prev.previousSibling;
        emit('DOM.childNodeInserted', { parentNodeId: id, previousNodeId: prev ? nid(prev) : 0, node: fresh(n, 0) });
      }
    }
    for (const [t, names] of attrs) {
      for (const name of names) {
        const v = t.getAttribute(name);
        if (v === null) emit('DOM.attributeRemoved', { nodeId: nid(t), name });
        else emit('DOM.attributeModified', { nodeId: nid(t), name, value: v });
      }
    }
    for (const t of texts) emit('DOM.characterDataModified', { nodeId: nid(t), characterData: t.nodeValue || '' });
    for (const t of counted) emit('DOM.childNodeCountUpdated', { nodeId: nid(t), childNodeCount: kids(t).length });
    if (events.length) reply(channel, { events: events.splice(0) });
  }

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
    const list = kids(n);
    d.childNodeCount = list.length;
    if (n.nodeType === 1) {
      d.attributes = attrs(n);
    } else if (n.nodeType === 9) {
      d.documentURL = String(location.href); d.baseURL = String(n.baseURI || location.href); d.xmlVersion = ''; d.compatibilityMode = 'NoQuirksMode';
    } else if (n.nodeType === 10) {
      d.publicId = n.publicId || ''; d.systemId = n.systemId || ''; d.nodeName = n.name || 'html';
    }
    // A lone text child comes along, as in Chrome (the tree shows it inline).
    if ((depth !== 0 && list.length) || (list.length === 1 && list[0].nodeType === 3)) {
      sentKids.add(n);
      d.children = list.map((c) => describe(c, depth - 1));
    }
    return d;
  }
  function quad(el) {
    const r = el.getBoundingClientRect();
    return [r.left, r.top, r.right, r.top, r.right, r.bottom, r.left, r.bottom];
  }
  const props = ['display', 'position', 'width', 'height', 'color', 'background-color', 'font-family', 'font-size', 'font-weight', 'line-height', 'margin-top', 'margin-right', 'margin-bottom', 'margin-left', 'padding-top', 'padding-right', 'padding-bottom', 'padding-left', 'border-top-width', 'visibility', 'opacity', 'overflow', 'z-index', 'float', 'text-align', 'box-sizing', 'flex-direction', 'top', 'left', 'right', 'bottom'];

  // A style declaration as CDP CSSStyle.
  function cssStyle(s) {
    const out = [];
    for (let i = 0; s && i < s.length; i++) out.push({ name: s[i], value: s.getPropertyValue(s[i]) + (s.getPropertyPriority(s[i]) ? ' !important' : ''), important: s.getPropertyPriority(s[i]) === 'important' });
    return { cssProperties: out, shorthandEntries: [], cssText: s ? String(s.cssText) : '' };
  }
  // Rules per sheet, keyed by what the rightmost compound selector needs (id, class, tag or '*'),
  // so a node is only tested against rules that can match it. Asking every rule about every
  // ancestor took a second per selection on a page with 20k rules, again on each mutation.
  const indexes = new WeakMap(); // sheet -> { length, list: [{ r, media }], keys: Map }
  function keysOf(selector) {
    if (selector.indexOf('\\') >= 0) return ['*']; // escaped names: always test
    let s = selector, was;
    do { was = s; s = s.replace(/\([^()]*\)|\[[^\[\]]*\]/g, ''); } while (s !== was);
    return s.split(',').map((part) => {
      const last = part.trim().split(/[\s>+~]+/).pop().split('::')[0];
      const m = /#[-\w]+/.exec(last) || /\.[-\w]+/.exec(last);
      if (m) return m[0];
      const t = /^[a-zA-Z][-\w]*/.exec(last);
      return t ? t[0].toLowerCase() : '*';
    });
  }
  function index(sheet) {
    let rules;
    try { rules = sheet.cssRules; } catch (e) { return null; } // cross-origin
    if (!rules) return null;
    let x = indexes.get(sheet);
    if (x && x.length === rules.length) return x;
    x = { length: rules.length, list: [], keys: new Map() };
    const walk = (rules, media) => {
      for (let i = 0; rules && i < rules.length; i++) {
        const r = rules[i], selector = r.selectorText;
        if (selector && r.style) {
          const n = x.list.push({ r, selector, media }) - 1;
          for (const k of keysOf(selector)) { const at = x.keys.get(k); if (!at) x.keys.set(k, [n]); else at.push(n); }
        } else if (r.cssRules) {
          walk(r.cssRules, r.type === 4 && r.conditionText ? media.concat(r.conditionText) : media);
        }
      }
    };
    walk(rules, []);
    indexes.set(sheet, x);
    return x;
  }
  // The page's style rules matching `el`, in sheet order (the front end reads later as
  // stronger). ponytail: not sorted by specificity or layer; UA rules are not listed.
  function matched(el) {
    const out = [], keys = ['*', String(el.localName).toLowerCase()];
    if (el.id) keys.push('#' + el.id);
    for (const c of Array.from(el.classList || [])) keys.push('.' + c);
    for (const sheet of Array.from(document.styleSheets)) {
      const x = index(sheet);
      if (!x) continue;
      const found = new Set();
      for (const k of keys) for (const n of x.keys.get(k) || []) found.add(n);
      for (const n of Array.from(found).sort((a, b) => a - b)) {
        const { r, selector, media } = x.list[n];
        let hit = false;
        try { hit = media.every((m) => matchMedia(m).matches) && el.matches(selector); } catch (e) { /* a selector matches() rejects */ }
        if (hit) out.push({ rule: { selectorList: { selectors: [{ text: selector }], text: selector }, origin: 'regular', style: cssStyle(r.style) }, matchingSelectors: [0] });
      }
    }
    return out;
  }
  const inlineStyle = (el) => (el.style ? cssStyle(el.style) : { cssProperties: [], shorthandEntries: [] });
  // The text of a page resource (Sources), from the HTTP cache when it can.
  // ponytail: the page's own fetch, so another origin's resource only if CORS lets the page read it.
  const load = (url) => fetch(url, { cache: 'force-cache' }).then((r) => r.text());
  function resources(frame) {
    const seen = new Map();
    const add = (url, type, mimeType) => { if (url && /^(https?|file):/.test(url) && !seen.has(url)) seen.set(url, { url, type, mimeType }); };
    for (const s of Array.from(document.scripts)) add(s.src, 'Script', 'text/javascript');
    for (const l of Array.from(document.querySelectorAll('link[rel~="stylesheet" i]'))) add(l.href, 'Stylesheet', 'text/css');
    for (const i of Array.from(document.images)) add(i.currentSrc || i.src, 'Image', 'image/*');
    return { frameTree: { frame, childFrames: [], resources: Array.from(seen.values()) } };
  }
  function scripts() {
    for (const s of Array.from(document.scripts)) {
      if (s.type && !/javascript|module|ecmascript/i.test(s.type)) continue;
      const text = s.src ? '' : s.textContent;
      emit('Debugger.scriptParsed', { scriptId: String(nid(s)), url: s.src || String(location.href), startLine: 0, startColumn: 0, endLine: text ? text.split('\n').length : 0, endColumn: 0, executionContextId: 1, hash: String(nid(s)), isModule: s.type === 'module', length: text.length });
    }
  }
  // Object preview for the console (Runtime.evaluate generatePreview).
  function preview(v, r) {
    if (v === null || typeof v !== 'object') return r;
    const props = [];
    let overflow = false;
    try {
      for (const k of Object.keys(v)) {
        if (props.length === 5 && !Array.isArray(v)) { overflow = true; break; }
        if (props.length === 100) { overflow = true; break; }
        const x = v[k], t = typeof x;
        props.push({ name: k, type: x === null ? 'object' : t, subtype: x === null ? 'null' : Array.isArray(x) ? 'array' : undefined, value: t === 'string' ? x.slice(0, 100) : t === 'object' && x !== null ? (Array.isArray(x) ? 'Array(' + x.length + ')' : className(x)) : t === 'function' ? '' : String(x) });
      }
    } catch (e) { return r; }
    r.preview = { type: 'object', subtype: r.subtype, description: r.description, overflow, properties: props };
    return r;
  }

  const H = {
    // The console's eager evaluation asks for no side effects, which only running it could
    // tell: refuse, and nothing is evaluated while the user types.
    'Runtime.evaluate': (p, id) => {
      if (p.throwOnSideEffect) return { result: { type: 'undefined' }, exceptionDetails: { exceptionId: 1, text: 'EvalError', lineNumber: 0, columnNumber: 0, exception: { type: 'object', subtype: 'error', className: 'EvalError', description: 'EvalError: Possible side-effect in debug-evaluate' } } };
      let value;
      const out = settle(id, p, () => (value = indirectEval(String(p.expression))));
      if (p.generatePreview && out !== DEFER && !out.exceptionDetails) preview(value, out.result);
      return out;
    },
    'Runtime.globalLexicalScopeNames': () => ({ names: [] }),
    'Runtime.compileScript': () => ({}),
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
    'DOM.getDocument': (p, id) => {
      // Mutations go out as events on this call's channel while the front end is attached.
      channel = id;
      sentKids.clear();
      queued = [];
      if (!observer && typeof MutationObserver === 'function') {
        observer = new MutationObserver(mutated);
        observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
      }
      return { root: describe(document, p.depth === undefined ? 2 : p.depth) };
    },
    'DOM.describeNode': (p) => ({ node: describe(node(p), p.depth === undefined ? 0 : p.depth) }),
    'DOM.requestChildNodes': (p) => { pushKids(node(p), p.depth === undefined ? 1 : p.depth); return {}; },
    'DOM.querySelector': (p) => { const r = node(p).querySelector(p.selector); return { nodeId: r ? nid(r) : 0 }; },
    'DOM.querySelectorAll': (p) => ({ nodeIds: Array.from(node(p).querySelectorAll(p.selector), nid) }),
    'DOM.resolveNode': (p) => ({ object: remote(node(p)) }),
    'DOM.requestNode': (p) => ({ nodeId: reveal(node({ objectId: p.objectId })) }),
    'DOM.pushNodesByBackendIdsToFrontend': (p) => ({ nodeIds: p.backendNodeIds.map((b) => (nodes.has(b) ? reveal(nodes.get(b)) : 0)) }),
    'DOM.getNodeForLocation': (p) => {
      const n = document.elementFromPoint(p.x, p.y) || document.documentElement;
      return { backendNodeId: nid(n), nodeId: nid(n) };
    },
    'DOM.setAttributesAsText': (p) => {
      const n = node(p), t = document.createElement('template');
      t.innerHTML = '<div ' + p.text + '></div>';
      const from = t.content.firstElementChild;
      if (p.name && !(from && from.hasAttribute(p.name))) n.removeAttribute(p.name);
      for (const a of from ? from.getAttributeNames() : []) n.setAttribute(a, from.getAttribute(a));
      return {};
    },
    // Runtime.addBinding (inject.rs): a global taking one string, as Chrome's. A page can ask for
    // one through here too; calls of names no client registered are dropped.
    'Sarko.addBinding': (p) => {
      const name = String(p.name);
      globalThis[name] = function (payload) {
        if (arguments.length !== 1 || typeof payload !== 'string') throw new TypeError('Invalid arguments: should be exactly one string.');
        N(1122, name, payload);
      };
      return {};
    },
    // "Inspect" from the page's context menu (sarko's own command).
    'Sarko.inspectAt': (p) => {
      const n = document.elementFromPoint(p.x, p.y) || document.body || document.documentElement;
      emit('Overlay.inspectNodeRequested', { backendNodeId: nid(n) });
      return {};
    },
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
    'CSS.getInlineStylesForNode': (p) => ({ inlineStyle: inlineStyle(node(p)) }),
    'CSS.getMatchedStylesForNode': (p) => {
      let el = node(p);
      if (el.nodeType !== 1) el = el.parentNode;
      const inherited = [];
      for (let a = el.parentNode; a && a.nodeType === 1; a = a.parentNode) inherited.push({ inlineStyle: inlineStyle(a), matchedCSSRules: matched(a) });
      return { inlineStyle: inlineStyle(el), matchedCSSRules: matched(el), inherited, pseudoElements: [], cssKeyframesRules: [] };
    },
    'CSS.getPlatformFontsForNode': () => ({ fonts: [] }),
    'CSS.getBackgroundColors': () => ({}),
    'Page.getResourceTree': (p) => resources(p.frame),
    'Page.getResourceContent': (p, id) => {
      if (p.url === String(location.href) || p.url === String(document.URL).split('#')[0]) {
        load(p.url).then((content) => reply(id, { result: { content, base64Encoded: false } }), () => reply(id, { result: { content: document.documentElement.outerHTML, base64Encoded: false } }));
      } else {
        load(p.url).then((content) => reply(id, { result: { content, base64Encoded: false } }), (e) => reply(id, { error: String(e) }));
      }
      return DEFER;
    },
    'Debugger.enable': () => { scripts(); return { debuggerId: 'sarko' }; },
    'Debugger.getScriptSource': (p, id) => {
      const s = nodes.get(Number(p.scriptId));
      if (!s) throw new Error('No script for id');
      if (!s.src) return { scriptSource: s.textContent };
      load(s.src).then((scriptSource) => reply(id, { result: { scriptSource } }), (e) => reply(id, { error: String(e) }));
      return DEFER;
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
        events = [];
        const r = f(q.p || {}, id);
        if (r === DEFER) return 2;
        reply(id, { result: r, events: events.splice(0) });
      } catch (e) {
        reply(id, { error: String((e && e.message) || e), events: events.splice(0) });
      }
      return 1;
    },
  });
})(globalThis.__sarko_cdp_n);
