// Scroll one inner scroller of an archived site hard, like a user flicking a list, and report
// whether it moved, how many frames were presented, memory, and whether the browser survived.
//   node scripts/gate/scroll-probe.mjs <browser.exe> <site> [css selector] [seconds] [wheel|js]
// wheel: CDP scroll gestures at the scroller's centre (input path); js: scrollTop stepped every
// frame from the page (rendering path only).
// Default selector: the visible overflow:auto/scroll element with the most to scroll.
// Real windowed GPU path, window parked off-screen; input only over CDP (no OS input).
import { join } from 'node:path';
import { mkdirSync, rmSync, readFileSync, existsSync } from 'node:fs';
import { launchSarko, kill } from './browsers.mjs';
import { evaluate, sleep } from './cdp.mjs';
import { startProxy, ARCHIVES } from './replay.mjs';

const [exe, siteName, selector = '', secs = '20', mode = 'wheel'] = process.argv.slice(2);
if (!exe || !siteName) { console.error('usage: scroll-probe.mjs <browser.exe> <site> [selector] [seconds]'); process.exit(2); }
const index = JSON.parse(readFileSync(join(ARCHIVES, siteName, 'index.json'), 'utf8'));
const url = (index.url || Object.keys(index.entries)[0]).replace(/^[A-Z]+ /, '');
const dir = join('E:/Software/sarko/target-agents/gate-runs', `probe-${siteName}`);
rmSync(dir, { recursive: true, force: true });
mkdirSync(dir, { recursive: true });

const FIND = `(() => {
  const sel = ${JSON.stringify(selector)};
  let best = null, bestRange = 0;
  for (const e of sel ? document.querySelectorAll(sel) : document.querySelectorAll('*')) {
    const o = getComputedStyle(e).overflowY;
    if (!sel && o !== 'auto' && o !== 'scroll') continue;
    const range = e.scrollHeight - e.clientHeight, r = e.getBoundingClientRect();
    if (range > bestRange && r.width > 50 && r.height > 50) { best = e; bestRange = range; }
  }
  if (!best) return null;
  window.__probe = best;
  const r = best.getBoundingClientRect();
  return { range: bestRange, x: r.left + r.width / 2, y: r.top + Math.min(r.height, innerHeight - r.top) / 2, tag: best.tagName, cls: String(best.className).slice(0, 60) };
})()`;

