// First vs repeat load (tasks/caches.md, item 1: the on-disk script cache), offline from the
// gate site archives (scripts/gate/replay.mjs), alternating builds per run.
//   node scripts/perf/repeat-load.mjs --exe base=<browser.exe> --exe new=<browser.exe> [--runs 5]
//        [--sites youtube,reddit,github] [--edge] [--out file.json]
// sarko (windowed GPU path as in the gates; HTTP disk cache off, so only the script cache is
// warm): `first` = new profile, new process; `same` = the same URL again in that process;
// `newproc` = a new process on the same profile (the disk cache's case).
// Edge (headless, as the gate references): connections warmed with its cache disabled, then
// `first` = cache disabled (cold), `repeat` = third load with caches on (HTTP + V8 code cache,
// which Chromium only consumes from the third sighting of a script).
// --bench <bench.exe>: instead, the JS time of each load (bench --child-reload, loading.rs
// js_ms: script compile + run) in one binary with the disk cache on (`disk`) and off
// (`nodisk`, SARKO_STENCIL_DISK=0): cold, reload, revisit (same process) and newproc.
import { mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { spawn } from 'node:child_process';
import { caPem } from '../gate/replay.mjs';
import { startProxy } from '../gate/replay.mjs';
import { launchSarko, launchEdge, kill } from '../gate/browsers.mjs';
import { sleep } from '../gate/cdp.mjs';

const repo = resolve(import.meta.dirname, '../..');
const argv = process.argv.slice(2);
const opt = (k, d) => { const i = argv.indexOf(k); return i >= 0 ? argv[i + 1] : d; };
const exes = argv.flatMap((a, i) => (a === '--exe' ? [argv[i + 1].split('=')] : []));
const runs = +opt('--runs', 5);
const sites = opt('--sites', 'youtube,reddit,github').split(',');
const URLS = { youtube: 'https://www.youtube.com/', reddit: 'https://www.reddit.com/r/rust/', github: 'https://github.com/servo/servo' };
const work = 'E:/Software/sarko/target-agents/repeat-load'; // never on C: (gate rule)
const log = (...a) => process.stderr.write(a.join(' ') + '\n');
const median = a => { const s = a.filter(x => x != null).sort((x, y) => x - y); return s.length ? s[Math.floor(s.length / 2)] : null; };

async function page(cdp) {
  for (let k = 0; k < 50; k++) {
    const { targetInfos } = await cdp.send('Target.getTargets');
    const t = targetInfos.find(t => t.type === 'page');
    if (t) {
      const { sessionId: s } = await cdp.send('Target.attachToTarget', { targetId: t.targetId, flatten: true });
      await cdp.send('Page.enable', {}, s);
      return s;
    }
    await sleep(100);
  }
  throw new Error('no page target');
}

async function load(cdp, s, url) {
  const loaded = cdp.once('Page.loadEventFired', s, 30000);
  const t0 = Date.now();
  await cdp.send('Page.navigate', { url }, s);
  const ok = await loaded;
  return ok ? Date.now() - t0 : null;
}

async function sarko(exe, site, port, dir) {
  rmSync(dir, { recursive: true, force: true });
  const data = join(dir, 'data');
  const logFile = join(dir, 'browser.log');
  const url = URLS[site];
  const r = {};
  let b = await launchSarko({ exe, cwd: repo, data, proxyPort: port, logFile });
  try {
    let s = await page(b.cdp);
    r.first = await load(b.cdp, s, url);
    await sleep(2000);
    await load(b.cdp, s, 'about:blank');
    r.same = await load(b.cdp, s, url);
    await sleep(2000); // the cache's writer thread finishes its files
    kill(b.proc);
    await b.exited;
    b = await launchSarko({ exe, cwd: repo, data, proxyPort: port, logFile });
    s = await page(b.cdp);
    r.newproc = await load(b.cdp, s, url);
  } finally {
    kill(b.proc);
    await b.exited;
  }
  return r;
}

async function edge(site, port, dir) {
  const e = await launchEdge({ profile: join(dir, 'edge'), proxyPort: port });
  const url = URLS[site];
  try {
    const s = await page(e.cdp);
    await e.cdp.send('Network.enable', {}, s);
    await e.cdp.send('Network.setCacheDisabled', { cacheDisabled: true }, s);
    await load(e.cdp, s, url); // open and verify connections
    const first = await load(e.cdp, s, url);
    await e.cdp.send('Network.setCacheDisabled', { cacheDisabled: false }, s);
    await load(e.cdp, s, url);
    await load(e.cdp, s, url);
    const repeat = await load(e.cdp, s, url);
    return { first, repeat };
  } finally {
    kill(e.proc);
    await e.exited;
  }
}

// One bench child; resolves to its CHILD json.
function benchChild(exe, args, env) {
  return new Promise(res => {
    const p = spawn(exe, args, { cwd: repo, env: { ...process.env, ...env }, stdio: ['ignore', 'pipe', 'ignore'], windowsHide: true });
    let text = '';
    p.stdout.on('data', d => { text += d; });
    p.on('exit', () => {
      const line = text.split(/\r?\n/).find(l => l.startsWith('CHILD '));
      try { res(JSON.parse(line.slice(6))); } catch { res({ error: 'no CHILD line' }); }
    });
  });
}

async function benchJs(exe, site, port, dir, env) {
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  const e = { ...env, SARKO_DATA: dir, SARKO_EXTRA_CA: caPem };
  const args = mode => ['--child-reload', dir, URLS[site], 'about:blank', '30', mode, `--proxy-server=http://127.0.0.1:${port}`];
  const a = await benchChild(exe, args('first'), e);
  await sleep(1000);
  const b = await benchChild(exe, args('newproc'), e);
  const js = v => v?.js_ms ?? null;
  return { cold: js(a.cold), reload: js(a.reload), revisit: js(a.revisit), newproc: js(b.newproc) };
}

if (opt('--bench')) {
  const exe = opt('--bench');
  const res = {};
  for (const site of sites) {
    const proxy = await startProxy(site);
    res[site] = {};
    try {
      for (let k = 0; k < runs; k++) {
        const sides = [['disk', {}], ['nodisk', { SARKO_STENCIL_DISK: '0' }]];
        for (const [name, env] of k % 2 ? sides.reverse() : sides) {
          const r = await benchJs(exe, site, proxy.port, join(work, `${site}-bench-${name}`), env);
          (res[site][name] ||= []).push(r);
          log(`${site} ${name} run ${k + 1}: ${JSON.stringify(r)}`);
        }
      }
    } finally {
      proxy.close();
    }
  }
  console.log('| site | side | cold JS ms | reload | revisit | new process |');
  console.log('|---|---|---|---|---|---|');
  for (const [site, sides] of Object.entries(res)) {
    for (const [name, rs] of Object.entries(sides)) {
      const m = k => median(rs.map(r => r[k]));
      console.log(`| ${site} | ${name} | ${m('cold')} | ${m('reload')} | ${m('revisit')} | ${m('newproc')} |`);
    }
  }
  if (opt('--out')) writeFileSync(opt('--out'), JSON.stringify(res, null, 1));
  process.exit(0);
}

const out = {};
mkdirSync(work, { recursive: true });
for (const site of sites) {
  const proxy = await startProxy(site);
  out[site] = {};
  try {
    for (let k = 0; k < runs; k++) {
      for (const [name, exe] of k % 2 ? [...exes].reverse() : exes) {
        const r = await sarko(exe, site, proxy.port, join(work, `${site}-${name}`)).catch(e => ({ error: e.message }));
        (out[site][name] ||= []).push(r);
        log(`${site} ${name} run ${k + 1}: ${JSON.stringify(r)}`);
      }
      if (argv.includes('--edge')) {
        const r = await edge(site, proxy.port, join(work, `${site}-edge`)).catch(e => ({ error: e.message }));
        (out[site].edge ||= []).push(r);
        log(`${site} edge run ${k + 1}: ${JSON.stringify(r)}`);
      }
    }
  } finally {
    proxy.close();
  }
}
console.log('| site | side | first | same process | new process / repeat |');
console.log('|---|---|---|---|---|');
for (const [site, sides] of Object.entries(out)) {
  for (const [name, rs] of Object.entries(sides)) {
    const m = k => median(rs.map(r => r[k]));
    console.log(name === 'edge' ? `| ${site} | edge | ${m('first')} | - | ${m('repeat')} |` : `| ${site} | ${name} | ${m('first')} | ${m('same')} | ${m('newproc')} |`);
  }
}
if (opt('--out')) writeFileSync(opt('--out'), JSON.stringify(out, null, 1));
