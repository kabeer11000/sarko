// sarko analytics: anonymous product metrics from sarko browsers (startup time, crashes,
// wake/hibernate times, page-load timings). No dependencies: node server.js.
//
// Privacy by construction: the client sends a random install id (not tied to a person), the
// sarko version, OS, and numeric timings; never URLs, page content or cookies. The server
// never stores IP addresses or headers. Users opt out in sarko's settings or with
// SARKO_TELEMETRY=0.
//
// POST /v1/events   {install, version, os, events:[{name, t, ms?, n?, tag?, level?, sig?}]} -> 204
//   name "log": {level: error|warn, sig: sanitized message template, n: count since last send}
// GET  /v1/summary  (header x-admin-key or ?key=)                               -> JSON
// GET  /            (same key) small HTML dashboard over /v1/summary
// GET  /health
//
// Storage: one NDJSON file per UTC day in DATA_DIR (a Render disk at /data).
// ponytail: summary rescans the last DAYS files per request; add a rollup if it gets slow.

const http = require('node:http');
const fs = require('node:fs');
const path = require('node:path');

const PORT = Number(process.env.PORT || 10000);
const DATA_DIR = process.env.DATA_DIR || path.join(__dirname, 'data');
const ADMIN_KEY = process.env.ADMIN_KEY || '';
const MAX_BODY = 64 * 1024;
const DAYS = 30;

