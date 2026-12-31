// Quality gates driver (tasks/quality-gates.md): what the user sees, on the path the user runs,
// on the sites the user uses. Sites come from spikes/blitz-arena/tests/sites/sites.txt and are
// replayed offline from their archives (scripts/gate/replay.mjs).
//
//   node scripts/gate/run.mjs --exe <browser.exe> [--suite gate|nightly] [--sites a,b]
//        [--out results.json] [--compare old.json] [--low-power] [--no-revive]
//   node scripts/gate/run.mjs --record [--sites a,b]     record archives (Edge, then sarko) and
//                                                        the Edge references from the replay
//   node scripts/gate/run.mjs --edge-refs [--sites a,b]  redo only the Edge references
//   (--record --edge-only: Edge's recording pass alone, no sarko build needed)
//   node scripts/gate/run.mjs --load N [--sites a,b]    load times only, both cold, N runs each
//
// Per site (sarko, windowed GPU path, scale 1.25, fresh profile): load (first paint, load
// event), memory after load, 6 s idle (nightly 10 s; CPU; present intervals over the first half = idle
// animation), screenshot vs Edge's (perceptual, per region), scripted wheel scroll down and
// up (present intervals), long tasks, JS errors, killed scripts, memory after 60 s (nightly),
// 3 hibernate/revive cycles (nightly 5) (memory growth), then a cross-process revive (close, relaunch,
// session restore: pixels vs before, JS still runs). Crash = the process died; hang = a CDP
// command got no answer in 15 s.

import { readFileSync, writeFileSync, existsSync, mkdirSync, rmSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { execFileSync } from 'node:child_process';
import { evaluate, sleep } from './cdp.mjs';
import { startProxy, ARCHIVES, blocked } from './replay.mjs';
import dns from 'node:dns';
import { createHash } from 'node:crypto';
import { launchSarko, launchEdge, kill, treeStats, SCALE } from './browsers.mjs';
import { decodePng, encodePng, diff } from './pngdiff.mjs';

const repo = resolve(import.meta.dirname, '../..');
const argv = process.argv.slice(2);
const opt = (k, d) => { const i = argv.indexOf(k); return i >= 0 ? argv[i + 1] : d; };
const has = k => argv.includes(k);

// Budgets (tasks/quality-gates.md section 1). A frame is on time if its present interval is
// within VSYNC_SLACK x 16.7 ms (presents are vsync-paced; the slack absorbs vsync jitter).
export const BUDGET = {
  frame_ms: 16.7, vsync_slack: 1.2, late_pct: 2, low_power_p95_ms: 33,
  idle_cpu_vs_edge: 1.2, idle_cpu_floor_ms_per_s: 20, // below the floor, the Edge ratio is noise
  private_vs_ws: 3, cycle_growth_pct: 5,
  compare_slower_pct: 20, compare_floor_ms: 250, compare_visual_drop: 2, revive_score: 99,
  compare_late_points: 5, compare_mem_pct: 10, compare_mem_floor_mb: 30,
};
const ON_TIME = BUDGET.frame_ms * BUDGET.vsync_slack;

const SUITE = opt('--suite', 'gate');
// Per merge the suite must finish in minutes: shorter load cap, idle window and cycle count
// than nightly (rates and growth are per second / first-vs-last, so both stay comparable).
const T = SUITE === 'gate' ? { load: 15000, idle: 3000, cycles: 3 } : { load: 30000, idle: 5000, cycles: 5 };
const SITES_FILE = join(repo, 'spikes/blitz-arena/tests/sites/sites.txt');
const sites = readFileSync(SITES_FILE, 'utf8').split(/\r?\n/).filter(l => l.trim() && !l.startsWith('#'))
  .map(l => l.trim().split(/\s+/)).map(([name, url, tier = 'gate']) => ({ name, url, tier }))
  .filter(s => SUITE === 'nightly' || s.tier === 'gate')
  .filter(s => !opt('--sites') || opt('--sites').split(',').includes(s.name));

const stamp = new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19);
const work = resolve(opt('--work', join('E:/Software/sarko/target-agents/gate-runs', stamp)));
mkdirSync(work, { recursive: true });
const exe = resolve(opt('--exe', process.env.SARKO_GATE_EXE || 'E:/Software/sarko/target/release/browser.exe'));
const log = (...a) => process.stderr.write(a.join(' ') + '\n');
const r1 = x => (x == null || !isFinite(x) ? null : Math.round(x * 10) / 10);

const pct = (a, q) => { if (!a.length) return null; const s = [...a].sort((x, y) => x - y); return s[Math.min(s.length - 1, Math.floor(s.length * q))]; };

// Present intervals (ms) between `from` and `to` (us).
function frames(presents, from, to) {
  const p = presents.filter(t => t >= from && t <= to);
  const iv = p.slice(1).map((t, i) => (t - p[i]) / 1000);
  const secs = (to - from) / 1e6;
  return {
    frames: p.length, fps: r1(p.length / secs), p50_ms: r1(pct(iv, 0.5)), p95_ms: r1(pct(iv, 0.95)), max_ms: r1(iv.length ? Math.max(...iv) : null),
    late_pct: iv.length ? r1(iv.filter(x => x > ON_TIME).length * 100 / iv.length) : null,
  };
}

// Memory and CPU of the browser and its tab processes (the frame log knows the window process only).
const mem = st => ({ private_mb: r1(st.private_mb), ws_mb: r1(st.ws_mb), private_ws_mb: r1(st.private_ws_mb) });
const FCP = `performance.getEntriesByName('first-contentful-paint')[0]?.startTime ?? null`;
const frameLog = (cdp, s, since = 0) => cdp.send('Sarko.getFrameLog', { sinceUs: since }, s);

