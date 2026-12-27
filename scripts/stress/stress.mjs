// Tab stress for sarko: random switch / navigate / hibernate / wake / close under load in the real
// (off-screen, never activated) GPU window, over CDP. After each switch the window's own pixels
// (PrintWindow, winshot.py) must show that tab's colour. Crashes: exit code, stderr, dump, last ops.
//   node stress.mjs --exe <browser.exe> --mode mix|local|sites|wake|insta|evict|click|press --secs 120 --seed 1 [--tabs 12] [--idle 4] [--proc] [--cpu] [--check]
// --check: self-test of the detector (expects the wrong colour, must report it).
import { spawn, execFileSync } from 'node:child_process';
import { createServer } from 'node:http';
import { createInterface } from 'node:readline';
import { mkdirSync, rmSync, existsSync, readFileSync, writeFileSync, appendFileSync, openSync, closeSync, statfsSync, readdirSync, copyFileSync, cpSync } from 'node:fs';
import { join, dirname, basename } from 'node:path';
import { fileURLToPath } from 'node:url';
import { connect, evaluate, sleep } from '../gate/cdp.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const arg = (n, d) => { const i = process.argv.indexOf('--' + n); return i < 0 ? d : process.argv[i + 1]; };
const has = n => process.argv.includes('--' + n);
const mode = arg('mode', 'mix'), secs = +arg('secs', 120), seed = +arg('seed', 1), maxTabs = +arg('tabs', 12), idle = arg('idle', '0');
const exe = arg('exe');
if (!exe) throw new Error('--exe <browser.exe> is needed (a copy: it is locked while it runs)');
const SETTLE = 10000; // a switch that shows nothing right for this long is a failure
const SLOW = 1000;    // wrong content for longer than this is what a user sees and reports
const SITES = mode === 'insta' ? ['', 'instagram/', 'natgeo/', 'nasa/', 'explore/', 'reels/', 'cristiano/', 'accounts/login/'].map(p => 'https://www.instagram.com/' + p) : ['https://www.instagram.com/', 'https://www.instagram.com/instagram/', 'https://www.youtube.com/', 'https://x.com/', 'https://www.reddit.com/', 'https://www.theguardian.com/international', 'https://www.twitch.tv/', 'https://en.wikipedia.org/wiki/Web_browser'];

