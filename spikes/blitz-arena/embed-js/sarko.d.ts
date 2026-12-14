// Types for sarko.mjs (embedding protocol v2, tasks/embed-protocol.md).
import { EventEmitter } from 'node:events'
import { ChildProcess } from 'node:child_process'

export declare const PROTOCOL: 3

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
  /** 0..1 while loading, 1 when done. */
  progress: number
  zoom: number
  favicon: string | null
  theme_color: string | null
  /** Placeholder (no audio yet): always false. */
  audible: boolean
  muted: boolean
  hibernation: 'auto' | 'never'
}

export interface HelloEvent { event: 'hello'; protocol: number; version: string; pid: number; profile: string; features: string[] }
export interface NavigationRequestedEvent { event: 'navigation_requested'; view: string; url: string; disposition: 'foreground_tab' | 'background_tab' | 'new_window' }
export interface LinkHoverEvent { event: 'link_hover'; view: string; url: string | null }
export interface HibernatedEvent { event: 'hibernated'; view: string; ms: number; bytes: number; reason: 'requested' | 'idle' }
export interface RevivedEvent { event: 'revived'; view: string; ms: number }
export interface CrashedEvent { event: 'crashed'; view: string; reason: string }
export interface UnhandledKeyEvent { event: 'unhandled_key'; view: string; key: number; ctrl: boolean; shift: boolean; alt: boolean; dom_key: string; code: string }
export interface ConsoleMessageEvent { event: 'console_message'; view: string; level: 'log' | 'warn' | 'error'; message: string }
export interface PageErrorEvent { event: 'page_error'; view: string; message: string }
export interface IpcMessageEvent { event: 'ipc_message'; view: string; channel: string; args: unknown[]; invoke_id?: number }
export type ResourceType = 'document' | 'script' | 'stylesheet' | 'image' | 'font' | 'xhr' | 'download' | 'other'
export interface RequestEvent { event: 'request'; id: number; view: string | null; url: string; method: string; resource_type: ResourceType; initiator: string | null }
export interface ProtocolRequestEvent { event: 'protocol_request'; id: number; view: string | null; url: string; method: string }
export interface LoadFailedEvent { event: 'load_failed'; view: string; url: string; error: string }
export interface PermissionRequestEvent { event: 'permission_request'; view: string; id: number; permission: 'notifications' | 'geolocation' | 'camera' | 'microphone' | string; origin: string }
export interface NotificationEvent { event: 'notification'; view: string; title: string; body: string; icon: string | null; tag: string | null }
export interface DownloadStartedEvent { event: 'download_started'; id: number; view: string | null; url: string; filename: string; mime: string; total: number | null }
export interface DownloadProgressEvent { event: 'download_progress'; id: number; received: number; total: number | null }
export interface DownloadDoneEvent { event: 'download_done'; id: number; state: 'completed' | 'cancelled' | 'interrupted'; path: string | null; error: string | null }
export interface UnresponsiveEvent { event: 'unresponsive'; view: string; ms: number }
// v3
export interface FrameReadyEvent { event: 'frame_ready'; view: string; seq: number; slot: number; offset: number; width: number; height: number; damage: [number, number, number, number]; copy_ms: number }
export interface CursorChangedEvent { event: 'cursor_changed'; view: string; cursor: string }
export interface WillNavigateEvent { event: 'will_navigate'; id: number; view: string; url: string }
export interface FileChooserEvent { event: 'file_chooser'; id: number; view: string; multiple: boolean }
export interface AuthRequiredEvent { event: 'auth_required'; id: number; view: string; url: string; realm: string; scheme: string }
export interface DialogEvent { event: 'dialog'; view: string; kind: 'alert' | 'confirm' | 'prompt'; message: string }
export type Question = 'permission_request' | 'will_navigate' | 'file_chooser' | 'auth' | 'dialog'
/** send_input event; coordinates and deltas in device px of the view. */
export interface InputEvent {
  type: 'mouse_move' | 'mouse_down' | 'mouse_up' | 'mouse_leave' | 'wheel' | 'key_down' | 'key_up' | 'text'
  x?: number
  y?: number
  /** 0 main, 1 middle, 2 right. */
  button?: number
  dx?: number
  /** Positive scrolls down. */
  dy?: number
  /** DOM KeyboardEvent.key / .code ("Enter", "a"; "KeyA"). */
  key?: string
  code?: string
  text?: string
  ctrl?: boolean
  shift?: boolean
  alt?: boolean
}
export interface ContentSettings { javascript?: boolean; images?: boolean; languages?: string[]; popups?: boolean }

