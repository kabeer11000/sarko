// compat survey: load the owner's daily sites live in headless sarko and headless Edge at the
// same viewport (1536x864 CSS px at scale 1.25 = 1920x1080 device px), screenshot both, diff
// them, and collect sarko's JS exceptions and console errors (tasks/compat.md).
//
//   node tools/compat/survey.mjs <browser.exe> <out dir> [name,name...] [--no-edge]
//
// Helpers come from the quality gates (scripts/gate/cdp.mjs, pngdiff.mjs); GATE_DIR overrides
// where they are found. Never on C:: TMP, profiles and SARKO_DATA live under <out dir>.

import { spawn, execFileSync } from 'node:child_process';
import { mkdirSync, writeFileSync, existsSync, readFileSync, rmSync, openSync, closeSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const gateDir = process.env.GATE_DIR ?? resolve(import.meta.dirname, '../../scripts/gate');
const { connect, sleep } = await import(pathToFileURL(join(gateDir, 'cdp.mjs')));
const { diffFiles, encodePng } = await import(pathToFileURL(join(gateDir, 'pngdiff.mjs')));

export const SITES = [
  ['youtube', 'https://www.youtube.com/'],
  ['youtube-watch', 'https://www.youtube.com/watch?v=jNQXAC9IVRw'],
  ['youtube-search', 'https://www.youtube.com/results?search_query=rust+programming'],
  ['bing', 'https://www.bing.com/search?q=rust+programming+language'],
  ['bing-images', 'https://www.bing.com/images/search?q=mountain+lake'],
  ['google', 'https://www.google.com/search?q=rust+programming+language&hl=en'],
  ['x', 'https://x.com/'],
  ['reddit', 'https://www.reddit.com/r/rust/'],
  ['github-repo', 'https://github.com/rust-lang/rust'],
  ['github-pr', 'https://github.com/servo/servo/pull/30000/files'],
  ['wikipedia', 'https://en.wikipedia.org/wiki/Rust_(programming_language)'],
  ['guardian', 'https://www.theguardian.com/international'],
  ['mdn', 'https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Array/map'],
  ['stackoverflow', 'https://stackoverflow.com/questions/927358/how-do-i-undo-the-most-recent-local-commits-in-git'],
  ['amazon', 'https://www.amazon.com/'],
  ['panes', 'https://panes.kabeers.network/'],
  ['otherdev', 'https://otherdev.com/'],
  ['otherdev-work', 'https://otherdev.com/work/narkins/'],
  ['lobsters', 'https://lobste.rs/'],
];

const W = 1536, H = 864, DPR = 1.25;
const EDGE = 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const LOAD_MS = 25000, SETTLE_MS = 5000;

async function waitPort(file, proc, ms = 60000) {
  for (let t = 0; t < ms; t += 100) {
    if (proc.exitCode !== null) throw new Error(`exited ${proc.exitCode} before DevTools was up`);
    if (existsSync(file)) { const p = readFileSync(file, 'utf8').split('\n')[0].trim(); if (p) return +p; }
    await sleep(100);
  }
  throw new Error('DevTools did not come up');
}

function kill(proc) {
  if (proc.exitCode === null) try { execFileSync('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore' }); } catch {}
}

// Attach to the first page target; returns its session id.
async function page(c) {
  const { targetInfos } = await c.send('Target.getTargets');
  const t = targetInfos.find(t => t.type === 'page');
  const { sessionId } = await c.send('Target.attachToTarget', { targetId: t.targetId, flatten: true });
  return sessionId;
}

// Navigate, wait for load (or time out), settle, screenshot. Errors go into `log`.
async function shoot(c, s, url, png, log) {
  await c.send('Page.enable', {}, s);
  await c.send('Runtime.enable', {}, s);
  c.on('Runtime.exceptionThrown', p => {
    const d = p.exceptionDetails;
    log.push({ kind: 'exception', text: (d.exception?.description || d.text || '').split('\n').slice(0, 3).join(' | '), url: d.url, line: d.lineNumber });
  }, s);
  c.on('Runtime.consoleAPICalled', p => {
    if (p.type === 'error' || p.type === 'assert')
      log.push({ kind: 'console', text: p.args.map(a => a.value ?? a.description ?? '').join(' ').slice(0, 400) });
  }, s);
  await c.send('Emulation.setDeviceMetricsOverride', { width: W, height: H, deviceScaleFactor: DPR, mobile: false }, s);
  // sarko is light-only today; Edge follows the OS theme unless told.
  await c.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] }, s);
  const loaded = c.once('Page.loadEventFired', s, LOAD_MS);
  const t0 = Date.now();
  await c.send('Page.navigate', { url }, s, 30000);
  const ev = await loaded;
  const loadMs = ev ? Date.now() - t0 : null;
  await sleep(SETTLE_MS);
  const { data } = await c.send('Page.captureScreenshot', { format: 'png' }, s, 60000);
  writeFileSync(png, Buffer.from(data, 'base64'));
  return loadMs;
}

