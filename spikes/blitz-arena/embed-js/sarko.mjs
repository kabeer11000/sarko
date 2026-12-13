// Client for sarko-host (embedding protocol v1, see tasks/embed-protocol.md).
// Plain ESM, no dependencies; works in Node and Bun (and an Electron main process).

import { spawn } from 'node:child_process'
import { EventEmitter } from 'node:events'

export const PROTOCOL = 1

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

export class SarkoHost extends EventEmitter {
  /**
   * Start sarko-host and complete the handshake.
   * opts: { profile, dataDir, idleSecs, args, env, stderr: 'inherit' | 'pipe' | 'ignore', timeoutMs }
   */
  static async spawn(exePath, opts = {}) {
    const args = [...(opts.args ?? [])]
    if (opts.profile) args.push('--profile', opts.profile)
    if (opts.dataDir) args.push('--data-dir', opts.dataDir)
    if (opts.idleSecs != null) args.push('--idle-secs', String(opts.idleSecs))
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
    if (hello.protocol !== PROTOCOL) {
      child.kill()
      throw new Error(`sarko-host speaks protocol ${hello.protocol}, client ${PROTOCOL}`)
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

  #onMessage(msg) {
    if (msg.event) {
      if (msg.event === 'view_state') this.states.set(msg.view, msg)
      const view = msg.view != null ? this.views.get(msg.view) : undefined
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

  /** opts: { url, parent (HWND), rect: {x, y, width, height} in device pixels, scale?, visible?, profile? } */
  async createView(opts) {
    const { view } = await this.request('create_view', {
      url: opts.url,
      parent_hwnd: hwndToNumber(opts.parent),
      rect: opts.rect,
      scale: opts.scale,
      visible: opts.visible ?? true,
      profile: opts.profile,
    })
    const v = new SarkoView(this, view)
    v.state = this.states.get(view) ?? null
    this.views.set(view, v)
    return v
  }

  async getState() {
    return (await this.request('get_state', {})).views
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
  }
}
