onmessage = (e) => { const m = e.data; switch (m.c) {
 case 'echo': return postMessage(m.v);
 case 'buf': return postMessage(m.v.byteLength, []);
 case 'back': { const b = new ArrayBuffer(8); postMessage(b, [b]); return postMessage('after ' + b.byteLength); }
 case 'throw': throw new RangeError('boom');
 case 'reject': Promise.reject(new Error('rej')); return;
 case 'busy': { postMessage('started'); for (;;); }
 case 'spin': { const t = performance.now(); while (performance.now() - t < m.ms); return postMessage('spun'); }
 case 'close': postMessage('a'); close(); postMessage('b'); return;
 case 'port': e.ports[0].onmessage = (x) => e.ports[0].postMessage('via ' + x.data); return;
 case 'portfirst': e.ports[0].postMessage('hello'); return;
 case 'sab': return postMessage(m.v instanceof SharedArrayBuffer);
 case 'oc': { const c = new OffscreenCanvas(2, 2); return postMessage(!!c.getContext('2d')); }
} };