export type HostEvent =
  | HelloEvent | ViewState | NavigationRequestedEvent | LinkHoverEvent | HibernatedEvent | RevivedEvent | CrashedEvent | UnhandledKeyEvent
  | ConsoleMessageEvent | PageErrorEvent | IpcMessageEvent | RequestEvent | ProtocolRequestEvent | LoadFailedEvent | PermissionRequestEvent
  | NotificationEvent | DownloadStartedEvent | DownloadProgressEvent | DownloadDoneEvent | UnresponsiveEvent
  | FrameReadyEvent | CursorChangedEvent | WillNavigateEvent | FileChooserEvent | AuthRequiredEvent | DialogEvent

interface EventMap {
  view_state: ViewState
  navigation_requested: NavigationRequestedEvent
  link_hover: LinkHoverEvent
  hibernated: HibernatedEvent
  revived: RevivedEvent
  crashed: CrashedEvent
  unhandled_key: UnhandledKeyEvent
  console_message: ConsoleMessageEvent
  page_error: PageErrorEvent
  ipc_message: IpcMessageEvent
  request: RequestEvent
  protocol_request: ProtocolRequestEvent
  load_failed: LoadFailedEvent
  permission_request: PermissionRequestEvent
  notification: NotificationEvent
  download_started: DownloadStartedEvent
  download_progress: DownloadProgressEvent
  download_done: DownloadDoneEvent
  unresponsive: UnresponsiveEvent
  frame_ready: FrameReadyEvent
  cursor_changed: CursorChangedEvent
  will_navigate: WillNavigateEvent
  file_chooser: FileChooserEvent
  auth_required: AuthRequiredEvent
  dialog: DialogEvent
}

export interface SpawnOptions {
  /** Profile name (one host per profile; default "default"). */
  profile?: string
  /** Profile folder (default %LOCALAPPDATA%\sarko-host\<profile>). */
  dataDir?: string
  /** Hidden views hibernate after this many idle seconds (default 60). */
  idleSecs?: number
  /** Proxy for every request of the profile, e.g. 'socks5h://127.0.0.1:9050'. */
  proxy?: string
  /** Raster on the GPU (device opened at the first frame) instead of the CPU. */
  gpu?: boolean
  /** Questions this client answers (default ['permission_request']); the host decides the rest. */
  subscribe?: Question[]
  args?: string[]
  env?: NodeJS.ProcessEnv
  stderr?: 'inherit' | 'pipe' | 'ignore'
  timeoutMs?: number
}

export interface CreateViewOptions {
  url: string
  /** HWND of the embedder window: number, bigint, or BrowserWindow.getNativeWindowHandle(). Omit for offscreen views. */
  parent?: number | bigint | Uint8Array
  rect: Rect
  /** Device pixel ratio (default 1). */
  scale?: number
  visible?: boolean
  profile?: string
  /** Script run in the page's context before page scripts (trusted views or local/custom-scheme pages only). */
  preload?: string
  /** Allow the preload and the IPC bridge on any origin (the preload shares the page's JS context). */
  trusted?: boolean
  userAgent?: string
  /** 'window' (default with a parent), 'shared_memory' (frame_ready events + readFrame) or 'headless' (capture only). */
  target?: 'window' | 'shared_memory' | 'headless'
  /** Save the view when the host exits; a later host restores it from this key. */
  restoreKey?: string
}

export interface CaptureResult {
  width: number
  height: number
  render_ms: number
  path?: string
  png_base64?: string
}

export interface ElementInfo { tag: string; id: string; text: string; x: number; y: number; width: number; height: number }
export interface FindResult { matches: number; active_match_ordinal: number }
export interface Cookie { name: string; value: string; domain: string; host_only: boolean; path: string; secure: boolean; http_only: boolean; expires: number | null }
export interface MemoryInfo { view: string; arena_bytes: number; js_heap_bytes: number; hibernated: boolean }
export interface IpcEvent { sender: SarkoView | undefined; channel: string; view: string }
export type IpcHandler = (event: IpcEvent, ...args: any[]) => unknown
/** A protocol handler answers with a fetch Response or a plain object. */
export type ProtocolAnswer = Response | { status?: number; mime?: string; body?: string | Uint8Array; path?: string }
export type ProtocolHandler = (req: { url: string; method: string; view: string | null }) => ProtocolAnswer | Promise<ProtocolAnswer>

export declare function hwndToNumber(h: number | bigint | Uint8Array): number