// The page's main scroller and how far it can scroll (px, capped): the document, or the visible
// overflow:auto/scroll element with the most to scroll (inner panes such as icon.kitchen's icon
// grid; the element under the viewport centre missed those). x/y: the middle of its visible box.
const SCROLL_RANGE = `(() => {
  const doc = Math.max(0, (document.scrollingElement || document.documentElement).scrollHeight - innerHeight);
  let best = { range: doc, x: innerWidth / 2, y: innerHeight / 2 };
  for (const e of document.querySelectorAll('*')) {
    const o = getComputedStyle(e).overflowY;
    if (o !== 'auto' && o !== 'scroll') continue;
    const range = e.scrollHeight - e.clientHeight;
    if (range <= best.range) continue;
    const r = e.getBoundingClientRect();
    const l = Math.max(r.left, 0), t = Math.max(r.top, 0), rr = Math.min(r.right, innerWidth), b = Math.min(r.bottom, innerHeight);
    if (rr - l < 50 || b - t < 50) continue;
    best = { range, x: (l + rr) / 2, y: (t + b) / 2 };
  }
  best.range = Math.min(best.range, 3000);
  return best;
})()`;

async function attachFirstPage(cdp) {
  for (let k = 0; k < 50; k++) {
    const { targetInfos } = await cdp.send('Target.getTargets');
    const t = targetInfos.find(t => t.type === 'page');
    if (t) {
      const { sessionId } = await cdp.send('Target.attachToTarget', { targetId: t.targetId, flatten: true });
      return { s: sessionId, targetId: t.targetId };
    }
    await sleep(100);
  }
  throw new Error('no page target');
}

async function navigate(cdp, s, url, capMs = 30000) {
  const loaded = cdp.once('Page.loadEventFired', s, capMs);
  const t0 = Date.now();
  await cdp.send('Page.navigate', { url }, s);
  const ok = await loaded;
  return { loaded: !!ok, load_ms: ok ? Date.now() - t0 : null };
}

// Device-pixel rectangles of media whose pixels depend on decode and timing (pngdiff mask).
const MEDIA_RECTS = `[...document.querySelectorAll('video, canvas, iframe, embed, object')].map(e => e.getBoundingClientRect())
  .filter(r => r.width > 0 && r.height > 0).map(r => [r.x, r.y, r.width, r.height].map(v => Math.round(v * ${SCALE})))`;

// Elements with a CSS animation (a pulsing dot): two screenshots catch different moments. Padded
// for what one draws outside its box. Computed style, since sarko's getAnimations() does not
// list CSS animations.
const ANIMATED_RECTS = `[...document.querySelectorAll('body *')]
  .filter(e => [null, '::before', '::after'].some(p => (getComputedStyle(e, p).animationName || 'none') !== 'none'))
  .map(e => e.getBoundingClientRect())
  .map(r => [r.x - 24, r.y - 24, r.width + 48, r.height + 48].map(v => Math.round(v * ${SCALE})))`;

async function screenshot(cdp, s, file) {
  const { data } = await cdp.send('Page.captureScreenshot', { format: 'png' }, s, 30000);
  const buf = Buffer.from(data, 'base64');
  writeFileSync(file, buf);
  return decodePng(buf);
}

async function scrollTest(cdp, s, sarko) {
  const { range, x, y } = await evaluate(cdp, s, SCROLL_RANGE);
  if (!(range > 200)) return { range, skipped: 'not scrollable' };
  const g = d => cdp.send('Input.synthesizeScrollGesture', { x, y, xDistance: 0, yDistance: d, speed: 2400, gestureSourceType: 'mouse' }, s, 30000);
  const t0 = sarko ? (await frameLog(cdp, s, Number.MAX_SAFE_INTEGER)).now : 0;
  await g(-range);
  await g(range);
  if (!sarko) return { range };
  const fl = await frameLog(cdp, s, t0);
  return { range, ...frames(fl.presents, t0, fl.now) };
}

