// Frame pacing of small pages: presents per second and their intervals in sarko's window (one
// process, a process per tab), idle, animating and scrolling.
//   node scripts/perf/frames.mjs <browser.exe> [case,case]
import { createServer } from 'node:http';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { evaluate, sleep } from '../gate/cdp.mjs';
import { launchSarko, kill, treeStats } from '../gate/browsers.mjs';

const box = '<div id=b style="position:absolute;top:100px;left:0;width:200px;height:200px;background:green"></div>';
const text = Array.from({ length: 400 }, (_, i) => `<p>Row ${i} of a page with some text to lay out and paint.</p>`).join('');
const CASES = {
  static: text,
  raf: box + '<script>let n=0;(function f(){b.style.transform=`translateX(${n++%600}px)`;window.n=n;requestAnimationFrame(f)})()</script>',
  css: box + '<style>@keyframes m{to{transform:translateX(600px)}}#b{animation:m 2s linear infinite}</style>',
  color: box + '<style>@keyframes m{to{background:red}}#b{animation:m 2s linear infinite}</style>',
  timer: text + '<script>let n=0;setInterval(()=>{document.title=n++},100)</script>',
  hidden: text + box.replace('100px', '9000px') + '<style>@keyframes m{to{transform:translateX(600px)}}#b{animation:m 2s linear infinite}</style>',
  scroll: text,
  scrollraf: text + '<script>let n=0;(function f(){n++;requestAnimationFrame(f)})();onscroll=()=>{document.body.dataset.y=scrollY}</script>',
};
const [exe, only] = process.argv.slice(2);
const cases = only ? only.split(',') : Object.keys(CASES);
const server = createServer((q, r) => { r.setHeader('content-type', 'text/html'); r.end('<!doctype html><title>t</title><body>' + (CASES[q.url.split('/').pop()] ?? '')); });
await new Promise(ok => server.listen(0, '127.0.0.1', ok));
const RAF = '[window.n ?? 0, performance.now()]';
const at = (a, q) => a.length ? a.sort((x, y) => x - y)[Math.min(a.length - 1, Math.floor(a.length * q))].toFixed(1) : '-';
process.env.SARKO_PORTABLE = '1'; process.env.SARKO_TELEMETRY = '0';
for (const [mode, on] of [['one', '0'], ['tabs', '1']]) {
  process.env.SARKO_PROCESS = on;
  const dir = mkdtempSync(join(tmpdir(), 'sarko-frames-'));
  const b = await launchSarko({ exe: resolve(exe), cwd: dir, data: join(dir, 'data'), proxyPort: server.address().port, logFile: join(dir, 'log') });
  try {
    const t = (await b.cdp.send('Target.getTargets')).targetInfos.find(t => t.type === 'page');
    const s = (await b.cdp.send('Target.attachToTarget', { targetId: t.targetId, flatten: true })).sessionId;
    const log = since => b.cdp.send('Sarko.getFrameLog', { sinceUs: since }, s);
    for (const c of cases) {
      await b.cdp.send('Page.navigate', { url: `http://127.0.0.1:${server.address().port}/${c}` }, s);
      await sleep(2500);
      const n0 = await evaluate(b.cdp, s, RAF);
      const c0 = treeStats(b.proc.pid);
      const t0 = (await log(Number.MAX_SAFE_INTEGER)).now;
      if (c.startsWith('scroll')) for (const d of [-3000, 3000]) await b.cdp.send('Input.synthesizeScrollGesture', { x: 400, y: 300, xDistance: 0, yDistance: d, speed: 1500, gestureSourceType: 'mouse' }, s, 30000);
      else await sleep(3000);
      const l = await log(t0);
      const n1 = await evaluate(b.cdp, s, RAF);
      const c1 = treeStats(b.proc.pid);
      const p = l.presents.filter(x => x >= t0), iv = p.slice(1).map((x, i) => (x - p[i]) / 1000);
      const secs = (l.now - t0) / 1e6;
      console.log(mode.padEnd(5), c.padEnd(10), `${(p.length / secs).toFixed(1).padStart(5)} fps`, `median ${at([...iv], 0.5)} p95 ${at([...iv], 0.95)} ms`, `rAF ${((n1[0] - n0[0]) / (n1[1] - n0[1]) * 1000).toFixed(0)}/s`, `cpu ${((c1.cpu_ms - c0.cpu_ms) / (c1.at - c0.at) * 1000).toFixed(0)} ms/s`);
    }
  } finally {
    kill(b.proc); await sleep(500); try { rmSync(dir, { recursive: true, force: true }); } catch {}
  }
}
process.exit(0);