// Event names the client may send, and the only fields kept. Anything else is dropped.
const NAMES = new Set(['start', 'crash', 'wake', 'hibernate', 'page_load', 'restore', 'session', 'log']);
// Log signatures: the client strips URLs, numbers, paths and quoted text before sending
// ("net: request failed: <url> status <n>"); the server re-checks the charset and length.
const SIG = /^[\w.\-:/<> ()=,'+#]{1,160}$/;
const LEVELS = new Set(['error', 'warn']);
const ID = /^[0-9a-f]{16,64}$/;
const SHORT = /^[\w.\-:/ ]{1,64}$/;

fs.mkdirSync(DATA_DIR, { recursive: true });

// Per-install request budget (in memory): 60 posts per hour.
const budget = new Map();
function allow(install) {
  const now = Date.now();
  const b = budget.get(install);
  if (!b || now - b.since > 3600e3) {
    budget.set(install, { since: now, n: 1 });
    return true;
  }
  return ++b.n <= 60;
}
setInterval(() => {
  const now = Date.now();
  for (const [k, b] of budget) if (now - b.since > 3600e3) budget.delete(k);
}, 600e3).unref();

function clean(body) {
  if (!body || typeof body !== 'object') return null;
  const { install, version, os, events } = body;
  if (typeof install !== 'string' || !ID.test(install)) return null;
  if (typeof version !== 'string' || !SHORT.test(version)) return null;
  if (typeof os !== 'string' || !SHORT.test(os)) return null;
  if (!Array.isArray(events) || events.length === 0 || events.length > 200) return null;
  const out = [];
  for (const e of events) {
    if (!e || !NAMES.has(e.name)) continue;
    const r = { name: e.name, t: Number.isFinite(e.t) ? Math.floor(e.t) : Date.now() };
    if (Number.isFinite(e.ms) && e.ms >= 0 && e.ms < 36e5) r.ms = Math.round(e.ms * 10) / 10;
    if (Number.isInteger(e.n) && e.n >= 0 && e.n < 1e6) r.n = e.n;
    if (typeof e.tag === 'string' && SHORT.test(e.tag)) r.tag = e.tag;
    if (e.name === 'log') {
      if (!LEVELS.has(e.level) || typeof e.sig !== 'string' || !SIG.test(e.sig) || /https?:|www\.|@/.test(e.sig)) continue;
      r.level = e.level;
      r.sig = e.sig;
    }
    out.push(r);
  }
  return out.length ? { install, version, os, events: out } : null;
}

function dayFile(d = new Date()) {
  return path.join(DATA_DIR, d.toISOString().slice(0, 10) + '.ndjson');
}

function store(rec) {
  const lines = rec.events.map((e) => JSON.stringify({ i: rec.install, v: rec.version, os: rec.os, ...e })).join('\n') + '\n';
  fs.appendFile(dayFile(), lines, (err) => err && console.error('append', err.message));
}

function median(a) {
  if (!a.length) return null;
  const s = [...a].sort((x, y) => x - y);
  return s[Math.floor(s.length / 2)];
}
function p95(a) {
  if (!a.length) return null;
  const s = [...a].sort((x, y) => x - y);
  return s[Math.min(s.length - 1, Math.floor(s.length * 0.95))];
}

function summary() {
  const installs = new Set();
  const daily = {};
  const byVersion = {};
  const crashes = {};
  const logs = {};
  for (let k = DAYS - 1; k >= 0; k--) {
    const d = new Date(Date.now() - k * 864e5);
    const f = dayFile(d);
    if (!fs.existsSync(f)) continue;
    const day = d.toISOString().slice(0, 10);
    const dayInstalls = new Set();
    for (const line of fs.readFileSync(f, 'utf8').split('\n')) {
      if (!line) continue;
      let e;
      try { e = JSON.parse(line); } catch { continue; }
      installs.add(e.i);
      dayInstalls.add(e.i);
      const v = (byVersion[e.v] ||= { installs: new Set(), starts: 0, crashes: 0, ms: {} });
      v.installs.add(e.i);
      if (e.name === 'start') v.starts++;
      if (e.name === 'crash') {
        v.crashes++;
        const key = e.tag || 'unknown';
        crashes[key] = (crashes[key] || 0) + 1;
      }
      if (e.name === 'log') {
        const k = e.level + ' ' + e.sig;
        const l = (logs[k] ||= { count: 0, installs: new Set(), versions: new Set(), last: 0 });
        l.count += e.n || 1;
        l.installs.add(e.i);
        l.versions.add(e.v);
        l.last = Math.max(l.last, e.t);
      }
      if (e.ms !== undefined) (v.ms[e.name + (e.tag && e.name !== 'crash' ? ':' + e.tag : '')] ||= []).push(e.ms);
    }
    daily[day] = dayInstalls.size;
  }
  const versions = {};
  for (const [ver, v] of Object.entries(byVersion)) {
    const timings = {};
    for (const [k, a] of Object.entries(v.ms)) timings[k] = { n: a.length, median: median(a), p95: p95(a) };
    versions[ver] = { installs: v.installs.size, starts: v.starts, crashes: v.crashes, timings };
  }
  return { days: DAYS, installs: installs.size, daily_active: daily, versions, top_crashes: Object.entries(crashes).sort((a, b) => b[1] - a[1]).slice(0, 20), top_logs: Object.entries(logs).sort((a, b) => b[1].installs.size - a[1].installs.size || b[1].count - a[1].count).slice(0, 50).map(([k, l]) => ({ sig: k, count: l.count, installs: l.installs.size, versions: [...l.versions], last: new Date(l.last).toISOString() })) };
}

function authorized(req, url) {
  const key = req.headers['x-admin-key'] || url.searchParams.get('key') || '';
  return ADMIN_KEY.length >= 16 && key === ADMIN_KEY;
}

const PAGE = (data) => `<!doctype html><meta charset=utf-8><title>sarko analytics</title>
<style>body{font:14px system-ui;margin:24px;max-width:1000px}table{border-collapse:collapse;margin:8px 0 20px}td,th{border:1px solid #ccc;padding:4px 8px;text-align:right}th{background:#f3f3f3}td:first-child,th:first-child{text-align:left}</style>
<h1>sarko analytics (last ${data.days} days)</h1><p>${data.installs} installs</p>
<h2>Daily active installs</h2><table><tr><th>day</th><th>installs</th></tr>${Object.entries(data.daily_active).map(([d, n]) => `<tr><td>${d}</td><td>${n}</td></tr>`).join('')}</table>
${Object.entries(data.versions).map(([v, x]) => `<h2>${v}</h2><p>${x.installs} installs, ${x.starts} starts, ${x.crashes} crashes</p><table><tr><th>metric</th><th>n</th><th>median ms</th><th>p95 ms</th></tr>${Object.entries(x.timings).map(([k, t]) => `<tr><td>${k}</td><td>${t.n}</td><td>${t.median}</td><td>${t.p95}</td></tr>`).join('')}</table>`).join('')}
<h2>Top errors and warnings</h2><table><tr><th>signature</th><th>installs</th><th>count</th><th>versions</th><th>last</th></tr>${data.top_logs.map((l) => `<tr><td>${l.sig.replace(/</g, '&lt;')}</td><td>${l.installs}</td><td>${l.count}</td><td>${l.versions.join(' ')}</td><td>${l.last}</td></tr>`).join('')}</table>
<h2>Top crashes</h2><table><tr><th>where</th><th>count</th></tr>${data.top_crashes.map(([k, n]) => `<tr><td>${k.replace(/</g, '&lt;')}</td><td>${n}</td></tr>`).join('')}</table>`;

const server = http.createServer((req, res) => {
  const url = new URL(req.url, 'http://x');
  if (req.method === 'GET' && url.pathname === '/health') return res.end('ok');
  if (req.method === 'POST' && url.pathname === '/v1/events') {
    let size = 0;
    const chunks = [];
    req.on('data', (c) => {
      size += c.length;
      if (size > MAX_BODY) req.destroy();
      else chunks.push(c);
    });
    req.on('end', () => {
      let rec = null;
      try { rec = clean(JSON.parse(Buffer.concat(chunks).toString('utf8'))); } catch {}
      if (!rec) { res.statusCode = 400; return res.end(); }
      if (!allow(rec.install)) { res.statusCode = 429; return res.end(); }
      store(rec);
      res.statusCode = 204;
      res.end();
    });
    return;
  }
  if (req.method === 'GET' && (url.pathname === '/v1/summary' || url.pathname === '/')) {
    if (!authorized(req, url)) { res.statusCode = 401; return res.end('unauthorized'); }
    const data = summary();
    if (url.pathname === '/') {
      res.setHeader('content-type', 'text/html; charset=utf-8');
      return res.end(PAGE(data));
    }
    res.setHeader('content-type', 'application/json');
    return res.end(JSON.stringify(data));
  }
  res.statusCode = 404;
  res.end();
});

if (require.main === module) server.listen(PORT, () => console.log(`sarko analytics on :${PORT}, data in ${DATA_DIR}`));
module.exports = { server, clean, summary };
