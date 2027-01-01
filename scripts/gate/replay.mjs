// Record/replay HTTP(S) proxy for the quality gates (tasks/quality-gates.md). Both browsers go
// through it (sarko: --proxy-server + SARKO_EXTRA_CA; Edge: --proxy-server +
// --ignore-certificate-errors), so they see identical bytes and no live network.
//
// Proxy: plain HTTP requests in absolute form, HTTPS through CONNECT, terminated here with a
// certificate per host signed by the archive's own CA (openssl). HTTP/1.1 only.
//
// Archive (default E:/Software/sarko/site-archives, SARKO_SITE_ARCHIVES overrides; outside git):
//   blobs/<sha256 prefix>/<sha256>.br   bodies, brotli, deduplicated across all sites
//   <site>/index.json                   request key -> status, headers, body hash
//   <site>/edge.json, edge.png          Edge reference (scripts/gate/run.mjs --record)
//   certs/                              CA + per-host leaf certificates
// Bodies are stored decoded; replay serves them without Content-Encoding. Bodies over
// MAX_BODY (and media over MAX_MEDIA) are not stored: replay answers 404 for them.
//
// Record mode serves what the archive has and fetches the rest upstream (DNS through public
// resolvers, so names the local resolver fails on still record). Replay mode never touches
// the network: an unknown request falls back to the closest recorded URL with the same host
// and path (most query parameters in common), else 404 (counted in `misses`).
//
// CLI: node scripts/gate/replay.mjs <site> [--record] [--port N]   (serves until Ctrl+C)
//      node scripts/gate/replay.mjs --gc                            (drop unreferenced blobs)

import http from 'node:http';
import https from 'node:https';
import tls from 'node:tls';
import dns from 'node:dns';
import zlib from 'node:zlib';
import crypto from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync, existsSync, mkdirSync, renameSync } from 'node:fs';
import { join, dirname } from 'node:path';

export const ARCHIVES = process.env.SARKO_SITE_ARCHIVES || 'E:/Software/sarko/site-archives';
const MAX_BODY = 16 << 20;
const DEBUG = !!process.env.SARKO_REPLAY_DEBUG;
const MAX_MEDIA = 2 << 20;
// Milliseconds before every replayed response (default 0). Without it a document answers in
// ~15 ms, which hides or inverts anything a browser does while it waits for the network.
const LATENCY = +(process.env.SARKO_REPLAY_LATENCY || 0);
// Per-site cap on newly stored body bytes while recording (HDD: archives must stay small).
const MAX_SITE = 150 << 20;
const DROP_HEADERS = new Set(['content-encoding', 'transfer-encoding', 'content-length', 'connection', 'keep-alive', 'strict-transport-security',
  'alt-svc', 'report-to', 'nel', 'expect-ct', 'public-key-pins', 'proxy-connection']);

// Browser-service and identity traffic is refused (403, never sent upstream, never stored):
// Edge on a work-joined Windows signs in implicitly (SSO) and would otherwise record the
// owner's tokens and profile into the archive. Same answer in record and replay mode.
const BLOCK_HOST = /(^|\.)(edge\.microsoft\.com|msedge\.net|skype\.com|office\.com|office\.net|graph\.microsoft\.com|manage\.microsoft\.com|cloud\.microsoft|microsoftonline\.com|login\.live\.com|login\.microsoft\.com|account\.live\.com|go\.microsoft\.com|turbo\.microsoft\.com|data\.microsoft\.com|data\.msn\.com|smartscreen\.microsoft\.com|smartscreen-prod\.microsoft\.com|msn\.com|live\.com|microsoftapp\.net|gvt1\.com|update\.googleapis\.com|safebrowsing\.googleapis\.com)$/i;
const BLOCK_PATH = /^\/(identity|accountlinking|api\/shopping|fd\/auth|secure\/Passport|rewardsapp|profile\/)/i;
export function blocked(url) {
  try { const u = new URL(url); return BLOCK_HOST.test(u.hostname) || (/(^|\.)bing\.com$/i.test(u.hostname) && BLOCK_PATH.test(u.pathname)); } catch { return true; }
}

