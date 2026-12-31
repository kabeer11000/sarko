// Live smoke run (tasks/quality-gates.md, "Live smoke"): a few real sites, signed out, in the real
// windowed browser (off-screen window). Run by `scripts/gate.sh --live <exe>` and by
// release-alpha.sh before it publishes.
//   node scripts/smoke/live.mjs <browser.exe> [--sites a,b] [--work dir]
// FAIL: crash, panic, hang, missing selector, click or typing that does not land, blank page, or
// flashing in the frames read from the window. BLOCKED (reported, not failed): a captcha page.
// The detector is first run against local pages that blank and flash; if it misses them, FAIL.
// Page input goes over CDP into sarko's own input path: no desktop input, nothing is submitted.
// Light only: the browser lays every page out with prefers-color-scheme light whatever its theme,
// and there is no CDP or environment switch for it.
// ponytail: frames are sampled every ~150 ms, so a one-vsync flash can slip through; a present-time
// hash in the engine would be the upgrade.
import { spawn, execFileSync } from 'node:child_process';
import { mkdirSync, existsSync, readFileSync, rmSync, openSync, closeSync, writeFileSync, statfsSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { connect, evaluate, sleep } from '../gate/cdp.mjs';
import { encodePng } from '../gate/pngdiff.mjs';

const argv = process.argv.slice(2);
const opt = (k, d) => { const i = argv.indexOf(k); return i >= 0 ? argv[i + 1] : d; };
if (!argv[0] || argv[0].startsWith('--')) { console.error('usage: scripts/gate.sh --live <browser.exe> [--sites a,b] [--work dir]'); process.exit(2); }
const exe = resolve(argv[0]);
if (!existsSync(exe)) { console.error(`no browser at ${exe}`); process.exit(2); }
const repo = resolve(import.meta.dirname, '../..');
const work = resolve(opt('--work', process.env.SARKO_LIVE_WORK || join(repo, 'target-agents/gate-runs', `live-${Date.now()}`)));
mkdirSync(work, { recursive: true });
const disk = statfsSync(work);
if (disk.bavail * disk.bsize < 2e9) { console.error(`live: under 2 GB free for ${work}; not running`); process.exit(2); }

// ready: must be visible; input: clicked, then `text` typed into it and read back (never submitted).
const SITES = {
  gemini: { url: 'https://gemini.google.com/app', ready: '[role="textbox"][contenteditable="true"], rich-textarea [contenteditable="true"], textarea', input: '[role="textbox"][contenteditable="true"], rich-textarea [contenteditable="true"], textarea' },
  instagram: { url: 'https://www.instagram.com/accounts/login/', ready: 'input[name="username"], input[name="email"]', input: 'input[name="username"], input[name="email"]' },
  youtube: { url: 'https://www.youtube.com/watch?v=aqz-KE-bpKQ', ready: 'ytd-watch-metadata #title h1', input: 'input[name="search_query"]', dwell: 30000, video: true },
  // The same page with a process per tab (Settings): its frames take another path to the window.
  'youtube-process': { url: 'https://www.youtube.com/watch?v=aqz-KE-bpKQ', ready: 'ytd-watch-metadata #title h1', input: 'input[name="search_query"]', dwell: 30000, video: true, env: { SARKO_PROCESS: '1' } },
  maps: { url:'https://maps.google.com/', ready: '#searchboxinput, input[name="q"]', input: '#searchboxinput, input[name="q"]' },
  gnar: { url: 'https://wheeler.build/gnar', ready: 'canvas', dwell: 20000 },
  'gnar-process': { url: 'https://wheeler.build/gnar', ready: 'canvas', dwell: 20000, env: { SARKO_PROCESS: '1' } },
};
// Local pages: the run is only trusted if `good` and `swap` pass and the others fail as named.
const page = (body, script = '') => 'data:text/html,' + encodeURIComponent(`<body style="margin:0;font:32px sans-serif"><div id=c><h1 id=ok>smoke fixture</h1><input id=i style="font-size:32px">${'<p>some words on the page</p>'.repeat(8)}</div>${body}<script>${script}</script>`);
const toggle = js => `let on=false;setTimeout(()=>setInterval(()=>{on=!on;${js}},700),2000)`;
const FIXTURES = {
  good: { url: page('<div id=b style="position:fixed;left:0;bottom:20px;width:40px;height:40px;background:green"></div>', 'let x=0;setInterval(()=>{b.style.left=(x=(x+7)%600)+"px"},30)'), ready: '#ok', input: '#i', dwell: 5000 },
  // Splash, a blank moment, then other content: an ordinary load, which must pass.
  swap: { url: page('', 'c.hidden=true;document.body.insertAdjacentHTML("afterbegin","<h2 id=s style=text-align:center;margin-top:300px>splash</h2>");setTimeout(()=>{s.remove();setTimeout(()=>c.hidden=false,500)},2500)'), ready: '#ok', dwell: 3000 },
  blank: { url: page('', 'c.style.opacity=0'), ready: '#ok', dwell: 1000, expect: /blank page/ },
  flash: { url: page('', toggle('c.style.visibility=on?"hidden":"visible"')), ready: '#ok', dwell: 6000, expect: /flash: page went blank/ },
  flicker: { url: page('<div id=f style="position:fixed;left:0;right:0;top:0;height:70%;background:#c00;display:none"></div>', toggle('f.style.display=on?"block":"none"')), ready: '#ok', dwell: 6000, expect: /flash: page changed and changed back/ },
};

const TW = 128, TH = 80;
// Share of pixels that differ by more than `by` in some channel; b is a frame or one colour.
const differ = (a, b, by) => {
  let n = 0;
  const step = b.length === 3 ? 0 : 3;
  for (let i = 0; i < a.length; i += 3) {
    const j = step ? i : 0;
    if (Math.max(Math.abs(a[i] - b[j]), Math.abs(a[i + 1] - b[j + 1]), Math.abs(a[i + 2] - b[j + 2])) > by) n++;
  }
  return n * 3 / a.length;
};
// The most common colour of a frame (as a subarray): what an empty page is filled with.
const background = f => {
  const count = new Map();
  for (let i = 0; i < f.length; i += 3) { const k = (f[i] >> 3) << 10 | (f[i + 1] >> 3) << 5 | f[i + 2] >> 3; count.set(k, (count.get(k) || [0, i])); count.get(k)[0]++; }
  const [, at] = [...count.values()].sort((x, y) => y[0] - x[0])[0];
  return f.subarray(at, at + 3);
};
const isBlank = f => differ(f, background(f), 8) < 0.003;
// Share of what was drawn in `a` (pixels off its background) that `b` shows again.
const kept = (a, b) => {
  const bg = background(a);
  let ink = 0, same = 0;
  for (let i = 0; i < a.length; i += 3) {
    if (differ(a.subarray(i, i + 3), bg, 8)) { ink++; if (!differ(a.subarray(i, i + 3), b.subarray(i, i + 3), 24)) same++; }
  }
  return ink ? same / ink : 0;
};
// Flashing: what was drawn goes away (blank page) and comes back, or most of the page changes for
// up to 8 frames (about 1 s) and returns to what it was. A blank between two different screens
// (splash -> blank -> form) is a load, not a flash. Returns [reason, [frame indices]] or null.
function flashes(frames) {
  const blank = frames.map(isBlank);
  for (let i = 1; i < frames.length - 1; i++) {
    if (!blank[i] || blank[i - 1]) continue;
    const back = blank.indexOf(false, i);
    // What returns may still be fading in: look a few frames past the first drawn one.
    if (back > 0 && frames.slice(back, back + 8).some(f => kept(frames[i - 1], f) > 0.6)) return ['flash: page went blank and came back', [i - 1, i, back]];
  }
  for (let i = 1; i < frames.length - 1; i++) {
    for (let j = i; j < Math.min(i + 8, frames.length - 1) && differ(frames[i - 1], frames[j], 24) > 0.25; j++) {
      if (differ(frames[i - 1], frames[j + 1], 24) < 0.05) return ['flash: page changed and changed back', [i - 1, i, j + 1]];
    }
  }
  return null;
}

// The window reader (PrintWindow of our PID only).
const py = spawn('python', ['-I', join(repo, 'scripts/stress/winshot.py')], { stdio: ['pipe', 'pipe', 'inherit'] });
const waiting = [];
createInterface({ input: py.stdout }).on('line', l => waiting.shift()?.(JSON.parse(l)));
py.on('exit', () => { while (waiting.length) waiting.shift()({ error: 'winshot.py exited' }); });
const win = q => new Promise(done => { waiting.push(done); py.stdin.write(JSON.stringify(q) + '\n'); });

const kill = p => { if (p.exitCode === null) try { execFileSync('taskkill', ['/PID', String(p.pid), '/T', '/F'], { stdio: 'ignore' }); } catch {} };
const visible = sel => `(() => { for (const e of document.querySelectorAll(${JSON.stringify(sel)})) { const r = e.getBoundingClientRect(); if (r.width > 1 && r.height > 1) return true; } return false; })()`;
const MUTE = `(() => { const mute = v => { v.muted = true; v.volume = 0; }; const play = HTMLMediaElement.prototype.play;
  HTMLMediaElement.prototype.play = function () { mute(this); return play.call(this); };
  addEventListener('play', e => mute(e.target), true); setInterval(() => document.querySelectorAll('video, audio').forEach(mute), 100); })()`;
const CAPTCHA = `location.pathname.startsWith('/sorry') || !!document.querySelector('iframe[src*="recaptcha/api2/anchor"], iframe[src*="challenges.cloudflare.com"], #captcha-form') ? location.href : ''`;
const VIDEO = `(() => { const v = document.querySelector('video'); const e = document.querySelector('.ytp-error-content-wrap, yt-playability-error-supported-renderers');
  return v ? 'video at ' + v.currentTime.toFixed(0) + 's' + (v.muted ? ' muted' : ' NOT MUTED') + (v.paused ? ' paused' : '') + (e && e.getBoundingClientRect().height ? ', player says: ' + e.textContent.trim().replace(/\\s+/g, ' ').slice(0, 90) : '') : 'no video element'; })()`;

async function clickAndType(c, s, sel, text) {
  const p = await evaluate(c, s, `(() => { const e = [...document.querySelectorAll(${JSON.stringify(sel)})].find(e => e.getBoundingClientRect().width > 1);
    if (!e) return null; window.__smoke = e; const r = e.getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; })()`);
  if (!p) return `missing input ${sel}`;
  const [x, y] = p;
  for (const type of ['mouseMoved', 'mousePressed', 'mouseReleased']) await c.send('Input.dispatchMouseEvent', { type, x, y, button: type === 'mouseMoved' ? 'none' : 'left', clickCount: 1 }, s);
  await sleep(700);
  // Focus is followed through shadow roots; a site may swap the element for another on focus.
  const focused = `(() => { let a = document.activeElement; while (a?.shadowRoot?.activeElement) a = a.shadowRoot.activeElement; return a; })()`;
  if (!await evaluate(c, s, `(() => { const a = ${focused}; return !!a && a !== document.body && (window.__smoke.contains(a) || a.matches(${JSON.stringify(sel)})); })()`)) return 'click did not focus the input';
  for (const ch of text) {
    await c.send('Input.dispatchKeyEvent', { type: 'keyDown', key: ch, text: ch }, s);
    await c.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ch }, s);
  }
  await sleep(700);
  const got = await evaluate(c, s, `(() => { const a = ${focused}; return a.value ?? a.textContent; })()`);
  return got?.includes(text) ? null : `typing: the input holds ${JSON.stringify(String(got).slice(0, 40))}, typed ${JSON.stringify(text)}`;
}

