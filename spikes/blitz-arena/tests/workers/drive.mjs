// node drive.mjs <cdpPort> <url> [timeoutSec]: open url, wait for window.__R.done, print __R
const [,, port, url, secs = '240'] = process.argv;
const t = await (await fetch(`http://127.0.0.1:${port}/json/new?${encodeURIComponent(url)}`, { method: 'PUT' })).json();
const ws = new WebSocket(t.webSocketDebuggerUrl); await new Promise((r, j) => { ws.onopen = r; ws.onerror = j; });
let id = 0; const w = new Map(); ws.onmessage = (e) => { const m = JSON.parse(e.data); if (m.id) { w.get(m.id)?.(m); w.delete(m.id); } };
const ev = (x) => new Promise((r) => { const i = ++id; w.set(i, (m) => r(m.result?.result?.value)); ws.send(JSON.stringify({ id: i, method: 'Runtime.evaluate', params: { expression: x, returnByValue: true } })); });
const end = Date.now() + secs * 1000; let s;
do { await new Promise((r) => setTimeout(r, 1000)); s = await ev('JSON.stringify(window.__R||null)'); } while (Date.now() < end && !(s && JSON.parse(s)?.done));
console.log(JSON.stringify(JSON.parse(s || 'null'), null, 1)); process.exit(0);
