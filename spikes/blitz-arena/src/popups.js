// window.open / window.opener across tabs (src/popups). Concatenated after forms.js, in its
// function: N, OP, location. A handle is a window id and nothing else, so it survives either
// tab hibernating; what needs the other page's objects (document, functions) is not there.
const M = globalThis.__sarko_msg; // webstd/messaging.js; frames.js, which runs next, deletes it
const handles = new Map();
const blocked = (what) => new DOMException("Blocked access to '" + what + "' of another window.", 'SecurityError');
function handle(id) {
  if (!id) return null;
  let w = handles.get(id);
  if (w) return w;
  const state = () => JSON.parse(N(OP.winState, id)); // [closed, URL or null if cross-origin]
  const nav = (u) => {
    let url;
    try { url = new URL(String(u), document.baseURI).href; } catch (e) { throw new DOMException("Invalid URL '" + u + "'", 'SyntaxError'); }
    N(OP.winNav, id, url);
  };
  const href = (what) => { const u = state()[1]; if (u === null) throw blocked(what); return u; };
  const loc = { assign: nav, replace: nav, reload: () => nav(href('reload')), toString: () => href('href') };
  Object.defineProperty(loc, 'href', { get: () => href('href'), set: nav, enumerable: true });
  for (const k of ['origin', 'protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash']) {
    Object.defineProperty(loc, k, { get: () => new URL(href(k))[k], enumerable: true });
  }
  w = {
    get closed() { return state()[0]; },
    close() { N(OP.winClose, id); },
    focus() { N(OP.winFocus, id); },
    blur() {},
    // postMessage(message, targetOrigin, transfer) / postMessage(message, { targetOrigin }).
    postMessage(message, options = undefined, transfer = undefined) {
      if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present.");
      const dict = options !== null && typeof options === 'object';
      let target = String(dict ? (options.targetOrigin === undefined ? '/' : options.targetOrigin) : options === undefined ? '/' : options);
      if (target !== '*' && target !== '/') {
        try { target = new URL(target).origin; } catch (e) { throw new DOMException("Invalid target origin '" + target + "' in a call to 'postMessage'.", 'SyntaxError'); }
      }
      const t = M.transferable(dict ? options.transfer : transfer, true);
      if (t.ports.length) throw new DOMException('A MessagePort cannot be transferred to another window.', 'DataCloneError');
      M.send(t, message, (s, ids, bytes) => N(OP.winPost, id, target, s, bytes));
    },
    get location() { return loc; },
    set location(u) { nav(u); },
    get document() { throw blocked('document'); },
    get window() { return w; },
    get self() { return w; },
    get frames() { return w; },
    get parent() { return w; },
    get top() { return w; },
    get opener() { return id === N(OP.opener) ? null : globalThis; },
    length: 0,
  };
  handles.set(id, w);
  return w;
}
M.mail.popup = (from, m, origin) => M.deliver(globalThis, m, origin, handle(from));

// HTML: assigning null disowns; anything else replaces the attribute with that value.
let disowned = false;
try {
  Object.defineProperty(globalThis, 'opener', {
    get: () => (disowned ? null : handle(N(OP.opener))),
    set(v) {
      if (v === null) disowned = true;
      else Object.defineProperty(globalThis, 'opener', { value: v, writable: true, enumerable: true, configurable: true });
    },
    enumerable: true,
    configurable: true,
  });
} catch (e) {}
globalThis.close = function close() { if (N(OP.close)) Object.defineProperty(globalThis, 'closed', { value: true, configurable: true }); };
globalThis.open = function (url = undefined, target = undefined, features = undefined) {
  url = url === undefined || url === null ? '' : String(url);
  target = target ? String(target) : '_blank';
  // window.open steps: an unparsable URL throws a SyntaxError.
  if (url) try { new URL(url, document.baseURI); } catch (e) { throw new DOMException("Failed to execute 'open' on 'Window': Invalid URL '" + url + "'", 'SyntaxError'); }
  if (['_self', '_top', '_parent'].includes(target.toLowerCase())) { if (url) location.assign(url); return globalThis; }
  const noopener = /(^|[,\s])(noopener|noreferrer)(\s*=\s*(1|yes|true))?\s*(,|$)/i.test(features || '');
  const id = N(OP.open, url, noopener ? 1 : 0, target);
  return noopener ? null : handle(id);
};
// The document's base URL: its own, except in about:blank and srcdoc, whose location is not it.
Object.defineProperty(globalThis, '__sarko_docbase', { value: () => N(OP.docBase), configurable: true });
