// Live page loads, sarko vs Edge, same machine and network, rounds alternating.
//   node scripts/perf/liveload.mjs <out dir> <runs> <sites|all> <name=browser.exe|edge> ...
//   e.g. liveload.mjs C:/tmp/ll 3 yt-search,yt-watch base=C:/a/browser.exe new=C:/b/browser.exe edge
// Fresh browser per run, scratch profile. Each run loads the page twice: cold, then warm (HTTP and
// script caches filled, as on a daily visit). Per load, ms since navigation start:
//   fcp = first contentful paint; ready = the site's content selector first matches with text (seen by a 30 ms timer in the page),
//   cpu = processor time of the busiest thread (sarko's page thread; not Edge) for the pass, the
//   number to compare on a loaded machine; load = load event, block = sum over 50 ms of how late that timer fired until 8 s (main thread busy).
// name[VAR:value;VAR:value]=exe sets variables for one build. Env passes through (SARKO_PROF_MAIN etc.). --windowed: with (off-screen) windows and the GPU, as the owner runs it.
import { spawn, execFileSync } from 'node:child_process';
import { mkdirSync, existsSync, readFileSync, rmSync, openSync, closeSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { connect, sleep } from '../gate/cdp.mjs';

const EDGE = 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const SITES = {
  'yt-home': ['https://www.youtube.com/', '#guide-content, ytd-mini-guide-renderer, ytd-rich-grid-renderer'],
  'yt-search': ['https://www.youtube.com/results?search_query=big+buck+bunny', 'ytd-video-renderer #video-title'],
  'yt-watch': ['https://www.youtube.com/watch?v=aqz-KE-bpKQ', 'ytd-watch-metadata #title h1'],
  wikipedia: ['https://en.wikipedia.org/wiki/Web_browser', '#mw-content-text p'],
  github: ['https://github.com/servo/servo', 'article'],
  guardian: ['https://www.theguardian.com/international', 'main a'],
  mdn: ['https://developer.mozilla.org/en-US/docs/Web/CSS/grid', 'main p'],
  reddit: ['https://www.reddit.com/r/programming/', 'shreddit-post, article'],
  bing: ['https://www.bing.com/search?q=rust+language', '#b_results li'],
};
const argv = process.argv.slice(2);
const windowed = argv.includes('--windowed');
const [outArg, runs, which, ...specs] = argv.filter(a => !a.startsWith('--'));
const out = resolve(outArg);
const sites = which === 'all' ? Object.keys(SITES) : which.split(',');
const builds = specs.map(s => s === 'edge' ? ['edge', EDGE, {}] : (([, name, vars, exe]) => [name, resolve(exe), Object.fromEntries((vars ?? '').split(';').filter(Boolean).map(v => [v.slice(0, v.indexOf(':')), v.slice(v.indexOf(':') + 1)]))])(s.match(/^(\w+)(?:\[(.*)\])?=(.*)$/)));

const probe = sel => `(() => { if (window !== top) return;
  const r = window.__ll = { ready: 0, load: 0, block: 0, worst: 0 }; let last = performance.now();
  addEventListener('load', () => { r.load = performance.now(); });
  const id = setInterval(() => { const t = performance.now(), late = t - last - 30; last = t;
    if (late > 50) { r.block += late; r.worst = Math.max(r.worst, late); }
    if (!r.ready) for (const e of document.querySelectorAll(${JSON.stringify(sel)})) if (e.textContent.trim()) { r.ready = t; break; }
    if (t > 8000 && r.ready && r.load || t > 30000) clearInterval(id); }, 30); })()`;

async function run(name, exe, vars, site, n) {
  const [url, sel] = SITES[site];
  const edge = name === 'edge';
  const dir = join(out, `${name}-${site}`), data = join(dir, 'data');
  rmSync(data, { recursive: true, force: true, maxRetries: 5, retryDelay: 300 });
  mkdirSync(join(data, 'tmp'), { recursive: true });
  const env = { ...process.env, ...vars, SARKO_DATA: data, TMP: join(data, 'tmp'), TEMP: join(data, 'tmp'), SARKO_PORTABLE: '1', SARKO_TELEMETRY: '0', ...(windowed ? { SARKO_WINDOW_POS: process.env.SARKO_WINDOW_POS ?? '-2600,100' } : {}) };
  delete env.SARKO_JS;
  const fd = openSync(join(dir, `log-${n}.txt`), 'w');
  const p = edge
    ? spawn(exe, [...(windowed ? ['--window-position=-2600,100', '--window-size=1536,900'] : ['--headless=new']), '--remote-debugging-port=0', `--user-data-dir=${data}`, '--no-first-run', '--disable-sync', '--disable-blink-features=AutomationControlled', 'about:blank'], { stdio: 'ignore' })
    : spawn(exe, [...(windowed ? [] : ['--headless']), '--remote-debugging-port=0', '--fresh'], { cwd: resolve(import.meta.dirname, '../..'), env, stdio: ['ignore', fd, fd], windowsHide: !windowed });
  closeSync(fd);
  const res = {};
  let c;
  try {
    let port;
    for (let t = 0; t < 60000 && !port; t += 100) {
      const f = join(data, 'DevToolsActivePort');
      if (existsSync(f)) port = +readFileSync(f, 'utf8').split('\n')[0].trim() || undefined;
      await sleep(100);
    }
    await sleep(1500);
    c = await connect(port, { timeoutMs: 60000 });
    const { targetInfos } = await c.send('Target.getTargets');
    const { sessionId: s } = await c.send('Target.attachToTarget', { targetId: targetInfos.find(t => t.type === 'page').targetId, flatten: true });
    await c.send('Page.enable', {}, s);
    await c.send('Emulation.setDeviceMetricsOverride', { width: 1536, height: 864, deviceScaleFactor: 1.25, mobile: false }, s);
    await c.send('Page.addScriptToEvaluateOnNewDocument', { source: probe(sel) }, s);
    for (const pass of ['cold', 'warm']) {
      const cpu0 = edge ? 0 : threadCpu(p.pid);
      await c.send('Page.navigate', { url }, s, 60000);
      let v;
      for (let t = 0; t < 32; t++) {
        await sleep(1000);
        const r = await c.send('Runtime.evaluate', { expression: '({...(window.__ll||{}), fcp: performance.getEntriesByName("first-contentful-paint")[0]?.startTime, t: performance.now(), href: location.href})', returnByValue: true }, s, 60000).catch(() => null);
        v = r?.result?.value;
        if (v?.t > 8200 && v.ready && v.load) break;
      }
      res[pass] = v;
      if (v && !edge) v.cpu = threadCpu(p.pid) - cpu0;
      await c.send('Page.navigate', { url: 'about:blank' }, s, 60000);
      await sleep(1000);
    }
  } catch (e) { res.error = String(e.message); }
  c?.close();
  await new Promise(done => spawn('taskkill', ['/PID', String(p.pid), '/T', '/F'], { stdio: 'ignore' }).on('exit', done));
  return res;
}

// CPU ms of the process's busiest thread so far.
const threadCpu = pid => +execFileSync('powershell', ['-NoProfile', '-Command', `[int](((Get-Process -Id ${pid}).Threads | ForEach-Object { $_.TotalProcessorTime.TotalMilliseconds }) | Sort-Object -Descending | Select-Object -First 1)`], { stdio: ['ignore', 'pipe', 'ignore'] }).toString().trim() || 0;

const med = a => { a = a.filter(x => x > 0).sort((x, y) => x - y); return a.length ? Math.round(a[a.length >> 1]) : 0; };
const all = {};
for (const site of sites) {
  for (let i = 0; i < +runs; i++) for (const [name, exe, vars] of builds) {
    const r = await run(name, exe, vars, site, i);
    (all[`${site} ${name}`] ??= []).push(r);
    if (r.error || !r.warm?.ready) console.log('!', site, name, JSON.stringify(r));
  }
  for (const [name] of builds) {
    const rs = all[`${site} ${name}`];
    console.log(`${site.padEnd(10)} ${name.padEnd(6)}` + ['cold', 'warm'].map(p => ` ${p}: ` + ['fcp', 'ready', 'load', 'block', 'worst', 'cpu'].map(k => `${k} ${String(med(rs.map(r => r[p]?.[k] ?? 0))).padStart(5)}`).join('  ')).join(' |'));
  }
}
writeFileSync(join(out, 'results.json'), JSON.stringify(all, null, 1));
