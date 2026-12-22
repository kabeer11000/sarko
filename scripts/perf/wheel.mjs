// Scripted wheel scroll over CDP (no OS input):
//   node wheel.mjs <port> [seconds=20] [deltaY=100] [hz=30] [move=0]
// Sends Input.dispatchMouseEvent mouseWheel near the left edge (x 40, mid-height: away from
// widgets that take the wheel), reversing direction every 40
// events, so a running browser's frame stats (SARKO_FRAME_STATS / HUD) cover a long scroll.
// move=1 also sends a mouseMoved before each wheel (a real pointer resting over the page).
const [port, secs = 20, dy = 100, hz = 30, move = 0] = process.argv.slice(2).map(Number);
const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
// The tab to drive: the last one whose URL contains $CDP_URL (default: the last tab).
const want = process.env.CDP_URL ?? "";
const pages = list.filter(t => (t.type ?? "page") === "page");
const tab = pages.filter(t => t.url.includes(want)).at(-1) ?? pages.at(-1);
console.log("tab", tab.url);
const ws = new WebSocket(tab.webSocketDebuggerUrl);
await new Promise((r, e) => { ws.onopen = r; ws.onerror = e; });
let id = 0;
const waiting = new Map();
ws.onmessage = m => { const d = JSON.parse(m.data); waiting.get(d.id)?.(d); waiting.delete(d.id); };
const send = (method, params) => new Promise(r => { waiting.set(++id, r); ws.send(JSON.stringify({ id, method, params })); });
const ev = async e => (await send('Runtime.evaluate', { expression: e, returnByValue: true })).result?.result?.value;
console.log('page', await ev('JSON.stringify([innerWidth, innerHeight, devicePixelRatio, scrollY, document.documentElement.scrollHeight])'));
// requestAnimationFrame intervals while scrolling: the same frame-rate measure in any browser.
await ev('window.__rafT = []; (function f(t) { __rafT.push(t); if (__rafT.length < 100000) requestAnimationFrame(f); })(performance.now()); 1');
const [vw, vh] = JSON.parse(await ev('JSON.stringify([innerWidth, innerHeight])'));
const at = { x: 40, y: Math.round(vh / 2) };
const end = Date.now() + secs * 1000;
let n = 0;
while (Date.now() < end) {
  const sign = Math.floor(n++ / 40) % 2 ? -1 : 1;
  if (move) send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: at.x + (n % 3), y: at.y });
  send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: at.x, y: at.y, deltaX: 0, deltaY: sign * dy });
  await new Promise(r => setTimeout(r, 1000 / hz));
}
console.log(`sent ${n} wheel events; scrollY now`, await ev('scrollY'));
const t = JSON.parse(await ev('JSON.stringify(__rafT)'));
const d = t.slice(2).map((v, i) => v - t[i + 1]).sort((a, b) => a - b);
const q = p => d[Math.min(d.length - 1, Math.floor(d.length * p))]?.toFixed(1);
console.log(`raf: ${d.length} frames, ${(d.length / secs).toFixed(1)} fps, interval p50 ${q(0.5)} p95 ${q(0.95)} p99 ${q(0.99)} ms, ${(100 * d.filter(x => x > 20).length / d.length).toFixed(1)}% over 20 ms`);
ws.close();
