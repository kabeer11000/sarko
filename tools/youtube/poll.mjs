// Headless YouTube playback poll (tasks/youtube.md): load <url> in sarko (or --edge), evaluate
// <expr> every --step ms for --total ms; --preload=<js> before page scripts, --final=<expr> dumps to <out>.
// ytpoll: load url in headless sarko (or --edge), then every <step> ms evaluate expr for <total> ms.
// node ytpoll.mjs <exe|--edge> <url> <out> <expr|@file> [--step=5000] [--total=90000] [--preload=file] [--shot]
// Edge: --ua=<string>, --webdriver=on|off (AutomationControlled; default off with --ua, else on),
// --cdp-ua=<string> (Emulation.setUserAgentOverride; --user-agent is replaced on youtube.com).
import { spawn } from 'node:child_process';
import { mkdirSync, writeFileSync, existsSync, readFileSync, rmSync, openSync, closeSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
const repo = resolve(import.meta.dirname, '../..');
const { connect, sleep } = await import(pathToFileURL(join(repo, 'scripts/gate/cdp.mjs')));
const EDGE = 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const argv = process.argv.slice(2);
const opt = (k, d) => argv.find(a => a.startsWith(`--${k}=`))?.split('=').slice(1).join('=') ?? d;
const pos = argv.filter(a => !a.startsWith('--') || a === '--edge');
const [exe, url, outArg, exprArg] = pos;
const out = resolve(outArg); mkdirSync(out, { recursive: true });
const edge = exe === '--edge';
const data = join(out, edge ? 'edge-profile' : 'sarko-data');
rmSync(data, { recursive: true, force: true }); mkdirSync(join(data, 'tmp'), { recursive: true });
const pre = opt('preload') ? readFileSync(opt('preload'), 'utf8') : null;
const env = { ...process.env, SARKO_DATA: data, TMP: join(data, 'tmp'), TEMP: join(data, 'tmp'), SARKO_NO_DISK_CACHE: '1' };
delete env.SARKO_JS; if (pre && !edge) env.SARKO_PRELOAD_JS = pre;
const fd = openSync(join(out, edge ? 'edge.log' : 'sarko.log'), 'w');
const proc = edge
  ? spawn(EDGE, ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${data}`, '--no-first-run', '--hide-scrollbars', '--autoplay-policy=no-user-gesture-required', ...(opt('ua') ? ['--user-agent=' + opt('ua')] : []), ...(opt('webdriver', opt('ua') ? 'off' : 'on') === 'off' ? ['--disable-blink-features=AutomationControlled'] : []), 'about:blank'], { stdio: 'ignore' })
  : spawn(resolve(exe), ['--headless', '--remote-debugging-port=0', '--fresh'], { cwd: repo, env, stdio: ['ignore', fd, fd], windowsHide: true });
closeSync(fd);
let port;
for (let t = 0; t < 60000 && !port; t += 100) { const f = join(data, 'DevToolsActivePort'); if (existsSync(f)) port = +readFileSync(f, 'utf8').split('\n')[0].trim() || undefined; await sleep(100); }
const c = await connect(port, { timeoutMs: 60000 });
const { targetInfos } = await c.send('Target.getTargets');
const { sessionId: s } = await c.send('Target.attachToTarget', { targetId: targetInfos.find(t => t.type === 'page').targetId, flatten: true });
await c.send('Page.enable', {}, s); await c.send('Runtime.enable', {}, s);
c.on('Runtime.exceptionThrown', p => console.log('EXC', (p.exceptionDetails.exception?.description || p.exceptionDetails.text || '').split('\n').slice(0, 3).join(' | ').slice(0, 300)), s);
if (pre && edge) await c.send('Page.addScriptToEvaluateOnNewDocument', { source: pre }, s);
// Edge replaces --user-agent on some Google sites (its site compatibility UA list); a CDP override wins.
if (edge && opt('cdp-ua')) await c.send('Emulation.setUserAgentOverride', { userAgent: opt('cdp-ua') }, s);
await c.send('Emulation.setDeviceMetricsOverride', { width: 1536, height: 864, deviceScaleFactor: 1.25, mobile: false }, s);
const t0 = Date.now();
c.send('Page.navigate', { url }, s, 30000).catch(e => console.log('nav', e.message));
const expression = exprArg.startsWith('@') ? readFileSync(exprArg.slice(1), 'utf8') : exprArg;
const step = +opt('step', 5000), total = +opt('total', 90000);
while (Date.now() - t0 < total) {
  await sleep(step);
  try { const r = await c.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }, s, 20000);
    console.log(((Date.now() - t0) / 1000).toFixed(0) + 's', r.exceptionDetails ? 'THROWS ' + (r.exceptionDetails.exception?.description || r.exceptionDetails.text) : (typeof r.result.value === 'string' ? r.result.value : JSON.stringify(r.result.value)));
  } catch (e) { console.log('eval fail', e.message); }
}
if (opt('final')) { const f = opt('final'); const ex = f.startsWith('@') ? readFileSync(f.slice(1), 'utf8') : f; try { const r = await c.send('Runtime.evaluate', { expression: ex, returnByValue: true, awaitPromise: true }, s, 60000); writeFileSync(join(out, (edge ? 'edge' : 'sarko') + '-final.json'), JSON.stringify(r.exceptionDetails ? r.exceptionDetails : r.result.value, null, 1)); console.log('final written'); } catch (e) { console.log('final fail', e.message); } }
if (argv.includes('--shot')) { const { data: png } = await c.send('Page.captureScreenshot', { format: 'png' }, s, 60000); writeFileSync(join(out, edge ? 'edge.png' : 'sarko.png'), Buffer.from(png, 'base64')); }
c.close(); spawn('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore' });
