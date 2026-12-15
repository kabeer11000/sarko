// Playwright / Puppeteer smoke test against sarko's CDP server (tasks/devtools.md).
//
//   npm install --prefix <dir on E:> playwright-core puppeteer-core   (npm_config_cache on E:)
//   NODE_PATH=<dir>/node_modules node tools/cdp-smoke/smoke.mjs <browser.exe> [playwright|puppeteer|both]
//
// Starts `browser --headless --remote-debugging-port=0` with a scratch SARKO_DATA next to the
// exe, connects with playwright-core `chromium.connectOverCDP` and/or puppeteer-core
// `connect`, and drives the cdp.html fixture: goto, evaluate, locator click, fill, screenshot.
import { spawn } from 'node:child_process';
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const require = createRequire(path.join(process.cwd(), 'noop.js'));
const exe = process.argv[2];
const which = process.argv[3] || 'both';
if (!exe) {
  console.error('usage: node smoke.mjs <browser.exe> [playwright|puppeteer|both]');
  process.exit(2);
}
const fixture = pathToFileURL(path.resolve('spikes/blitz-arena/tests/cdp.html')).href;
let failed = 0;
const check = (name, ok, detail) => {
  console.log(`  ${ok ? 'PASS' : 'FAIL'} ${name}${ok ? '' : ': ' + detail}`);
  if (!ok) failed++;
};

async function start() {
  const data = path.join(path.dirname(exe), 'cdp-smoke-data');
  fs.rmSync(data, { recursive: true, force: true });
  fs.mkdirSync(data, { recursive: true });
  const child = spawn(exe, ['--headless', '--remote-debugging-port=0'], { env: { ...process.env, SARKO_DATA: data }, stdio: 'ignore' });
  const file = path.join(data, 'DevToolsActivePort');
  for (let i = 0; i < 600 && !fs.existsSync(file); i++) await new Promise((r) => setTimeout(r, 50));
  const port = fs.readFileSync(file, 'utf8').split('\n')[0].trim();
  return { child, port };
}

async function playwright() {
  console.log('playwright-core connectOverCDP');
  const { chromium } = require('playwright-core');
  const { child, port } = await start();
  try {
    const browser = await chromium.connectOverCDP(`http://127.0.0.1:${port}`, { timeout: 30000 });
    const context = browser.contexts()[0];
    const page = context.pages()[0] || (await context.newPage());
    const res = await page.goto(fixture, { timeout: 30000 });
    check('goto', res === null || res.ok(), res && res.status());
    check('title', (await page.title()) === 'CDP fixture', await page.title());
    check('evaluate', (await page.evaluate(() => 6 * 7)) === 42, '');
    await page.click('#btn', { timeout: 10000 });
    check('click', (await page.evaluate(() => window.clicks)) === 1, await page.evaluate(() => window.clicks));
    await page.fill('#inp', 'hello', { timeout: 10000 });
    check('fill', (await page.inputValue('#inp')) === 'hello', await page.inputValue('#inp'));
    const png = await page.screenshot({ timeout: 10000 });
    check('screenshot', png.length > 1000 && png[0] === 0x89, png.length);
    await browser.close();
  } catch (e) {
    check('playwright', false, e.message.split('\n').slice(0, 6).join(' | '));
  } finally {
    child.kill();
  }
}

async function puppeteer() {
  console.log('puppeteer-core connect');
  const pp = require('puppeteer-core');
  const { child, port } = await start();
  try {
    const browser = await pp.connect({ browserURL: `http://127.0.0.1:${port}`, protocolTimeout: 30000 });
    const pages = await browser.pages();
    const page = pages[0] || (await browser.newPage());
    await page.goto(fixture, { waitUntil: 'load', timeout: 30000 });
    check('title', (await page.title()) === 'CDP fixture', await page.title());
    check('evaluate', (await page.evaluate(() => 6 * 7)) === 42, '');
    await page.click('#btn');
    check('click', (await page.evaluate(() => window.clicks)) === 1, await page.evaluate(() => window.clicks));
    await page.type('#inp', 'abc');
    check('type', (await page.$eval('#inp', (e) => e.value)) === 'abc', await page.$eval('#inp', (e) => e.value));
    const png = await page.screenshot();
    check('screenshot', png.length > 1000, png.length);
    await browser.close();
  } catch (e) {
    check('puppeteer', false, e.message.split('\n').slice(0, 6).join(' | '));
  } finally {
    child.kill();
  }
}

if (which !== 'puppeteer') await playwright();
if (which !== 'playwright') await puppeteer();
console.log(failed ? `cdp smoke: ${failed} failed` : 'cdp smoke: all passed');
process.exit(failed ? 1 : 0);