export declare class SarkoHost extends EventEmitter {
  static spawn(exePath: string, opts?: SpawnOptions): Promise<SarkoHost>
  readonly child: ChildProcess
  readonly views: Map<string, SarkoView>
  info: HelloEvent
  request(method: string, params?: object): Promise<any>
  createView(opts: CreateViewOptions): Promise<SarkoView>
  getState(): Promise<ViewState[]>
  setRequestFilter(opts?: { rules?: string[]; intercept?: boolean; interceptTypes?: ResourceType[] }): Promise<{ rules: number }>
  decideRequest(id: number, action: 'allow' | 'block' | 'redirect', opts?: { url?: string; headers?: Record<string, string> }): Promise<{}>
  registerProtocol(scheme: string, handler: ProtocolHandler): Promise<void>
  unregisterProtocol(scheme: string): Promise<void>
  setProxy(proxy: string | null): Promise<{ proxy: string | null }>
  getCookies(url?: string): Promise<Cookie[]>
  setCookie(url: string, setCookieHeader: string): Promise<{}>
  removeCookies(opts?: { url?: string; name?: string }): Promise<number>
  setUserAgent(userAgent: string): Promise<{}>
  setExtraHeaders(headers: Record<string, string>): Promise<{}>
  downloadURL(url: string): Promise<{}>
  decideDownload(id: number, path: string | null): Promise<{}>
  cancelDownload(id: number): Promise<boolean>
  getMemory(): Promise<{ views: MemoryInfo[]; process: { working_set_bytes: number; private_bytes: number } }>
  handle(channel: string, handler: IpcHandler): void
  removeHandler(channel: string): void
  setPolicy(p: { permissions?: Record<string, Record<string, boolean>>; blockNavigation?: string[]; confirm?: boolean; prompt?: string; subscribe?: Question[] }): Promise<{}>
  setContentSettings(s: ContentSettings): Promise<{}>
  decideNavigation(id: number, allow: boolean, url?: string): Promise<{}>
  chooseFiles(id: number, paths: string[]): Promise<{}>
  replyAuth(id: number, user?: string, password?: string): Promise<{}>
  getSavedViews(): Promise<{ key: string; url: string; title: string; snapshot: boolean }[]>
  discardSavedView(key: string): Promise<{ discarded: boolean }>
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
  /** createView restored a saved view (restoreKey). */
  restored: boolean
  /** Frames file of a shared_memory view. */
  framesPath: string | null
  sendInput(event: InputEvent): Promise<{}>
  /** Electron's sendInputEvent shape (mouseDown, mouseUp, mouseMove, mouseWheel, keyDown, keyUp, char). */
  sendInputEvent(e: { type: string; x?: number; y?: number; button?: 'left' | 'middle' | 'right'; modifiers?: string[]; deltaX?: number; deltaY?: number; keyCode?: string }): Promise<{}>
  setContentSettings(s: ContentSettings & { colorScheme?: 'light' | 'dark' }): Promise<{}>
  /** Pixels of a frame_ready event: width*height 0x00RRGGBB (BGRA bytes). */
  readFrame(ev: FrameReadyEvent): Buffer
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
  executeJavaScript(code: string, opts?: { awaitPromise?: boolean }): Promise<any>
  insertCSS(css: string): Promise<string>
  removeInsertedCSS(key: string): Promise<boolean>
  setZoomFactor(factor: number): Promise<{ factor: number }>
  getZoomFactor(): Promise<number>
  setUserAgent(userAgent: string): Promise<{}>
  setExtraHeaders(headers: Record<string, string>): Promise<{}>
  findInPage(text: string, opts?: { matchCase?: boolean; forward?: boolean; newSession?: boolean }): Promise<FindResult>
  stopFindInPage(): Promise<{}>
  getHTML(): Promise<string>
  getText(): Promise<string>
  querySelector(selector: string): Promise<ElementInfo | null>
  querySelectorAll(selector: string): Promise<ElementInfo[]>
  scrollTo(target: { y: number } | { selector: string }): Promise<number>
  checkBeforeUnload(): Promise<boolean>
  setPreload(preload: string | null, opts?: { trusted?: boolean }): Promise<{}>
  send(channel: string, ...args: unknown[]): Promise<{}>
  handle(channel: string, handler: IpcHandler): void
  removeHandler(channel: string): void
  decidePermission(id: number, granted: boolean, data?: unknown): Promise<{}>
  getMemory(): Promise<MemoryInfo>
  setHibernation(policy: 'auto' | 'never' | 'now', idleSecs?: number): Promise<{}>
  setAudioMuted(muted: boolean): Promise<{}>
  downloadURL(url: string): Promise<{}>
  waitFor(pred: (s: ViewState) => boolean, timeoutMs?: number): Promise<ViewState>
  close(): Promise<void>
  on<K extends keyof EventMap>(event: K, cb: (e: EventMap[K]) => void): this
  on(event: 'closed', cb: () => void): this
}
