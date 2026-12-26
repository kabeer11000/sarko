// Test server for the worker probes (tasks/web-apis.md): static files, WPT .any.js worker variants, WebSocket echo.
//   node server.mjs <port> [wptRoot]
// ws paths: /echo (echoes text/binary), /greet (sends "greeting" in the SAME packet as the 101),
//           /close (closes with 4001 "bye" on first message), /proto (accepts first subprotocol)
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
const port = +process.argv[2] || 8123;
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1'));
const wpt = process.argv[3] || path.join(here, '../wpt').replaceAll('\\', '/');
const types = { html: 'text/html', htm: 'text/html', js: 'text/javascript', mjs: 'text/javascript', json: 'application/json', css: 'text/css', txt: 'text/plain', xml: 'application/xml', wasm: 'application/wasm', svg: 'image/svg+xml', png: 'image/png' };
const read = (p) => { try { return fs.readFileSync(p); } catch { return null; } };
const metas = (src) => { const m = []; for (const l of src.split(/\r?\n/)) { if (!l.startsWith('//') && l.trim()) break; const x = /^\/\/\s*META:\s*([^=]+)=(.*)$/.exec(l); if (x) m.push([x[1].trim(), x[2].trim()]); } return m; };
const abs = (dir, v) => (v.startsWith('/') ? v : dir + '/' + v.replace(/^\.\//, ''));
const G = "self.GLOBAL={isWindow:()=>false,isWorker:()=>true,isShadowRealm:()=>false};\n";
function variant(url, query) {
  let m;
  if ((m = /^(.*)\.any\.(worker|sharedworker|worker-module)\.html$/.exec(url))) {
    const js = m[1] + '.any.js', src = read(wpt + js); if (!src) return null;
    const long = metas(src.toString()).some(([k, v]) => k === 'timeout' && v === 'long');
    const make = m[2] === 'worker' ? `new Worker("${m[1]}.any.worker.js${query}")` : m[2] === 'sharedworker' ? `new SharedWorker("${m[1]}.any.worker.js${query}")` : `new Worker("${m[1]}.any.worker-module.js${query}", { type: "module" })`;
    return ['text/html', `<!doctype html><meta charset=utf-8>${long ? '<meta name=timeout content=long>' : ''}<script src="/resources/testharness.js"></script><script src="/resources/testharnessreport.js"></script><div id=log></div><script>fetch_tests_from_worker(${make});</script>`];
  }
  if ((m = /^(.*)\.any\.worker(-module)?\.js$/.exec(url))) {
    const js = m[1] + '.any.js', src = read(wpt + js); if (!src) return null;
    const dir = js.slice(0, js.lastIndexOf('/'));
    const list = ['/resources/testharness.js', ...metas(src.toString()).filter(([k]) => k === 'script').map(([, v]) => abs(dir, v)), js];
    return ['text/javascript', m[2] ? `import "/g.js";\n${list.map((s) => `import "${s}";`).join('\n')}\ndone();` : `${G}${list.map((s) => `importScripts("${s}");`).join('\n')}\ndone();`];
  }
  if ((m = /^(.*)\.(any|window)\.html$/.exec(url))) {
    const js = `${m[1]}.${m[2]}.js`, src = read(wpt + js); if (!src) return null;
    const dir = js.slice(0, js.lastIndexOf('/')), mt = metas(src.toString());
    return ['text/html', `<!doctype html><meta charset=utf-8><script>self.GLOBAL={isWindow:()=>true,isWorker:()=>false,isShadowRealm:()=>false};</script><script src="/resources/testharness.js"></script><script src="/resources/testharnessreport.js"></script>${mt.filter(([k]) => k === 'script').map(([, v]) => `<script src="${abs(dir, v)}"></script>`).join('')}<div id=log></div><script src="${js}"></script>`];
  }
  return null;
}
const sub = (s) => s.replace(/\{\{(host|domains\[[^\]]*\]|hosts\[[^}]*)\}\}/g, '127.0.0.1').replace(/\{\{ports\[[^}]*\}\}/g, String(port));
let sse = 0;
const srv = http.createServer(async (rq, rs) => {
  const [url, q] = rq.url.split('?'), query = q ? '?' + q : '';
  rq.resume();
  if (url === '/g.js') { rs.writeHead(200, { 'content-type': 'text/javascript' }); return rs.end(G); }
  if (url === '/headers') return rs.end(JSON.stringify({ origin: rq.headers.origin, referer: rq.headers.referer }));
  if (url === '/sse') { rs.writeHead(200, { 'content-type': 'text/event-stream' }); rs.write('data: tick\n\n'); return; }
  if (url === '/sse-count') { sse++; rs.writeHead(200, { 'content-type': 'text/event-stream' }); return rs.end('retry: 0\n\n'); } // ends at once
  if (url === '/sse-seen') return rs.end(String(sse));
  if (url === '/slow') { await new Promise((r) => setTimeout(r, 300)); return rs.end('slow'); }
  const v = variant(url, query);
  if (v) { rs.writeHead(200, { 'content-type': v[0] }); return rs.end(v[1]); }
  const alias = { '/resources/testharnessreport.js': '/sarko-testharnessreport.js', '/resources/testdriver-vendor.js': '/sarko-testdriver-vendor.js', '/resources/WebIDLParser.js': '/resources/webidl2/lib/webidl2.js' }[url] || url;
  let b = url.startsWith('/probe/') ? read(here + url) : read(wpt + (alias.endsWith('/') ? alias + 'index.html' : alias));
  if (!b) { rs.writeHead(404); return rs.end(); }
  if (url.includes('.sub.')) b = Buffer.from(sub(b.toString()));
  const h = { 'content-type': types[url.split('.').pop()] || 'application/octet-stream', 'cache-control': 'no-store' };
  const hf = read(wpt + alias + '.headers');
  if (hf) for (const l of hf.toString().split(/\r?\n/)) { const i = l.indexOf(':'); if (i > 0) h[l.slice(0, i).trim().toLowerCase()] = l.slice(i + 1).trim(); }
  let status = 200; const pipe = new URLSearchParams(query).get('pipe') || '';
  for (const p of pipe.split('|')) { const m = /^(\w+)\((.*)\)$/.exec(p); if (!m) continue; if (m[1] === 'status') status = +m[2]; if (m[1] === 'header') { const i = m[2].indexOf(','); h[m[2].slice(0, i).trim().toLowerCase()] = m[2].slice(i + 1).trim(); } if (m[1] === 'trickle') await new Promise((r) => setTimeout(r, 1000 * Math.min(10, (m[2].match(/d([\d.]+)/g) || []).reduce((a, d) => a + +d.slice(1), 0)))); }
  rs.writeHead(status, h); rs.end(rq.method === 'HEAD' ? undefined : b);
});
const fr = (op, p) => { const n = p.length; const h = n < 126 ? Buffer.from([0x80 | op, n]) : n < 65536 ? Buffer.from([0x80 | op, 126, n >> 8, n & 255]) : (() => { const b = Buffer.alloc(10); b[0] = 0x80 | op; b[1] = 127; b.writeBigUInt64BE(BigInt(n), 2); return b; })(); return Buffer.concat([h, p]); };
srv.on('upgrade', (rq, s) => {
  s.on('error', () => {});
  const url = rq.url.split('?')[0], acc = crypto.createHash('sha1').update(rq.headers['sec-websocket-key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64');
  const pr = rq.headers['sec-websocket-protocol'];
  console.log('ws', rq.url, 'origin=' + rq.headers.origin, 'protocol=' + JSON.stringify(rq.headers['sec-websocket-protocol']), 'ua=' + (rq.headers['user-agent'] ? 'y' : 'n'));
  const head = `HTTP/1.1 101 X\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${acc}\r\n${pr && url === '/proto' ? `Sec-WebSocket-Protocol: ${pr.split(',')[0].trim()}\r\n` : ''}\r\n`;
  s.setNoDelay(true);
  s.write(url === '/greet' ? Buffer.concat([Buffer.from(head), fr(1, Buffer.from('greeting'))]) : head);
  if (url === '/huge') s.write(Buffer.from([0x82, 127, 255, 255, 255, 255, 255, 255, 255, 250])); // a frame of 2^64 - 6 bytes
  let buf = Buffer.alloc(0);
  s.on('data', (d) => {
    buf = Buffer.concat([buf, d]);
    for (;;) {
      if (buf.length < 2) return;
      const op = buf[0] & 15; let n = buf[1] & 127, i = 2;
      if (n === 126) { if (buf.length < 4) return; n = buf.readUInt16BE(2); i = 4; } else if (n === 127) { if (buf.length < 10) return; n = Number(buf.readBigUInt64BE(2)); i = 10; }
      if (buf.length < i + 4 + n) return;
      const m = buf.subarray(i, i + 4), p = Buffer.from(buf.subarray(i + 4, i + 4 + n)); for (let k = 0; k < n; k++) p[k] ^= m[k & 3];
      buf = buf.subarray(i + 4 + n);
      if (op === 8) { if (url === "/close") s.end(); else s.end(fr(8, p)); return; }
      if (op === 9) { s.write(fr(10, p)); continue; }
      if (url === '/close') { s.write(fr(8, Buffer.concat([Buffer.from([4001 >> 8, 4001 & 255]), Buffer.from('bye')]))); continue; }
      s.write(fr(op, p));
    }
  });
});
srv.listen(port, '127.0.0.1', () => console.log('listening', port));