const sha256 = b => crypto.createHash('sha256').update(b).digest('hex');
const blobPath = h => join(ARCHIVES, 'blobs', h.slice(0, 2), `${h}.br`);

function putBlob(body) {
  const h = sha256(body);
  const p = blobPath(h);
  if (!existsSync(p)) {
    mkdirSync(dirname(p), { recursive: true });
    const br = zlib.brotliCompressSync(body, { params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 6, [zlib.constants.BROTLI_PARAM_SIZE_HINT]: body.length } });
    writeFileSync(p + '.tmp', br);
    renameSync(p + '.tmp', p);
    return { h, added: br.length };
  }
  return { h, added: 0 };
}

const getBlob = h => zlib.brotliDecompressSync(readFileSync(blobPath(h)));

// ---- certificates (openssl from Git for Windows or PATH)
const certDir = join(ARCHIVES, 'certs');
export const caPem = join(certDir, 'ca.pem');
const openssl = (args, opts = {}) => execFileSync('openssl', args, { stdio: ['pipe', 'pipe', 'pipe'], ...opts });

function ensureCa() {
  if (existsSync(caPem)) return;
  mkdirSync(join(certDir, 'hosts'), { recursive: true });
  const key = join(certDir, 'ca.key');
  openssl(['ecparam', '-name', 'prime256v1', '-genkey', '-noout', '-out', key]);
  openssl(['req', '-x509', '-new', '-key', key, '-out', caPem, '-days', '3650', '-subj', '/CN=sarko quality-gates replay CA',
    '-addext', 'basicConstraints=critical,CA:TRUE', '-addext', 'keyUsage=critical,keyCertSign,cRLSign']);
  openssl(['ecparam', '-name', 'prime256v1', '-genkey', '-noout', '-out', join(certDir, 'leaf.key')]);
}

// SHA-256 of the shared leaf key's SubjectPublicKeyInfo (base64), for Chromium's
// --ignore-certificate-errors-spki-list: Edge then accepts the proxy's certificates without
// building a chain (a chain to an unknown root makes Windows try to download root lists,
// ~2.5 s per new connection, which skewed Edge's load times).
export function leafSpki() {
  ensureCa();
  const der = crypto.createPublicKey(readFileSync(join(certDir, 'leaf.key'))).export({ type: 'spki', format: 'der' });
  return crypto.createHash('sha256').update(der).digest('base64');
}

const contexts = new Map();
function contextFor(host) {
  let c = contexts.get(host);
  if (c) return c;
  ensureCa();
  const safe = host.replace(/[^a-zA-Z0-9.-]/g, '_');
  const crt = join(certDir, 'hosts', `${safe}.pem`);
  const leafKey = join(certDir, 'leaf.key');
  if (!existsSync(crt)) {
    const isIp = /^[\d.]+$/.test(host) || host.includes(':');
    const ext = join(certDir, 'hosts', `${safe}.ext`);
    writeFileSync(ext, `subjectAltName=${isIp ? 'IP' : 'DNS'}:${host}\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\nkeyUsage=critical,digitalSignature\n`);
    const csr = openssl(['req', '-new', '-key', leafKey, '-subj', `/CN=${host.slice(0, 64)}`]);
    openssl(['x509', '-req', '-CA', caPem, '-CAkey', join(certDir, 'ca.key'), '-set_serial', '0x' + crypto.randomBytes(8).toString('hex'),
      '-days', '800', '-extfile', ext, '-out', crt], { input: csr });
  }
  c = tls.createSecureContext({ key: readFileSync(leafKey), cert: readFileSync(crt) + readFileSync(caPem) });
  contexts.set(host, c);
  return c;
}

// ---- upstream (record mode)
const resolver = new dns.Resolver();
resolver.setServers(['1.1.1.1', '8.8.8.8']);
// Public resolvers first (the owner's machine fails some names locally), system as fallback.
function lookup(host, opts, cb) {
  resolver.resolve4(host, (err, addrs) => {
    if (!err && addrs.length) return opts.all ? cb(null, addrs.map(a => ({ address: a, family: 4 }))) : cb(null, addrs[0], 4);
    dns.lookup(host, opts, cb);
  });
}

