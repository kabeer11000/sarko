// Electron-shaped facade over sarko-host: a useful subset of Electron's main-process API so an
// app (Panes first) can swap WebContentsView-based tabs to sarko with few changes.
//
//   import { session, ipcMain, protocol, WebContentsView, webContents, app, configure } from './electron.mjs'
//   configure({ exe: 'C:/.../sarko-host.exe', dataDir: app.getPath('userData') + '/sarko' })
//   const view = new WebContentsView({ webPreferences: { preload, partition: 'persist:main' } })
//   await view.attach(browserWindow, { scaleFactor })      // instead of win.contentView.addChildView(view)
//   view.setBounds({ x, y, width, height })                 // DIP, like Electron
//   await view.webContents.loadURL('https://example.com/')
//
// Mapping: one sarko-host process per session partition ('persist:x' -> profile x in
// dataDir/x, '' -> 'default', other names -> a temporary profile). Views are child windows of
// the embedder's window (sarko draws them; input goes straight to them).
//
// Differences from Electron:
// - WebContentsView needs attach(win) (sarko cannot join Electron's contentView tree);
//   webContents calls made before attach wait for it.
// - Preloads run in the page's own JS context (no contextIsolation / isolated world), and only
//   for local or custom-scheme pages unless webPreferences.sarkoTrusted is true. require() in a
//   preload offers only 'electron' (ipcRenderer, contextBridge). No nodeIntegration.
// - webRequest: onBeforeRequest only (block / cancel / redirectURL); setBlockList(rules) is a
//   sarko extension that decides Adblock Plus rules in the host without a round trip.
// - 'console-message' uses the legacy (event, level, message, line, sourceId) arguments.
// - 'before-input-event' is emitted for keys the page did not use and cannot be cancelled.
// Not supported (throw or no-op): BrowserWindow, BrowserView, Menu, Tray, dialog, clipboard,
// webRequest.onBeforeSendHeaders / onHeadersReceived / onCompleted, sendInputEvent, print,
// printToPDF, savePage, devtools (no-op), offscreen rendering, setBackgroundThrottling (no-op),
// cookies 'changed' events, session.setSpellChecker*, desktopCapturer, webFrameMain.

import { EventEmitter } from 'node:events'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { SarkoHost } from './sarko.mjs'

const here = path.dirname(fileURLToPath(import.meta.url))
const config = {
  exe: process.env.SARKO_HOST ?? path.resolve(here, '../../../target/release/sarko-host.exe'),
  dataDir: path.join(process.env.LOCALAPPDATA ?? os.tmpdir(), 'sarko-electron'),
  idleSecs: undefined,
  stderr: 'inherit',
}

/** exe: sarko-host.exe; dataDir: parent folder of the persistent profiles; idleSecs; stderr. */
export function configure(opts) {
  Object.assign(config, opts)
}

const unsupported = (what) => () => {
  throw new Error(`${what} is not supported by sarko (see electron.mjs)`)
}

// ---------------------------------------------------------------------------------------
// ipcMain

class IpcMain extends EventEmitter {
  constructor() {
    super()
    this.handlers = new Map()
  }
  handle(channel, fn) {
    if (this.handlers.has(channel)) throw new Error(`Attempted to register a second handler for '${channel}'`)
    this.handlers.set(channel, fn)
  }
  handleOnce(channel, fn) {
    this.handle(channel, (...a) => {
      this.removeHandler(channel)
      return fn(...a)
    })
  }
  removeHandler(channel) {
    this.handlers.delete(channel)
  }
}
export const ipcMain = new IpcMain()

// ---------------------------------------------------------------------------------------
// Sessions

const sessions = new Map()
const temps = []

class WebRequest {
  constructor(session) {
    this.session = session
    this.blockList = []
    this.listener = null
  }
  async #apply() {
    const host = await this.session.host()
    await host.setRequestFilter({ rules: this.blockList, intercept: !!this.listener })
  }
  /** onBeforeRequest([filter,] listener | null): listener(details, callback({cancel, redirectURL})). */
  onBeforeRequest(filter, listener) {
    this.listener = typeof filter === 'function' || filter === null ? filter : listener
    return this.#apply()
  }
  /** sarko extension: Adblock Plus rules decided in the host (no round trip per request). */
  setBlockList(rules) {
    this.blockList = rules
    return this.#apply()
  }
  onBeforeSendHeaders = unsupported('webRequest.onBeforeSendHeaders')
  onHeadersReceived = unsupported('webRequest.onHeadersReceived')
  onCompleted = unsupported('webRequest.onCompleted')
}

