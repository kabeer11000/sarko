// Client for sarko-host (embedding protocol v2, see tasks/embed-protocol.md).
// Plain ESM, no dependencies; works in Node and Bun (and an Electron main process).

import { spawn } from 'node:child_process'
import { EventEmitter } from 'node:events'

export const PROTOCOL = 2

/** HWND as a number: accepts a number, a bigint or Electron's getNativeWindowHandle() Buffer. */
export function hwndToNumber(h) {
  if (typeof h === 'number') return h
  if (typeof h === 'bigint') return Number(h)
  if (h && typeof h.length === 'number') {
    const b = Buffer.from(h)
    return b.length >= 8 ? Number(b.readBigUInt64LE(0)) : b.readUInt32LE(0)
  }
  throw new TypeError('parent must be a number, bigint or Buffer')
}

const errText = (e) => String(e && e.message !== undefined ? e.message : e)

/** Turn a protocol handler's answer (fetch Response, or {status, mime, body, path}) into protocol_response params. */
async function protocolAnswer(r) {
  if (r && typeof r.arrayBuffer === 'function' && r.headers) {
    const body = Buffer.from(await r.arrayBuffer())
    return { status: r.status, mime: r.headers.get('content-type') ?? undefined, body_base64: body.toString('base64') }
  }
  const out = { status: r?.status ?? 200, mime: r?.mime ?? r?.mimeType, path: r?.path }
  const body = r?.body ?? r?.data
  if (typeof body === 'string') out.body = body
  else if (body != null) out.body_base64 = Buffer.from(body).toString('base64')
  return out
}

