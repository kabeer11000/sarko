// Live sites in sarko and Edge, side by side, for eyes: clean profiles, no sign-in.
//   node scripts/gate/look.mjs <browser.exe> <out-dir> <url>...
// Writes <out-dir>/<n>.png (sarko left, Edge right) and prints, per site, the links, buttons and
// fields in view that something else covers in sarko but not in Edge (a paint order bug hid the
// buttons of Google's sign-in page), script errors, and the load time of both (not a benchmark).
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { connect, evaluate, sleep } from './cdp.mjs';
import { kill, launchEdge } from './browsers.mjs';

const [exe, outArg, ...urls] = process.argv.slice(2);
if (!urls.length) { console.error('usage: look.mjs <browser.exe> <out-dir> <url>...'); process.exit(2); }
const out = resolve(outArg);
mkdirSync(out, { recursive: true });

const PROBE = `(() => {
  const shown = (e) => { for (; e; e = e.parentElement) { const c = getComputedStyle(e); if (c.visibility !== 'visible' || +c.opacity < 0.1 || c.pointerEvents === 'none') return false; } return true; };
  const covered = [], seen = [];
  for (const e of document.querySelectorAll('a[href],button,input,select,textarea,[role=button],[role=link]')) {
    const r = e.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + r.height / 2;
    if (r.width < 8 || r.height < 8 || x < 0 || y < 0 || x >= innerWidth || y >= innerHeight || !shown(e)) continue;
    const name = (e.innerText || e.getAttribute('aria-label') || e.placeholder || e.name || e.tagName).trim().replace(/\\s+/g, ' ').slice(0, 40);
    seen.push(name);
    const h = document.elementFromPoint(x, y);
    if (!h || !(e.contains(h) || h.contains(e) && !h.matches('body,html'))) covered.push(name + ' <' + (h ? h.tagName + '.' + String(h.getAttribute('class')).slice(0, 24) : 'none') + '>');
    else if (h !== e && h.contains(e)) covered.push(name + ' <parent ' + h.tagName + '>');
  }
  const n = performance.getEntriesByType('navigation')[0];
  return { title: document.title, w: innerWidth, h: innerHeight, text: (document.body?.innerText || '').length, height: document.documentElement.scrollHeight, seen: seen.length, covered, load: n ? Math.round(n.loadEventEnd) : -1 };
})()`;

async function tab(c) {
  let t;
  for (let i = 0; i < 50 && !t; i++) { t = (await c.send('Target.getTargets')).targetInfos.find((t) => t.type === 'page'); if (!t) await sleep(200); }
  const s = (await c.send('Target.attachToTarget', { targetId: t.targetId, flatten: true })).sessionId;
  const errors = [];
  c.on('Runtime.exceptionThrown', (e) => errors.push((e.exceptionDetails?.exception?.description || e.exceptionDetails?.text || '').split('\n')[0].slice(0, 140)), s);
  await c.send('Page.enable', {}, s);
  await c.send('Runtime.enable', {}, s);
  return { c, s, errors };
}

async function visit(t, url) {
  t.errors.length = 0;
  try {
    await t.c.send('Page.navigate', { url }, t.s, 30000).catch(() => {});
    await sleep(9000);
    const r = await evaluate(t.c, t.s, PROBE, 20000);
    const shot = (await t.c.send('Page.captureScreenshot', { format: 'png' }, t.s, 30000)).data;
    return { ...r, shot, errors: [...new Set(t.errors)] };
  } catch (e) { return { failed: String(e.message), covered: [], errors: [...t.errors] }; }
}

const data = join(out, 'data');
rmSync(data, { recursive: true, force: true });
mkdirSync(data, { recursive: true });
const log = openSync(join(out, 'sarko.log'), 'w');
const env = { ...process.env, SARKO_DATA: data, SARKO_PORTABLE: '1', SARKO_TELEMETRY: '0', SARKO_WINDOW_POS: '-20000,-20000' };
delete env.SARKO_JS;
writeFileSync(join(data, 'ui.txt'), 'theme light\n');
const proc = spawn(resolve(exe), ['--remote-debugging-port=0', '--fresh'], { cwd: out, env, stdio: ['ignore', log, log], windowsHide: true });
let edge;
try {
  const portFile = join(data, 'DevToolsActivePort');
  for (let i = 0; i < 100 && !existsSync(portFile); i++) await sleep(200);
  await sleep(1500);
  const sarko = await tab(await connect(+readFileSync(portFile, 'utf8').split('\n')[0]));
  edge = await launchEdge({ profile: join(out, 'edge') });
  const ed = await tab(edge.cdp);
  const view = await evaluate(sarko.c, sarko.s, '({ w: innerWidth, h: innerHeight })');
  const size = { width: view.w, height: view.h, deviceScaleFactor: 1, mobile: false };
  for (const [i, url] of urls.entries()) {
    await ed.c.send('Emulation.setDeviceMetricsOverride', size, ed.s);
    const [a, b] = await Promise.all([visit(sarko, url), visit(ed, url)]);
    const only = a.covered.filter((x) => !b.covered.some((y) => y.split(' <')[0] === x.split(' <')[0]));
    console.log(`\n${i} ${url}\n  sarko: ${a.failed || `${a.seen} controls, text ${a.text}, height ${a.height}, load ${a.load}`}\n  edge:  ${b.failed || `${b.seen} controls, text ${b.text}, height ${b.height}, load ${b.load}`}`);
    if (only.length) console.log(`  covered only in sarko (${only.length}): ${only.slice(0, 8).join(' | ')}`);
    const errs = a.errors.filter((e) => !b.errors.includes(e));
    if (errs.length) console.log(`  errors only in sarko: ${errs.slice(0, 5).join(' | ')}`);
    // Edge joins the two pictures.
    const t = (await edge.cdp.send('Target.createTarget', { url: 'about:blank' })).targetId;
    const s = (await edge.cdp.send('Target.attachToTarget', { targetId: t, flatten: true })).sessionId;
    await edge.cdp.send('Emulation.setDeviceMetricsOverride', { ...size, width: 1600, height: Math.ceil(795 * view.h / view.w) }, s);
    const img = (r) => r.shot ? `<img src="data:image/png;base64,${r.shot}" style="width:795px;display:block">` : `<p style="width:795px">${r.failed}</p>`;
    await evaluate(edge.cdp, s, `document.body.style.cssText='margin:0;display:flex;gap:10px;background:red';document.body.innerHTML=${JSON.stringify(img(a) + img(b))};Promise.all([...document.images].map((i)=>i.decode())).then(()=>1)`, 20000);
    writeFileSync(join(out, `${i}.png`), Buffer.from((await edge.cdp.send('Page.captureScreenshot', { format: 'png' }, s)).data, 'base64'));
    await edge.cdp.send('Target.closeTarget', { targetId: t });
  }
} finally {
  kill(proc);
  if (edge) kill(edge.proc);
  await sleep(500);
  for (const d of ['data', 'edge']) try { rmSync(join(out, d), { recursive: true, force: true }); } catch {}
}
process.exit(0);
