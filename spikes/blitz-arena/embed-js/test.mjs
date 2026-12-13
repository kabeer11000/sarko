// End-to-end test embedder: a stand-in embedder window (sarko-host --test-parent), one
// sarko-host with two views side by side in it, navigation, hibernate/revive (explicit and
// by the host's idle policy), resize, PNG captures. Never sends input to the desktop.
//
//   node embed-js/test.mjs [path\to\sarko-host.exe] [--hidden]
//   bun  embed-js/test.mjs [path\to\sarko-host.exe] [--hidden]

import { spawn } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { SarkoHost } from './sarko.mjs'

const here = path.dirname(fileURLToPath(import.meta.url))
const exe = process.argv.slice(2).find((a) => a.endsWith('.exe')) ?? path.resolve(here, '../../../target/release/sarko-host.exe')
const hidden = process.argv.includes('--hidden')
const runtime = typeof Bun !== 'undefined' ? `bun ${Bun.version}` : `node ${process.version}`
const outDir = path.join(here, 'out')
fs.mkdirSync(outDir, { recursive: true })

let failures = 0
const check = (ok, what) => {
  console.log(`  [${ok ? 'ok' : 'FAIL'}] ${what}`)
  if (!ok) failures++
}
const once = (emitter, event, pred = () => true, ms = 20000) =>
  new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`timed out waiting for ${event}`)), ms)
    const on = (e) => {
      if (!pred(e)) return
      clearTimeout(timer)
      emitter.off(event, on)
      resolve(e)
    }
    emitter.on(event, on)
  })
const loaded = (s) => !s.loading
// Some pages settle on their second frame (first-layout effects), so compare against a
// capture that repeats itself.
const stableCapture = async (view) => {
  let prev = (await view.capture()).png_base64
  for (let i = 0; i < 5; i++) {
    const next = (await view.capture()).png_base64
    if (next === prev) return next
    prev = next
  }
  return prev
}

console.log(`sarko embed test (${runtime}, ${exe})`)

// 1. The stand-in embedder window (in Panes this is the BrowserWindow's HWND).
const parentProc = spawn(exe, ['--test-parent', ...(hidden ? ['--hidden'] : [])], { stdio: ['pipe', 'pipe', 'inherit'], windowsHide: true })
const hwnd = await new Promise((resolve, reject) => {
  let text = ''
  parentProc.stdout.on('data', (d) => {
    text += d
    const nl = text.indexOf('\n')
    if (nl >= 0) resolve(JSON.parse(text.slice(0, nl)).hwnd)
  })
  parentProc.once('exit', () => reject(new Error('test parent exited')))
})
console.log(`  parent window hwnd ${hwnd}`)

// 2. The host, with a scratch profile folder and a 1 s idle policy.
const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'sarko-embed-'))
const page = path.join(dataDir, 'page.html')
fs.writeFileSync(page, `<!doctype html><title>Local page</title><body style="font-family:sans-serif;margin:24px">
<h1>Local page</h1><p>Loaded from disk by sarko-host.</p><div style="height:400px;background:linear-gradient(#2457c5,#f3f4f8)"></div></body>`)
const pageUrl = 'file:///' + page.replaceAll('\\', '/')
let t0 = performance.now()
const host = await SarkoHost.spawn(exe, { dataDir, idleSecs: 1 })
const startupMs = performance.now() - t0
check(host.info.protocol === 1, `host up in ${startupMs.toFixed(0)} ms (pid ${host.info.pid}, protocol ${host.info.protocol})`)
host.on('crashed', (e) => check(false, `view ${e.view} crashed: ${e.reason}`))

try {
  t0 = performance.now()
  const a = await host.createView({ url: 'about:blitz', parent: hwnd, rect: { x: 8, y: 8, width: 600, height: 680 } })
  const b = await host.createView({ url: 'https://example.com/', parent: hwnd, rect: { x: 616, y: 8, width: 600, height: 680 } })
  await Promise.all([a.waitFor(loaded), b.waitFor(loaded)])
  console.log(`  two views loaded in ${(performance.now() - t0).toFixed(0)} ms: "${a.state.title}" | "${b.state.title}"`)
  check(a.state.title === 'New tab', 'view a shows the start page')
  check(b.state.url.startsWith('https://example.com'), `view b at ${b.state.url}${b.state.title === 'Problem loading page' ? ' (offline: error page)' : ''}`)

  // Navigation and history.
  await a.navigate(pageUrl)
  await a.waitFor((s) => loaded(s) && s.title === 'Local page')
  check(a.state.can_go_back && !a.state.can_go_forward, 'navigate: can_go_back')
  await a.goBack()
  await a.waitFor((s) => loaded(s) && s.title === 'New tab')
  check(a.state.can_go_forward, 'go_back: back on the start page, can_go_forward')

  // Captures.
  const capA = await stableCapture(a)
  const capB = await stableCapture(b)
  check(capA.length > 1000 && capB.length > 1000, `captured both views (${capA.length} / ${capB.length} base64 bytes)`)

  // Explicit hibernate / revive.
  const hib = await a.hibernate()
  check(a.state.hibernated, `hibernate_view a: ${(hib.bytes / 1048576).toFixed(2)} MB in ${hib.ms.toFixed(1)} ms`)
  const rev = await a.revive()
  check(!a.state.hibernated, `revive_view a: ${rev.ms.toFixed(3)} ms`)
  check((await a.capture()).png_base64 === capA, 'view a pixels identical after revive')

  // Host policy: a hidden view hibernates after the idle time; showing it revives it.
  const hibB = once(b, 'hibernated')
  await b.setVisible(false)
  const eh = await hibB
  check(eh.reason === 'idle', `hidden view b hibernated by policy: ${(eh.bytes / 1048576).toFixed(2)} MB in ${eh.ms.toFixed(1)} ms`)
  const revB = once(b, 'revived')
  await b.setVisible(true)
  const er = await revB
  check(!b.state.hibernated, `showing view b revived it in ${er.ms.toFixed(3)} ms`)
  const afterB = (await b.capture()).png_base64
  if (afterB !== capB) { fs.writeFileSync(path.join(outDir, 'b-before.png'), Buffer.from(capB, 'base64')); fs.writeFileSync(path.join(outDir, 'b-after.png'), Buffer.from(afterB, 'base64')) }
  check(afterB === capB, 'view b pixels identical after policy hibernate + revive')

  // Geometry: swap sides, different sizes.
  await a.setRect({ x: 616, y: 8, width: 600, height: 400 })
  await b.setRect({ x: 8, y: 8, width: 600, height: 680 })
  const ca = await a.capture({ path: path.join(outDir, 'a.png') })
  const cb = await b.capture({ path: path.join(outDir, 'b.png') })
  check(ca.width === 600 && ca.height === 400 && fs.statSync(ca.path).size > 0, `set_rect + capture to ${ca.path} (${ca.render_ms.toFixed(0)} ms render)`)
  check(fs.statSync(cb.path).size > 0, `capture to ${cb.path}`)
  const all = await host.getState()
  check(all.length === 2, `get_state lists ${all.length} views, arena ${(all[0].arena_bytes / 1048576).toFixed(1)} + ${(all[1].arena_bytes / 1048576).toFixed(1)} MB`)

  await a.close()
  await b.close()
  check((await host.getState()).length === 0, 'views closed')
} catch (e) {
  check(false, String(e?.stack ?? e))
} finally {
  await host.close()
  parentProc.stdin.end()
  fs.rmSync(dataDir, { recursive: true, force: true })
}
console.log(`embed test: ${failures} failure(s)`)
process.exit(failures ? 1 : 0)