const ELECTRON_TYPES = { document: 'mainFrame', script: 'script', stylesheet: 'stylesheet', image: 'image', font: 'font', xhr: 'xhr', download: 'other', other: 'other' }

class Cookies {
  constructor(session) {
    this.session = session
  }
  async get({ url, name, domain } = {}) {
    const list = await (await this.session.host()).getCookies(url)
    return list
      .filter((c) => (!name || c.name === name) && (!domain || c.domain === domain.replace(/^\./, '')))
      .map((c) => ({ name: c.name, value: c.value, domain: c.domain, hostOnly: c.host_only, path: c.path, secure: c.secure, httpOnly: c.http_only, session: c.expires == null, expirationDate: c.expires ?? undefined }))
  }
  async set({ url, name, value = '', domain, path: p, secure, httpOnly, expirationDate }) {
    let line = `${name}=${value}`
    if (domain) line += `; Domain=${domain}`
    if (p) line += `; Path=${p}`
    if (secure) line += '; Secure'
    if (httpOnly) line += '; HttpOnly'
    if (expirationDate) line += `; Max-Age=${Math.max(0, Math.round(expirationDate - Date.now() / 1000))}`
    await (await this.session.host()).setCookie(url, line)
  }
  async remove(url, name) {
    await (await this.session.host()).removeCookies({ url, name })
  }
  flushStore() {
    return Promise.resolve()
  }
}

class Protocol {
  constructor(session) {
    this.session = session
    this.schemes = new Set()
  }
  /** handler(request) -> Response (fetch API) or Promise of one, as in Electron. */
  async handle(scheme, handler) {
    const host = await this.session.host()
    await host.registerProtocol(scheme, ({ url, method }) => {
      let req
      try {
        req = new Request(url, { method })
      } catch {
        req = { url, method, headers: new Headers() }
      }
      return handler(req)
    })
    this.schemes.add(scheme)
  }
  async unhandle(scheme) {
    this.schemes.delete(scheme)
    await (await this.session.host()).unregisterProtocol(scheme)
  }
  isProtocolHandled(scheme) {
    return this.schemes.has(scheme)
  }
}

class DownloadItem extends EventEmitter {
  constructor(host, e) {
    super()
    Object.assign(this, { host, id: e.id, url: e.url, filename: e.filename, mime: e.mime, total: e.total ?? 0, received: 0, state: 'progressing', savePath: undefined, decided: false })
  }
  setSavePath(p) {
    this.savePath = p
    if (!this.decided) {
      this.decided = true
      this.host.decideDownload(this.id, p).catch(() => {})
    }
  }
  getSavePath() { return this.savePath ?? '' }
  getFilename() { return this.filename }
  getMimeType() { return this.mime }
  getURL() { return this.url }
  getTotalBytes() { return this.total }
  getReceivedBytes() { return this.received }
  getState() { return this.state }
  isDone() { return this.state !== 'progressing' }
  setSaveDialogOptions() {}
  cancel() {
    if (!this.decided) {
      this.decided = true
      this.host.decideDownload(this.id, null).catch(() => {})
    } else this.host.cancelDownload(this.id).catch(() => {})
  }
  pause() {}
  resume() {}
  canResume() { return false }
}

