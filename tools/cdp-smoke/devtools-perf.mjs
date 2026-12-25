// Cost of DevTools on a big, busy page (tasks/devtools.md). Headless, no npm packages:
//   node tools/cdp-smoke/devtools-perf.mjs <browser.exe> <empty data dir, deleted first>
// env: ROWS (2000) SHEETS (60, 100 rules each) DEEP (0 wrapper divs) MUT (ms between
// mutations, 0 none) SHOT=<png of DevTools>
import { spawn } from 'node:child_process';
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
const [exe, data] = process.argv.slice(2);
const ROWS = +(process.env.ROWS || 2000), SHEETS = +(process.env.SHEETS || 60), MUT = +(process.env.MUT ?? 100), DEEP = +(process.env.DEEP || 0);
let html = '<!doctype html><title>Big</title>';
for (let s = 0; s < SHEETS; s++) {
  let css = '';
  for (let r = 0; r < 100; r++) css += `.s${s}r${r} > span, div.row .c${(s * 100 + r) % 700}:hover { color: #${(100 + r) % 999}; padding: ${r % 3}px }\n`;
  html += `<style>${css}</style>`;
}
html += '<style>.row{display:flex;gap:4px;height:18px;font-size:12px}.sel{background:#eef}</style><body><div id="clock">0</div>' + '<div class="nz app">'.repeat(DEEP) + '<div id="list">';
for (let i = 0; i < ROWS; i++) html += `<div class="row" id="row-${i}" role="row" data-id="${i}"><div class="c1"><span class="c2" tabindex="-1">sender ${i}</span></div><div class="c3"><span class="c4"><b>subject line ${i}</b></span><span class="c5"> snippet text of the message</span></div><div class="c6"><span title="date">Dec ${i % 28}</span></div></div>`;
html += '</div>'.repeat(DEEP);
html += `</div><script>
window.__gap = 0; window.__ticks = 0; let last = performance.now();
setInterval(() => { const n = performance.now(); window.__gap = Math.max(window.__gap, n - last); last = n; window.__ticks++; }, 16);
if (${MUT}) setInterval(() => {
  document.body.className = 'b' + (window.__ticks % 2);
  document.getElementById('clock').textContent = String(window.__ticks);
  const list = document.getElementById('list'); list.appendChild(list.firstElementChild);
  for (let k = 0; k < 20; k++) { const r = document.getElementById('row-' + ((window.__ticks * 7 + k * 31) % ${ROWS})); r.classList.toggle('sel'); r.setAttribute('data-t', window.__ticks); r.querySelector('b').textContent = 'updated ' + window.__ticks; }
}, ${MUT || 1000});
</script>`;
const srv = http.createServer((q, r) => { r.writeHead(200, { 'content-type': 'text/html' }); r.end(html); });
await new Promise((ok) => srv.listen(0, '127.0.0.1', ok));
fs.rmSync(data, { recursive: true, force: true }); fs.mkdirSync(data, { recursive: true });
const child = spawn(exe, ['--headless', '--remote-debugging-port=0', `http://127.0.0.1:${srv.address().port}/big.html`], { env: { ...process.env, SARKO_DATA: data }, stdio: ['ignore', 'pipe', 'pipe'] });
let log = '';
child.stdout.on('data', (d) => (log += d)); child.stderr.on('data', (d) => (log += d));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const now = () => performance.now();
let port;
for (let i = 0; i < 300 && !port; i++) { await sleep(100); try { port = +fs.readFileSync(path.join(data, 'DevToolsActivePort'), 'utf8').split('\n')[0]; } catch {} }
const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
const ws = new WebSocket(`ws://127.0.0.1:${port}/devtools/browser/x`);
await new Promise((ok, no) => { ws.onopen = ok; ws.onerror = no; });
let next = 1; const wait = new Map();
ws.onmessage = (m) => { const v = JSON.parse(m.data); if (v.id) wait.get(v.id)?.(v); };
const call = (method, params = {}, sessionId) => new Promise((ok) => { const id = next++; wait.set(id, ok); ws.send(JSON.stringify({ id, method, params, sessionId })); setTimeout(() => ok({ error: 'timeout ' + method }), 120000); });
const attach = async (targetId) => (await call('Target.attachToTarget', { targetId, flatten: true })).result.sessionId;
const page = await attach(list[0].id);
const ev = async (s, e) => (await call('Runtime.evaluate', { expression: e, returnByValue: true }, s)).result?.result?.value;
for (let i = 0; i < 600; i++) { if (await ev(page, 'window.__ticks > 3')) break; await sleep(100); }
async function measure(label, secs) {
  await ev(page, 'window.__gap = 0; window.__t0 = window.__ticks');
  const lat = []; const t0 = now();
  while (now() - t0 < secs * 1000) { const a = now(); await ev(page, '1'); lat.push(now() - a); await sleep(200); }
  lat.sort((a, b) => a - b);
  const v = await ev(page, 'JSON.stringify([window.__gap, window.__ticks - window.__t0])');
  const [gap, ticks] = JSON.parse(v || '[0,0]');
  console.log(`${label}: eval median ${lat[lat.length >> 1].toFixed(0)} ms, max ${lat.at(-1).toFixed(0)} ms; page timer max gap ${gap.toFixed(0)} ms, ${(ticks / ((now() - t0) / 1000)).toFixed(1)} ticks/s`);
}
console.log('nodes', await ev(page, 'document.getElementsByTagName("*").length'), 'rules', SHEETS * 100);
await measure('before DevTools', 4);
const { result: { targetId } } = await call('Target.createTarget', { url: 'about:blank' });
const dt = await attach(targetId);
await call('Emulation.setDeviceMetricsOverride', { width: 1200, height: 800, deviceScaleFactor: 1 }, dt);
const t0 = now();
await call('Page.navigate', { url: `http://127.0.0.1:${port}` + list[0].devtoolsFrontendUrl + '&panel=' + (process.env.PANEL || 'elements') }, dt);
const deep = `(() => { const out = []; const walk = (n) => { if (n.shadowRoot) walk(n.shadowRoot); for (const c of n.childNodes) { if (c.nodeType === 3) out.push(c.nodeValue); else walk(c); } }; if (document.body) walk(document.body); const s = out.join(''); return s.includes('clock') && s.includes('element.style'); })()`;
let open = 0;
while (now() - t0 < 150000) { if (await ev(dt, deep)) { open = now() - t0; break; } await sleep(250); }
console.log('open: tree and styles shown after', open ? (open / 1000).toFixed(1) + ' s' : 'NEVER (150 s)');
await measure('DevTools open', 10);
const lat = async (label) => { const a = now(); await ev(dt, '1'); console.log(label, 'front end answers in', ((now() - a) / 1000).toFixed(2), 's'); };
await lat('idle');
const key = async (k) => { const a = now(); await call('Input.dispatchKeyEvent', { type: 'keyDown', key: k, code: k }, dt); await call('Input.dispatchKeyEvent', { type: 'keyUp', key: k, code: k }, dt); await ev(dt, '1'); return now() - a; };
const click = async (x, y) => { for (const type of ['mousePressed', 'mouseReleased']) await call('Input.dispatchMouseEvent', { type, x, y, button: 'left' }, dt); await sleep(500); };
// Expand down to the list with the keyboard (the click is the first wrapper's row).
await click(150, 124);
const keys = [];
for (let k = 0; k < 2 * DEEP + 8; k++) keys.push(await key('ArrowRight'));
console.log('expand keys ms: total', keys.reduce((a, b) => a + b, 0).toFixed(0), 'max', Math.max(...keys).toFixed(0));
await sleep(3000);
await measure('list expanded', 10);
if (process.env.SHOT) { const r = await call('Page.captureScreenshot', {}, dt); if (r.result) fs.writeFileSync(process.env.SHOT, Buffer.from(r.result.data, 'base64')); }
fs.writeFileSync(path.join(data, 'log.txt'), log);
child.kill(); srv.close(); process.exit(0);
