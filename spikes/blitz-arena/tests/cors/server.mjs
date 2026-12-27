// Three origins on one port for the CORS test (run.sh maps the names to 127.0.0.1):
// bank.test (the victim: /login sets a cookie, /secret shows it), api.bank.test (same site,
// another origin) and evil.test (the page). node server.mjs <port>
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
const port = +process.argv[2] || 8124, here = path.dirname(fileURLToPath(import.meta.url));
const types = { html: 'text/html', js: 'text/javascript' };
const pixel = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGP476AARAwQCgAp7gV9rRjazwAAAABJRU5ErkJggg==', 'base64'); // 2x2, #ff4020
const seen = []; // "METHOD path" of what reached bank.test, for /seen
const cookie = (rq) => rq.headers.cookie || '-';
http.createServer(async (rq, rs) => {
  rq.resume();
  const u = new URL(rq.url, 'http://' + rq.headers.host), q = u.searchParams, origin = rq.headers.origin || '-';
  if (u.hostname.endsWith('bank.test')) seen.push(`${rq.method} ${u.pathname}${rq.headers.authorization ? ' authorization' : ''}`);
  // ?allow=* | origin | none, &cred, &expose=.., &type=.., &pre (answers the preflight)
  const h = { 'content-type': q.get('type') || 'text/plain', 'x-secret': 'token' };
  const allow = q.get('allow');
  if (allow) h['access-control-allow-origin'] = allow === 'origin' ? origin : allow;
  if (q.has('cred')) h['access-control-allow-credentials'] = 'true';
  if (q.has('expose')) h['access-control-expose-headers'] = q.get('expose');
  if (q.has('pre')) h['access-control-allow-headers'] = 'x-custom, content-type, authorization';
  if (q.has('pre')) h['access-control-allow-methods'] = 'PUT';
  const send = (status, body, more) => { rs.writeHead(status, { ...h, ...more }); rs.end(rq.method === 'HEAD' ? undefined : body); };
  if (q.has('wait')) await new Promise((r) => setTimeout(r, +q.get('wait')));
  if (u.pathname === '/pixel.png') return send(200, pixel, { 'content-type': 'image/png' });
  if (u.pathname === '/login') return send(200, 'in', { 'set-cookie': ['sid=lax; Path=/', 'strict=1; Path=/; SameSite=Strict'] });
  if (u.pathname === '/secret') return send(200, `secret cookie=${cookie(rq)} origin=${origin}`);
  if (u.pathname === '/json') return send(200, '{"secret":1}', { 'content-type': 'application/json' });
  if (u.pathname === '/lib.js') return send(200, `self.lib = ${JSON.stringify('cookie=' + cookie(rq))};`, { 'content-type': 'text/javascript' });
  if (u.pathname === '/throws.js') return send(200, 'throw new Error("secret");', { 'content-type': 'text/javascript' });
  // Cacheable: what the request said of its user (header or cookie), fresh for a minute; /etag* only
  // once a 304 has said so; /swr* stale at once, with a minute to revalidate in the background.
  const who = `${rq.headers['x-custom'] || '-'} cookie=${cookie(rq)}`;
  if (u.pathname.startsWith('/cached')) return send(200, who, { 'cache-control': 'max-age=60' });
  if (u.pathname.startsWith('/etag')) return rq.headers['if-none-match'] ? send(304, '', { 'cache-control': 'max-age=60', etag: '"1"' }) : send(200, who, { 'cache-control': 'no-cache', etag: '"1"' });
  if (u.pathname.startsWith('/swr')) return send(200, who, { 'cache-control': 'max-age=0, stale-while-revalidate=60' });
  if (u.pathname === '/logout') return send(200, 'out', { 'set-cookie': ['sid=; Path=/; Max-Age=0', 'strict=; Path=/; Max-Age=0'] });
  if (/^\/r[12]$/.test(u.pathname)) return send(302, '', { location: `http://bank.test:${port}/secret` });
  if (u.pathname === '/own.txt') return send(200, 'own');
  if (u.pathname === '/go') return send(302, '', { location: q.get('to') });
  if (u.pathname === '/seen') return send(200, JSON.stringify(seen), { 'access-control-allow-origin': '*', 'cache-control': 'no-store' });
  const f = path.join(here, path.basename(u.pathname));
  if (!fs.existsSync(f)) return send(404, '');
  // reader.js as a script and as a module worker's script; index.html and frame.html as documents.
  send(200, fs.readFileSync(f), { 'content-type': types[f.split('.').pop()] || 'text/plain', 'cache-control': 'no-store' });
}).listen(port, '127.0.0.1');