class Session extends EventEmitter {
  constructor(partition) {
    super()
    this.partition = partition
    this.preloads = []
    this.permissionHandler = null
    this.userAgent = null
    this.webRequest = new WebRequest(this)
    this.cookies = new Cookies(this)
    this.protocol = new Protocol(this)
    this.hostPromise = null
  }
  /** The sarko-host serving this partition (spawned on first use). */
  host() {
    this.hostPromise ??= this.#spawn()
    return this.hostPromise
  }
  async #spawn() {
    const persist = this.partition === '' || this.partition.startsWith('persist:')
    const name = (this.partition.replace(/^persist:/, '') || 'default').replace(/[^A-Za-z0-9_-]/g, '_')
    let dataDir
    if (persist) dataDir = path.join(config.dataDir, name)
    else {
      dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'sarko-partition-'))
      temps.push(dataDir)
    }
    const host = await SarkoHost.spawn(config.exe, { profile: name, dataDir, idleSecs: config.idleSecs, stderr: config.stderr })
    host.on('download_started', (e) => {
      const item = new DownloadItem(host, e)
      this.downloads.set(e.id, item)
      const wc = webContentsByView.get(e.view)
      let prevented = false
      this.emit('will-download', { preventDefault: () => (prevented = true) }, item, wc)
      if (prevented || !this.listenerCount('will-download')) item.cancel()
      else if (!item.decided) item.setSavePath(path.join(os.homedir(), 'Downloads', item.filename))
    })
    host.on('download_progress', (e) => {
      const item = this.downloads.get(e.id)
      if (!item) return
      item.received = e.received
      if (e.total) item.total = e.total
      item.emit('updated', {}, 'progressing')
    })
    host.on('download_done', (e) => {
      const item = this.downloads.get(e.id)
      if (!item) return
      this.downloads.delete(e.id)
      item.state = e.state
      if (e.path) item.savePath = e.path
      item.emit('done', {}, e.state)
    })
    host.on('permission_request', (e) => {
      const wc = webContentsByView.get(e.view)
      const decide = (granted) => host.request('permission_decision', { view: e.view, id: e.id, granted: !!granted }).catch(() => {})
      if (!this.permissionHandler) return decide(false)
      this.permissionHandler(wc, e.permission === 'camera' || e.permission === 'microphone' ? 'media' : e.permission, decide, { requestingUrl: wc?.getURL() ?? '', securityOrigin: e.origin, isMainFrame: true })
    })
    host.on('request', (e) => {
      const listener = this.webRequest.listener
      const decide = (r = {}) =>
        host.decideRequest(e.id, r.cancel ? 'block' : r.redirectURL ? 'redirect' : 'allow', { url: r.redirectURL }).catch(() => {})
      if (!listener) return decide()
      const wc = e.view ? webContentsByView.get(e.view) : undefined
      listener({ id: e.id, url: e.url, method: e.method, resourceType: ELECTRON_TYPES[e.resource_type] ?? 'other', referrer: e.initiator ?? '', webContentsId: wc?.id, webContents: wc, timestamp: Date.now() }, decide)
    })
    host.on('ipc_message', (e) => {
      const wc = webContentsByView.get(e.view)
      if (!wc) return
      const event = { sender: wc, senderFrame: null, processId: host.info.pid, frameId: 0, reply: (ch, ...a) => wc.send(ch, ...a) }
      if (e.invoke_id != null) return
      wc.emit('ipc-message', event, e.channel, ...e.args)
      ipcMain.emit(e.channel, event, ...e.args)
    })
    // invoke: every channel goes to ipcMain.handle handlers, looked up per call (a missing
    // handler rejects the page's promise, as in Electron).
    host.ipcHandlers = {
      get: (channel) => (event, ...args) => {
        const h = ipcMain.handlers.get(channel)
        if (!h) throw new Error(`No handler registered for '${channel}'`)
        return h({ ...event, sender: webContentsByView.get(event.view), processId: host.info.pid, frameId: 0 }, ...args)
      },
    }
    if (this.userAgent) await host.setUserAgent(this.userAgent)
    return host
  }
  downloads = new Map()
  async setProxy({ proxyRules, mode } = {}) {
    const rule = mode === 'direct' || !proxyRules ? null : proxyRules.split(';')[0].replace(/^\w+=/, '')
    await (await this.host()).setProxy(rule)
  }
  async setUserAgent(ua) {
    this.userAgent = ua
    if (this.hostPromise) await (await this.host()).setUserAgent(ua)
  }
  getUserAgent() {
    return this.userAgent ?? 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) sarko/0.1'
  }
  setPermissionRequestHandler(fn) {
    this.permissionHandler = fn
  }
  setPermissionCheckHandler() {}
  /** { filePath } or { script } (sarko extension: source text). Applies to views created afterwards. */
  registerPreloadScript(p) {
    this.preloads.push(p)
    return String(this.preloads.length)
  }
  setPreloads(paths) {
    this.preloads = paths.map((filePath) => ({ filePath }))
  }
  getPreloads() {
    return this.preloads.map((p) => p.filePath).filter(Boolean)
  }
  async clearStorageData() {
    await (await this.host()).removeCookies({})
  }
  clearCache() {
    return Promise.resolve()
  }
  async downloadURL(url) {
    await (await this.host()).downloadURL(url)
  }
}