// ---- sarko, one site
async function runSarko(site, { proxyPort, lowPower = false, revive = true, long = false }) {
  const dir = join(work, site.name + (lowPower ? '-lowpower' : ''));
  mkdirSync(dir, { recursive: true });
  const data = join(dir, 'data');
  const logFile = join(dir, 'browser.log');
  const v = { name: site.name, url: site.url, profile: lowPower ? 'low-power' : 'default' };
  const errors = [];
  let b;
  const hangs = [];
  const guard = async (what, f) => {
    try { return await f(); } catch (e) {
      const msg = `${what}: ${e.message}`;
      if (/timeout/i.test(e.message)) hangs.push(msg);
      if (b && b.proc.exitCode !== null) v.crash = `${what}: process exited ${b.proc.exitCode}`;
      throw new Error(msg);
    }
  };
  try {
    // One retry: a start right after another process died sometimes fails DLL init
    // (0xC0000142); counted in launch_retries so it stays visible.
    const launch = fresh => launchSarko({ exe, cwd: repo, data, proxyPort, lowPower, fresh, logFile }).catch(async e => {
      v.launch_retries = [...(v.launch_retries || []), e.message.slice(0, 120)];
      await sleep(3000);
      return launchSarko({ exe, cwd: repo, data, proxyPort, lowPower, fresh, logFile });
    });
    b = await guard('launch', () => launch(true));
    const { cdp } = b;
    const { s, targetId } = await guard('attach', () => attachFirstPage(cdp));
    cdp.on('Runtime.exceptionThrown', p => errors.push(p.exceptionDetails?.text?.slice(0, 160)), s);
    cdp.on('Runtime.consoleAPICalled', p => { if (p.type === 'error' && /script terminated/.test(p.args?.[0]?.value || '')) errors.push(p.args[0].value); }, s);
    await guard('enable', async () => { await cdp.send('Runtime.enable', {}, s); await cdp.send('Page.enable', {}, s); });
    const start = (await frameLog(cdp, s, Number.MAX_SAFE_INTEGER)).now;
    const nav = await guard('load', () => navigate(cdp, s, site.url, T.load));
    Object.assign(v, nav);
    await sleep(2000);
    let fl = await guard('frame log', () => frameLog(cdp, s, start));
    v.renderer = fl.renderer;
    v.scale = fl.scale;
    v.fcp_ms = r1(await guard('first paint', () => evaluate(cdp, s, FCP)));
    v.viewport = await guard('viewport', () => evaluate(cdp, s, '[innerWidth, innerHeight]'));
    const st0 = treeStats(b.proc.pid);
    v.mem_load = mem(st0);
    // Idle without input (2 x T.idle): CPU over all of it; presents over the first half.
    const idle0 = fl;
    await sleep(T.idle);
    const mid = await frameLog(cdp, s, idle0.now);
    v.idle_anim = frames(mid.presents, idle0.now, mid.now);
    v.idle_anim.animating = v.idle_anim.frames >= 30;
    await sleep(T.idle);
    const st1 = treeStats(b.proc.pid);
    v.idle_cpu_ms_per_s = r1((st1.cpu_ms - st0.cpu_ms) / ((st1.at - st0.at) / 1000));
    v.mem_idle = { ...mem(st1), processes: st1.processes };
    if (!lowPower) {
      const shot = await guard('screenshot', () => screenshot(cdp, s, join(dir, 'sarko.png')));
      const ref = join(ARCHIVES, site.name, 'edge.png');
      // The references were taken at viewport.json's size; another size is no comparison.
      if (JSON.stringify(v.viewport) !== JSON.stringify(viewport())) v.viewport_mismatch = viewport();
      else if (existsSync(ref)) {
        const mask = [...(await evaluate(cdp, s, MEDIA_RECTS).catch(() => [])), ...(edgeRef(site)?.mask || [])];
        const d = diff(shot, decodePng(readFileSync(ref)), { mask });
        writeFileSync(join(dir, 'vs-edge.png'), encodePng(d.diff));
        v.visual = { score: d.score, worst: d.worst, regions: d.regions, size: d.size };
      }
    }
    v.scroll = await guard('scroll', () => scrollTest(cdp, s, true));
    v.mem_scroll = mem(treeStats(b.proc.pid));
    if (long) {
      const wait = 60000 - (Date.now() - (start / 1000));
      if (wait > 0) await sleep(wait);
      v.mem_60s = mem(treeStats(b.proc.pid));
    }
    if (!lowPower) {
      // Hibernate/revive cycles in this process: memory after the first vs after the fifth.
      try {
        const cyc = [];
        // A tab with requests in flight refuses to hibernate: retry for up to 10 s.
        const hibernate = async () => {
          for (let k = 0; ; k++) {
            try { return await cdp.send('Sarko.hibernate', { targetId }, undefined, 30000); } catch (e) {
              if (!/still loading/.test(e.message) || k >= 20) throw e;
              await sleep(500);
            }
          }
        };
        for (let k = 0; k < T.cycles; k++) {
          const h = await guard('hibernate', hibernate);
          const w = await guard('revive', () => cdp.send('Sarko.revive', { targetId }, undefined, 30000));
          cyc.push({ hib_ms: r1(h.ms), revive_ms: r1(w.ms), snapshot_mb: r1(h.bytes / 1048576), ...mem(treeStats(b.proc.pid)) });
        }
        v.cycles = cyc;
        v.cycle_growth_pct = r1((cyc.at(-1).private_mb - cyc[0].private_mb) * 100 / cyc[0].private_mb);
        v.mem_cycles = { private_mb: cyc.at(-1).private_mb, ws_mb: cyc.at(-1).ws_mb };
      } catch (e) {
        if (b.proc.exitCode !== null) throw e;
        v.cycles_error = e.message; // e.g. a page that never stops loading: reported, run goes on
      }
    }
    fl = await frameLog(cdp, s, start);
    v.long_tasks = fl.longTasks.length;
    v.long_task_max_ms = fl.longTasks.length ? Math.max(...fl.longTasks.map(l => l[1])) : 0;
    v.scripts_killed = fl.scriptsKilled;
    if (revive && !lowPower) {
      // Cross-process revive: the page at the top, screenshot, close (session saved, tab
      // hibernated), relaunch on the same profile, screenshot of the restored tab.
      await guard('scroll to top', () => evaluate(cdp, s, 'scrollTo(0, 0), 1'));
      await sleep(500);
      const before = await guard('screenshot', () => screenshot(cdp, s, join(dir, 'before-close.png')));
      const mask = [...(await evaluate(cdp, s, MEDIA_RECTS).catch(() => [])), ...(await evaluate(cdp, s, ANIMATED_RECTS).catch(() => []))];
      await cdp.send('Browser.close').catch(() => {});
      const code = await Promise.race([b.exited, sleep(30000).then(() => 'hang')]);
      if (code === 'hang') { hangs.push('close: no exit in 30 s'); kill(b.proc); }
      // Saved as a snapshot (session.txt: `slot:stamp`, session.rs), or as a bare URL that the relaunch
      // reloads (the tab never got quiet enough to hibernate)? The active tab is revived at
      // start either way, so its live state after relaunch says nothing.
      // `@id.base`: a tab in its own process, whose snapshot is named in session-proc.txt (ipc/tabs.rs).
      const lines = f => (existsSync(join(data, f)) ? readFileSync(join(data, f), 'utf8').split('\n') : []);
      const sess = lines('session.txt');
      const active = +(sess[0]?.split('\t')[1] ?? 0);
      const saved = sess[1 + active]?.split('\t')[0] ?? '';
      const own = /^@(\d+)\./.exec(saved)?.[1];
      const snap = own ? lines('session-proc.txt').map(l => l.split('\t')).find(l => l[0] === own)?.[1] ?? '-' : saved;
      const restored = snap !== '-' && (own || /^\d+(:[0-9a-f]+)?$/.test(snap)) ? 'hibernated' : 'reloaded';
      b = await guard('relaunch', () => launch(false));
      const t = await guard('attach after relaunch', () => attachFirstPage(b.cdp));
      await b.cdp.send('Runtime.enable', {}, t.s);
      const after = await guard('screenshot after revive', () => screenshot(b.cdp, t.s, join(dir, 'after-revive.png')));
      const d = diff(before, after, { scale: 1, threshold: 0.05, mask });
      const js = await guard('js after revive', () => evaluate(b.cdp, t.s, '(() => { let n = 0; for (let i = 0; i < 1000; i++) n += i; return n; })()'));
      v.revive = { restored, identical: d.identical, score: d.score, worst: d.worst, js: js === 499500 };
      writeFileSync(join(dir, 'revive-diff.png'), encodePng(d.diff));
    }
    await b.cdp.send('Browser.close').catch(() => {});
    const code = await Promise.race([b.exited, sleep(30000).then(() => 'hang')]);
    if (code === 'hang') hangs.push('close: no exit in 30 s');
  } catch (e) {
    v.error = e.message;
    // A dropped CDP connection is usually the process dying: give it a moment to report.
    if (b && !v.crash) {
      const code = await Promise.race([b.exited, sleep(3000).then(() => null)]);
      if (code !== null) v.crash = `exited with code ${code} (0x${(code >>> 0).toString(16)})`;
    }
  } finally {
    if (b) kill(b.proc);
  }
  v.js_errors = errors.length;
  v.js_error_samples = [...new Set(errors)].slice(0, 5);
  v.hangs = hangs;
  const crashLog = join(data, 'crash.log');
  if (existsSync(crashLog)) v.crash = (v.crash ? v.crash + '; ' : '') + readFileSync(crashLog, 'utf8').split('\n').slice(0, 2).join(' ').slice(0, 300);
  // The profile holds snapshots and caches (50-500 MB a site): keep only logs and screenshots.
  if (v.crash || v.error) v.profile_kept = data; // crash.log, session and snapshots for the post-mortem
  else if (!has('--keep-profiles')) await sleep(500).then(() => rmSync(data, { recursive: true, force: true }));
  return v;
}