async function run(name, site) {
  const dir = join(work, name), data = join(dir, 'data');
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(join(data, 'tmp'), { recursive: true });
  const env = {
    ...process.env, SARKO_DATA: data, TMP: join(data, 'tmp'), TEMP: join(data, 'tmp'),
    // A release exe run from anywhere else installs itself over the user's copy.
    SARKO_PORTABLE: '1', SARKO_TELEMETRY: '0', SARKO_UPDATE: '0', SARKO_SCALE: '1.25', SARKO_WINDOW_POS: '-20000,-20000',
  };
  delete env.SARKO_JS;
  delete env.SARKO_RENDER;
  delete env.SARKO_PROCESS; // each site says its mode
  Object.assign(env, site.env);
  const logFile = join(dir, 'browser.log');
  const fd = openSync(logFile, 'w');
  const proc = spawn(exe, ['--remote-debugging-port=0', '--fresh'], { cwd: dir, env, stdio: ['ignore', fd, fd], windowsHide: true });
  closeSync(fd);
  proc.on('error', () => {});
  const fails = [], notes = [], frames = [];
  let c, sampling = false, sampler, content, blocked;
  const grab = async png => {
    const r = await win({ op: 'shot', pid: proc.pid, thumb: [TW, TH], content, png });
    if (r.thumb) frames.push(Buffer.from(r.thumb, 'base64'));
    return r;
  };
  try {
    let port;
    for (let t = 0; t < 60000 && !port && proc.exitCode === null; t += 100) {
      const f = join(data, 'DevToolsActivePort');
      if (existsSync(f)) port = +readFileSync(f, 'utf8').split('\n')[0].trim() || undefined;
      await sleep(100);
    }
    if (!port) throw new Error('hang: DevTools did not come up');
    c = await connect(port);
    let s;
    for (let k = 0; k < 50 && !s; k++) {
      const t = (await c.send('Target.getTargets')).targetInfos.find(t => t.type === 'page');
      if (t) s = (await c.send('Target.attachToTarget', { targetId: t.targetId, flatten: true })).sessionId;
      else await sleep(100);
    }
    await c.send('Page.enable', {}, s);
    await c.send('Runtime.enable', {}, s);
    if (site.video) await c.send('Page.addScriptToEvaluateOnNewDocument', { source: MUTE }, s);
    // The page area without the scrollbar (right) and the chrome's separator line (top): either
    // alone would keep an empty page from reading as blank.
    // Leave the start page first: start page -> white -> site is a navigation, not a flash.
    await c.send('Page.navigate', { url: 'about:blank' }, s);
    await sleep(1000);
    content = await evaluate(c, s, '[Math.round(innerWidth * devicePixelRatio) - 24, Math.round(innerHeight * devicePixelRatio) - 4]');
    sampling = true;
    sampler = (async () => { while (sampling && proc.exitCode === null) { await grab(); await sleep(100); } })();
    const t0 = Date.now();
    await c.send('Page.navigate', { url: site.url }, s, 30000);
    let ready = false;
    while (!ready && Date.now() - t0 < 60000) {
      await sleep(500);
      // An evaluate can fail while the document is being replaced; a timeout is a hang.
      ready = await evaluate(c, s, visible(site.ready)).catch(e => { if (/timeout|closed/i.test(e.message)) throw e; return false; });
    }
    blocked = await evaluate(c, s, CAPTCHA);
    if (!blocked) {
      if (!ready) fails.push(`missing selector ${site.ready} after 60 s`);
      else notes.push(`ready ${((Date.now() - t0) / 1000).toFixed(1)} s`);
      await sleep(3000);
      if (ready && site.input) { const e = await clickAndType(c, s, site.input, 'smoke test'); if (e) fails.push(e); }
      await sleep(site.dwell ?? 4000);
      if (site.video) notes.push(await evaluate(c, s, VIDEO));
    }
    await evaluate(c, s, '1'); // still answering
  } catch (e) {
    fails.push(/timeout/i.test(e.message) ? `hang: ${e.message}` : e.message);
  }
  sampling = false;
  await sampler;
  if (proc.exitCode === null) {
    const box = await win({ op: 'dialog', pid: proc.pid });
    if (box.text) fails.push(`error dialog: ${box.text.slice(0, 200)}`);
    await grab(join(dir, 'last.png'));
    if (!frames.length) fails.push('no window to read frames from');
  } else fails.unshift(`crash: exited with code ${proc.exitCode}`);
  c?.close();
  kill(proc);
  const crashLog = join(data, 'crash.log');
  if (existsSync(crashLog)) fails.unshift(`crash.log: ${readFileSync(crashLog, 'utf8').trim().split('\n')[0]}`);
  const panic = readFileSync(logFile, 'utf8').match(/^.*(panicked at|\bpanic:).*$/m);
  if (panic) fails.push(`panic: ${panic[0].slice(0, 200)}`);
  if (frames.length && !blocked) {
    if (isBlank(frames.at(-1))) fails.push('blank page');
    const f = flashes(frames);
    if (f) {
      fails.push(`${f[0]} (frames ${f[1].join(', ')} of ${frames.length})`);
      f[1].forEach((i, k) => {
        const px = Buffer.alloc(TW * TH * 4, 255);
        for (let p = 0; p < TW * TH; p++) frames[i].copy(px, p * 4, p * 3, p * 3 + 3);
        writeFileSync(join(dir, `flash-${k}.png`), encodePng({ w: TW, h: TH, px }));
      });
    }
  }
  // Profiles hold caches (tens of MB a site): kept only after a crash, for the post-mortem.
  if (!fails.some(f => /crash|panic/.test(f))) { await sleep(300); try { rmSync(data, { recursive: true, force: true, maxRetries: 5, retryDelay: 300 }); } catch {} }
  notes.push(`${frames.length} frames`);
  return { name, verdict: fails.length ? 'FAIL' : blocked ? 'BLOCKED' : 'PASS', fails, notes: blocked ? [`captcha at ${blocked.slice(0, 100)}`, ...notes] : notes, dir };
}

