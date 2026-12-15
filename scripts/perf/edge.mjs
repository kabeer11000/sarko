// Edge side of the sarko vs Edge comparison (sarko side: bench --only cmp; tasks/perf2.md).
// node scripts/perf/edge.mjs [name,name...]   (sites: spikes/blitz-arena/tests/bench/cmp-sites.txt)
// node scripts/perf/edge.mjs --speedometer [iterations] [suites]   (tasks/speedometer.md; the
//   benchmark copy as for bench --only speedometer: SARKO_SPEEDOMETER or .verify/speedometer)
// Headless Edge, own profile under .verify/bench, 1100x800 viewport, driven over the DevTools
// protocol. Each site loads once to warm the HTTP cache (sarko's profile cache is warm too),
// then is measured on a second load. Main-thread time comes from Performance.getMetrics
// TaskDuration (the renderer main thread of the tab), CPU from SystemInfo.getProcessInfo,
// private memory from Win32_Process over Edge's process tree.
import { spawn, execFileSync } from 'node:child_process';
import { readFileSync, rmSync, existsSync, mkdirSync } from 'node:fs';
import { createServer } from 'node:http';
import { join, resolve, normalize, extname } from 'node:path';

const repo = resolve(import.meta.dirname, '../..');
const tests = join(repo, 'spikes/blitz-arena/tests');
const speedo = process.argv[2] === '--speedometer';
const only = speedo ? null : process.argv[2]?.split(',');
const sites = readFileSync(join(tests, 'bench/cmp-sites.txt'), 'utf8').split(/\r?\n/)
  .filter(l => l.trim() && !l.startsWith('#')).map(l => l.split(' '))
  .filter(([n]) => !only || only.includes(n))
  .map(([n, u]) => [n, u.startsWith('fixture:') ? 'file:///' + join(tests, 'bench', u.slice(8)).replace(/\\/g, '/') : u]);