// ---- Edge: recording pass, or reference measurement on the replay.
// `capture` (an Archive): Edge loads directly and every response it gets is stored through
// CDP Fetch (decoded body, status, headers); identity/service requests are failed.
async function runEdge(site, { proxyPort, viewport, refs, capture }) {
  const dir = join(work, site.name);
  mkdirSync(dir, { recursive: true });
  const resolve = {};
  if (capture) {
    const host = new URL(site.url).hostname;
    const ip = await new Promise(r => { const d = new dns.Resolver(); d.setServers(['1.1.1.1', '8.8.8.8']); d.resolve4(host, (err, a) => r(err ? null : a[0])); });
    if (ip) resolve[host] = ip;
  }
  const e = await launchEdge({ profile: join(dir, 'edge-profile'), proxyPort: capture ? null : proxyPort, resolve });
  const { cdp } = e;
  const v = { name: site.name, url: site.url };
  try {
    const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank' });
    const { sessionId: s } = await cdp.send('Target.attachToTarget', { targetId, flatten: true });
    // Headless Edge says so in its User-Agent; Google and Reddit answer that with a captcha.
    const ua = (await cdp.send('Browser.getVersion')).userAgent.replace('HeadlessEdg', 'Edg').replace('HeadlessChrome', 'Chrome');
    await cdp.send('Network.setUserAgentOverride', { userAgent: ua }, s);
    if (capture) {
      cdp.on('Fetch.requestPaused', async p => {
        const { requestId, request } = p;
        try {
          if (p.responseStatusCode === undefined) {
            if (blocked(request.url)) return await cdp.send('Fetch.failRequest', { requestId, errorReason: 'BlockedByClient' }, s);
            return await cdp.send('Fetch.continueRequest', { requestId }, s);
          }
          let body = Buffer.alloc(0);
          if (p.responseStatusCode < 300 || p.responseStatusCode >= 400) {
            const b = await cdp.send('Fetch.getResponseBody', { requestId }, s).catch(() => null);
            if (b) body = Buffer.from(b.body, b.base64Encoded ? 'base64' : 'utf8');
          }
          const post = request.postData ?? (request.postDataEntries || []).map(x => Buffer.from(x.bytes || '', 'base64').toString('latin1')).join('');
          const bodyHash = request.method !== 'GET' && request.method !== 'HEAD' && post ? createHash('sha256').update(Buffer.from(post, request.postData ? 'utf8' : 'latin1')).digest('hex') : null;
          const url = request.url.split('#')[0];
          if (!blocked(url) && !capture.find(request.method, url, bodyHash, true)) {
            capture.store(request.method, url, bodyHash, { status: p.responseStatusCode, headers: (p.responseHeaders || []).flatMap(h => [h.name, h.value]), body, big: false });
          }
          await cdp.send('Fetch.continueRequest', { requestId }, s);
        } catch (err) {
          cdp.send('Fetch.continueRequest', { requestId }, s).catch(() => {});
        }
      }, s);
      await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*', requestStage: 'Request' }, { urlPattern: '*', requestStage: 'Response' }] }, s);
    }
    await cdp.send('Page.enable', {}, s);
    await cdp.send('Runtime.enable', {}, s);
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: Math.round(viewport[0]), height: Math.round(viewport[1]), deviceScaleFactor: SCALE, mobile: false }, s);
    // Light, as sarko runs in the gates (headless Edge follows the Windows app theme).
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] }, s);
    if (refs) {
      // Edge verifies the proxy's certificates through Windows, which for an unknown root
      // takes seconds per new connection (root-list lookups); sarko (rustls + SARKO_EXTRA_CA)
      // does not. So Edge loads once to open and verify its connections, then is measured on
      // a second load with its HTTP cache disabled: warm connections, cold cache.
      await navigate(cdp, s, site.url);
      await cdp.send('Network.enable', {}, s);
      await cdp.send('Network.setCacheDisabled', { cacheDisabled: true }, s);
    }
    // References: the median of 3 measured loads (one load swings 2-3x on this machine).
    const loads = [];
    for (let k = 0; k < (refs ? 3 : 1); k++) {
      const nav = await navigate(cdp, s, site.url);
      await sleep(2000);
      loads.push({ ...nav, ...await evaluate(cdp, s, `(() => {
        const nav = performance.getEntriesByType('navigation')[0] || {};
        const fcp = performance.getEntriesByName('first-contentful-paint')[0];
        return { fcp_ms: fcp ? Math.round(fcp.startTime) : null, load_event_ms: Math.round(nav.loadEventEnd || 0) || null };
      })()`) });
    }
    const med = k => pct(loads.map(l => l[k]).filter(x => x != null), 0.5) ?? null;
    Object.assign(v, { loaded: loads.every(l => l.loaded), load_ms: med('load_ms'), fcp_ms: med('fcp_ms'), load_event_ms: med('load_event_ms'), loads });
    const cpu = async () => (await cdp.send('SystemInfo.getProcessInfo')).processInfo.reduce((m, p) => m.set(p.id, p.cpuTime * 1000), new Map());
    const c0 = await cpu(), t0 = Date.now();
    await sleep(10000);
    const c1 = await cpu();
    v.idle_cpu_ms_per_s = r1([...c1].reduce((a, [id, t]) => a + (c0.has(id) ? t - c0.get(id) : 0), 0) / ((Date.now() - t0) / 1000));
    const st = treeStats(e.proc.pid);
    v.mem_idle = { private_mb: r1(st.private_mb), ws_mb: r1(st.ws_mb), private_ws_mb: r1(st.private_ws_mb), processes: st.processes };
    if (refs) {
      v.mask = await evaluate(cdp, s, MEDIA_RECTS);
      await screenshot(cdp, s, join(ARCHIVES, site.name, 'edge.png'));
    }
    v.scroll = await scrollTest(cdp, s, false); // also makes lazy content load while recording
    await sleep(1500);
    v.mem_scroll = { private_ws_mb: r1(treeStats(e.proc.pid).private_ws_mb) };
  } finally {
    cdp.close();
    kill(e.proc);
    await sleep(1000);
    try { rmSync(join(dir, 'edge-profile'), { recursive: true, force: true }); } catch {}
  }
  return v;
}