let s = seed >>> 0; // mulberry32
const rnd = () => { s = (s + 0x6d2b79f5) >>> 0; let t = s; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
const pick = a => a[Math.floor(rnd() * a.length)];

// 60 colours at least 40 apart per differing channel, none near the blank canvas greys.
const COLORS = [];
for (const r of [10, 90, 170, 250]) for (const g of [10, 90, 170, 250]) for (const b of [10, 90, 170, 250]) if (Math.max(r, g, b) - Math.min(r, g, b) > 60) COLORS.push([r, g, b]);
COLORS.sort((a, b) => ((a[0] * 7 + a[1] * 13 + a[2] * 29) % 97) - ((b[0] * 7 + b[1] * 13 + b[2] * 29) % 97));
const near = (a, b) => a.every((v, i) => Math.abs(v - b[i]) <= 12);
// Colour index shown by most sample points; -1 blank canvas, -2 anything else.
function shown(pts) {
  const n = new Map();
  for (const p of pts) {
    let k = COLORS.findIndex(c => near(p, c));
    if (k < 0 && Math.min(...p) > 0xe0) k = -1; else if (k < 0) k = -2;
    n.set(k, (n.get(k) || 0) + 1);
  }
  const [k, c] = [...n].sort((a, b) => b[1] - a[1])[0];
  return c >= pts.length * 0.8 ? k : -2;
}

const LOADS = ['script', 'canvas', 'css', 'dom', 'heap', 'slow'];
function page(c, load) {
  const [r, g, b] = COLORS[c];
  const js = {
    script: `(function f(){const e=performance.now()+12;let x=0;while(performance.now()<e)x+=Math.sqrt(x+1);box.style.width=100+x%80+'px';box.offsetWidth;requestAnimationFrame(f)})();setInterval(()=>{const e=performance.now()+60;while(performance.now()<e);},200);`,
    canvas: `const v=document.createElement('canvas');v.width=640;v.height=360;v.style.cssText='width:320px;height:180px';box.append(v);const x=v.getContext('2d'),d=x.createImageData(640,360);let n=0;(function f(){n++;for(let i=0;i<d.data.length;i+=4){d.data[i]=n;d.data[i+1]=i>>8;d.data[i+3]=255}x.putImageData(d,0,0);requestAnimationFrame(f)})();`,
    css: `box.innerHTML='<style>@keyframes k{to{transform:rotate(360deg) scale(.5);opacity:.3}}i{display:inline-block;width:14px;height:14px;background:#888;animation:k 1s infinite alternate;filter:blur(1px)}</style>'+'<i></i>'.repeat(150);`,
    dom: `let k=0;setInterval(()=>{const f=document.createDocumentFragment();for(let i=0;i<800;i++){const e=document.createElement('p');e.textContent='row '+k+++' lorem ipsum';e.className='c'+i%9;f.append(e)}box.replaceChildren(f)},50);`,
    heap: `window.keep=[];for(let i=0;i<60;i++){keep.push(Array.from({length:20000},(_,j)=>({i,j,s:'v'+j,f(){return j}})))}setInterval(()=>{keep[Math.random()*60|0]=Array.from({length:20000},(_,j)=>({j,s:'w'+j}))},100);`,
    slow: `setInterval(()=>fetch('/slow?'+Math.random()).then(r=>r.text()).catch(()=>{}),300);new Worker(URL.createObjectURL(new Blob(['setInterval(()=>{let x=0;for(let i=0;i<1e6;i++)x+=i;postMessage(x)},20)']))).onmessage=e=>{box.textContent=e.data};`,
    stall: `setInterval(()=>{if(document.hidden)return;const e=performance.now()+1300;while(performance.now()<e);},1500);`,
  }[load];
  return `<!doctype html><title>C${c} ${load}</title><style>html,body{margin:0;height:100%;background:rgb(${r},${g},${b})}#box{position:fixed;right:0;bottom:0;width:340px;height:190px;overflow:hidden;font:10px sans-serif}</style>` +
    `<div id=box></div><script>const box=document.getElementById('box');window.C=${c};${js}</script>` + (load === 'slow' ? '<img src="/slow?img"><script src="/slow?js" async></script>' : '');
}
const server = createServer((q, a) => {
  const u = new URL(q.url, 'http://x');
  if (u.pathname === '/slow') return setTimeout(() => a.end(''), 1500);
  if (u.pathname !== '/p') { a.statusCode = 404; return a.end(); }
  a.setHeader('content-type', 'text/html');
  a.setHeader('cache-control', 'no-store');
  setTimeout(() => a.end(page(+u.searchParams.get('c'), u.searchParams.get('l'))), +u.searchParams.get('d') || 0);
});
await new Promise(r => server.listen(0, '127.0.0.1', r));
const base = `http://127.0.0.1:${server.address().port}`;

// ---- process under test ----
const run = join(here, '../../.verify/stress', `${mode}-s${seed}-${new Date().toISOString().slice(11, 19).replace(/:/g, '')}`);
mkdirSync(run, { recursive: true });
const data = arg('data') ? join(arg('data'), run.split(/[\\/]/).pop()) : join(run, 'profile'), tmp = join(data, 'tmp');
mkdirSync(tmp, { recursive: true });
writeFileSync(join(data, 'ui.txt'), 'theme light\n');
const env = { ...process.env, SARKO_PORTABLE: '1', SARKO_TELEMETRY: '0', SARKO_UPDATE: '0', SARKO_DATA: data, TMP: tmp, TEMP: tmp, SARKO_WINDOW_POS: '-20000,-20000', SARKO_IDLE_SECS: idle, RUST_BACKTRACE: '1' };
for (const k of ['SARKO_JS', 'SARKO_RENDER', 'SARKO_PROCESS']) delete env[k];
// click: real clicks on the tab strip, posted by the browser to its own window (seconds are whole),
// while the shown page stalls the engine 1.3 s of every 1.5 s. Tab i of 4 is at x = 150 + 348 i (150% scale).
const clicks = []; // { at: s after the window opened, tab }
if (mode === 'click') {
  for (let at = 14, last = -1; at < secs; at += pick([1, 1, 2, 3])) { let i; do i = Math.floor(rnd() * 4); while (i === last); last = i; clicks.push({ at, tab: i }); }
  env.SARKO_UI_CLICK_TEST = clicks.map(c => `${c.at},${150 + 348 * c.tab},32`).join(';');
}
if (mode === 'press') env.SARKO_UI_CLICK_TEST = '16,120,32'; // posts to its own window, no desktop input
if (has('warp')) Object.assign(env, { WGPU_BACKEND: 'dx12', WGPU_ADAPTER_NAME: 'Microsoft Basic Render Driver' });
if (has('cpu')) env.SARKO_RENDER = 'cpu';
if (has('proc')) env.SARKO_PROCESS = '1';
const fd = openSync(join(run, 'stderr.log'), 'a');
const proc = spawn(exe, ['--remote-debugging-port=0', '--fresh'], { cwd: run, env, stdio: ['ignore', fd, fd] });
closeSync(fd);
let exit = null;
proc.on('exit', (code, sig) => { exit = { code, hex: code === null ? sig : '0x' + (code >>> 0).toString(16), at: Date.now() }; });
const py = spawn('python', [join(here, 'winshot.py')], { stdio: ['pipe', 'pipe', 'inherit'] });
const waiting = [];
createInterface({ input: py.stdout }).on('line', l => waiting.shift()(JSON.parse(l)));
const win = q => new Promise(r => { waiting.push(r); py.stdin.write(JSON.stringify({ pid: proc.pid, ...q }) + '\n'); });

const t0 = Date.now(), ops = [];
const log = m => { const l = `${((Date.now() - t0) / 1000).toFixed(2)} ${m}`; ops.push(l); appendFileSync(join(run, 'ops.log'), l + '\n'); };
const fails = [], lat = [], count = {};
let shots = 0, dialogText = null;
const fail = (kind, d) => { fails.push({ kind, t: (Date.now() - t0) / 1000, ...d }); log(`FAIL ${kind} ${JSON.stringify(d)}`); };
const dead = () => exit || dialogText;
const watch = setInterval(async () => { // a crash shows a message box and waits: record it, close it
  if (exit) return;
  const { text } = await win({ op: 'dialog', close: true });
  if (text && !dialogText) { dialogText = text; log('DIALOG ' + text); }
}, 250);

let cdp;
const tabs = []; // { id, sess, exp: Set of colours it may show (empty: a real site), pend, name }
const send = (m, p = {}, sess, ms = 30000) => cdp.send(m, p, sess, ms);
async function op(name, m, p, sess, ms) {
  count[name] = (count[name] || 0) + 1;
  log(name + ' ' + (p.targetId ?? '').replace(/^0+/, '') + ' ' + (p.url ?? ''));
  try { return await send(m, p, sess, ms); } catch (e) {
    if (dead()) throw e;
    if (/timeout/.test(e.message)) fail('hang', { op: name, msg: e.message }); else { count[name + ':err'] = (count[name + ':err'] || 0) + 1; log('  -> ' + e.message); }
    return null;
  }
}
// Colours that may legitimately still be on screen: every tab activated since the last settled
// switch (null: a close picked the next tab, anything goes until the next settled switch).
let recent = new Set();
const may = t => { if (recent) for (const c of t.exp) recent.add(c); };
const url = (c, l, d = 0) => `${base}/p?c=${c}&l=${l}&d=${d}`;
const freeColor = () => pick(COLORS.map((_, i) => i).filter(i => !tabs.some(t => t.exp.has(i))));
async function create(site, delay = 0) {
  const c = site ? null : freeColor(), l = site ? site : mode === 'click' ? 'stall' : pick(LOADS);
  const background = rnd() < 0.5;
  if (c !== null) recent?.add(c); // even in the background it is active for a moment
  const r = await op('create', 'Target.createTarget', { url: site ?? url(c, l, delay), background });
  if (!r) return;
  const t = { id: r.targetId, exp: new Set(site ? [] : [c]), name: site ? new URL(site).host : `C${c} ${l}`, site };
  tabs.push(t);
  return t;
}
// Activate `t` and follow the window until it shows it. What it showed meanwhile, by kind.
async function show(t, how = 'switch') {
  const prev = show.cur, before = recent && new Set(recent);
  if (!await op(how, 'Target.activateTarget', { targetId: t.id })) return;
  show.cur = t;
  const at = Date.now(), seen = [], mix = [];
  let good = 0, first = null, lastWrong = 0;
  for (;;) {
    if (dead()) return;
    const f = await win({ op: 'shot' });
    if (f.error) { if (!dead()) fail('no-window', f); return; }
    shots++;
    const k = shown(f.pts), ms = Date.now() - at, want = has('check') ? new Set([(([...t.exp][0] ?? 0) + 1) % COLORS.length]) : t.exp;
    const other = k >= 0 && !want.has(k);
    // The title is set in the same turn as the paint: it tells a late frame of the previous tab
    // (title and content agree) from one tab's content under another's title.
    const titled = +(/^C(\d+) /.exec(f.title)?.[1] ?? -1), mixed = other && titled >= 0 && titled !== k && t.exp.has(titled);
    if (mixed) mix.push(ms);
    const ok = t.site ? !other : want.has(k);
    if (seen.at(-1)?.k !== k) seen.push({ k, ms });
    if (ok) { first ??= ms; if (++good >= 3) break; } else {
      if (good && mixed) { fail('changed-after-right', { tab: t.name, want: [...want], got: k, ms }); await win({ op: 'shot', png: join(run, `flip-${fails.length}.png`) }); }
      good = 0; first = null;
      if (other) lastWrong = ms;
    }
    if (ms > (has('check') ? 1500 : SETTLE)) {
      const st = await send('Sarko.getTargetState', { targetId: t.id }).catch(e => ({ state: e.message }));
      await win({ op: 'shot', png: join(run, `wrong-${fails.length}.png`) });
      fail(other ? 'wrong-tab-content' : k === -1 ? 'blank' : 'garbage', { tab: t.name, want: [...want], got: k, prev: prev?.name, state: st.state, title: f.title, seen, owner: tabs.find(x => x.exp.has(k))?.name });
      return;
    }
    await sleep(15);
  }
  lat.push(first);
  recent = new Set(t.exp);
  if (lastWrong > SLOW) fail('stale-over-1s', { tab: t.name, prev: prev?.name, ms: lastWrong, seen, mix });
  else if (mix.length > 1 && mix.at(-1) - mix[0] > 100) fail('title-content-mismatch', { tab: t.name, prev: prev?.name, mix, seen });
  // A third tab's pixels: neither the one left nor the one asked for.
  const third = before && mix.length && seen.find(x => x.k >= 0 && !t.exp.has(x.k) && !before.has(x.k));
  if (third && !has('check')) fail('third-tab-flash', { tab: t.name, prev: prev?.name, got: third.k, seen });
}
// The page's own idea of who it is (a snapshot swapped with another tab's shows here).
async function identity(t) {
  if (t.site) return;
  t.sess ??= (await op('attach', 'Target.attachToTarget', { targetId: t.id, flatten: true }))?.sessionId;
  if (!t.sess) return;
  try { const c = await evaluate(cdp, t.sess, 'window.C', 15000); if (c !== undefined && c !== null && !t.exp.has(c)) fail('wrong-document', { tab: t.name, got: c }); } catch (e) { log('  identity: ' + e.message); if (/timeout/.test(e.message) && !dead()) fail('hang', { op: 'evaluate', tab: t.name }); }
}

// Scroll and move the pointer over the page (engine input over CDP, never the desktop).
async function use(t) {
  t.sess ??= (await op('attach', 'Target.attachToTarget', { targetId: t.id, flatten: true }))?.sessionId;
  if (!t.sess || dead()) return;
  count.use = (count.use || 0) + 1;
  log('use ' + t.name);
  for (let i = 0; i < 6; i++) {
    await send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: 500, y: 300 + i * 20, deltaX: 0, deltaY: i < 4 ? 500 : -900 }, t.sess).catch(e => log('  use: ' + e.message));
    await sleep(60);
  }
  if (has('png') && !t.png) { t.png = 1; await win({ op: 'shot', png: join(run, `site-${t.name.replace(/\W/g, '_')}-${t.id.slice(-2)}.png`) }); }
}

