importScripts('tests.js');
let n = 0;
onconnect = (e) => { const p = e.ports[0], me = ++n; p.onmessage = async (m) => { if (m.data === 'count') return p.postMessage({ n, me, name: self.name }); p.postMessage(await __runProbe(m.data)); }; };
