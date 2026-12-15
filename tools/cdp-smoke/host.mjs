// CDP through sarko-host (embedders): a view created over the embedding protocol is a CDP
// target; puppeteer-core attaches to it, evaluates and takes a screenshot (tasks/devtools.md).
//
//   NODE_PATH=<dir>/node_modules node tools/cdp-smoke/host.mjs <sarko_host.exe>
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const require = createRequire(path.join(process.cwd(), 'noop.js'));
const exe = process.argv[2];
const { SarkoHost } = await import(pathToFileURL(path.resolve('spikes/blitz-arena/embed-js/sarko.mjs')).href);
const pp = require('puppeteer-core');
const dataDir = path.join(path.dirname(exe), 'cdp-host-data');
fs.rmSync(dataDir, { recursive: true, force: true });
const host = await SarkoHost.spawn(exe, { dataDir, args: ['--remote-debugging-port', '0'] });
let failed = 0;
const check = (name, ok, detail) => {
  console.log(`  ${ok ? 'PASS' : 'FAIL'} ${name}${ok ? '' : ': ' + detail}`);
  if (!ok) failed++;
};
try {
  const fixture = pathToFileURL(path.resolve('spikes/blitz-arena/tests/cdp.html')).href;
  await host.createView({ url: fixture, rect: { x: 0, y: 0, width: 640, height: 360 }, target: 'shared_memory' });
  const port = fs.readFileSync(path.join(dataDir, 'DevToolsActivePort'), 'utf8').split('\n')[0].trim();
  const browser = await pp.connect({ browserURL: `http://127.0.0.1:${port}`, protocolTimeout: 30000 });
  const page = (await browser.pages())[0];
  for (let i = 0; i < 100 && (await page.evaluate(() => document.title).catch(() => '')) !== 'CDP fixture'; i++) await new Promise((r) => setTimeout(r, 100));
  check('evaluate in a host view', (await page.evaluate(() => document.title)) === 'CDP fixture', await page.evaluate(() => document.title));
  const png = await page.screenshot();
  check('screenshot of a host view', png.length > 1000, png.length);
  browser.disconnect();
} catch (e) {
  check('host', false, e.message.split('\n').slice(0, 4).join(' | '));
}
await host.close();
process.exit(failed ? 1 : 0);