const t0 = Date.now();
const results = [];
let ok = true;
for (const [name, fx] of Object.entries(FIXTURES)) {
  const r = await run(name, fx);
  const good = fx.expect ? r.fails.some(f => fx.expect.test(f)) : r.verdict === 'PASS';
  ok &&= good;
  console.log(`fixture ${name.padEnd(8)} ${good ? 'PASS' : 'FAIL'}  ${fx.expect ? 'detected: ' : ''}${r.fails.join('; ') || r.notes.join(', ')}`);
}
if (!ok) console.log('live: the detector does not behave on the local fixtures; sites not run');
else {
  const names = opt('--sites', Object.keys(SITES).join(',')).split(',');
  for (const name of names) {
    if (!SITES[name]) { console.error(`unknown site ${name}`); ok = false; continue; }
    const r = await run(name, SITES[name]);
    results.push(r);
    ok &&= r.verdict !== 'FAIL';
    console.log(`${name.padEnd(10)} ${r.verdict.padEnd(7)} ${r.notes.join(', ')}${r.fails.map(f => `\n    ${f}`).join('')}`);
  }
}
py.stdin.end();
writeFileSync(join(work, 'live.json'), JSON.stringify(results, null, 1));
console.log(`live: ${ok ? 'PASS' : 'FAIL'} (${((Date.now() - t0) / 60000).toFixed(1)} min) -> ${work}`);
process.exitCode = ok ? 0 : 1;
