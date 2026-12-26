// Video frames keep reaching the screen while a script holds the page thread (the render thread
// draws them, src/render/video.rs). Own off-screen window, muted, no input sent. GPU only.
//   node scripts/gate/video-blocked.mjs <browser.exe> [--block-ms 2500]
import { copyFileSync, mkdirSync, rmSync } from 'node:fs';
import { resolve } from 'node:path';
import { launchSarko, kill } from './browsers.mjs';

const exe = process.argv[2];
if (!exe) throw new Error('usage: video-blocked.mjs <browser.exe> [--block-ms n]');
const i = process.argv.indexOf('--block-ms');
const block = i > 0 ? +process.argv[i + 1] : 2500;
Object.assign(process.env, { SARKO_PORTABLE: '1', SARKO_TELEMETRY: '0' });
const repo = resolve(import.meta.dirname, '../..');
const media = `${repo}/spikes/blitz-arena/tests/media`;
const work = `${repo}/target-agents/video-blocked`;
const sleep = ms => new Promise(r => setTimeout(r, ms));
rmSync(work, { recursive: true, force: true });
mkdirSync(work, { recursive: true });
for (const f of ['play.html', 'clip.mp4', 'mse-open.html', 'seg.js']) copyFileSync(`${media}/${f}`, `${work}/${f}`);

let failed = false;
// The clip is 4 s and `loop` needs page script, so the block has to end before it does.
for (const page of ['play.html', 'mse-open.html']) {
  const s = await launchSarko({ exe: resolve(exe), cwd: work, data: `${work}/data`, proxyPort: 9, logFile: `${work}/browser.log` });
  try {
    const { targetInfos } = await s.cdp.send('Target.getTargets');
    const { sessionId } = await s.cdp.send('Target.attachToTarget', { targetId: targetInfos.find(t => t.type === 'page').targetId, flatten: true });
    const ev = async e => (await s.cdp.send('Runtime.evaluate', { expression: e, returnByValue: true }, sessionId)).result.value;
    await s.cdp.send('Page.navigate', { url: `file:///${work}/${page}` }, sessionId);
    await sleep(4000); // the GPU renderer opens after the first frames
    await ev(`var v = document.getElementById('v'); v.muted = true; v.pause(); v.currentTime = 0; v.play(); 1`);
    await sleep(500);
    const t0 = Date.now();
    await ev(`setTimeout(function () { var t = Date.now(); while (Date.now() - t < ${block}); }, 100), 1`);
    await sleep(block + 1500);
    const log = await s.cdp.send('Sarko.getFrameLog', { sinceUs: t0 * 1000 }, sessionId);
    if (!log.renderer?.startsWith('gpu')) {
      console.log(`SKIP ${page}: no GPU renderer (${log.renderer})`);
      continue;
    }
    const inside = (log.video || []).filter(([at]) => at >= (t0 + 400) * 1000 && at < (t0 + block) * 1000);
    const fps = inside.length / ((block - 400) / 1000);
    const lag = inside.map(v => v[1]).sort((a, b) => a - b)[Math.floor(inside.length * 0.95)] ?? NaN;
    const ok = fps > 24 && lag < 50;
    failed ||= !ok;
    console.log(`${ok ? 'PASS' : 'FAIL'} ${page}: ${fps.toFixed(1)} video frames/s while blocked, lag p95 ${lag} ms`);
  } finally {
    kill(s.proc);
    await s.exited;
  }
}
process.exit(failed ? 1 : 0);