export class SarkoHost extends EventEmitter {
  /**
   * Start sarko-host and complete the handshake.
   * opts: { profile, dataDir, idleSecs, proxy, args, env, stderr: 'inherit' | 'pipe' | 'ignore', timeoutMs }
   */
  static async spawn(exePath, opts = {}) {
    const args = [...(opts.args ?? [])]
    if (opts.profile) args.push('--profile', opts.profile)
    if (opts.dataDir) args.push('--data-dir', opts.dataDir)
    if (opts.idleSecs != null) args.push('--idle-secs', String(opts.idleSecs))
    if (opts.proxy) args.push('--proxy', opts.proxy)
    const child = spawn(exePath, args, {
      stdio: ['pipe', 'pipe', opts.stderr ?? 'inherit'],
      env: opts.env ?? process.env,
      windowsHide: true,
    })
    const host = new SarkoHost(child)
    const hello = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('sarko-host did not say hello')), opts.timeoutMs ?? 15000)
      host.once('hello', (e) => {
        clearTimeout(timer)
        resolve(e)
      })
      host.once('exit', (code) => {
        clearTimeout(timer)
        reject(new Error(`sarko-host exited during startup (code ${code})`))
      })
      child.once('error', (err) => {
        clearTimeout(timer)
        reject(err)
      })
    })
    if (hello.protocol < PROTOCOL) {
      child.kill()
      throw new Error(`sarko-host speaks protocol ${hello.protocol}, client needs ${PROTOCOL}`)
    }
    host.info = hello
    await host.request('hello', { protocol: PROTOCOL })
    return host
  }

  constructor(child) {
    super()
    this.child = child
    this.views = new Map()
    this.states = new Map() // latest view_state per view id (may arrive before createView resolves)
    this.pending = new Map()
    this.protocols = new Map() // scheme -> handler
    this.ipcHandlers = new Map() // channel -> handler, for every view
    this.nextId = 1
    this.exited = false
    this.buf = Buffer.alloc(0)
    child.stdout.on('data', (chunk) => this.#onData(chunk))
    child.on('exit', (code, signal) => {
      this.exited = true
      for (const { reject } of this.pending.values()) reject(new Error('sarko-host exited'))
      this.pending.clear()
      this.emit('exit', code, signal)
    })
    child.stdin.on('error', () => {}) // EPIPE after exit is reported through 'exit'
  }

  #onData(chunk) {
    this.buf = this.buf.length ? Buffer.concat([this.buf, chunk]) : chunk
    while (this.buf.length >= 4) {
      const len = this.buf.readUInt32LE(0)
      if (this.buf.length < 4 + len) break
      const msg = JSON.parse(this.buf.toString('utf8', 4, 4 + len))
      this.buf = this.buf.subarray(4 + len)
      this.#onMessage(msg)
    }
  }

  /** Listeners for `event` on the host plus on `view`. */
  #listeners(event, view) {
    return this.listenerCount(event) + (view ? view.listenerCount(event) : 0)
  }

  #onMessage(msg) {
    if (msg.event) {
      if (msg.event === 'view_state') this.states.set(msg.view, msg)
      const view = msg.view != null ? this.views.get(msg.view) : undefined
      this.#defaults(msg, view)
      if (view) {
        if (msg.event === 'view_state') view.state = msg
        view.emit(msg.event, msg)
      }
      this.emit(msg.event, msg)
      this.emit('event', msg)
      return
    }
    const p = this.pending.get(msg.id)
    if (!p) return
    this.pending.delete(msg.id)
    if (msg.ok) p.resolve(msg.result ?? {})
    else p.reject(new Error(`${p.method}: ${msg.error}`))
  }

  /** Events that need an answer get one even if nobody listens (so the host never waits for a timeout). */
  #defaults(msg, view) {
    const ignore = () => {}
    switch (msg.event) {
      case 'ipc_message': {
        if (msg.invoke_id == null) return
        const h = view?.ipcHandlers.get(msg.channel) ?? this.ipcHandlers.get(msg.channel)
        if (!h) {
          if (!this.#listeners('ipc_message', view)) this.request('ipc_reply', { view: msg.view, invoke_id: msg.invoke_id, ok: false, error: `no handler for '${msg.channel}'` }).catch(ignore)
          return
        }
        Promise.resolve()
          .then(() => h({ sender: view, channel: msg.channel, view: msg.view }, ...msg.args))
          .then(
            (value) => this.request('ipc_reply', { view: msg.view, invoke_id: msg.invoke_id, ok: true, value: value === undefined ? null : value }),
            (e) => this.request('ipc_reply', { view: msg.view, invoke_id: msg.invoke_id, ok: false, error: errText(e) }),
          )
          .catch(ignore)
        return
      }
      case 'protocol_request': {
        const scheme = msg.url.split(':')[0].toLowerCase()
        const h = this.protocols.get(scheme)
        if (!h) return void this.request('protocol_response', { id: msg.id, error: `no handler for ${scheme}:` }).catch(ignore)
        Promise.resolve()
          .then(() => h({ url: msg.url, method: msg.method, view: msg.view }))
          .then(protocolAnswer)
          .then(
            (r) => this.request('protocol_response', { id: msg.id, ...r }),
            (e) => this.request('protocol_response', { id: msg.id, error: errText(e) }),
          )
          .catch(ignore)
        return
      }
      case 'request':
        if (!this.#listeners('request', view)) this.request('request_decision', { id: msg.id, action: 'allow' }).catch(ignore)
        return
      case 'permission_request':
        if (!this.#listeners('permission_request', view)) this.request('permission_decision', { view: msg.view, id: msg.id, granted: false }).catch(ignore)
        return
      case 'download_started':
        if (!this.#listeners('download_started', view)) this.request('download_decision', { id: msg.id, path: null }).catch(ignore)
        return
    }
  }

  /** Send one request; resolves with its result, rejects with its error. */
  request(method, params) {
    if (this.exited) return Promise.reject(new Error('sarko-host exited'))
    const id = this.nextId++
    const body = Buffer.from(JSON.stringify(params === undefined ? { id, method } : { id, method, params }), 'utf8')
    const head = Buffer.alloc(4)
    head.writeUInt32LE(body.length, 0)
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject, method })
      this.child.stdin.write(Buffer.concat([head, body]))
    })
  }

  /** opts: { url, parent (HWND), rect: {x, y, width, height} in device pixels, scale?, visible?, profile?, preload?, trusted?, userAgent? } */
  async createView(opts) {
    const { view } = await this.request('create_view', {
      url: opts.url,
      parent_hwnd: hwndToNumber(opts.parent),
      rect: opts.rect,
      scale: opts.scale,
      visible: opts.visible ?? true,
      profile: opts.profile,
      preload: opts.preload,
      trusted: opts.trusted ?? false,
      user_agent: opts.userAgent,
    })
    const v = new SarkoView(this, view)
    v.state = this.states.get(view) ?? null
    this.views.set(view, v)
    return v
  }

  async getState() {
    return (await this.request('get_state', {})).views
  }

  // ---- network (the whole profile)
  /** rules: Adblock Plus lines decided in the host; intercept: emit 'request' events (answer with decideRequest). */
  setRequestFilter({ rules = [], intercept = false, interceptTypes = [] } = {}) {
    return this.request('set_request_filter', { rules, intercept, intercept_types: interceptTypes })
  }
  /** action: 'allow' | 'block' | 'redirect' (with url). */
  decideRequest(id, action, { url, headers } = {}) {
    return this.request('request_decision', { id, action, url, headers })
  }
  /** handler({url, method, view}) -> fetch Response | {status, mime, body: string|Buffer, path} (sync or async). */
  async registerProtocol(scheme, handler) {
    await this.request('register_protocol', { scheme })
    this.protocols.set(scheme.toLowerCase(), handler)
  }
  async unregisterProtocol(scheme) {
    this.protocols.delete(scheme.toLowerCase())
    await this.request('unregister_protocol', { scheme })
  }
  /** 'socks5h://127.0.0.1:9050', 'http://host:port', or null for direct. */
  setProxy(proxy) {
    return this.request('set_proxy', { proxy: proxy ?? null })
  }
  async getCookies(url) {
    return (await this.request('get_cookies', url ? { url } : {})).cookies
  }
  /** cookie: a Set-Cookie header value, e.g. 'sid=1; Max-Age=3600; Secure'. */
  setCookie(url, cookie) {
    return this.request('set_cookie', { url, cookie })
  }
  async removeCookies({ url, name } = {}) {
    return (await this.request('remove_cookies', { url, name })).removed
  }
  /** Profile default ('' = built-in). */
  setUserAgent(userAgent) {
    return this.request('set_user_agent', { user_agent: userAgent ?? '' })
  }
  setExtraHeaders(headers) {
    return this.request('set_extra_headers', { headers })
  }
  downloadURL(url) {
    return this.request('download_url', { url })
  }
  /** path: where to save, or null to cancel. */
  decideDownload(id, path) {
    return this.request('download_decision', { id, path: path ?? null })
  }
  async cancelDownload(id) {
    return (await this.request('cancel_download', { id })).cancelled
  }
  getMemory() {
    return this.request('get_memory', {})
  }
  /** ipc invoke handler for every view: handler(event, ...args) -> value (sync or async). */
  handle(channel, handler) {
    this.ipcHandlers.set(channel, handler)
  }
  removeHandler(channel) {
    this.ipcHandlers.delete(channel)
  }

  /** Ask the host to exit (closing every view); resolves when the process is gone. */
  async close() {
    if (this.exited) return
    const gone = new Promise((resolve) => this.once('exit', resolve))
    await this.request('shutdown').catch(() => {})
    this.child.stdin.end()
    await gone
  }
}

