// compat probe: load one URL in headless sarko (or Edge with --edge), then evaluate
// expressions in the page and print their values (JSON). For narrowing down a site bug.
//
//   node tools/compat/probe.mjs <browser.exe|--edge> <url> <out dir> [expr...] [--wait=ms] [--shot]
//
// An expression starting with @ is read from a file. Errors and console errors are printed too.

import { spawn } from 'node:child_process';
import { mkdirSync, writeFileSync, existsSync, readFileSync, rmSync, openSync, closeSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const gateDir = process.env.GATE_DIR ?? resolve(import.meta.dirname, '../../scripts/gate');
const { connect, sleep } = await import(pathToFileURL(join(gateDir, 'cdp.mjs')));
const EDGE = 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';

const argv = process.argv.slice(2);
const opt = k => argv.find(a => a.startsWith(`--${k}=`))?.split('=')[1];
const pos = argv.filter(a => !a.startsWith('--') || a === '--edge');
const [exe, url, outArg, ...exprs] = pos;
const out = resolve(outArg);
const edge = exe === '--edge';
// --windowed: sarko with its window (as the owner runs it); Edge headed, its window off screen.
const windowed = argv.includes('--windowed');
const data = join(out, edge ? 'edge-profile' : 'sarko-data');
rmSync(data, { recursive: true, force: true });
mkdirSync(join(data, 'tmp'), { recursive: true });
const env = { ...process.env, SARKO_DATA: data, TMP: join(data, 'tmp'), TEMP: join(data, 'tmp'), SARKO_NO_DISK_CACHE: '1' };
delete env.SARKO_JS;
const fd = openSync(join(out, edge ? 'edge.log' : 'sarko.log'), 'w');
const proc = edge
  ? spawn(EDGE, [...(windowed ? ['--window-position=-2600,-2600', '--window-size=1280,860'] : ['--headless=new']), '--remote-debugging-port=0', `--user-data-dir=${data}`, '--no-first-run', '--inprivate', '--disable-sync', '--hide-scrollbars', 'about:blank'], { stdio: 'ignore' })
  : spawn(resolve(exe), [...(windowed ? [] : ['--headless']), '--remote-debugging-port=0', '--fresh'], { cwd: resolve(import.meta.dirname, '../..'), env, stdio: ['ignore', fd, fd], windowsHide: !windowed });
closeSync(fd);
let port;
for (let t = 0; t < 60000 && !port; t += 100) {
  const f = join(data, 'DevToolsActivePort');
  if (existsSync(f)) port = +readFileSync(f, 'utf8').split('\n')[0].trim() || undefined;
  await sleep(100);
}
const c = await connect(port, { timeoutMs: 60000 });
const { targetInfos } = await c.send('Target.getTargets');
const { sessionId: s } = await c.send('Target.attachToTarget', { targetId: targetInfos.find(t => t.type === 'page').targetId, flatten: true });
await c.send('Page.enable', {}, s);
await c.send('Runtime.enable', {}, s);
c.on('Runtime.exceptionThrown', p => console.log('EXC', (p.exceptionDetails.exception?.description || p.exceptionDetails.text || '').split('\n').slice(0, 4).join(' | ')), s);
c.on('Runtime.consoleAPICalled', p => { if (p.type === 'error') console.log('CONSOLE', p.args.map(a => a.value ?? a.description).join(' ').slice(0, 300)); }, s);
await c.send('Emulation.setDeviceMetricsOverride', { width: 1536, height: 864, deviceScaleFactor: 1.25, mobile: false }, s);
await c.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] }, s);
const loaded = c.once('Page.loadEventFired', s, 25000);
await c.send('Page.navigate', { url }, s, 30000);
await loaded;
await sleep(+(opt('wait') ?? 5000));
for (const e of exprs) {
  const expression = e.startsWith('@') ? readFileSync(e.slice(1), 'utf8') : e;
  const r = await c.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }, s);
  console.log('>', e.slice(0, 80));
  console.log(r.exceptionDetails ? 'THROWS ' + (r.exceptionDetails.exception?.description || r.exceptionDetails.text) : JSON.stringify(r.result.value, null, 1));
}
if (argv.includes('--shot')) {
  const { data: png } = await c.send('Page.captureScreenshot', { format: 'png' }, s, 60000);
  writeFileSync(join(out, edge ? 'edge.png' : 'sarko.png'), Buffer.from(png, 'base64'));
}
c.close();
spawn('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore' });