const edgeRef = site => { const f = join(ARCHIVES, site.name, 'edge.json'); return existsSync(f) ? JSON.parse(readFileSync(f, 'utf8')) : null; };

// The viewport the sarko window shows (CSS px); Edge references use the same.
const VIEWPORT_FILE = join(ARCHIVES, 'viewport.json');
const viewport = () => (existsSync(VIEWPORT_FILE) ? JSON.parse(readFileSync(VIEWPORT_FILE, 'utf8')) : [1200, 780]);

async function record() {
  for (const site of sites) {
    log(`record: ${site.name} ${site.url}`);
    const p = await startProxy(site.name, { mode: 'record', log });
    try {
      await runEdge(site, { proxyPort: p.port, viewport: viewport(), refs: false, capture: p.archive }).catch(e => log(`  edge record: ${e.message}`));
      if (!has('--edge-only')) {
        const sv = await runSarko(site, { proxyPort: p.port, revive: false });
        if (sv.viewport && !existsSync(VIEWPORT_FILE)) writeFileSync(VIEWPORT_FILE, JSON.stringify(sv.viewport));
        log(`  sarko record pass: ${sv.error || 'ok'}`);
      }
    } finally {
      await p.close();
      log(`  archive: ${Object.keys(p.archive.data.entries).length} responses, ${(p.archive.added / 1048576).toFixed(1)} MB new bodies`);
    }
    if (!has('--edge-only')) await edgeRefs(site).catch(e => log(`  edge ref: ${e.message}`));
  }
}