const exe = 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const prof = join(repo, '.verify/bench/edge-cmp-profile');
rmSync(prof, { recursive: true, force: true });
mkdirSync(prof, { recursive: true });
const edge = spawn(exe, ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${prof}`, '--window-size=1100,800',
  '--no-first-run', '--no-default-browser-check', 'about:blank'], { stdio: 'ignore' });
const sleep = ms => new Promise(r => setTimeout(r, ms));
let port;
for (let i = 0; i < 100 && !port; i++) {
  await sleep(100);
  const f = join(prof, 'DevToolsActivePort');
  if (existsSync(f)) port = readFileSync(f, 'utf8').split('\n')[0];
}
const ws = new WebSocket((await (await fetch(`http://127.0.0.1:${port}/json/version`)).json()).webSocketDebuggerUrl);
await new Promise(r => ws.addEventListener('open', r));
let nextId = 1;
const pending = new Map(), waiters = [];
ws.addEventListener('message', e => {
  const m = JSON.parse(e.data);
  if (m.id && pending.has(m.id)) { const [ok, bad] = pending.get(m.id); pending.delete(m.id); m.error ? bad(new Error(JSON.stringify(m.error))) : ok(m.result); }
  else for (const w of [...waiters]) if (w.method === m.method && w.session === m.sessionId) { waiters.splice(waiters.indexOf(w), 1); w.done(m.params); }
});
const send = (method, params = {}, sessionId) => new Promise((ok, bad) => {
  const id = nextId++; pending.set(id, [ok, bad]); ws.send(JSON.stringify({ id, method, params, sessionId }));
});
const once = (method, session, ms = 30000) => new Promise(done => {
  const w = { method, session, done }; waiters.push(w);
  setTimeout(() => { const i = waiters.indexOf(w); if (i >= 0) { waiters.splice(i, 1); done(null); } }, ms);
});

const median = a => [...a].sort((x, y) => x - y)[a.length >> 1];
const p90 = a => [...a].sort((x, y) => x - y)[Math.min(a.length - 1, Math.floor(a.length * 0.9))];
const r2 = x => Math.round(x * 100) / 100;
// CPU ms per process id (processes that exit or start inside a window are left out).
const cpuMs = async () => new Map((await send('SystemInfo.getProcessInfo')).processInfo.map(p => [p.id, p.cpuTime * 1000]));
const cpuDelta = (a, b) => [...b].reduce((s, [id, t]) => s + (a.has(id) ? t - a.get(id) : 0), 0);
function treePrivateMb() {
  const out = execFileSync('powershell', ['-NoProfile', '-Command',
    'Get-CimInstance Win32_Process | ForEach-Object { "$($_.ProcessId) $($_.ParentProcessId) $($_.PrivatePageCount)" }'], { encoding: 'utf8' });
  const procs = out.trim().split(/\r?\n/).map(l => l.trim().split(' ').map(Number));
  const tree = new Set([edge.pid]);
  for (let grew = true; grew;) { grew = false; for (const [pid, ppid] of procs) if (tree.has(ppid) && !tree.has(pid)) { tree.add(pid); grew = true; } }
  return procs.filter(([pid]) => tree.has(pid)).reduce((s, p) => s + p[2], 0) / 1048576;
}

async function measure(name, url) {
  const { targetId } = await send('Target.createTarget', { url: 'about:blank' });
  const { sessionId: s } = await send('Target.attachToTarget', { targetId, flatten: true });
  await send('Page.enable', {}, s);
  await send('Performance.enable', {}, s);
  const task = async () => (await send('Performance.getMetrics', {}, s)).metrics.find(m => m.name === 'TaskDuration').value * 1000;
  const evalP = async expr => (await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true }, s)).result.value;
  const frame = () => evalP('new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => r(1))))');
  const load = async () => {
    const loaded = once('Page.loadEventFired', s, 20000);
    await send('Page.navigate', { url }, s);
    await loaded;
    await sleep(1500); // settle, like sarko's drive()
  };
  await load(); // warm the HTTP cache
  const mem0 = treePrivateMb();
  await load();
  const v = { name, url };
  Object.assign(v, await evalP(`new Promise(r => {
    const nav = performance.getEntriesByType('navigation')[0] || {};
    const fcp = performance.getEntriesByName('first-contentful-paint')[0];
    let lcp = 0;
    new PerformanceObserver(l => { for (const e of l.getEntries()) lcp = e.startTime; }).observe({ type: 'largest-contentful-paint', buffered: true });
    setTimeout(() => r({ fcp_ms: fcp ? fcp.startTime : null, lcp_ms: lcp || null, load_ms: nav.loadEventEnd || null, title: document.title }), 50);
  })`));
  // Idle: 3 s, CPU of the whole tree.
  const c0 = await cpuMs(), t0 = Date.now();
  await sleep(3000);
  v.idle_cpu_ms_per_s = cpuDelta(c0, await cpuMs()) / ((Date.now() - t0) / 1000);
  v.private_mb = treePrivateMb();
  v.private_delta_mb = v.private_mb - mem0;
  // Hover: the same 40-spot grid as sarko; main-thread time of each move and its frame.
  const hov = [];
  for (let k = 0; k < 40; k++) {
    const x = (k % 8) * 1100 / 8 + 37, y = Math.floor(k / 8) * 800 / 5 + 41;
    const a = await task();
    await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y }, s);
    await frame();
    hov.push(await task() - a);
    await sleep(8);
  }
  v.hover_ms = median(hov); v.hover_p90_ms = p90(hov);
  // Scroll: 120 wheel steps of 40 px, one per frame, bouncing at the ends.
  await evalP('scrollTo(0, 0)');
  const sc = [];
  let dy = 40;
  for (let k = 0; k < 120; k++) {
    const before = await evalP('scrollY');
    const a = await task();
    await send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: 550, y: 400, deltaX: 0, deltaY: dy }, s);
    await frame();
    sc.push(await task() - a);
    if (await evalP('scrollY') === before) dy = -dy;
  }
  v.scroll_ms = median(sc); v.scroll_p90_ms = p90(sc);
  v.scroll_jank_pct = sc.filter(t => t > 16.7).length * 100 / sc.length;
  await send('Target.closeTarget', { targetId });
  for (const k in v) if (typeof v[k] === 'number') v[k] = r2(v[k]);
  return v;
}

