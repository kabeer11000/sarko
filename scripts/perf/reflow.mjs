// Forced-reflow micro benchmark (tests/reflow-bench.html) in sarko and headless Edge.
//   node scripts/perf/reflow.mjs <work dir> <runs> [label=browser.exe ...]
// "edge" is a label of its own. Prints median us per write+read pair. SARKO_* pass through;
// QUERY adds to the URL (e.g. QUERY=case=text&n=2000).
import { createServer } from 'node:http';
import { readFileSync, mkdirSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { evaluate, sleep } from '../gate/cdp.mjs';
import { launchSarko, launchEdge, kill, SCALE } from '../gate/browsers.mjs';

const [work, runs, ...builds] = process.argv.slice(2);
mkdirSync(work, { recursive: true });
const repo = resolve(import.meta.dirname, '../..');
const page = readFileSync(join(repo, 'spikes/blitz-arena/tests/reflow-bench.html'));
const server = createServer((_q, r) => { r.setHeader('content-type', 'text/html'); r.end(page); });
await new Promise(ok => server.listen(0, '127.0.0.1', ok));
const url = `http://127.0.0.1:${server.address().port}/?${process.env.QUERY || ''}`;
process.env.SARKO_PORTABLE = '1';
process.env.SARKO_TELEMETRY = '0';

async function once(label, exe, k) {
  const dir = join(work, `${label}-${k}`);
  const b = label === 'edge' ? await launchEdge({ profile: dir })
    : await launchSarko({ exe: resolve(exe), cwd: repo, data: dir, proxyPort: server.address().port, logFile: join(work, `${label}-${k}.log`) });
  try {
    const { targetInfos } = await b.cdp.send('Target.getTargets');
    const t = targetInfos.find(t => t.type === 'page');
    const { sessionId: s } = await b.cdp.send('Target.attachToTarget', { targetId: t.targetId, flatten: true });
    if (label === 'edge') await b.cdp.send('Emulation.setDeviceMetricsOverride', { width: 1100, height: 750, deviceScaleFactor: SCALE, mobile: false }, s);
    await b.cdp.send('Page.navigate', { url }, s);
    for (let i = 0; i < 300; i++) {
      await sleep(200);
      const r = await evaluate(b.cdp, s, '[window.__result || null, innerWidth, innerHeight]', 60000).catch(() => null);
      if (r?.[0]) return { ...r[0], viewport: `${r[1]}x${r[2]}` };
    }
    throw new Error('no result');
  } finally { kill(b.proc); await sleep(500); }
}

const all = {};
for (let k = 0; k < +runs; k++) {
  for (const spec of builds) {
    const [label, exe] = spec.split('=');
    const r = await once(label, exe, k);
    (all[label] ||= []).push(r);
    process.stderr.write(`${label} ${k} ${JSON.stringify(r)}\n`);
  }
}
for (const [label, rs] of Object.entries(all)) {
  const med = {};
  for (const key of Object.keys(rs[0])) {
    const v = rs.map(r => r[key]).sort((a, b) => a - b);
    med[key] = v[v.length >> 1];
  }
  console.log(label, JSON.stringify(med));
}
server.close();
process.exit(0);