async function step() {
  const x = rnd(), bg = tabs.filter(t => t !== show.cur);
  if (mode === 'evict') { // one asleep tab is activated in the turn in which four others go to sleep
    const v = bg.sort(() => rnd() - 0.5).slice(0, 5);
    for (const t of v) await send('Sarko.revive', { targetId: t.id }).catch(() => {});
    if (!await op('hibernate', 'Sarko.hibernate', { targetId: v[0].id })) return;
    await sleep(300);
    const others = v.slice(1);
    const act = op('wake', 'Target.activateTarget', { targetId: v[0].id });
    const slept = (await Promise.all([act, ...others.map(t => op('hibernate', 'Sarko.hibernate', { targetId: t.id }))])).slice(1).filter(Boolean).length;
    show.cur = null;
    await sleep(1500);
    const f = await win({ op: 'shot' }), st = await send('Sarko.getTargetState', { targetId: v[0].id });
    count['evict' + slept] = (count['evict' + slept] || 0) + 1;
    if (st.state !== 'live') fail('activated-but-asleep', { tab: v[0].name, slept, state: st.state, got: shown(f.pts), title: f.title });
    recent = new Set(v[0].exp);
    await show(v[1]);
    return;
  }
  if (mode === 'wake' || mode === 'insta') { // big tabs only: sleep and wake as fast as they allow
    // Several at once (their snapshot writes overlap), then wake at once, mid-write or after it.
    const v = [pick(bg), ...bg.filter(() => rnd() < 0.25)], ok = [];
    await Promise.all([...new Set(v)].map(async t => { if (await op('hibernate', 'Sarko.hibernate', { targetId: t.id })) ok.push(t); }));
    if (!ok.length) return show(pick(bg));
    await sleep(pick([0, 50, 400, 2500]));
    const t = pick(ok);
    await show(t, 'wake');
    await sleep(pick([0, 100, 800, 2500]));
    await use(t); // the woken page must run: timers, observers, layout, new images
    return;
  }
  if (x < 0.4) return show(pick(bg));
  if (x < 0.55) { // burst: many switches without waiting, then the last one must win
    const n = 4 + Math.floor(rnd() * 12);
    await Promise.all(Array.from({ length: n }, () => { const t = pick(tabs); may(t); return op('burst', 'Target.activateTarget', { targetId: t.id }); }));
    return show(pick(tabs));
  }
  if (x < 0.72) { // sleep some background tabs, wake one at once (the write may still run)
    const v = bg.filter(() => rnd() < 0.5);
    await Promise.all(v.map(t => op('hibernate', 'Sarko.hibernate', { targetId: t.id })));
    if (v.length) await show(pick(v), 'wake');
    return;
  }
  if (x < 0.84) { // navigate, sometimes a background tab, then look at it while it loads
    const t = pick(tabs.filter(t => !t.site));
    if (!t) return;
    t.sess ??= (await op('attach', 'Target.attachToTarget', { targetId: t.id, flatten: true }))?.sessionId;
    const c = freeColor(), l = pick(LOADS);
    t.exp = new Set([...t.exp, c]); t.name = `C${c} ${l}`;
    recent?.add(c);
    await op('navigate', 'Page.navigate', { url: url(c, l, rnd() * 600 | 0) }, t.sess);
    if (rnd() < 0.7) await show(pick(tabs));
    return;
  }
  if (x < 0.95) { // close, half of the time one that has only just started loading
    let t = pick(bg);
    if (rnd() < 0.5) t = await create(null, 800) ?? t; else if (tabs.length < 5) return;
    if (rnd() < 0.5) await show(t);
    await op('close', 'Target.closeTarget', { targetId: t.id });
    tabs.splice(tabs.indexOf(t), 1);
    recent = null;
    while (tabs.length < maxTabs && !dead()) await create(mode !== 'local' && rnd() < 0.25 ? pick(SITES) : null);
    return;
  }
  return identity(pick(tabs));
}

