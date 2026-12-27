// Page state kept beside every snapshot (session.rs). When a tab cannot be revived (a sarko
// update, an updated system DLL, a damaged file), it reloads from its URL and gets back its
// scroll position, edited form fields and sessionStorage. Op 1230 hands a capture to Rust.
// ponytail: fields are matched by id, else name, else document position; contenteditable
// text, password and file fields are not kept; sessionStorage is restored after load, so a
// page that reads it only at start-up misses it.
(function () {
  'use strict';
  const g = globalThis;
  const N = g.__sarko_pagestate_native;
  delete g.__sarko_pagestate_native;
  const [scrollX, scrollY] = ['scrollX', 'scrollY'].map((k) => (Object.getOwnPropertyDescriptor(g, k) || {}).get); // pages may replace them
  if (typeof N !== 'function' || !g.document) return;
  const MAX = 256 << 10;
  const SKIP = new Set(['password', 'hidden', 'file', 'submit', 'button', 'reset', 'image']);
  const fields = () => Array.from(document.querySelectorAll('input,textarea,select'));
  const key = (e) => (e.id ? '#' + e.id : e.name ? e.localName + '|' + e.name : '');

  function capture() {
    const f = [];
    fields().forEach((e, i) => {
      if (SKIP.has(e.type)) return;
      if (e.type === 'checkbox' || e.type === 'radio') {
        if (e.checked !== e.defaultChecked) f.push([key(e), i, e.checked]);
      } else if (e.localName === 'select') {
        // Every select: its default is not reliably known (selectedIndex may set the option's
        // selected attribute); `apply` leaves unchanged ones alone.
        if (e.selectedIndex >= 0) f.push([key(e), i, e.selectedIndex]);
      } else if (e.value !== e.defaultValue) {
        f.push([key(e), i, String(e.value)]);
      }
    });
    const s = {};
    try {
      for (let j = 0; j < sessionStorage.length; j++) {
        const n = sessionStorage.key(j);
        s[n] = sessionStorage.getItem(n);
      }
    } catch (_) {}
    const at = { x: scrollX(), y: scrollY(), f };
    let out = JSON.stringify(Object.assign({ s }, at));
    if (out.length > MAX) out = JSON.stringify(Object.assign({ s: {} }, at));
    N(1230, out.length > MAX ? '' : out);
    return 1;
  }

  function apply(_, json) {
    let st;
    try { st = JSON.parse(json); } catch (_) { return 0; }
    try {
      for (const [k, v] of Object.entries(st.s || {})) if (sessionStorage.getItem(k) === null) sessionStorage.setItem(k, v);
    } catch (_) {}
    const all = fields();
    for (const [k, i, v] of st.f || []) {
      let e = k && k[0] === '#' ? document.getElementById(k.slice(1)) : null;
      if (!e) e = all[i] && key(all[i]) === k ? all[i] : (k && all.find((x) => key(x) === k)) || (!k ? all[i] : null);
      if (!e || SKIP.has(e.type)) continue;
      if (typeof v === 'boolean' && e.checked !== v) e.checked = v;
      else if (typeof v === 'number' && e.localName === 'select' && e.selectedIndex !== v) e.selectedIndex = v;
      else if (typeof v === 'string' && e.localName !== 'select' && e.value !== v) e.value = v;
      else continue;
      e.dispatchEvent(new Event('input', { bubbles: true }));
      e.dispatchEvent(new Event('change', { bubbles: true }));
    }
    if (st.x || st.y) g.scrollTo(st.x, st.y);
    return 1;
  }

  // Not enumerable: page scripts listing window's own keys should not see them.
  Object.defineProperty(g, '__sarko_page_state', { value: capture, configurable: true });
  Object.defineProperty(g, '__sarko_apply_page_state', { value: apply, configurable: true });
})();