// Globals Edge has and sarko lacks (own window properties, constructors and functions only).
const GLOBALS = `Object.getOwnPropertyNames(globalThis).filter(k => /^[A-Za-z]/.test(k)).sort()`;

async function runSarko(exe, cwd, out, name, url) {
  const data = join(out, 'sarko-data', name);
  rmSync(data, { recursive: true, force: true });
  mkdirSync(join(data, 'tmp'), { recursive: true });
  const env = { ...process.env, SARKO_DATA: data, TMP: join(data, 'tmp'), TEMP: join(data, 'tmp'), SARKO_NO_DISK_CACHE: '1' };
  delete env.SARKO_JS;
  delete env.SARKO_RENDER;
  const logFile = join(out, name, 'sarko.log');
  const fd = openSync(logFile, 'w');
  const proc = spawn(exe, ['--headless', '--remote-debugging-port=0', '--fresh'], { cwd, env, stdio: ['ignore', fd, fd], windowsHide: true });
  closeSync(fd);
  const log = [];
  let loadMs = null, globals = null, error = null;
  try {
    const c = await connect(await waitPort(join(data, 'DevToolsActivePort'), proc), { timeoutMs: 60000 });
    const s = await page(c);
    loadMs = await shoot(c, s, url, join(out, name, 'sarko.png'), log);
    try { globals = (await c.send('Runtime.evaluate', { expression: GLOBALS, returnByValue: true }, s)).result.value; } catch {}
    c.close();
  } catch (e) { error = String(e.message || e); }
  kill(proc);
  await sleep(500);
  rmSync(data, { recursive: true, force: true, maxRetries: 5 });
  return { loadMs, log, globals, error };
}

async function runEdge(out, name, url) {
  const prof = join(out, 'edge-profile');
  rmSync(prof, { recursive: true, force: true });
  mkdirSync(prof, { recursive: true });
  const proc = spawn(EDGE, ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${prof}`, `--window-size=${W},${H}`,
    '--no-first-run', '--no-default-browser-check', '--disable-sync', '--hide-scrollbars', 'about:blank'], { stdio: 'ignore' });
  const log = [];
  let loadMs = null, globals = null, error = null;
  try {
    const c = await connect(await waitPort(join(prof, 'DevToolsActivePort'), proc), { timeoutMs: 60000 });
    const s = await page(c);
    loadMs = await shoot(c, s, url, join(out, name, 'edge.png'), log);
    try { globals = (await c.send('Runtime.evaluate', { expression: GLOBALS, returnByValue: true }, s)).result.value; } catch {}
    c.close();
  } catch (e) { error = String(e.message || e); }
  kill(proc);
  await sleep(500);
  rmSync(prof, { recursive: true, force: true, maxRetries: 5 });
  return { loadMs, log, globals, error };
}

const args = process.argv.slice(2);
const noEdge = args.includes('--no-edge');
const [exe, outArg, only] = args.filter(a => !a.startsWith('--'));
if (!exe || !outArg) { console.error('usage: node tools/compat/survey.mjs <browser.exe> <out dir> [names] [--no-edge]'); process.exit(2); }
const out = resolve(outArg), cwd = resolve(import.meta.dirname, '../..');
process.env.TMP = process.env.TEMP = join(out, 'tmp');
mkdirSync(join(out, 'tmp'), { recursive: true });
const pick = only ? SITES.filter(([n]) => only.split(',').includes(n)) : SITES;
const summary = [];
for (const [name, url] of pick) {
  mkdirSync(join(out, name), { recursive: true });
  const sarko = await runSarko(resolve(exe), cwd, out, name, url);
  const edge = noEdge ? null : await runEdge(out, name, url);
  let score = null;
  try {
    const d = diffFiles(join(out, name, 'sarko.png'), join(out, name, 'edge.png'));
    writeFileSync(join(out, name, 'diff.png'), encodePng(d.diff));
    score = d.score;
  } catch {}
  const missing = sarko.globals && edge?.globals ? edge.globals.filter(g => !sarko.globals.includes(g)) : null;
  const r = { name, url, score, sarko: { loadMs: sarko.loadMs, error: sarko.error, errors: sarko.log }, edge: edge && { loadMs: edge.loadMs, error: edge.error, errors: edge.log.length }, missing };
  writeFileSync(join(out, name, 'report.json'), JSON.stringify(r, null, 1));
  summary.push(r);
  console.log(`${name.padEnd(16)} diff ${String(score).padStart(5)}  sarko errors ${String(sarko.log.length).padStart(3)}  edge errors ${String(edge?.log.length ?? '-').padStart(3)}  load ${sarko.loadMs ?? 'timeout'}/${edge?.loadMs ?? '-'}${sarko.error ? '  FAIL ' + sarko.error : ''}`);
}
writeFileSync(join(out, 'summary.json'), JSON.stringify(summary, null, 1));