const p = await startProxy(siteName, { mode: 'replay' });
const b = await launchSarko({ exe, cwd: process.cwd(), data: join(dir, 'data'), proxyPort: p.port, logFile: join(dir, 'browser.log') });
const { cdp } = b;
const out = { site: siteName, url, mode };
try {
  const { targetInfos } = await cdp.send('Target.getTargets');
  const t = targetInfos.find(t => t.type === 'page');
  const { sessionId: s } = await cdp.send('Target.attachToTarget', { targetId: t.targetId, flatten: true });
  await cdp.send('Page.enable', {}, s);
  const loaded = cdp.once('Page.loadEventFired', s, 30000);
  await cdp.send('Page.navigate', { url }, s);
  await loaded;
  await sleep(3000);
  out.target = await evaluate(cdp, s, FIND);
  out.dom_nodes = await evaluate(cdp, s, 'document.getElementsByTagName("*").length');
  if (!out.target) throw new Error('no scroller found');
  const { x, y } = out.target;
  // Wheel diagnostics: events seen, their targets, whether the page cancelled them, and what
  // sits at the gesture point.
  await evaluate(cdp, s, `(() => { const w = window.__wheel = { n: 0, prevented: 0, targets: {} };
    addEventListener('wheel', e => { w.n++; const t = e.target; const k = t.tagName + '.' + String(t.className).slice(0, 30); w.targets[k] = (w.targets[k] || 0) + 1; }, { capture: true, passive: true });
    addEventListener('wheel', e => { if (e.defaultPrevented) w.prevented++; }, { passive: true });
    const h = document.elementFromPoint(${x}, ${y}); w.hit = h ? h.tagName + '.' + String(h.className).slice(0, 40) : null;
    w.hitInGrid = !!(h && window.__probe.contains(h));
    w.types = {};
    for (const t of ['scroll', 'scrollend', 'wheel', 'pointermove', 'pointerover', 'pointerout', 'pointerenter', 'pointerleave', 'mousemove', 'mouseover', 'mouseout', 'mouseenter', 'mouseleave', 'focus', 'blur', 'resize'])
      addEventListener(t, () => { const c = w.types[t] = (w.types[t] || 0) + 1; if (c === 1 || c % 50 === 0) console.log('probe-event ' + t + ' ' + c + ' t=' + Math.round(performance.now())); }, { capture: true, passive: true });
    return 1; })()`);
  const t0 = (await cdp.send('Sarko.getFrameLog', { sinceUs: Number.MAX_SAFE_INTEGER }, s)).now;
  const deadline = Date.now() + Number(secs) * 1000;
  let dir = 1, flicks = 0, maxTop = 0;
  if (mode === 'dispatch') {
    const T = (code) => evaluate(cdp, s, `(() => { const t = performance.now(); ${code}; return Math.round((performance.now() - t) * 1000) / 1000; })()`, 60000).catch(e => e.message);
    out.signal_removes = await evaluate(cdp, s, `(() => { let n = 0; const c = new AbortController(); addEventListener('x-probe', () => n++, { capture: true, signal: c.signal }); c.abort(); dispatchEvent(new Event('x-probe')); return n === 0; })()`);
    out.t_idle = await T('0');
    out.t_new_event_x100 = await T("for (let i = 0; i < 100; i++) new Event('x-none')");
    out.t_dispatch_none_x10 = await T("for (let i = 0; i < 10; i++) window.dispatchEvent(new Event('x-none'))");
    out.t_window_miss_x100 = await T("for (let i = 0; i < 100; i++) window['onx-none']");
    out.t_obj_miss_x100 = await T("const o = {}; for (let i = 0; i < 100; i++) o['onx-none']");
    out.t_window_hit_x100 = await T("for (let i = 0; i < 100; i++) window['onscroll']");
    out.t_body_attr_x100 = await T("for (let i = 0; i < 100; i++) document.body.getAttribute('onscroll')");
    out.t_div_dispatch_x10 = await T("const d = document.createElement('div'); for (let i = 0; i < 10; i++) d.dispatchEvent(new Event('x-none'))");
    out.t_et_dispatch_x10 = await T("const d = new EventTarget(); for (let i = 0; i < 10; i++) d.dispatchEvent(new Event('x-none'))");
  }
  if (mode === 'inspect') {
    // Scroll-relevant styles under the gesture point, shadow trees included.
    out.inspect = await evaluate(cdp, s, `(() => { const res = []; const walk = (root, depth) => { for (const e of root.querySelectorAll('*')) { const cs = getComputedStyle(e); const ob = cs.overscrollBehaviorY || cs.overscrollBehavior; const oy = cs.overflowY; if ((ob && ob !== 'auto') || oy === 'auto' || oy === 'scroll' || e.tagName === 'IFRAME') res.push(depth + ' ' + e.tagName + '.' + String(e.className).slice(0, 30) + ' oy=' + oy + ' ob=' + ob + ' sh=' + e.scrollHeight + ' ch=' + e.clientHeight); if (e.shadowRoot) walk(e.shadowRoot, depth + 1); } }; const ie = document.querySelector('interactive-example'); if (ie) { res.push('host oy=' + getComputedStyle(ie).overflowY); if (ie.shadowRoot) walk(ie.shadowRoot, 1); } return res.slice(0, 40); })()`);
  }
  if (mode === 'js') {
    // 600 px per frame down to the end and back, for the whole run.
    await evaluate(cdp, s, `(() => { let d = 600; const e = window.__probe; window.__probeMax = 0; const f = () => { e.scrollTop += d; window.__probeMax = Math.max(window.__probeMax, e.scrollTop); if (e.scrollTop + e.clientHeight >= e.scrollHeight - 1) d = -600; else if (e.scrollTop <= 0) d = 600; requestAnimationFrame(f); }; requestAnimationFrame(f); return 1; })()`);
    while (Date.now() < deadline && b.proc.exitCode === null) await sleep(500);
    if (b.proc.exitCode === null) maxTop = await evaluate(cdp, s, 'window.__probeMax', 10000);
  }
  while (mode === 'wheel' && Date.now() < deadline && b.proc.exitCode === null) {
    // A flick: 1500 px at 6000 px/s, alternating direction every 4 flicks (down, then back up).
    await cdp.send('Input.synthesizeScrollGesture', { x, y, xDistance: 0, yDistance: -1500 * dir, speed: 6000, gestureSourceType: 'mouse' }, s, 30000);
    flicks++;
    if (flicks % 4 === 0) dir = -dir;
    maxTop = Math.max(maxTop, await evaluate(cdp, s, 'window.__probe.scrollTop', 10000));
  }
  if (b.proc.exitCode !== null) throw new Error(`browser exited ${b.proc.exitCode} during the scroll`);
  out.wheel = await evaluate(cdp, s, 'window.__wheel', 10000);
  const fl = await cdp.send('Sarko.getFrameLog', { sinceUs: t0 }, s);
  const iv = fl.presents.slice(1).map((v, i) => (v - fl.presents[i]) / 1000).sort((a, c) => a - c);
  Object.assign(out, {
    flicks, max_scroll_top: maxTop, frames: fl.presents.length,
    fps: +(fl.presents.length / ((fl.now - t0) / 1e6)).toFixed(1),
    p50_ms: iv.length ? +iv[Math.floor(iv.length / 2)].toFixed(1) : null,
    p95_ms: iv.length ? +iv[Math.floor(iv.length * 0.95)].toFixed(1) : null,
    private_mb: Math.round(fl.privateBytes / 1048576), ws_mb: Math.round(fl.workingSet / 1048576),
  });
} catch (e) {
  out.error = e.message;
} finally {
  out.exit = b.proc.exitCode;
  const crash = join(dir, 'data', 'crash.log');
  if (existsSync(crash)) out.crash = readFileSync(crash, 'utf8').slice(0, 600);
  kill(b.proc);
  await p.close();
}
console.log(JSON.stringify(out, null, 1));