async function edgeRefs(site) {
  const p = await startProxy(site.name, { mode: 'replay', log });
  try {
    const vp = viewport();
    const v = await runEdge(site, { proxyPort: p.port, viewport: vp, refs: true });
    v.viewport = vp;
    v.misses = p.archive.misses.length;
    v.recorded = new Date().toISOString();
    writeFileSync(join(ARCHIVES, site.name, 'edge.json'), JSON.stringify(v, null, 1));
    log(`  edge ref: fcp ${v.fcp_ms} load ${v.load_ms} idle ${v.idle_cpu_ms_per_s} ms/s private ${v.mem_idle.private_mb} MB, misses ${v.misses}`);
  } finally {
    await p.close();
  }
}

// ---- load timing only (--load N): both browsers cold (new process, new profile, one
// navigation), interleaved on the same replay so machine load hits both alike. The Edge
// references in edge.json are warm-connection loads taken on another day: not comparable.
async function loadOnly(n) {
  const out = [];
  for (const site of sites) {
    if (!existsSync(join(ARCHIVES, site.name, 'index.json'))) continue;
    const p = await startProxy(site.name, { mode: 'replay', log });
    const runs = { sarko: [], edge: [] };
    const dir = join(work, site.name);
    mkdirSync(dir, { recursive: true });
    const one = async (name, b, s) => {
      const nav = await navigate(b.cdp, s, site.url);
      await sleep(500);
      const t = name === 'sarko' ? { fcp_ms: r1(await evaluate(b.cdp, s, FCP)) }
        : await evaluate(b.cdp, s, `({ fcp_ms: Math.round(performance.getEntriesByName('first-contentful-paint')[0]?.startTime ?? NaN) })`);
      runs[name].push({ ...nav, ...t });
    };
    try {
      for (let k = 0; k < n; k++) {
        for (const name of ['sarko', 'edge']) {
          let b;
          try {
            if (name === 'sarko') {
              const data = join(dir, 'data');
              rmSync(data, { recursive: true, force: true });
              b = await launchSarko({ exe, cwd: repo, data, proxyPort: p.port, logFile: join(dir, 'browser.log') });
              const { s } = await attachFirstPage(b.cdp);
              await b.cdp.send('Page.enable', {}, s);
              await one(name, b, s);
            } else {
              b = await launchEdge({ profile: join(dir, 'edge-profile'), proxyPort: p.port });
              const { targetId } = await b.cdp.send('Target.createTarget', { url: 'about:blank' });
              const { sessionId: s } = await b.cdp.send('Target.attachToTarget', { targetId, flatten: true });
              const [width, height] = viewport().map(Math.round);
              await b.cdp.send('Page.enable', {}, s);
              await b.cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: SCALE, mobile: false }, s);
              await one(name, b, s);
            }
          } catch (e) {
            log(`  ${site.name} ${name}: ${e.message}`);
          } finally {
            if (b) { kill(b.proc); await sleep(500); }
          }
        }
      }
    } finally {
      await p.close();
      for (const d of ['data', 'edge-profile']) try { rmSync(join(dir, d), { recursive: true, force: true }); } catch {}
    }
    const med = (name, k) => pct(runs[name].map(r => r[k]).filter(x => x != null), 0.5);
    const v = { name: site.name, load_ms: med('sarko', 'load_ms'), fcp_ms: med('sarko', 'fcp_ms'), edge_load_ms: med('edge', 'load_ms'), edge_fcp_ms: med('edge', 'fcp_ms'), misses: p.archive.misses.length, runs };
    out.push(v);
    log(`${site.name.padEnd(13)} load ${v.load_ms} (edge ${v.edge_load_ms}) | fcp ${v.fcp_ms} (edge ${v.edge_fcp_ms}) | runs ${runs.sarko.map(r => r.load_ms)} / ${runs.edge.map(r => r.load_ms)}`);
    writeFileSync(join(work, 'load.json'), JSON.stringify(out, null, 1));
  }
}

// ---- budgets
function judge(v, edge) {
  const f = [];
  if (v.error) f.push(`error: ${v.error}`);
  if (v.viewport_mismatch) f.push(`viewport ${v.viewport} != references' ${v.viewport_mismatch}`);
  if (v.crash) f.push('crash');
  if (v.hangs?.length) f.push('hang');
  const sc = v.scroll;
  if (v.profile === 'low-power') {
    if (sc?.p95_ms > BUDGET.low_power_p95_ms) f.push(`low-power scroll p95 ${sc.p95_ms} ms`);
    return f;
  }
  if (sc?.p95_ms > ON_TIME) f.push(`scroll p95 ${sc.p95_ms} ms`);
  if (sc?.late_pct > BUDGET.late_pct) f.push(`scroll late ${sc.late_pct}%`);
  if (v.idle_anim?.animating && v.idle_anim.p95_ms > ON_TIME) f.push(`anim p95 ${v.idle_anim.p95_ms} ms`);
  if (edge && v.idle_cpu_ms_per_s > BUDGET.idle_cpu_floor_ms_per_s && v.idle_cpu_ms_per_s > edge.idle_cpu_ms_per_s * BUDGET.idle_cpu_vs_edge) f.push(`idle CPU ${v.idle_cpu_ms_per_s} vs Edge ${edge.idle_cpu_ms_per_s} ms/s`);
  for (const k of ['mem_load', 'mem_idle', 'mem_scroll', 'mem_60s', 'mem_cycles']) {
    const m = v[k];
    if (m && m.private_mb > BUDGET.private_vs_ws * m.ws_mb) { f.push(`private ${m.private_mb} MB > ${BUDGET.private_vs_ws}x ws ${m.ws_mb} (${k})`); break; }
  }
  if (v.cycle_growth_pct > BUDGET.cycle_growth_pct) f.push(`cycles +${v.cycle_growth_pct}%`);
  if (v.cycles_error) f.push(`hibernate cycles: ${v.cycles_error}`);
  if (v.scripts_killed) f.push(`${v.scripts_killed} scripts killed`);
  if (v.revive && v.revive.restored !== 'hibernated') f.push(`revive: tab restored ${v.revive.restored} (not from a snapshot)`);
  if (v.revive && (!v.revive.js || v.revive.score < BUDGET.revive_score)) f.push(`revive ${v.revive.js ? '' : 'JS dead '}pixels ${v.revive.score}%`);
  return f;
}

