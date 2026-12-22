// Replay probe: load an archived site (scripts/gate/replay.mjs, no live network) in sarko's
// windowed path (parked off-screen, like the gate) and print expressions evaluated in the page
// every --every ms until --secs, plus JS errors from the log. The way to narrow a gate failure.
//
//   node tools/compat/rprobe.mjs <browser.exe> <site> [expr|@file]... [--secs=20] [--every=5000]
import { join, resolve } from 'node:path';
import { mkdirSync, rmSync, readFileSync } from 'node:fs';
import { launchSarko, kill } from '../../scripts/gate/browsers.mjs';
import { evaluate, sleep } from '../../scripts/gate/cdp.mjs';
import { startProxy, ARCHIVES } from '../../scripts/gate/replay.mjs';

const argv = process.argv.slice(2);
const opt = (k, d) => +(argv.find(a => a.startsWith(`--${k}=`))?.split('=')[1] ?? d);
const [exe, site, ...exprs] = argv.filter(a => !a.startsWith('--'));
const index = JSON.parse(readFileSync(join(ARCHIVES, site, 'index.json'), 'utf8'));
const url = (index.url || Object.keys(index.entries)[0]).replace(/^[A-Z]+ /, '');
const dir = join('E:/Software/sarko/target-agents/gate-runs', `rprobe-${site}`);
rmSync(dir, { recursive: true, force: true });
mkdirSync(dir, { recursive: true });
const ex = exprs.map(e => e.startsWith('@') ? readFileSync(e.slice(1), 'utf8') : e);

const p = await startProxy(site, { mode: 'replay' });
const b = await launchSarko({ exe: resolve(exe), cwd: process.cwd(), data: join(dir, 'data'), proxyPort: p.port, logFile: join(dir, 'browser.log') });
const { cdp } = b;
try {
  const { targetInfos } = await cdp.send('Target.getTargets');
  const t = targetInfos.find(t => t.type === 'page');
  const { sessionId: s } = await cdp.send('Target.attachToTarget', { targetId: t.targetId, flatten: true });
  const t0 = Date.now();
  await cdp.send('Page.navigate', { url }, s);
  while (Date.now() - t0 < opt('secs', 20) * 1000 && b.proc.exitCode === null) {
    await sleep(opt('every', 5000));
    const at = ((Date.now() - t0) / 1000).toFixed(1);
    for (const e of ex) {
      const t1 = Date.now();
      const v = await evaluate(cdp, s, e, 30000).catch(err => `ERR ${err.message}`);
      console.log(`[${at}s +${Date.now() - t1}ms] ${e.slice(0, 60)} => ${JSON.stringify(v)?.slice(0, 2000)}`);
    }
  }
  if (argv.includes('--shot')) {
    const { data } = await cdp.send('Page.captureScreenshot', { format: 'png' }, s, 30000);
    const f = join(dir, 'shot.png');
    (await import('node:fs')).writeFileSync(f, Buffer.from(data, 'base64'));
    console.log('shot', f);
  }
} finally {
  kill(b.proc);
  await p.close();
  console.log('misses', p.misses ?? '?', 'log', join(dir, 'browser.log'));
}