function decode(body, enc) {
  switch ((enc || '').trim().toLowerCase()) {
    case 'gzip': case 'x-gzip': return zlib.gunzipSync(body, { finishFlush: zlib.constants.Z_SYNC_FLUSH });
    case 'deflate': try { return zlib.inflateSync(body); } catch { return zlib.inflateRawSync(body); }
    case 'br': return zlib.brotliDecompressSync(body);
    default: return body;
  }
}

function upstream(url, method, headers, body) {
  return new Promise((ok, bad) => {
    const u = new URL(url);
    const lib = u.protocol === 'https:' ? https : http;
    const h = {};
    for (const [k, v] of Object.entries(headers)) {
      const l = k.toLowerCase();
      if (l.startsWith('proxy-') || ['connection', 'keep-alive', 'accept-encoding', 'if-none-match', 'if-modified-since', 'if-range', 'range', 'te', 'upgrade'].includes(l)) continue;
      h[k] = v;
    }
    h['accept-encoding'] = 'gzip, deflate, br';
    const req = lib.request({ protocol: u.protocol, hostname: u.hostname, port: u.port || undefined, path: u.pathname + u.search, method, headers: h, lookup, servername: u.hostname, timeout: 30000 }, res => {
      const chunks = [];
      let size = 0, big = false;
      res.on('data', d => { size += d.length; if (size > MAX_BODY * 2) { big = true; res.destroy(); } else chunks.push(d); });
      const done = () => {
        let b = Buffer.concat(chunks);
        try { b = decode(b, res.headers['content-encoding']); } catch { /* keep raw */ }
        ok({ status: res.statusCode, headers: res.rawHeaders, body: b, big });
      };
      res.on('end', done);
      res.on('close', () => big && done());
    });
    req.on('timeout', () => req.destroy(new Error('upstream timeout')));
    req.on('error', bad);
    if (body?.length) req.write(body);
    req.end();
  });
}

// ---- the archive of one site
export class Archive {
  constructor(site) {
    this.site = site;
    this.dir = join(ARCHIVES, site);
    this.file = join(this.dir, 'index.json');
    this.data = existsSync(this.file) ? JSON.parse(readFileSync(this.file, 'utf8')) : { site, recorded: null, entries: {} };
    this.dirty = false;
    this.added = 0;
    this.misses = [];
    this.served = 0;
    this.fuzzy = 0;
    this.cache = new Map();
    this.byPath = null;
  }
  static key(method, url, bodyHash) {
    return `${method} ${url}${bodyHash ? ' #' + bodyHash.slice(0, 16) : ''}`;
  }
  find(method, url, bodyHash, exactOnly = false) {
    const e = this.data.entries;
    const exact = e[Archive.key(method, url, bodyHash)] || (bodyHash && e[Archive.key(method, url)]);
    if (exact || exactOnly) return exact;
    // Same method, host and path: the most query parameters in common (cache busters,
    // timestamps and session ids differ between runs).
    if (!this.byPath) {
      this.byPath = new Map();
      for (const [k, v] of Object.entries(e)) {
        const [m, rest] = [k.slice(0, k.indexOf(' ')), k.slice(k.indexOf(' ') + 1).split(' #')[0]];
        try {
          const u = new URL(rest);
          const pk = `${m} ${u.origin}${u.pathname}`;
          if (!this.byPath.has(pk)) this.byPath.set(pk, []);
          this.byPath.get(pk).push([u.searchParams, v]);
        } catch {}
      }
    }
    let u;
    try { u = new URL(url); } catch { return null; }
    const cands = this.byPath.get(`${method} ${u.origin}${u.pathname}`);
    if (!cands) return null;
    let best = null, bestScore = -1;
    for (const [q, v] of cands) {
      let s = 0;
      for (const [k, val] of u.searchParams) if (q.get(k) === val) s += 2; else if (q.has(k)) s += 1;
      if (s > bestScore) { best = v; bestScore = s; }
    }
    if (best) this.fuzzy++;
    return best;
  }
  hosts() {
    if (!this.hostSet) {
      this.hostSet = new Set();
      for (const k of Object.keys(this.data.entries)) try { this.hostSet.add(new URL(k.split(' ')[1]).hostname); } catch {}
    }
    return this.hostSet;
  }
  body(entry) {
    if (!entry.body) return Buffer.alloc(0);
    let b = this.cache.get(entry.body);
    if (!b) { b = getBlob(entry.body); this.cache.set(entry.body, b); }
    return b;
  }
  store(method, url, bodyHash, r) {
    const headers = [];
    for (let i = 0; i < r.headers.length; i += 2) if (!DROP_HEADERS.has(r.headers[i].toLowerCase())) headers.push([r.headers[i], r.headers[i + 1]]);
    const type = headers.find(([k]) => k.toLowerCase() === 'content-type')?.[1] || '';
    const media = /^(video|audio)\//i.test(type);
    const tooBig = r.big || r.body.length > MAX_BODY || (media && r.body.length > MAX_MEDIA) || this.added > MAX_SITE;
    const entry = { status: r.status, headers, body: null, size: r.body.length };
    if (tooBig) entry.skipped = true;
    else if (r.body.length) {
      const { h, added } = putBlob(r.body);
      entry.body = h;
      this.added += added;
    }
    this.data.entries[Archive.key(method, url, bodyHash)] = entry;
    this.byPath = null;
    this.hostSet = null;
    this.dirty = true;
    return entry;
  }
  save() {
    if (!this.dirty) return;
    mkdirSync(this.dir, { recursive: true });
    this.data.recorded = new Date().toISOString();
    writeFileSync(this.file + '.tmp', JSON.stringify(this.data));
    renameSync(this.file + '.tmp', this.file);
    this.dirty = false;
  }
}

