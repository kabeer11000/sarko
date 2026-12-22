// What a page sees of the device in sarko (and headless Edge): viewport, screen, DPR, touch and
// pointer media features, UA client hints. Sites pick tablet/mobile layouts from these.
//   node scripts/gate/device-probe.mjs <browser.exe> [site=wikipedia]
import { join } from 'node:path';
import { mkdirSync, rmSync, readFileSync } from 'node:fs';
import { launchSarko, launchEdge, kill } from './browsers.mjs';
import { evaluate, sleep } from './cdp.mjs';
import { startProxy, ARCHIVES } from './replay.mjs';

const [exe, siteName = 'wikipedia'] = process.argv.slice(2);
const index = JSON.parse(readFileSync(join(ARCHIVES, siteName, 'index.json'), 'utf8'));
const url = (index.url || Object.keys(index.entries)[0]).replace(/^[A-Z]+ /, '');
const PROBE = `(() => {
  const mq = (q) => matchMedia(q).matches;
  return {
    ua: navigator.userAgent, platform: navigator.platform, mobileHint: navigator.userAgentData ? navigator.userAgentData.mobile : 'n/a',
    uaPlatform: navigator.userAgentData ? navigator.userAgentData.platform : 'n/a',
    inner: [innerWidth, innerHeight], outer: [outerWidth, outerHeight], screen: [screen.width, screen.height, screen.availWidth, screen.availHeight],
    dpr: devicePixelRatio, docWidth: document.documentElement.clientWidth,
    maxTouchPoints: navigator.maxTouchPoints, ontouchstart: 'ontouchstart' in window, TouchEvent: typeof TouchEvent,
    pointerFine: mq('(pointer: fine)'), pointerCoarse: mq('(pointer: coarse)'), anyCoarse: mq('(any-pointer: coarse)'), anyFine: mq('(any-pointer: fine)'),
    hover: mq('(hover: hover)'), anyHover: mq('(any-hover: hover)'), noHover: mq('(hover: none)'),
    w1024: mq('(min-width: 1024px)'), w1200: mq('(min-width: 1200px)'), w1280: mq('(min-width: 1280px)'),
    orientation: screen.orientation ? screen.orientation.type : 'n/a', landscape: mq('(orientation: landscape)'),
  };
})()`;

const page = async (cdp) => {
  const { targetInfos } = await cdp.send('Target.getTargets');
  const t = targetInfos.find(t => t.type === 'page');
  const { sessionId: s } = await cdp.send('Target.attachToTarget', { targetId: t.targetId, flatten: true });
  await cdp.send('Page.enable', {}, s);
  const loaded = cdp.once('Page.loadEventFired', s, 30000);
  await cdp.send('Page.navigate', { url }, s);
  await loaded;
  await sleep(1500);
  return evaluate(cdp, s, PROBE);
};

const dir = 'E:/Software/sarko/target-agents/gate-runs/device-probe';
rmSync(dir, { recursive: true, force: true });
mkdirSync(dir, { recursive: true });
const p = await startProxy(siteName, { mode: 'replay' });
const out = {};
try {
  const b = await launchSarko({ exe, cwd: process.cwd(), data: join(dir, 'data'), proxyPort: p.port, logFile: join(dir, 'browser.log') });
  try { out.sarko = await page(b.cdp); } finally { kill(b.proc); }
  const e = await launchEdge({ profile: join(dir, 'edge'), proxyPort: p.port });
  try { out.edge = await page(e.cdp); } finally { kill(e.proc); }
} finally { await p.close(); }
for (const k of Object.keys(out.sarko || {})) {
  const a = JSON.stringify(out.sarko[k]), b = JSON.stringify(out.edge?.[k]);
  console.log(`${a === b ? ' ' : '*'} ${k.padEnd(15)} sarko ${a}   edge ${b}`);
}
