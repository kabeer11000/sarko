// Launching sarko and Edge for the gates, both through the replay proxy, both driven over CDP.
// sarko runs its real windowed GPU path (browser.exe, not --headless) in an off-screen,
// never-activated window (SARKO_WINDOW_POS, vendor/minifb) at display scale 1.25.
// Process tree memory/CPU comes from outside (Win32_Process) for Edge; sarko reports its own
// over Sarko.getFrameLog (same counters: private bytes, working set, CPU time).

import { spawn, execFileSync } from 'node:child_process';
import { existsSync, readFileSync, rmSync, mkdirSync, openSync, closeSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { connect, sleep } from './cdp.mjs';
import { caPem, leafSpki } from './replay.mjs';

export const SCALE = 1.25;
const EDGE = 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';

async function waitPort(file, proc, ms = 120000) {
  let failed = null;
  proc.on('error', e => { failed = e; });
  for (let t = 0; t < ms; t += 100) {
    if (failed) throw new Error(`cannot start: ${failed.message}`);
    if (proc.exitCode !== null) throw new Error(`exited with code ${proc.exitCode} before DevTools was up`);
    if (existsSync(file)) {
      const port = readFileSync(file, 'utf8').split('\n')[0].trim();
      if (port) return +port;
    }
    await sleep(100);
  }
  throw new Error('DevTools did not come up (hang at start)');
}

// Pin a process to the first 4 logical CPUs (low-power profile).
function pinFourCores(pid) {
  execFileSync('powershell', ['-NoProfile', '-Command', `(Get-Process -Id ${pid}).ProcessorAffinity = 15`], { stdio: 'ignore' });
}

// sarko: browser.exe with a private data dir; `fresh` starts with a new session, else the saved
// one is restored (cross-process revive). Resolves to { proc, cdp, data, log, exited }.
export async function launchSarko({ exe, cwd, data, proxyPort, fresh = true, lowPower = false, logFile }) {
  mkdirSync(data, { recursive: true });
  rmSync(join(data, 'DevToolsActivePort'), { force: true });
  // Light theme whatever Windows uses (pages follow it via prefers-color-scheme; Edge's
  // references are light).
  if (fresh) writeFileSync(join(data, 'ui.txt'), 'theme light\n');
  const tmp = join(data, 'tmp');
  mkdirSync(tmp, { recursive: true });
  const env = {
    ...process.env, SARKO_DATA: data, TMP: tmp, TEMP: tmp,
    // A release exe run from anywhere else installs itself over the user's copy.
    SARKO_PORTABLE: '1', SARKO_TELEMETRY: '0',
    SARKO_EXTRA_CA: caPem, SARKO_NO_DISK_CACHE: '1', SARKO_SCALE: String(SCALE),
    SARKO_WINDOW_POS: '-20000,-20000',
  };
  delete env.SARKO_JS; // the preview and the gates run SpiderMonkey
  delete env.SARKO_RENDER;
  if (lowPower) Object.assign(env, { WGPU_BACKEND: 'dx12', WGPU_ADAPTER_NAME: 'Microsoft Basic Render Driver' });
  const args = ['--remote-debugging-port=0', `--proxy-server=http://127.0.0.1:${proxyPort}`];
  if (fresh) args.push('--fresh');
  const fd = openSync(logFile, 'a');
  const proc = spawn(exe, args, { cwd, env, stdio: ['ignore', fd, fd], windowsHide: true });
  closeSync(fd);
  const exited = new Promise(r => { proc.on('exit', code => r(code)); proc.on('error', () => r(-1)); });
  if (lowPower) try { pinFourCores(proc.pid); } catch {}
  try {
    const port = await waitPort(join(data, 'DevToolsActivePort'), proc);
    const cdp = await connect(port);
    return { proc, cdp, data, exited };
  } catch (e) {
    kill(proc);
    throw e;
  }
}

// Edge: headless, own profile, through the proxy (certificate errors ignored: the proxy's CA).
// proxyPort null: Edge fetches directly (the recording pass captures over CDP Fetch, with
// Edge's own TLS: sites that turn away non-browser clients still answer); `resolve` maps
// host -> IP for names the local resolver fails on.
export async function launchEdge({ profile, proxyPort, lowPower = false, resolve = {} }) {
  rmSync(profile, { recursive: true, force: true });
  mkdirSync(profile, { recursive: true });
  const net = proxyPort ? [`--proxy-server=http://127.0.0.1:${proxyPort}`, '--proxy-bypass-list=<-loopback>', `--ignore-certificate-errors-spki-list=${leafSpki()}`, '--ignore-certificate-errors']
    : Object.keys(resolve).length ? [`--host-resolver-rules=${Object.entries(resolve).map(([h, ip]) => `MAP ${h} ${ip}`).join(',')}`] : [];
  const proc = spawn(EDGE, ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`, '--window-size=1400,1000',
    ...net, '--disable-quic', '--disable-blink-features=AutomationControlled', '--hide-scrollbars',
    '--no-first-run', '--no-default-browser-check', '--disable-background-networking', '--disable-component-update', '--disable-sync',
    '--disable-domain-reliability', '--no-pings', '--disable-features=msSmartScreenProtection,Translate,OptimizationHints,MediaRouter',
    'about:blank'], { stdio: 'ignore' });
  const exited = new Promise(r => { proc.on('exit', code => r(code)); proc.on('error', () => r(-1)); });
  if (lowPower) try { pinFourCores(proc.pid); } catch {}
  const port = await waitPort(join(profile, 'DevToolsActivePort'), proc);
  return { proc, cdp: await connect(port, { timeoutMs: 60000 }), exited };
}

// Kill one process tree we started (never by image name).
export function kill(proc) {
  if (proc.exitCode !== null) return;
  try { execFileSync('taskkill', ['/PID', String(proc.pid), '/T', '/F'], { stdio: 'ignore' }); } catch {}
}

// Private bytes, working set, private working set (MB) and CPU ms of `pid` and its descendants.
// private_ws is what Task Manager shows as "Memory"; the summed ws counts shared pages once per process.
export function treeStats(pid) {
  const out = execFileSync('powershell', ['-NoProfile', '-Command',
    '$w = @{}; Get-CimInstance Win32_PerfRawData_PerfProc_Process | ForEach-Object { $w[[int]$_.IDProcess] = $_.WorkingSetPrivate }; ' +
    'Get-CimInstance Win32_Process | ForEach-Object { "$($_.ProcessId) $($_.ParentProcessId) $($_.PrivatePageCount) $($_.WorkingSetSize) $($_.KernelModeTime) $($_.UserModeTime) $([long]$w[[int]$_.ProcessId])" }'], { encoding: 'utf8' });
  const procs = out.trim().split(/\r?\n/).map(l => l.trim().split(' ').map(Number));
  const tree = new Set([pid]);
  for (let grew = true; grew;) { grew = false; for (const [p, pp] of procs) if (tree.has(pp) && !tree.has(p)) { tree.add(p); grew = true; } }
  const mine = procs.filter(([p]) => tree.has(p));
  const sum = i => mine.reduce((s, p) => s + p[i], 0);
  return { private_mb: sum(2) / 1048576, ws_mb: sum(3) / 1048576, private_ws_mb: sum(6) / 1048576, cpu_ms: (sum(4) + sum(5)) / 1e4, at: Date.now(), processes: mine.length };
}
