// node test.js: starts the server on a free port with a temp data dir and checks ingest,
// validation, auth and the summary.
const assert = require('node:assert');
const os = require('node:os');
const fs = require('node:fs');
const path = require('node:path');

process.env.DATA_DIR = fs.mkdtempSync(path.join(os.tmpdir(), 'sarko-analytics-'));
process.env.ADMIN_KEY = 'test-admin-key-0123456789';
const { server } = require('./server.js');

server.listen(0, async () => {
  const base = `http://127.0.0.1:${server.address().port}`;
  const post = (body) => fetch(base + '/v1/events', { method: 'POST', body: JSON.stringify(body) });
  const install = 'a1b2c3d4e5f60718';
  try {
    assert.equal((await fetch(base + '/health')).status, 200);
    assert.equal((await post({ install, version: 'alpha-1', os: 'windows-10.0', events: [{ name: 'start', ms: 812.34 }, { name: 'crash', tag: 'engine.rs:42' }, { name: 'wake', ms: 11, tag: 'gpu' }] })).status, 204);
    // Unknown names and fields are dropped; a URL in a tag is rejected by the pattern.
    assert.equal((await post({ install, version: 'alpha-1', os: 'windows-10.0', events: [{ name: 'page_load', ms: 900, url: 'https://secret.example/' }, { name: 'bogus' }] })).status, 204);
    assert.equal((await post({ install, version: 'alpha-1', os: 'windows-10.0', events: [
      { name: 'log', level: 'error', sig: 'net: request failed: <url> status <n>', n: 3 },
      { name: 'log', level: 'warn', sig: 'leak https://user.example/x' },
      { name: 'log', level: 'info', sig: 'too chatty' },
      { name: 'log', level: 'error', sig: 'mail kabeer@x.y' },
    ] })).status, 204);
    assert.equal((await post({ install: 'not hex!', version: 'x', os: 'y', events: [{ name: 'start' }] })).status, 400);
    assert.equal((await post({ install, version: 'alpha-1', os: 'w', events: [] })).status, 400);
    assert.equal((await fetch(base + '/v1/summary')).status, 401);
    await new Promise((r) => setTimeout(r, 100)); // appendFile is async
    const s = await (await fetch(base + '/v1/summary', { headers: { 'x-admin-key': process.env.ADMIN_KEY } })).json();
    assert.equal(s.installs, 1);
    const v = s.versions['alpha-1'];
    assert.equal(v.starts, 1);
    assert.equal(v.crashes, 1);
    assert.equal(v.timings.start.median, 812.3);
    assert.equal(v.timings['wake:gpu'].n, 1);
    assert.equal(v.timings.page_load.n, 1);
    assert.deepEqual(s.top_crashes, [['engine.rs:42', 1]]);
    assert.equal(s.top_logs.length, 1, 'only the sanitized error signature is kept');
    assert.equal(s.top_logs[0].sig, 'error net: request failed: <url> status <n>');
    assert.equal(s.top_logs[0].count, 3);
    const stored = fs.readFileSync(fs.readdirSync(process.env.DATA_DIR).map((f) => path.join(process.env.DATA_DIR, f))[0], 'utf8');
    assert.ok(!stored.includes('secret.example'), 'URLs must never be stored');
    assert.ok(!stored.includes('user.example') && !stored.includes('kabeer@'), 'URLs/emails in log signatures are dropped');
    assert.equal((await fetch(base + '/?key=' + process.env.ADMIN_KEY)).status, 200);
    console.log('analytics tests passed');
  } finally {
    server.close();
  }
});