let error = null;
try {
  const pf = join(data, 'DevToolsActivePort');
  for (let i = 0; i < 600 && !existsSync(pf) && !dead(); i++) await sleep(100);
  await sleep(100);
  cdp = await connect(+readFileSync(pf, 'utf8').split('\n')[0]);
  if (arg('cap')) log('memory cap ' + JSON.stringify(await win({ op: 'cap', mb: +arg('cap') })));
  const first = (await send('Target.getTargets')).targetInfos.map(t => t.targetId);
  const n = mode === 'wake' || mode === 'insta' || mode === 'sites' ? Math.min(maxTabs, SITES.length) : maxTabs;
  for (let i = 0; i < n; i++) await create(['local', 'evict', 'press', 'click'].includes(mode) ? null : mode === 'mix' ? (i % 3 === 0 ? SITES[(i / 3 + seed) % SITES.length | 0] : null) : SITES[i % SITES.length]);
  if (mode === 'wake') { await create(null); await create(null); }
  for (const id of first) await op('close', 'Target.closeTarget', { targetId: id });
  recent = null;
  await sleep(mode === 'local' ? 2500 : 12000);
  if (mode === 'click') {
    // What the content shows from 0.35 s after each click until the next one.
    let n = 0, wrongSince = null, cur = null, was = [];
    const c = { right: 0, left: 0, third: 0, blank: 0, other: 0 };
    while (Date.now() - t0 < secs * 1000 && !dead()) {
      const posted = clicks.filter(c => c.at * 1000 + 300 < Date.now() - t0).length; // the window opens ~0.2 s after the start
      if (posted > n) { n = posted; was = cur ? [cur, ...was.filter(x => x !== cur)] : was; cur = tabs[clicks[n - 1].tab]; wrongSince = Date.now(); log(`click ${n} -> ${cur.name}`); }
      const f = await win({ op: 'shot' }); shots++;
      const due = clicks[n] ? clicks[n].at * 1000 + 300 - (Date.now() - t0) : 1e9; // the next click may be a little early
      if (cur && Date.now() - wrongSince > 350 && due > 250) { // the overlay is due after 30 ms of a blocked turn
        const k = shown(f.pts), kind = cur.exp.has(k) ? 'right' : k === -1 ? 'blank' : was[0]?.exp.has(k) ? 'left' : k >= 0 ? 'third' : 'other';
        c[kind]++;
        if (kind !== 'right' && kind !== 'blank' && cur.bad !== n) { cur.bad = n; await win({ op: 'shot', png: join(run, `click-${n}-${kind}.png`) }); fail('click-shows-' + kind, { tab: cur.name, got: k, ms: Date.now() - wrongSince, title: f.title }); }
      }
      await sleep(20);
    }
    Object.assign(count, { clicks: n, ...Object.fromEntries(Object.entries(c).map(([k, v]) => ['frames ' + k, v])) });
  } else if (mode === 'press') { // the page blocks the engine; the first tab is clicked meanwhile
    const t = tabs.at(-1); await show(t);
    t.sess = (await send('Target.attachToTarget', { targetId: t.id, flatten: true })).sessionId;
    await sleep(Math.max(0, 13500 - (Date.now() - t0)));
    send('Runtime.evaluate', { expression: 'setTimeout(()=>{const e=Date.now()+8000;while(Date.now()<e);},0)' }, t.sess).catch(() => {});
    for (let i = 0; i < 24; i++) {
      await sleep(500);
      const f = await win({ op: 'shot', png: join(run, `press-${String(i).padStart(2, '0')}.png`) });
      log(`press shot ${i} shows ${shown(f.pts)} title ${f.title}`);
    }
  } else while (Date.now() - t0 < secs * 1000 && !dead()) {
    if (statfsSync('C:/').bavail * statfsSync('C:/').bsize < 2.5e9) { log('STOP: C: is low'); break; }
    await step();
    await sleep(0); // rejected commands resolve without the event loop: let the exit event in
    if (cdp.closed && !exit) await sleep(1000);
    if (has('check') && fails.length) break;
  }
} catch (e) { error = e.message; log('driver: ' + (e.stack || e)); }

