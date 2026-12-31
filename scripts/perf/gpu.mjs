// Canvas and WebGL throughput of a sarko build against Edge (scripts/perf/gpu.html):
//   node scripts/perf/gpu.mjs [--exe target/release/deps/browser.exe] [--only sarko|process|edge] [--runs 3] [--case "2d 200 texts"]
// Medians, ms per iteration "total (page thread)". Edge runs headless with the GPU on; sarko in a
// window off the screen with a scratch profile. Numbers: tasks/gpu-apis.md.
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { connect, evaluate, sleep } from '../gate/cdp.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const opt = (n, d) => { const i = process.argv.indexOf('--' + n); return i > 0 ? process.argv[i + 1] : d; };
const exe = resolve(opt('exe', join(here, '../../target/release/deps/browser.exe')));
const runs = +opt('runs', 3), only = opt('only');
const edge = ['C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', 'C:/Program Files/Microsoft/Edge/Application/msedge.exe', '/usr/bin/microsoft-edge', '/usr/bin/chromium'].find(existsSync);
const page = readFileSync(join(here, 'gpu.html'));
const server = createServer((_, r) => r.writeHead(200, { 'content-type': 'text/html' }).end(page)).listen(0, '127.0.0.1');
await new Promise((r) => server.on('listening', r));
// One case runs for 15 s: long enough to profile.
const url = `http://127.0.0.1:${server.address().port}/${opt('case') ? '?case=' + encodeURIComponent(opt('case')) : ''}`;

async function once(who) {
  const dir = mkdtempSync(join(tmpdir(), 'gpu-bench-'));
  const env = { ...process.env, SARKO_DATA: dir, SARKO_PORTABLE: '1', SARKO_TELEMETRY: '0', SARKO_UPDATE: '0', SARKO_WINDOW_POS: '-20000,-20000', SARKO_PROCESS: who === 'process' ? '1' : '0' };
  const p = who === 'edge'
    ? spawn(edge, ['--headless=new', '--enable-gpu', '--remote-debugging-port=0', `--user-data-dir=${dir}`, '--no-first-run', 'about:blank'], { stdio: 'ignore' })
    : spawn(exe, ['--remote-debugging-port=0', '--fresh'], { env, cwd: dir, stdio: 'ignore', windowsHide: true });
  let c;
  try {
    const f = join(dir, 'DevToolsActivePort');
    for (let i = 0; !existsSync(f); i++) { if (i > 300 || p.exitCode !== null) throw new Error(who + ' did not start'); await sleep(100); }
    await sleep(200);
    c = await connect(+readFileSync(f, 'utf8').split('\n')[0]);
    const t = (await c.send('Target.getTargets')).targetInfos.find((t) => t.type === 'page');
    const s = (await c.send('Target.attachToTarget', { targetId: t.targetId, flatten: true })).sessionId;
    await c.send('Page.enable', {}, s);
    await c.send('Page.navigate', { url }, s, 60000);
    for (let i = 0; i < 120; i++) {
      await sleep(500);
      const v = await evaluate(c, s, 'window.__result || ""').catch(() => '');
      if (v) return JSON.parse(v);
    }
    // Out of time: what finished, and `last`, the case it is in.
    const part = await evaluate(c, s, 'JSON.stringify(window.__partial || {})').catch((e) => JSON.stringify({ last: 'page does not answer: ' + e }));
    return { ...JSON.parse(part), fatal: who + ': out of time' };
  } finally {
    await c?.send('Browser.close').catch(() => {});
    for (let i = 0; i < 50 && p.exitCode === null; i++) await sleep(100);
    if (p.exitCode === null) p.kill();
    await sleep(300);
    rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  }
}

const res = {};
for (const who of ['sarko', 'process', 'edge'].filter((w) => !only || only.split(',').includes(w))) {
  const all = [];
  for (let i = 0; i < runs; i++) all.push(await once(who).catch((e) => ({ fatal: String(e) })));
  res[who] = {};
  for (const k of new Set(all.flatMap(Object.keys))) {
    const v = all.map((r) => r[k]).filter(Array.isArray);
    const mid = (j) => v.map((x) => x[j]).sort((a, b) => a - b)[v.length >> 1];
    res[who][k] = v.length ? `${mid(0).toFixed(2)} (${mid(1).toFixed(2)})` : String(all.map((r) => r[k]).find((x) => x !== undefined));
  }
}
const names = Object.keys(res), keys = [...new Set(names.flatMap((n) => Object.keys(res[n])))];
console.log(['case'.padEnd(30), ...names.map((n) => n.padStart(18))].join(''));
for (const k of keys) console.log([k.padEnd(30), ...names.map((n) => String(res[n][k] ?? '-').slice(0, 60).padStart(18))].join(''));
server.close();
process.exit(0);