// Private memory of both runs at the same phase. A run whose load failed has no mem_cycles,
// and its pre-scroll number against the other's post-scroll one reads as ~150 MB of growth.
function memPair(v, old) {
  const k = ['mem_cycles', 'mem_scroll', 'mem_idle'].find(k => v[k] && old[k]);
  return [v[k]?.private_mb, old[k]?.private_mb];
}

// Regressions against a previous run of the same suite (the merge criterion: master today
// misses several absolute budgets, so a merge must not make any site worse).
function compare(v, old) {
  const f = [];
  if (!old) return f;
  for (const k of ['error', 'crash']) if (v[k] && !old[k]) f.push(`new ${k}`);
  if (v.hangs?.length > (old.hangs?.length ?? 0)) f.push('new hang');
  // A baseline page that never loaded is a fraction of the page: nothing below compares.
  if (old.error || old.loaded === false) return f;
  // Worse by more than `pct` and by a margin a single run's noise does not reach.
  const worse = (a, b, pct, floor) => a != null && b != null && a - b > floor && (a - b) * 100 / Math.max(b, 1e-9) > pct;
  const P = BUDGET.compare_slower_pct;
  if (worse(v.fcp_ms, old.fcp_ms, P, BUDGET.compare_floor_ms)) f.push(`fcp ${old.fcp_ms} -> ${v.fcp_ms} ms`);
  if (worse(v.load_ms, old.load_ms, P, BUDGET.compare_floor_ms)) f.push(`load ${old.load_ms} -> ${v.load_ms} ms`);
  if (worse(v.scroll?.p95_ms, old.scroll?.p95_ms, P, 2) && v.scroll.p95_ms > ON_TIME) f.push(`scroll p95 ${old.scroll.p95_ms} -> ${v.scroll.p95_ms} ms`);
  if (worse(v.scroll?.late_pct, old.scroll?.late_pct, 0, BUDGET.compare_late_points)) f.push(`scroll late ${old.scroll.late_pct} -> ${v.scroll.late_pct}%`);
  if (worse(v.idle_cpu_ms_per_s, old.idle_cpu_ms_per_s, P, BUDGET.idle_cpu_floor_ms_per_s)) f.push(`idle CPU ${old.idle_cpu_ms_per_s} -> ${v.idle_cpu_ms_per_s} ms/s`);
  const [now, was] = memPair(v, old);
  if (worse(now, was, BUDGET.compare_mem_pct, BUDGET.compare_mem_floor_mb)) f.push(`private ${was} -> ${now} MB`);
  if (v.visual && old.visual && old.visual.score - v.visual.score > BUDGET.compare_visual_drop) f.push(`visual ${old.visual.score} -> ${v.visual.score}`);
  if (v.js_errors > (old.js_errors ?? 0)) f.push(`js errors ${old.js_errors} -> ${v.js_errors}`);
  if (v.scripts_killed > (old.scripts_killed ?? 0)) f.push(`scripts killed ${old.scripts_killed} -> ${v.scripts_killed}`);
  if (old.revive?.identical && v.revive && !v.revive.identical) f.push(`revive ${v.revive.score}% (was identical)`);
  if (old.revive?.js && v.revive && !v.revive.js) f.push('revive: JS dead');
  if (old.revive?.restored === 'hibernated' && v.revive && v.revive.restored !== 'hibernated') f.push('revive: no longer from a snapshot');
  return f;
}

// One before -> after line per site for the merge message.
function delta(v, old) {
  const d = (label, a, b, u = '') => (a == null && b == null ? null : `${label} ${b ?? '-'}->${a ?? '-'}${u}`);
  const [now, was] = memPair(v, old);
  return [d('scroll p95', v.scroll?.p95_ms, old.scroll?.p95_ms, 'ms'), d('fps', v.scroll?.fps, old.scroll?.fps),
    d('idle', v.idle_cpu_ms_per_s, old.idle_cpu_ms_per_s, 'ms/s'), d('private', now, was, 'MB'),
    d('fcp', v.fcp_ms, old.fcp_ms, 'ms'), d('vis', v.visual?.score, old.visual?.score)].filter(Boolean).join(' | ');
}