export class SarkoView extends EventEmitter {
  constructor(host, id) {
    super()
    this.host = host
    this.id = id
    this.state = null
    this.ipcHandlers = new Map()
  }
  #call(method, extra) {
    return this.host.request(method, { view: this.id, ...extra })
  }
  navigate(url) {
    return this.#call('navigate', { url })
  }
  goBack() {
    return this.#call('go_back')
  }
  goForward() {
    return this.#call('go_forward')
  }
  reload() {
    return this.#call('reload')
  }
  stop() {
    return this.#call('stop')
  }
  setRect(rect, scale) {
    return this.#call('set_rect', { rect, scale })
  }
  setVisible(visible) {
    return this.#call('set_visible', { visible })
  }
  focus() {
    return this.#call('focus')
  }
  hibernate() {
    return this.#call('hibernate_view')
  }
  revive() {
    return this.#call('revive_view')
  }
  /** { path } writes a PNG file; without it the result carries png_base64. */
  capture(opts = {}) {
    return this.#call('capture_view', opts.path ? { path: opts.path } : {})
  }
  async getState() {
    const { views } = await this.#call('get_state')
    this.state = views[0]
    return this.state
  }

  // ---- page control
  /** Completion value of `code` (JSON); promises are awaited unless awaitPromise is false. */
  async executeJavaScript(code, { awaitPromise = true } = {}) {
    return (await this.#call('execute_javascript', { code, await_promise: awaitPromise })).value
  }
  async insertCSS(css) {
    return (await this.#call('insert_css', { css })).key
  }
  async removeInsertedCSS(key) {
    return (await this.#call('remove_css', { key })).removed
  }
  setZoomFactor(factor) {
    return this.#call('set_zoom', { factor })
  }
  async getZoomFactor() {
    return (await this.#call('get_zoom')).factor
  }
  /** '' = the profile default. Applies to new requests now, to navigator.userAgent from the next page. */
  setUserAgent(userAgent) {
    return this.#call('set_user_agent', { user_agent: userAgent ?? '' })
  }
  setExtraHeaders(headers) {
    return this.#call('set_extra_headers', { headers })
  }
  /** Same text again steps to the next (forward) or previous match. Resolves {matches, active_match_ordinal}. */
  findInPage(text, { matchCase = false, forward = true, newSession = false } = {}) {
    return this.#call('find_in_page', { text, match_case: matchCase, forward, new_session: newSession })
  }
  stopFindInPage() {
    return this.#call('stop_find_in_page')
  }
  async getHTML() {
    return (await this.#call('get_html')).html
  }
  async getText() {
    return (await this.#call('get_text')).text
  }
  /** First match: {tag, id, text, x, y, width, height} (CSS px, viewport-relative) or null. */
  async querySelector(selector) {
    return (await this.#call('query_selector', { selector })).elements[0] ?? null
  }
  async querySelectorAll(selector) {
    return (await this.#call('query_selector', { selector, all: true })).elements
  }
  /** { y } in CSS px or { selector }; resolves the new scroll position. */
  async scrollTo(target) {
    return (await this.#call('scroll_to', target)).scroll_y
  }
  async checkBeforeUnload() {
    return (await this.#call('check_before_unload')).prevented
  }

  // ---- preload and IPC
  /** Runs before page scripts from the next document on (trusted views, or local/custom-scheme pages only). */
  setPreload(preload, { trusted } = {}) {
    return this.#call('set_preload', { preload: preload ?? null, trusted })
  }
  /** Like webContents.send: listeners registered with sarko.ipc.on(channel) in the page. */
  send(channel, ...args) {
    return this.#call('ipc_send', { channel, args })
  }
  /** ipc invoke handler for this view only: handler(event, ...args) -> value. */
  handle(channel, handler) {
    this.ipcHandlers.set(channel, handler)
  }
  removeHandler(channel) {
    this.ipcHandlers.delete(channel)
  }
  /** Answer a permission_request. data: e.g. {latitude, longitude} for geolocation. */
  decidePermission(id, granted, data) {
    return this.#call('permission_decision', { id, granted, data })
  }

  // ---- lifecycle
  getMemory() {
    return this.host.request('get_memory', { view: this.id }).then((r) => r.views[0])
  }
  /** policy: 'auto' | 'never' (pinned) | 'now'; idleSecs overrides the host's idle time for this view. */
  setHibernation(policy, idleSecs) {
    return this.#call('set_hibernation', { policy, idle_secs: idleSecs })
  }
  setAudioMuted(muted) {
    return this.#call('set_audio_muted', { muted })
  }
  downloadURL(url) {
    return this.#call('download_url', { url })
  }

  /** Resolves once a view_state event satisfies pred (checks the latest state first). */
  waitFor(pred, timeoutMs = 20000) {
    if (this.state && pred(this.state)) return Promise.resolve(this.state)
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.off('view_state', on)
        reject(new Error(`view ${this.id}: timed out`))
      }, timeoutMs)
      const on = (s) => {
        if (!pred(s)) return
        clearTimeout(timer)
        this.off('view_state', on)
        resolve(s)
      }
      this.on('view_state', on)
    })
  }
  async close() {
    await this.#call('close_view')
    this.host.views.delete(this.id)
    this.host.states.delete(this.id)
    this.emit('closed')
  }
}