// Start the proxy for `site`. mode: 'replay' | 'record'. Resolves to { port, archive, close() }.
export async function startProxy(site, { mode = 'replay', port = 0, log = () => {} } = {}) {
  const archive = new Archive(site);
  if (mode === 'replay' && !existsSync(archive.file)) throw new Error(`no archive for ${site} (${archive.file}); record it with run.mjs --record`);
  ensureCa();
  // Certificates for every recorded host up front: signing one runs openssl synchronously,
  // which would stall every connection in flight (cached on disk after the first run).
  for (const h of archive.hosts()) if (!blocked(`https://${h}/`)) contextFor(h);
  const inflight = new Map();
  async function handle(req, res) {
    const sock = req.socket;
    const url = sock.__host ? `https://${sock.__host}${sock.__port && sock.__port !== '443' ? ':' + sock.__port : ''}${req.url}` : req.url;
    if (blocked(url)) {
      archive.blocked = (archive.blocked || 0) + 1;
      req.resume();
      res.writeHead(403, { 'content-type': 'text/plain', 'x-sarko-replay': 'blocked' });
      return res.end();
    }
    const chunks = [];
    for await (const d of req) chunks.push(d);
    const reqBody = Buffer.concat(chunks);
    const bodyHash = req.method !== 'GET' && req.method !== 'HEAD' && reqBody.length ? sha256(reqBody) : null;
    let entry = archive.find(req.method, url, bodyHash);
    if (!entry && mode === 'record') {
      const k = Archive.key(req.method, url, bodyHash);
      try {
        if (!inflight.has(k)) inflight.set(k, upstream(url, req.method, req.headers, reqBody).then(r => archive.store(req.method, url, bodyHash, r)).finally(() => inflight.delete(k)));
        entry = await inflight.get(k);
      } catch (e) {
        log(`record: ${req.method} ${url}: ${e.message}`);
        res.writeHead(502, { 'content-type': 'text/plain' });
        return res.end(String(e.message));
      }
    }
    if (!entry || entry.skipped) {
      if (!entry) archive.misses.push(`${req.method} ${url}`);
      res.writeHead(404, { 'content-type': 'text/plain', 'x-sarko-replay': entry ? 'skipped' : 'miss' });
      return res.end();
    }
    archive.served++;
    if (LATENCY && mode === 'replay') await new Promise(r => setTimeout(r, LATENCY));
    if (DEBUG) log(`serve ${Date.now() % 100000} ${url.slice(0, 80)}`);
    const body = req.method === 'HEAD' ? Buffer.alloc(0) : archive.body(entry);
    const flat = [];
    for (const [k, v] of entry.headers) flat.push(k, v);
    if (![204, 304].includes(entry.status) && !(entry.status >= 100 && entry.status < 200)) flat.push('content-length', String(archive.body(entry).length));
    try {
      res.writeHead(entry.status, flat);
      res.end(body);
    } catch (e) {
      log(`serve: ${url}: ${e.message}`);
      res.destroy();
    }
  }
  const inner = http.createServer(handle);
  const server = http.createServer(handle);
  inner.keepAliveTimeout = server.keepAliveTimeout = 30000;
  server.on('connect', (req, sock, head) => {
    const [host, p] = req.url.split(/:(?=\d+$)/);
    sock.on('error', () => {});
    // Refused before any certificate work (openssl blocks the event loop while it signs one):
    // service/identity hosts, and in replay hosts the archive has nothing for.
    if (blocked(`https://${host}/`) || (mode === 'replay' && !archive.hosts().has(host))) {
      if (!blocked(`https://${host}/`)) archive.misses.push(`CONNECT ${host}`);
      return sock.end('HTTP/1.1 403 Forbidden\r\n\r\n');
    }
    sock.write('HTTP/1.1 200 Connection Established\r\n\r\n');
    if (head?.length) sock.unshift(head);
    let ctx;
    try { ctx = contextFor(host); } catch (e) { log(`cert ${host}: ${e.message}`); return sock.destroy(); }
    const t = new tls.TLSSocket(sock, { isServer: true, secureContext: ctx, ALPNProtocols: ['http/1.1'] });
    t.__host = host;
    t.__port = p;
    t.on('error', () => {});
    if (DEBUG) { const t0 = Date.now(); log(`connect ${host} ${t0 % 100000}`); t.on('secure', () => log(`secure ${host} +${Date.now() - t0} ms`)); }
    inner.emit('connection', t);
  });
  server.on('clientError', (e, s) => s.destroy());
  inner.on('clientError', (e, s) => s.destroy());
  await new Promise(r => server.listen(port, '127.0.0.1', r));
  const timer = mode === 'record' ? setInterval(() => archive.save(), 5000) : null;
  return {
    port: server.address().port,
    archive,
    async close() {
      if (timer) clearInterval(timer);
      await Promise.allSettled([...inflight.values()]);
      archive.save();
      server.closeAllConnections?.();
      inner.closeAllConnections?.();
      await new Promise(r => server.close(r));
    },
  };
}