export const session = {
  fromPartition(partition = '') {
    if (!sessions.has(partition)) sessions.set(partition, new Session(partition))
    return sessions.get(partition)
  },
  get defaultSession() {
    return session.fromPartition('')
  },
}

export const protocol = {
  handle: (scheme, handler) => session.defaultSession.protocol.handle(scheme, handler),
  unhandle: (scheme) => session.defaultSession.protocol.unhandle(scheme),
  isProtocolHandled: (scheme) => session.defaultSession.protocol.isProtocolHandled(scheme),
  registerSchemesAsPrivileged() {},
}

// ---------------------------------------------------------------------------------------
// webContents

const webContentsByView = new Map()
const allWebContents = new Map()
let nextId = 1

class NativeImageLite {
  constructor(png, width, height) {
    Object.assign(this, { png, width, height })
  }
  toPNG() { return this.png }
  toDataURL() { return 'data:image/png;base64,' + this.png.toString('base64') }
  getSize() { return { width: this.width, height: this.height } }
  isEmpty() { return this.png.length === 0 }
}

const LEVELS = { log: 1, warn: 2, error: 3 }

export class WebContents extends EventEmitter {
  constructor(sess, opts) {
    super()
    this.id = nextId++
    this.session = sess
    this.opts = opts
    this.view = null
    this.state = null
    this.zoom = 1
    this.muted = false
    this.userAgent = null
    this.destroyed = false
    this.windowOpenHandler = null
    this.nextFind = 1
    let ready
    this.ready = new Promise((r) => (ready = r))
    this._ready = ready
    allWebContents.set(this.id, this)
    this.navigationHistory = {
      canGoBack: () => this.canGoBack(),
      canGoForward: () => this.canGoForward(),
      goBack: () => this.goBack(),
      goForward: () => this.goForward(),
    }
  }

  /** Called by WebContentsView.attach with the created sarko view. */
  _bind(view) {
    this.view = view
    webContentsByView.set(view.id, this)
    const ev = () => ({ sender: this, preventDefault() {} })
    let failed = false
    view.on('view_state', (s) => {
      const p = this.state
      this.state = s
      if (!p || (!p.loading && s.loading)) {
        failed = false
        this.emit('did-start-loading')
      }
      if (p && p.url !== s.url) this.emit('did-navigate', ev(), s.url, 200, 'OK')
      if (!p || p.title !== s.title) this.emit('page-title-updated', ev(), s.title, true)
      if (s.favicon && (!p || p.favicon !== s.favicon)) this.emit('page-favicon-updated', ev(), [s.favicon])
      if (!p || p.theme_color !== s.theme_color) this.emit('did-change-theme-color', ev(), s.theme_color ?? null)
      if (p && p.loading && !s.loading) {
        this.emit('did-stop-loading')
        if (!failed) {
          this.emit('dom-ready', ev())
          this.emit('did-finish-load')
        }
      }
    })
    view.on('load_failed', (e) => {
      failed = true
      const blocked = /BLOCKED_BY_CLIENT/.test(e.error)
      this.emit('did-fail-load', ev(), blocked ? -20 : -2, blocked ? 'ERR_BLOCKED_BY_CLIENT' : e.error, e.url, true)
    })
    view.on('link_hover', (e) => this.emit('update-target-url', ev(), e.url ?? ''))
    view.on('console_message', (e) => this.emit('console-message', ev(), LEVELS[e.level] ?? 1, e.message, 0, ''))
    view.on('page_error', (e) => this.emit('console-message', ev(), 3, e.message, 0, ''))
    view.on('crashed', (e) => this.emit('render-process-gone', ev(), { reason: 'crashed', exitCode: 0, details: e.reason }))
    view.on('unresponsive', () => this.emit('unresponsive'))
    view.on('hibernated', () => this.emit('sarko-hibernated'))
    view.on('revived', () => this.emit('sarko-revived'))
    view.on('notification', (e) => this.emit('sarko-notification', e))
    view.on('unhandled_key', (e) => this.emit('before-input-event', ev(), { type: 'keyDown', keyCode: e.key, control: e.ctrl, shift: e.shift, alt: e.alt, meta: false }))
    view.on('navigation_requested', (e) => {
      const details = { url: e.url, disposition: e.disposition, frameName: '', features: '', referrer: { url: this.getURL(), policy: 'default' } }
      const r = this.windowOpenHandler ? this.windowOpenHandler(details) : { action: 'deny' }
      this.emit('sarko-window-open', details, r)
    })
    this._ready(view)
  }

