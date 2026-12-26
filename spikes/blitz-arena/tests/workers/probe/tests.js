// Runs in every realm kind (page, dedicated, blob, module, shared). Classic or imported.
(function (g) {
  const HOST = g.__HOST || g.location.host;
  const WS = 'ws://' + HOST, HTTP = 'http://' + HOST;
  const lim = (p, ms = 3000) => Promise.race([p, new Promise((_, r) => setTimeout(() => r(new Error('timeout')), ms))]);
  const med = (a) => a.sort((x, y) => x - y)[a.length >> 1];
  const open = (path, bt, pr) => new Promise((ok, no) => { const w = pr ? new WebSocket(WS + path, pr) : new WebSocket(WS + path); if (bt) w.binaryType = bt; w.onopen = () => ok(w); w.onerror = () => no(new Error('ws error')); });
  const next = (w) => new Promise((ok) => { w.onmessage = (e) => ok(e.data); });
  const idb = (name) => new Promise((ok, no) => { const r = indexedDB.open(name, 1); r.onupgradeneeded = () => r.result.createObjectStore('s'); r.onsuccess = () => ok(r.result); r.onerror = () => no(r.error); });
  const rq = (r) => new Promise((ok, no) => { r.onsuccess = () => ok(r.result); r.onerror = () => no(r.error); });
  const T = {
    async ws_text() { const w = await open('/echo'); const n = next(w); w.send('h\u00e9llo \u{1F30D}'); const r = await n; w.close(); return r === 'h\u00e9llo \u{1F30D}' || 'got ' + r; },
    async ws_bin_arraybuffer() { const w = await open('/echo', 'arraybuffer'); const n = next(w); w.send(Uint8Array.from({ length: 256 }, (_, i) => i)); const r = new Uint8Array(await n); w.close(); return (r.length === 256 && r.every((x, i) => x === i)) || 'bad bytes ' + r.length; },
    async ws_bin_blob() { const w = await open('/echo', 'blob'); const n = next(w); w.send(new Blob([Uint8Array.from({ length: 256 }, (_, i) => i)])); const b = await n; w.close(); if (!(b instanceof Blob)) return 'not a Blob: ' + typeof b; const r = new Uint8Array(await b.arrayBuffer()); return (r.length === 256 && r.every((x, i) => x === i)) || 'bad bytes, length ' + r.length; },
    async ws_frame_with_handshake() { const w = new WebSocket(WS + '/greet'); const r = await next(w); w.close(); return r === 'greeting' || r; },
    async ws_server_close() { const w = await open('/close'); const c = new Promise((ok) => { w.onclose = ok; }); w.send('x'); const e = await c; return (e.code === 4001 && e.reason === 'bye' && e.wasClean && e instanceof CloseEvent) || [e.code, e.reason, e.wasClean, String(e)].join(); },
    async ws_client_close_event() { const w = await open('/echo'); const c = new Promise((ok) => { w.onclose = ok; }); w.close(3001, 'x'); const e = await c; return (e.code === 3001 && w.readyState === 3) || e.code; },
    async ws_subprotocol() { const w = await open('/proto', null, ['a', 'b']); const p = w.protocol; w.close(); return p === 'a' || p; },
    async ws_rtt_ms() { const w = await open('/echo'); const a = []; for (let i = 0; i < 15; i++) { const t = performance.now(), n = next(w); w.send('p'); await n; a.push(performance.now() - t); } w.close(); return 'median ' + med(a).toFixed(1); },
    async eventsource() { const e = new EventSource(HTTP + '/sse'); const r = await new Promise((ok, no) => { e.onmessage = (m) => ok(m.data); e.onerror = () => no(new Error('sse error')); }); e.close(); return r === 'tick' || r; },
    async idb_put_get() { const d = await idb('probe-' + g.__KIND); await rq(d.transaction('s', 'readwrite').objectStore('s').put({ a: new Date(5), b: [1, 2] }, 'k')); const v = await rq(d.transaction('s').objectStore('s').get('k')); d.close(); return (v && v.a.getTime() === 5 && v.b[1] === 2) || JSON.stringify(v); },
    async idb_reads_page_db() { const d = await idb('from-page'); const v = await rq(d.transaction('s').objectStore('s').get('k')); d.close(); return v === 'page-value' || String(v); },
    async broadcast_to_page() { const b = new BroadcastChannel('probe'); const n = new Promise((ok) => { b.onmessage = (e) => ok(e.data); }); b.postMessage({ hi: g.__KIND }); const r = await n; b.close(); return r === 'ack ' + g.__KIND || r; },
    async fetch_text() { const r = await fetch(HTTP + '/slow'); return (await r.text()) === 'slow'; },
    async timeout0_ms() { const a = []; for (let i = 0; i < 10; i++) { const t = performance.now(); await new Promise((r) => setTimeout(r, 0)); a.push(performance.now() - t); } return 'median ' + med(a).toFixed(1); },
    async channel_rtt_ms() { const c = new MessageChannel(); c.port2.onmessage = () => c.port2.postMessage(1); const a = []; for (let i = 0; i < 10; i++) { const t = performance.now(); await new Promise((r) => { c.port1.onmessage = r; c.port1.postMessage(1); }); a.push(performance.now() - t); } return 'median ' + med(a).toFixed(1); },
    async dynamic_import() { const m = await import(HTTP + '/probe/dep.mjs'); return m.value === 42; },
    async nested_worker() { const w = new Worker(HTTP + '/probe/echo.js'); const n = new Promise((ok, no) => { w.onmessage = (e) => ok(e.data); w.onerror = (e) => no(new Error('error event ' + e.message)); }); w.postMessage('n'); const r = await n; w.terminate(); return r === 'n' || r; },
    async crypto_digest() { return (await crypto.subtle.digest('SHA-256', new Uint8Array(1))).byteLength === 32; },
    async storage_estimate() { return typeof (await navigator.storage.estimate()).quota === 'number'; },
    async caches_roundtrip() { const c = await caches.open('p'); await c.put(HTTP + '/x', new Response('y')); return (await (await c.match(HTTP + '/x')).text()) === 'y'; },
    async locks() { return (await navigator.locks.request('l', () => 7)) === 7; },
  };
  const NAMES = ['WebSocket', 'CloseEvent', 'EventSource', 'indexedDB', 'IDBKeyRange', 'BroadcastChannel', 'Worker', 'SharedWorker', 'caches', 'CacheStorage', 'OffscreenCanvas', 'createImageBitmap', 'ImageBitmap', 'ImageData', 'Path2D', 'DOMMatrix', 'CompressionStream', 'DecompressionStream', 'FontFace', 'fonts', 'Notification', 'SharedArrayBuffer', 'Atomics', 'WebAssembly', 'PerformanceObserver', 'requestAnimationFrame', 'trustedTypes', 'scheduler', 'ReadableStream', 'TextDecoderStream', 'URLPattern', 'AbortSignal', 'DOMException', 'QuotaExceededError', 'ProgressEvent', 'PromiseRejectionEvent', 'MessageChannel', 'structuredClone', 'crypto', 'FileReaderSync', 'WebTransport', 'VideoDecoder', 'AudioDecoder', 'WebGL2RenderingContext', 'FileSystemHandle', 'PermissionStatus', 'ServiceWorkerRegistration', 'NavigatorUAData', 'WorkerGlobalScope', 'DedicatedWorkerGlobalScope', 'SharedWorkerGlobalScope'];
  const NAV = ['userAgent', 'userAgentData', 'language', 'languages', 'onLine', 'hardwareConcurrency', 'deviceMemory', 'storage', 'locks', 'permissions', 'serviceWorker', 'connection', 'gpu', 'mediaCapabilities'];
  g.__runProbe = async (kind) => {
    g.__KIND = kind;
    const out = {};
    for (const k in T) { if (g.__SKIP && g.__SKIP.includes(k)) continue; try { const r = await lim(T[k]()); out[k] = r === true ? 'ok' : typeof r === 'string' && r.startsWith('median') ? r : 'FAIL ' + r; } catch (e) { out[k] = 'FAIL ' + (e && e.name) + ': ' + (e && e.message); } }
    out.missing = NAMES.filter((n) => { try { return typeof g[n] === 'undefined'; } catch (e) { return true; } }).join(' ');
    out.missingNav = NAV.filter((n) => !(n in navigator)).join(' ');
    out.href = String(g.location.href).slice(0, 60);
    out.scope = Object.prototype.toString.call(g);
    return out;
  };
})(globalThis);