// Speedometer: served from 127.0.0.1 like sarko's run; same JSON shape as bench's child.
async function speedometer(iter, suites) {
  const dir = process.env.SARKO_SPEEDOMETER || join(repo, '.verify/speedometer');
  const types = { '.html': 'text/html', '.js': 'text/javascript', '.mjs': 'text/javascript', '.css': 'text/css', '.json': 'application/json', '.svg': 'image/svg+xml', '.png': 'image/png', '.jpg': 'image/jpeg', '.webp': 'image/webp', '.woff2': 'font/woff2' };
  const server = createServer((req, res) => {
    let path = normalize(decodeURIComponent(req.url.split(/[?#]/)[0])).replace(/^[\\/]+/, '');
    if (path === '' || /[\\/]$/.test(path)) path += 'index.html'; // Perf-Dashboard loads public/v3/
    if (path.startsWith('..')) { res.writeHead(404); res.end(); return; }
    try { const b = readFileSync(join(dir, path)); res.writeHead(200, { 'content-type': types[extname(path)] || 'application/octet-stream' }); res.end(b); }
    catch { res.writeHead(404); res.end(); }
  }).listen(0, '127.0.0.1');
  await new Promise(r => server.on('listening', r));
  const url = `http://127.0.0.1:${server.address().port}/index.html?startAutomatically&iterationCount=${iter}${suites ? '&suites=' + suites : ''}`;
  const { targetId } = await send('Target.createTarget', { url: 'about:blank' });
  const { sessionId: s } = await send('Target.attachToTarget', { targetId, flatten: true });
  const evalP = async expr => (await send('Runtime.evaluate', { expression: expr, returnByValue: true }, s)).result.value;
  const t0 = Date.now();
  await send('Page.navigate', { url }, s);
  let v = null;
  for (let k = 1; !v && Date.now() - t0 < 1800e3; k++) {
    await sleep(500);
    if (k % 20 === 0) process.stderr.write(`edge: speedometer ${await evalP(`(globalThis.benchmarkClient?._finishedTestCount ?? '-') + '/' + (globalThis.benchmarkClient?.stepCount ?? '-') + ' ' + location.href`)}\n`);
    v = await evalP(`(() => { const c = globalThis.benchmarkClient; if (!c || !c._hasResults) return null;
      const m = {}; for (const [k, x] of Object.entries(c.metrics)) if (!k.startsWith('Iteration-')) m[k] = Math.round(x.mean * 1000) / 1000;
      const sc = c.metrics.Score; return { score: sc ? sc.mean : null, score_delta: sc ? sc.delta : null, metrics: m }; })()`);
  }
  server.close();
  v = v || { error: 'not finished' };
  v.wall_s = (Date.now() - t0) / 1000; v.iterations = iter; v.browser = 'edge';
  return v;
}

const rows = [];
if (speedo) {
  console.log(JSON.stringify(await speedometer(Number(process.argv[3] || 5), process.argv[4])));
  ws.close();
  try { execFileSync('taskkill', ['/PID', String(edge.pid), '/T', '/F'], { stdio: 'ignore' }); } catch {}
  process.exit(0);
}
for (const [n, u] of sites) {
  process.stderr.write(`edge: ${n}\n`);
  try { rows.push(await measure(n, u)); } catch (e) { rows.push({ name: n, error: String(e).slice(0, 120) }); }
}
ws.close();
try { execFileSync('taskkill', ['/PID', String(edge.pid), '/T', '/F'], { stdio: 'ignore' }); } catch {}
console.log('| site | fcp | lcp | load | scroll med | p90 | jank % | hover med | p90 | idle CPU ms/s | private MB (delta) |\n|---|---|---|---|---|---|---|---|---|---|---|');
for (const v of rows) console.log(v.error ? `| ${v.name} | ${v.error} |` :
  `| ${v.name} | ${v.fcp_ms} | ${v.lcp_ms} | ${v.load_ms} | ${v.scroll_ms} | ${v.scroll_p90_ms} | ${v.scroll_jank_pct} | ${v.hover_ms} | ${v.hover_p90_ms} | ${v.idle_cpu_ms_per_s} | ${v.private_mb} (${v.private_delta_mb}) |`);
console.log(JSON.stringify(rows));
