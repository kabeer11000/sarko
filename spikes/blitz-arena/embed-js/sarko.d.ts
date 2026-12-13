// Types for sarko.mjs (embedding protocol v1, tasks/embed-protocol.md).
import { EventEmitter } from 'node:events'
import { ChildProcess } from 'node:child_process'

export declare const PROTOCOL: 1

/** Device pixels relative to the parent window's client area. */
export interface Rect {
  x: number
  y: number
  width: number
  height: number
}

export interface ViewState {
  event: 'view_state'
  view: string
  url: string
  title: string
  loading: boolean
  can_go_back: boolean
  can_go_forward: boolean
  hibernated: boolean
  crashed: boolean
  visible: boolean
  arena_bytes: number
}

export interface HelloEvent { event: 'hello'; protocol: number; version: string; pid: number; profile: string }
export interface NavigationRequestedEvent { event: 'navigation_requested'; view: string; url: string; disposition: 'foreground_tab' | 'background_tab' | 'new_window' }
export interface LinkHoverEvent { event: 'link_hover'; view: string; url: string | null }
export interface HibernatedEvent { event: 'hibernated'; view: string; ms: number; bytes: number; reason: 'requested' | 'idle' }
export interface RevivedEvent { event: 'revived'; view: string; ms: number }
export interface CrashedEvent { event: 'crashed'; view: string; reason: string }
export interface UnhandledKeyEvent { event: 'unhandled_key'; view: string; key: number; ctrl: boolean; shift: boolean; alt: boolean }

export type HostEvent = HelloEvent | ViewState | NavigationRequestedEvent | LinkHoverEvent | HibernatedEvent | RevivedEvent | CrashedEvent | UnhandledKeyEvent

interface EventMap {
  view_state: ViewState
  navigation_requested: NavigationRequestedEvent
  link_hover: LinkHoverEvent
  hibernated: HibernatedEvent
  revived: RevivedEvent
  crashed: CrashedEvent
  unhandled_key: UnhandledKeyEvent
}

export interface SpawnOptions {
  /** Profile name (one host per profile; default "default"). */
  profile?: string
  /** Profile folder (default %LOCALAPPDATA%\sarko-host\<profile>). */
  dataDir?: string
  /** Hidden views hibernate after this many idle seconds (default 60). */
  idleSecs?: number
  args?: string[]
  env?: NodeJS.ProcessEnv
  stderr?: 'inherit' | 'pipe' | 'ignore'
  timeoutMs?: number
}

export interface CreateViewOptions {
  url: string
  /** HWND of the embedder window: number, bigint, or BrowserWindow.getNativeWindowHandle(). */
  parent: number | bigint | Uint8Array
  rect: Rect
  /** Device pixel ratio (default 1). */
  scale?: number
  visible?: boolean
  profile?: string
}

export interface CaptureResult {
  width: number
  height: number
  render_ms: number
  path?: string
  png_base64?: string
}

export declare function hwndToNumber(h: number | bigint | Uint8Array): number

export declare class SarkoHost extends EventEmitter {
  static spawn(exePath: string, opts?: SpawnOptions): Promise<SarkoHost>
  readonly child: ChildProcess
  readonly views: Map<string, SarkoView>
  info: HelloEvent
  request(method: string, params?: object): Promise<any>
  createView(opts: CreateViewOptions): Promise<SarkoView>
  getState(): Promise<ViewState[]>
  close(): Promise<void>
  on<K extends keyof EventMap>(event: K, cb: (e: EventMap[K]) => void): this
  on(event: 'event', cb: (e: HostEvent) => void): this
  on(event: 'exit', cb: (code: number | null, signal: string | null) => void): this
}

export declare class SarkoView extends EventEmitter {
  readonly host: SarkoHost
  readonly id: string
  /** Latest view_state (updated from events). */
  state: ViewState | null
  navigate(url: string): Promise<{}>
  goBack(): Promise<{}>
  goForward(): Promise<{}>
  reload(): Promise<{}>
  stop(): Promise<{}>
  setRect(rect: Rect, scale?: number): Promise<{}>
  setVisible(visible: boolean): Promise<{}>
  focus(): Promise<{}>
  hibernate(): Promise<{ ms: number; bytes: number }>
  revive(): Promise<{ ms: number }>
  capture(opts?: { path?: string }): Promise<CaptureResult>
  getState(): Promise<ViewState>
  waitFor(pred: (s: ViewState) => boolean, timeoutMs?: number): Promise<ViewState>
  close(): Promise<void>
  on<K extends keyof EventMap>(event: K, cb: (e: EventMap[K]) => void): this
}