function line(v, edge, verdict, fails) {
  const p = (x, u = '') => (x == null ? '-' : `${x}${u}`);
  const sc = v.scroll || {};
  const scroll = sc.skipped ? 'scroll n/a' : `scroll p95 ${p(sc.p95_ms)} ${p(sc.fps)}fps late ${p(sc.late_pct)}%`;
  const anim = v.idle_anim?.animating ? `anim p95 ${p(v.idle_anim.p95_ms)}` : 'static';
  const m = v.mem_cycles || v.mem_idle || {};
  return `${v.name.padEnd(13)} ${verdict.padEnd(7)} ${scroll} | ${anim} | idle ${p(v.idle_cpu_ms_per_s)} (edge ${p(edge?.idle_cpu_ms_per_s)}) ms/s | ` +
    `mem ${p(m.private_mb)}/${p(m.ws_mb)} MB cyc ${p(v.cycle_growth_pct, '%')} | fcp ${p(v.fcp_ms)} load ${p(v.load_ms)} (edge ${p(edge?.fcp_ms)}/${p(edge?.load_ms)}) | ` +
    `vis ${p(v.visual?.score)}/${p(v.visual?.worst)} | js ${v.js_errors}e ${p(v.long_tasks)}lt ${p(v.scripts_killed)}k | revive ${v.revive ? (v.revive.identical ? 'identical' : v.revive.score + '%') + (v.revive.js ? '' : ' JS dead') : '-'}` +
    fails.map(f => `\n${' '.repeat(15)}${f}`).join('');
}

function commit() {
  try { return execFileSync('git', ['-C', repo, 'rev-parse', '--short', 'HEAD'], { encoding: 'utf8' }).trim(); } catch { return '?'; }
}

// Verdict per site: REGRESS (worse than the baseline: blocks the merge), OVER (misses an
// absolute budget of tasks/quality-gates.md that the baseline missed too: known debt), PASS.
// Without a baseline every budget miss counts. --strict: OVER fails the run as well.
// The baseline is a results.json of the same suite on master, machine-specific, kept next to
// the archives (BASELINE); --save-baseline makes this run the new one.
const BASELINE = join(ARCHIVES, `baseline-${SUITE}.json`);
async function gate() {
  if (!existsSync(exe)) throw new Error(`no browser at ${exe} (--exe or SARKO_GATE_EXE)`);
  const oldFile = opt('--compare') ?? (has('--save-baseline') || !existsSync(BASELINE) ? null : BASELINE);
  const old = oldFile ? JSON.parse(readFileSync(oldFile, 'utf8')) : null;
  if (old) log(`baseline: ${oldFile} (${old.meta.commit}, ${old.meta.date.slice(0, 16)})`);
  const out = { meta: { commit: commit(), exe, suite: SUITE, date: new Date().toISOString(), budgets: BUDGET, work, baseline: old?.meta.commit }, sites: [] };
  const t0 = Date.now();
  for (const site of sites) {
    const edgeFile = join(ARCHIVES, site.name, 'edge.json');
    if (!existsSync(join(ARCHIVES, site.name, 'index.json'))) { log(`${site.name.padEnd(13)} SKIP  no archive (run.mjs --record --sites ${site.name})`); continue; }
    const edge = existsSync(edgeFile) ? JSON.parse(readFileSync(edgeFile, 'utf8')) : null;
    const runs = [{ lowPower: false }];
    if (SUITE === 'nightly' || has('--low-power')) runs.push({ lowPower: true });
    for (const r of runs) {
      const p = await startProxy(site.name, { mode: 'replay', log: () => {} });
      let v;
      try {
        v = await runSarko(site, { proxyPort: p.port, lowPower: r.lowPower, revive: !has('--no-revive'), long: SUITE === 'nightly' && !r.lowPower });
      } finally {
        await p.close();
      }
      v.replay = { served: p.archive.served, fuzzy: p.archive.fuzzy, misses: p.archive.misses.length, miss_samples: p.archive.misses.slice(0, 5) };
      v.edge = edge && { fcp_ms: edge.fcp_ms, load_ms: edge.load_ms, idle_cpu_ms_per_s: edge.idle_cpu_ms_per_s, mem_idle: edge.mem_idle, mem_scroll: edge.mem_scroll };
      const prev = old?.sites.find(o => o.name === v.name && o.profile === v.profile);
      v.over = judge(v, edge);
      v.regress = prev ? compare(v, prev) : old ? [] : v.over;
      v.verdict = v.regress.length ? 'REGRESS' : v.over.length ? 'OVER' : 'PASS';
      out.sites.push(v);
      const notes = [...v.regress.map(f => `regress: ${f}`), ...v.over.filter(f => !v.regress.includes(f)).map(f => `over budget: ${f}`)];
      if (prev) notes.push(`before->after: ${delta(v, prev)}`);
      console.log(line({ ...v, name: v.name + (r.lowPower ? '/lp' : '') }, edge, v.verdict, notes));
    }
  }
  const n = k => out.sites.filter(s => s.verdict === k).length;
  out.pass = n('REGRESS') === 0 && (!has('--strict') || n('OVER') === 0);
  out.meta.minutes = r1((Date.now() - t0) / 60000);
  const file = opt('--out', join(work, 'results.json'));
  writeFileSync(file, JSON.stringify(out, null, 1));
  if (has('--save-baseline')) writeFileSync(BASELINE, JSON.stringify(out, null, 1));
  // The summary line goes into the merge commit message.
  console.log(`gate ${SUITE} on ${out.meta.commit}${old ? ` vs ${old.meta.commit}` : ''}: ${out.pass ? 'PASS' : 'FAIL'} ` +
    `(${n('PASS')} pass, ${n('OVER')} over budget, ${n('REGRESS')} regressed of ${out.sites.length}; ${out.meta.minutes} min) -> ${file}`);
  return out.pass;
}

if (has('--record')) await record();
else if (has('--load')) await loadOnly(+opt('--load'));
else if (has('--edge-refs')) for (const s of sites) { log(`edge refs: ${s.name}`); await edgeRefs(s).catch(e => log(`  edge ref: ${e.message}`)); }
else process.exitCode = (await gate()) ? 0 : 1;