  async #v() {
    if (this.destroyed) throw new Error('webContents was destroyed')
    return this.view ?? this.ready
  }

  /** Resolves on did-finish-load, rejects on did-fail-load (as Electron). */
  async loadURL(url) {
    const v = await this.#v()
    const done = new Promise((resolve, reject) => {
      const ok = () => { off(); resolve() }
      const fail = (_e, code, desc) => { off(); reject(new Error(`ERR_FAILED (${code}) loading '${url}': ${desc}`)) }
      const off = () => { this.off('did-finish-load', ok); this.off('did-fail-load', fail) }
      this.on('did-finish-load', ok)
      this.on('did-fail-load', fail)
    })
    await v.navigate(url)
    return done
  }
  loadFile(file) {
    return this.loadURL(pathToFileURL(path.resolve(file)).href)
  }
  getURL() { return this.state?.url ?? '' }
  getTitle() { return this.state?.title ?? '' }
  isLoading() { return this.state?.loading ?? false }
  isLoadingMainFrame() { return this.isLoading() }
  isDestroyed() { return this.destroyed }
  isCrashed() { return this.state?.crashed ?? false }
  canGoBack() { return this.state?.can_go_back ?? false }
  canGoForward() { return this.state?.can_go_forward ?? false }
  async goBack() { await (await this.#v()).goBack() }
  async goForward() { await (await this.#v()).goForward() }
  async reload() { await (await this.#v()).reload() }
  async stop() { await (await this.#v()).stop() }
  async focus() { await (await this.#v()).focus() }
  async executeJavaScript(code) { return (await this.#v()).executeJavaScript(code) }
  async insertCSS(css) { return (await this.#v()).insertCSS(css) }
  async removeInsertedCSS(key) { await (await this.#v()).removeInsertedCSS(key) }
  send(channel, ...args) {
    this.#v().then((v) => v.send(channel, ...args)).catch(() => {})
  }
  setZoomFactor(f) {
    this.zoom = f
    this.#v().then((v) => v.setZoomFactor(f)).catch(() => {})
  }
  getZoomFactor() { return this.zoom }
  setZoomLevel(level) { this.setZoomFactor(Math.pow(1.2, level)) }
  getZoomLevel() { return Math.log(this.zoom) / Math.log(1.2) }
  async capturePage() {
    const r = await (await this.#v()).capture()
    return new NativeImageLite(Buffer.from(r.png_base64, 'base64'), r.width, r.height)
  }
  /** Returns a request id; the result arrives as 'found-in-page'. */
  findInPage(text, { forward = true, findNext = false, matchCase = false } = {}) {
    const requestId = this.nextFind++
    this.#v()
      .then((v) => v.findInPage(text, { forward, matchCase, newSession: findNext }))
      .then((r) => this.emit('found-in-page', { sender: this }, { requestId, activeMatchOrdinal: r.active_match_ordinal, matches: r.matches, finalUpdate: true }))
      .catch(() => {})
    return requestId
  }
  stopFindInPage() {
    this.#v().then((v) => v.stopFindInPage()).catch(() => {})
  }
  setUserAgent(ua) {
    this.userAgent = ua
    this.#v().then((v) => v.setUserAgent(ua)).catch(() => {})
  }
  getUserAgent() { return this.userAgent ?? this.session.getUserAgent() }
  setWindowOpenHandler(fn) { this.windowOpenHandler = fn }
  setAudioMuted(m) {
    this.muted = m
    this.#v().then((v) => v.setAudioMuted(m)).catch(() => {})
  }
  isAudioMuted() { return this.muted }
  isCurrentlyAudible() { return false }
  downloadURL(url) {
    this.#v().then((v) => v.downloadURL(url)).catch(() => {})
  }
  getOSProcessId() { return this.view?.host.info.pid ?? 0 }
  getProcessId() { return this.getOSProcessId() }
  openDevTools() {}
  closeDevTools() {}
  isDevToolsOpened() { return false }
  setBackgroundThrottling() {}
  invalidate() {}
  sendInputEvent = unsupported('webContents.sendInputEvent')
  print = unsupported('webContents.print')
  printToPDF = unsupported('webContents.printToPDF')
  savePage = unsupported('webContents.savePage')
  // sarko extras
  async hibernate() { return (await this.#v()).hibernate() }
  async revive() { return (await this.#v()).revive() }
  async setHibernation(policy, idleSecs) { return (await this.#v()).setHibernation(policy, idleSecs) }
  async getMemory() { return (await this.#v()).getMemory() }
  async close() {
    if (this.destroyed) return
    this.destroyed = true
    allWebContents.delete(this.id)
    if (this.view) {
      webContentsByView.delete(this.view.id)
      await this.view.close().catch(() => {})
    }
    this.emit('destroyed')
  }
}

export const webContents = {
  getAllWebContents: () => [...allWebContents.values()],
  fromId: (id) => allWebContents.get(id),
  getFocusedWebContents: () => null,
}

// ---------------------------------------------------------------------------------------
// WebContentsView

const toHwnd = (win) => (win && typeof win.getNativeWindowHandle === 'function' ? win.getNativeWindowHandle() : win)

export class WebContentsView extends EventEmitter {
  /** webPreferences: preload (file path), partition, session, sarkoTrusted (allow the preload/IPC bridge on remote pages). */
  constructor({ webPreferences = {} } = {}) {
    super()
    this.prefs = webPreferences
    const sess = webPreferences.session ?? session.fromPartition(webPreferences.partition ?? '')
    this.webContents = new WebContents(sess, webPreferences)
    this.bounds = { x: 0, y: 0, width: 0, height: 0 }
    this.visible = true
    this.scaleFactor = 1
  }
  /** Place the view in `win` (Electron BrowserWindow, or an HWND). scaleFactor: the display's DPI scale. */
  async attach(win, { scaleFactor = 1, url = 'about:blank' } = {}) {
    if (this.webContents.view) throw new Error('view is already attached')
    this.scaleFactor = scaleFactor
    const sess = this.webContents.session
    const host = await sess.host()
    const sources = [...sess.preloads, ...(this.prefs.preload ? [{ filePath: this.prefs.preload }] : [])]
    const preload = sources.map((p) => p.script ?? fs.readFileSync(p.filePath, 'utf8')).join('\n;\n') || undefined
    const view = await host.createView({ url, parent: toHwnd(win), rect: this.#rect(), scale: scaleFactor, visible: this.visible, preload, trusted: !!this.prefs.sarkoTrusted })
    this.webContents._bind(view)
    return this
  }
  #rect() {
    const s = this.scaleFactor
    const b = this.bounds
    return { x: Math.round(b.x * s), y: Math.round(b.y * s), width: Math.round(b.width * s), height: Math.round(b.height * s) }
  }
  /** DIP rect relative to the window's client area. */
  setBounds(b) {
    this.bounds = { ...b }
    this.webContents.view?.setRect(this.#rect(), this.scaleFactor).catch(() => {})
  }
  getBounds() { return { ...this.bounds } }
  setVisible(v) {
    this.visible = v
    this.webContents.view?.setVisible(v).catch(() => {})
  }
  getVisible() { return this.visible }
  setBorderRadius() {}
  setBackgroundColor() {}
}

export const BrowserWindow = unsupported('BrowserWindow (use your own window with WebContentsView.attach)')
export const BrowserView = unsupported('BrowserView (use WebContentsView)')

// ---------------------------------------------------------------------------------------
// app (only what a host app needs around the views)

export const app = Object.assign(new EventEmitter(), {
  whenReady: () => Promise.resolve(),
  isReady: () => true,
  /** Close every sarko-host and remove temporary partitions. */
  async quit() {
    for (const s of sessions.values()) if (s.hostPromise) await (await s.hostPromise).close().catch(() => {})
    sessions.clear()
    for (const d of temps.splice(0)) fs.rmSync(d, { recursive: true, force: true })
    app.emit('quit')
  },
})
