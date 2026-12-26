// What a realm of any kind can read of http://bank.test. Loaded by the page, its frames and
// workers; `readAll(origin)` resolves with the list of failures ([] = as Fetch says). `origin` is
// what the realm's Origin header must say. Runs in a worker by itself (?origin=..).
self.readAll = async function (origin, port) {
  const bank = 'http://bank.test:' + port, bad = [];
  const is = (name, got, want) => { if (JSON.stringify(got) !== JSON.stringify(want)) bad.push(`${name}: got ${JSON.stringify(got)}, want ${JSON.stringify(want)}`); };
  const get = (q, init) => fetch(bank + '/secret' + q, init).then(async (r) => `${r.type} ${await r.text()}`, (e) => e.name);
  is('no allow-origin', await get(''), 'TypeError');
  is('with credentials', await get('?allow=*&cred', { credentials: 'include' }), 'TypeError');
  is('of another origin', await get('?allow=http://other.test'), 'TypeError');
  is('public', await get('?allow=*'), `cors secret cookie=- origin=${origin}`);
  // Cross-site: the bank's cookies are Lax and Strict, so not even an allowed request has them.
  is('allowed', await get('?allow=origin&cred', { credentials: 'include' }), `cors secret cookie=- origin=${origin}`);
  is('same-origin mode', await get('?allow=*', { mode: 'same-origin' }), 'TypeError');
  is('no-cors', await fetch(bank + '/secret', { mode: 'no-cors', credentials: 'include' }).then(async (r) => [r.type, r.status, r.url, r.body, [...r.headers].length, await r.text()]), ['opaque', 0, '', null, 0, '']);
  // A page cannot say who it is.
  is('forged', await get('?allow=origin&pre', { headers: { Origin: 'http://bank.test', 'sarko-client': 'http://bank.test:' + port + '|0|cors include|', 'x-custom': '1' } }), `cors secret cookie=- origin=${origin}`);
  const each = Headers.prototype.forEach;
  Headers.prototype.forEach = function (f) { f(bank, 'origin'); f(bank + '|0|cors include follow 0|', 'sarko-client'); each.call(this, f); };
  is('forged below', await get('?allow=origin'), `cors secret cookie=- origin=${origin}`);
  Headers.prototype.forEach = each;
  // Whether something is in the cache is not for another origin to ask (the constructor refuses it).
  const kept = bank + '/cached/' + Math.random() + '?allow=*', stored = () => fetch(kept).then((r) => r.text(), (e) => e.name);
  is('cached', await stored(), '- cookie=-');
  Headers.prototype.forEach = function (f) { f('only-if-cached', 'sarko-cache-mode'); each.call(this, f); };
  is('forged only-if-cached', await stored(), 'TypeError');
  Headers.prototype.forEach = each;
  // Headers, preflight, redirects.
  is('exposed', await fetch(bank + '/secret?allow=*').then((r) => [r.headers.get('x-secret'), r.headers.get('content-type')]), [null, 'text/plain']);
  is('exposed x-secret', await fetch(bank + '/secret?allow=*&expose=x-secret').then((r) => r.headers.get('x-secret')), 'token');
  const id = Math.random();
  is('PUT refused', await get('/' + id + '?allow=*', { method: 'PUT' }), 'TypeError');
  const seen = await (await fetch(bank + '/seen')).json();
  is('PUT not sent', seen.filter((s) => s.endsWith(id)), ['OPTIONS /secret/' + id]);
  is('PUT allowed', await get('?allow=*&pre', { method: 'PUT', body: 'x', headers: { 'x-custom': 'a' } }), `cors secret cookie=- origin=${origin}`);
  const own = 'http://evil.test:' + port;
  if (origin !== 'null') is('redirect', await fetch(own + '/go?to=' + encodeURIComponent(bank + '/secret')).then((r) => r.text(), (e) => e.name), 'TypeError');
  is('tainted', await fetch(bank + '/go?allow=*&to=' + encodeURIComponent(own + '/secret?allow=*')).then(async (r) => [r.type, r.redirected, await r.text()], (e) => e.name), ['cors', true, 'secret cookie=- origin=null']);
  // XMLHttpRequest, also synchronous.
  const xhr = (q, async, cred) => new Promise((done) => {
    const x = new XMLHttpRequest();
    x.open('GET', bank + '/secret' + q, async);
    x.withCredentials = !!cred;
    x.onload = () => done(`${x.status} ${x.responseText} ${x.getResponseHeader('x-secret')}`);
    x.onerror = () => done('error');
    try { x.send(); } catch (e) { done(e.name); }
  });
  is('xhr', [await xhr('', true), await xhr('?allow=*', true, true)], ['error', 'error']);
  is('xhr allowed', await xhr('?allow=*', true), `200 secret cookie=- origin=${origin} null`);
  is('sync xhr', [await xhr('', false), await xhr('?allow=*', false, true)], ['NetworkError', 'NetworkError']);
  is('sync xhr allowed', await xhr('?allow=*', false), `200 secret cookie=- origin=${origin} null`);
  is('file', await fetch('file:///C:/Windows/win.ini').then(() => 'read', (e) => e.name), 'TypeError');
  if (self.importScripts) {
    // Any origin's script runs, without the user's cookies; what is not one, or throws, stays secret.
    importScripts(bank + '/lib.js');
    is('importScripts', self.lib, 'cookie=-');
    const err = (u) => { try { importScripts(bank + u); return 'ran'; } catch (e) { return /secret"|Error: secret/.test(String(e)) ? 'leak: ' + e : e.name; } };
    is('importScripts of data', [err('/json'), err('/throws.js')], ['NetworkError', 'NetworkError']);
    // Nor does the message say what is there: data, nothing (404), no such host, or a script that throws.
    const why = (u) => { try { importScripts(u); return 'ran'; } catch (e) { return e.message.replaceAll(u, 'URL'); } };
    const said = [bank + '/json', bank + '/missing.js', 'http://bank.test:1/x.js', bank + '/throws.js'].map(why);
    is('importScripts says', [...new Set(said)], ["Failed to execute 'importScripts': The script at 'URL' failed to load."]);
  } else {
    is('module of data', await import(bank + '/json', { with: { type: 'json' } }).then(() => 'read', (e) => e.name), 'TypeError');
  }
  return bad;
};
if (self.importScripts) onmessage = (e) => readAll(...e.data).then((bad) => postMessage(bad), (x) => postMessage(['threw ' + x]));