if (process.argv[1]?.replaceAll('\\', '/').endsWith('scripts/gate/replay.mjs')) {
  const site = process.argv[2];
  if (site === '--gc') {
    // Delete blobs no site index references (after re-recording).
    const { readdirSync, unlinkSync } = await import('node:fs');
    const used = new Set();
    for (const d of readdirSync(ARCHIVES)) {
      const f = join(ARCHIVES, d, 'index.json');
      if (existsSync(f)) for (const e of Object.values(JSON.parse(readFileSync(f, 'utf8')).entries)) if (e.body) used.add(e.body);
    }
    let n = 0;
    for (const pre of readdirSync(join(ARCHIVES, 'blobs'))) for (const b of readdirSync(join(ARCHIVES, 'blobs', pre))) if (!used.has(b.replace('.br', ''))) { unlinkSync(join(ARCHIVES, 'blobs', pre, b)); n++; }
    console.log(`gc: ${n} unreferenced blobs deleted, ${used.size} kept`);
    process.exit(0);
  }
  if (!site) { console.error('usage: node scripts/gate/replay.mjs <site> [--record] [--port N]'); process.exit(2); }
  const pi = process.argv.indexOf('--port');
  const p = await startProxy(site, { mode: process.argv.includes('--record') ? 'record' : 'replay', port: pi > 0 ? +process.argv[pi + 1] : 0, log: m => console.error(m) });
  console.log(`replay proxy for ${site} on 127.0.0.1:${p.port} (CA ${caPem})`);
  process.on('SIGINT', async () => { await p.close(); console.log(`served ${p.archive.served}, fuzzy ${p.archive.fuzzy}, misses ${p.archive.misses.length}`); process.exit(0); });
}
