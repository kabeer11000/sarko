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
check(host.info.protocol === 3,`host up in ${startupMs.toFixed(0)} ms (pid ${host.info.pid}, protocol ${host.info.protocol})`)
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

  // ---- protocol v2: page control
  check((await a.executeJavaScript('document.title')) === 'New tab', 'executeJavaScript reads the DOM')
  check((await a.executeJavaScript('new Promise((r) => setTimeout(() => r({ n: 42 }), 20))')).n === 42, 'executeJavaScript awaits promises')
  check(await a.executeJavaScript('nope()').then(() => false, (e) => /nope/.test(e.message)), 'executeJavaScript rejects on exceptions')
  const logged = once(a, 'console_message', (e) => e.message === 'from page')
  await a.executeJavaScript("console.log('from page')")
  check((await logged).level === 'log', 'console_message event')
  const plain = (await a.capture()).png_base64
  const key = await a.insertCSS('body { background: #ff00ff !important }')
  const styled = (await a.capture()).png_base64
  await a.removeInsertedCSS(key)
  check(styled !== plain && (await a.capture()).png_base64 === plain, 'insertCSS / removeInsertedCSS')
  const found = await a.findInPage('arena')
  check(found.matches >= 1 && found.active_match_ordinal === 1, `findInPage: ${found.matches} match(es)`)
  await a.stopFindInPage()
  check((await a.querySelectorAll('mark')).length === 0, 'stopFindInPage removes the highlights')
  const h1 = await a.querySelector('h1')
  check(h1?.tag === 'h1' && h1.height > 0 && (await a.getText()).includes('sarko on Blitz'), 'querySelector / getText')
  await a.setZoomFactor(1.5)
  check((await a.getZoomFactor()) === 1.5 && a.state.zoom === 1.5, 'setZoomFactor')
  await a.setZoomFactor(1)

  // ---- preload + IPC
  const ipcPage = path.join(dataDir, 'ipc.html')
  fs.writeFileSync(ipcPage, `<!doctype html><title>IPC</title><body><script>api.ping(21).then((v) => sarko.ipc.send('result', v))</script></body>`)
  host.handle('ping', (_e, x) => x * 2)
  const preload = `const { ipcRenderer, contextBridge } = require('electron')
contextBridge.exposeInMainWorld('api', { ping: (x) => ipcRenderer.invoke('ping', x) })
ipcRenderer.on('hello', (_e, who) => { document.title = 'got ' + who })`
  const resultP = new Promise((resolve) => host.on('ipc_message', (e) => e.channel === 'result' && resolve(e)))
  const c = await host.createView({ url: 'file:///' + ipcPage.replaceAll('\\', '/'), parent: hwnd, rect: { x: 8, y: 420, width: 300, height: 200 }, preload })
  const result = await resultP
  check(result.view === c.id && result.args[0] === 42, 'preload: page invoke -> host.handle -> reply -> page send')
  await c.send('hello', 'world')
  check((await c.executeJavaScript('document.title')) === 'got world', 'view.send reaches sarko.ipc.on in the page')

  // ---- custom protocol, request filter
  await host.registerProtocol('app', ({ url }) =>
    url.endsWith('/index.html') ? new Response('<title>App</title><h1>served by the embedder</h1>', { headers: { 'content-type': 'text/html' } }) : { status: 404, body: 'not found' })
  await c.navigate('app://site/index.html')
  await c.waitFor((s) => loaded(s) && s.title === 'App')
  check((await c.getText()).includes('served by the embedder'), 'registerProtocol serves app:// pages')
  await host.setRequestFilter({ rules: ['||blocked.invalid^'] })
  const failed = once(c, 'load_failed')
  await c.navigate('https://ads.blocked.invalid/')
  check(/BLOCKED_BY_CLIENT/.test((await failed).error), 'setRequestFilter blocks in the host')
  await host.setRequestFilter({})

  // ---- cookies, downloads, memory
  await host.setCookie('https://example.com/', 'sid=1; Max-Age=600')
  check((await host.getCookies('https://example.com/')).length === 1 && (await host.removeCookies()) === 1, 'setCookie / getCookies / removeCookies')
  const blob = path.join(dataDir, 'blob.bin')
  fs.writeFileSync(blob, Buffer.alloc(50000, 1))
  const saved = path.join(dataDir, 'blob-saved.bin')
  const onStart = (e) => host.decideDownload(e.id, saved)
  host.on('download_started', onStart)
  const done = once(host, 'download_done')
  await host.downloadURL('file:///' + blob.replaceAll('\\', '/'))
  check((await done).state === 'completed' && fs.statSync(saved).size === 50000, 'downloadURL + decideDownload')
  host.off('download_started', onStart)
  const mem = await host.getMemory()
  check(mem.views.length === 3 && mem.process.working_set_bytes > 0, `getMemory: ${(mem.process.working_set_bytes / 1048576).toFixed(0)} MB working set`)
  await c.close()

  // ---- Electron-shaped facade (its own host, temporary partition)
  const E = await import('./electron.mjs')
  E.configure({ exe })
  const sess = E.session.fromPartition('facade-test')
  E.ipcMain.handle('add', (_e, x, y) => x + y)
  const preloadFile = path.join(dataDir, 'preload.js')
  fs.writeFileSync(preloadFile, "const { ipcRenderer, contextBridge } = require('electron'); contextBridge.exposeInMainWorld('calc', { add: (x, y) => ipcRenderer.invoke('add', x, y) })")
  const ev = new E.WebContentsView({ webPreferences: { session: sess, preload: preloadFile } })
  ev.setBounds({ x: 320, y: 420, width: 300, height: 200 })
  await ev.attach(hwnd)
  const wc = ev.webContents
  const titles = []
  wc.on('page-title-updated', (_e, t) => titles.push(t))
  await wc.loadURL(pageUrl)
  check(wc.getTitle() === 'Local page' && titles.includes('Local page'), 'facade: loadURL resolves on did-finish-load; page-title-updated')
  check((await wc.executeJavaScript('calc.add(2, 3)')) === 5, 'facade: preload + ipcMain.handle')
  const img = await wc.capturePage()
  fs.writeFileSync(path.join(outDir, 'facade.png'), img.toPNG())
  check(img.toPNG().length > 1000 && img.getSize().width === 300, `facade: capturePage().toPNG() (${img.toPNG().length} bytes, ${JSON.stringify(img.getSize())})`)
  const foundP = new Promise((resolve) => wc.once('found-in-page', (_e, r) => resolve(r)))
  wc.findInPage('disk')
  check((await foundP).matches === 1, 'facade: findInPage -> found-in-page')
  await sess.webRequest.setBlockList(['||blocked.invalid^'])
  check(await wc.loadURL('https://blocked.invalid/').then(() => false, (e) => /BLOCKED|-20/.test(e.message)), 'facade: blocked loadURL rejects (did-fail-load)')
  await sess.protocol.handle('panes', (req) => new Response(`<title>panes ${new URL(req.url).hostname}</title>`, { headers: { 'content-type': 'text/html' } }))
  await wc.loadURL('panes://settings/')
  check(wc.getTitle() === 'panes settings', 'facade: protocol.handle')
  await wc.close()
  await E.app.quit()

  // ---- offscreen view: shared-memory frames, all input through sendInput (protocol v3)
  fs.writeFileSync(path.join(dataDir, 'form.html'), '<!doctype html><title>Offscreen</title><body style="margin:0"><input id=q style="width:300px;height:40px"></body>')
  const framesOf = (v) => {
    const list = []
    v.on('frame_ready', (e) => list.push(e))
    return list
  }
  const s = await host.createView({ url: 'file:///' + path.join(dataDir, 'form.html').replaceAll('\\', '/'), rect: { x: 0, y: 0, width: 640, height: 360 }, target: 'shared_memory' })
  const frames = framesOf(s)
  await s.waitFor(loaded)
  const f1 = frames.at(-1) ?? (await once(s, 'frame_ready'))
  const px1 = s.readFrame(f1)
  check(s.framesPath && f1.width === 640 && px1.length === 640 * 360 * 4 && px1.some((b) => b !== 0xff), `offscreen view: frame_ready + readFrame (${(px1.length / 1048576).toFixed(2)} MB, ${f1.copy_ms.toFixed(2)} ms to store)`)
  const q = await s.querySelector('#q')
  const at = { x: q.x + 10, y: q.y + q.height / 2 }
  const typed = once(s, 'frame_ready', (e) => e.seq > f1.seq)
  await s.sendInputEvent({ type: 'mouseDown', ...at })
  await s.sendInputEvent({ type: 'mouseUp', ...at })
  for (const ch of 'sarko') await s.sendInputEvent({ type: 'char', keyCode: ch })
  await s.sendInputEvent({ type: 'keyDown', keyCode: 'Backspace' })
  const f2 = await typed
  const value = await s.executeJavaScript("document.getElementById('q').value")
  check(value === 'sark', `sendInputEvent typed into the offscreen page (${JSON.stringify(value)})`)
  const last = frames.at(-1)
  const px2 = s.readFrame(last)
  check(!px2.equals(px1) && last.damage[3] > 0 && last.damage[3] < 360, `typing produced new frames (seq ${f2.seq}..${last.seq}) with damage ${JSON.stringify(last.damage)}`)
  await s.close()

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
