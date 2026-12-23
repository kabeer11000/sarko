// reCAPTCHA probe: load a page in headless sarko (or Edge with --edge), screenshot, then click
// at CSS pixel points through CDP Input.dispatchMouseEvent (sarko's own input path, never OS
// input) and screenshot after each click. Prints exceptions and console errors/warnings.
//
//   node tools/compat/rcprobe.mjs <browser.exe|--edge> <url> <out dir> [--click=x,y]... [--wait=ms]
//        [--after=ms] [--eval=expr]... [--hib] [--real-ua] [--net]
//
// --real-ua (Edge): the UA without "Headless" and AutomationControlled off, as a normal Edge
// window reports. --net: log every request (method, URL, status), frames' included (Edge:
// auto-attached out-of-process frames), with a timestamp relative to the first click.
//
// Writes 0.png (before clicks), 1.png, 2.png ... (after each click) into <out dir>.

import { spawn } from 'node:child_process';
import { mkdirSync, writeFileSync, existsSync, readFileSync, rmSync, openSync, closeSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const gateDir = process.env.GATE_DIR ?? resolve(import.meta.dirname, '../../scripts/gate');
const { connect, sleep } = await import(pathToFileURL(join(gateDir, 'cdp.mjs')));
const EDGE = 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';

const argv = process.argv.slice(2);
const opts = k => argv.filter(a => a.startsWith(`--${k}=`)).map(a => a.slice(k.length + 3));
const pos = argv.filter(a => !a.startsWith('--') || a === '--edge');
const [exe, url, outArg] = pos;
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
  ? spawn(EDGE, [...(windowed ? ['--window-position=-2600,-2600', '--window-size=1280,860'] : ['--headless=new']), '--remote-debugging-port=0', `--user-data-dir=${data}`, '--no-first-run', '--inprivate', '--disable-sync', '--hide-scrollbars', ...(argv.includes('--real-ua') ? ['--disable-blink-features=AutomationControlled'] : []), 'about:blank'], { stdio: 'ignore' })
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
c.on('Runtime.consoleAPICalled', p => { if (p.type === 'error' || p.type === 'warning') console.log('CONSOLE', p.type, p.args.map(a => a.value ?? a.description).join(' ').slice(0, 300)); }, s);
if (edge && argv.includes('--real-ua')) {
  const { userAgent } = await c.send('Browser.getVersion');
  await c.send('Network.setUserAgentOverride', { userAgent: userAgent.replace('HeadlessEdg', 'Edg').replace('HeadlessChrome', 'Chrome') }, s);
}
let clickAt = 0;
const stamp = () => (clickAt ? `+${((Date.now() - clickAt) / 1000).toFixed(1)}s` : 'pre');
if (argv.includes('--net')) {
  const watch = async (sid) => {
    c.on('Network.requestWillBeSent', p => console.log('NET', stamp(), p.request.method, p.request.url.slice(0, 160)), sid);
    // Set-Cookie names per response (cookie-store bugs look like challenges that never end).
    const setCookies = (h) => Object.entries(h || {}).filter(([k]) => k.toLowerCase() === 'set-cookie').flatMap(([, v]) => String(v).split('\n').map((c) => c.split('=')[0].trim()));
    c.on('Network.responseReceived', p => { const sc = setCookies(p.response.headers); console.log('NET', stamp(), p.response.status, p.response.url.slice(0, 160), sc.length ? 'SET-COOKIE ' + sc.join(',') : ''); }, sid);
    c.on('Network.responseReceivedExtraInfo', p => { const sc = setCookies(p.headers); if (sc.length) console.log('NET', stamp(), 'SET-COOKIE(extra)', sc.join(','), (p.blockedCookies || []).map((b) => b.cookie?.name + ':' + b.blockedReasons).join(' ')); }, sid);
    await c.send('Network.enable', {}, sid).catch(() => {});
  };
  await watch(s);
  c.on('Target.attachedToTarget', async p => { await watch(p.sessionId); await c.send('Runtime.runIfWaitingForDebugger', {}, p.sessionId).catch(() => {}); }, s);
  await c.send('Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }, s).catch(() => {});
}
await c.send('Emulation.setDeviceMetricsOverride', { width: 1536, height: 864, deviceScaleFactor: 1.25, mobile: false }, s);
await c.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] }, s);
const loaded = c.once('Page.loadEventFired', s, 25000);
await c.send('Page.navigate', { url }, s, 30000);
await loaded;
await sleep(+(opts('wait')[0] ?? 5000));
const shot = async n => {
  const { data: png } = await c.send('Page.captureScreenshot', { format: 'png' }, s, 60000);
  writeFileSync(join(out, `${n}.png`), Buffer.from(png, 'base64'));
};
const evals = async () => {
  for (const expression of opts('eval')) {
    const r = await c.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }, s);
    console.log('>', expression.slice(0, 80));
    console.log(r.exceptionDetails ? 'THROWS ' + (r.exceptionDetails.exception?.description || r.exceptionDetails.text) : JSON.stringify(r.result.value));
  }
};
await shot(0);
await evals();
let n = 0;
for (const pt of opts('click')) {
  // --click=@<selector>: scroll the element (or its first ancestor with a box, for a hidden
  // input) to the middle of the viewport and press 28 px from its left edge (a Turnstile
  // checkbox), wherever the page laid it out.
  const [x, y] = pt.startsWith('@')
    ? (await c.send('Runtime.evaluate', { expression: `new Promise((res) => { const t0 = Date.now(); const f = () => { const e = document.querySelector(${JSON.stringify(pt.slice(1))}); if (!e) { scrollBy(0, 300); return Date.now() - t0 < 20000 ? setTimeout(f, 700) : res(null); } let box = e; while (box.parentElement && !box.getBoundingClientRect().width) box = box.parentElement; box.scrollIntoView({ block: 'center' }); setTimeout(() => { const b = box.getBoundingClientRect(); res([Math.round(b.left + 28), Math.round(b.top + b.height / 2)]); }, 6000); }; f(); })`, returnByValue: true, awaitPromise: true }, s, 30000)).result.value
    : pt.split(',').map(Number);
  if (pt.startsWith('@')) { console.log('CLICK', pt, x, y); await sleep(800); }
  // A human moves onto the target before pressing; send the same sequence.
  for (let k = 5; k >= 0; k--) {
    await c.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: x - k * 7, y: y - k * 3 }, s);
    await sleep(30);
  }
  await c.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 }, s);
  clickAt ||= Date.now();
  await sleep(90);
  await c.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 }, s);
  await sleep(+(opts('after')[0] ?? 6000));
  await shot(++n);
  await evals();
  // --hib (sarko only): hibernate and revive the tab after the first click, so the next clicks
  // run against the revived arena (frames, entangled ports, challenge state).
  if (n === 1 && argv.includes('--hib') && !edge) {
    const h = await c.send('Sarko.hibernate', {}, s, 60000);
    const r = await c.send('Sarko.revive', {}, s, 60000);
    console.log('HIB', JSON.stringify(h), 'REVIVE', JSON.stringify(r));
    await sleep(1500);
  }
}
c.close();
spawn('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore' });