// ---- wind down and evidence ----
const seconds = (Date.now() - t0) / 1000;
if (error || dead()) for (let i = 0; i < 300 && !exit; i++) { await sleep(100); if (!dialogText && i > 50) break; }
const crashed = !!(exit || dialogText);
clearInterval(watch);
const closeAt = Date.now();
if (!exit) { cdp?.send('Browser.close').catch(() => {}); for (let i = 0; i < 900 && !exit; i++) await sleep(100); }
const closeMs = exit ? exit.at - closeAt : null;
if (!exit) { fail('no-exit', {}); proc.kill(); await sleep(500); } // our own PID
if (!crashed && exit?.code !== 0) fail('bad-exit-at-close', exit ?? {});
const dumps = join(process.env.LOCALAPPDATA, 'CrashDumps');
await sleep(crashed ? 3000 : 0);
const dump = existsSync(dumps) ? readdirSync(dumps).find(f => f.endsWith(`.${proc.pid}.dmp`)) : null;
if (dump) copyFileSync(join(dumps, dump), join(run, dump));
if (existsSync(join(data, 'logs'))) cpSync(join(data, 'logs'), join(run, 'logs'), { recursive: true });
if (existsSync(join(data, 'crash.log'))) copyFileSync(join(data, 'crash.log'), join(run, 'crash.log'));
if (crashed || exit?.code) try { writeFileSync(join(run, 'eventlog.txt'), execFileSync('powershell', ['-NoProfile', '-Command', `Get-WinEvent -FilterHashtable @{LogName='Application';ProviderName='Application Error','Windows Error Reporting';StartTime=(Get-Date).AddMinutes(-3)} -EA SilentlyContinue | ? { $_.Message -match '${basename(exe)}' } | fl TimeCreated,Message`], { encoding: 'utf8' })); } catch {}
rmSync(data, { recursive: true, force: true, maxRetries: 5 });
lat.sort((a, b) => a - b);
const q = p => lat.length ? lat[Math.min(lat.length - 1, lat.length * p | 0)] : null;
const kinds = {}; for (const f of fails) kinds[f.kind] = (kinds[f.kind] || 0) + 1;
const out = { run, mode, seed, seconds: Math.round(seconds), pid: proc.pid, crashed, exit: exit?.hex, dialog: dialogText, dump, error, count, shots, switches: lat.length, closeMs, showMs: { p50: q(.5), p95: q(.95), max: lat.at(-1) }, kinds, fails, lastOps: crashed ? ops.slice(-12) : undefined };
writeFileSync(join(run, 'result.json'), JSON.stringify(out, null, 1));
console.log(JSON.stringify({ ...out, fails: fails.slice(0, 6) }, null, 1));
py.stdin.end(); server.closeAllConnections(); server.close();
process.exit(crashed || fails.length ? 1 : 0);
