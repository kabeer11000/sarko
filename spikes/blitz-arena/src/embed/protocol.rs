//! Embedding protocol v3 (spec: tasks/embed-protocol.md). Frames on stdin/stdout of
//! sarko-host: u32 little-endian byte length, then that many bytes of UTF-8 JSON.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};

pub const PROTOCOL: u32 = 3;
/// What this host supports beyond the protocol number (v3 hello `features`): additive work is
/// announced here instead of bumping the version.
pub const FEATURES: &[&str] = &["send_input", "headless", "shared_memory", "restore_key", "policy", "content_settings", "gpu_raster"];
/// Questions a v3 client may subscribe to (hello `subscribe`); unsubscribed ones take their
/// default without a round trip. v1/v2 clients are subscribed to `permission_request`.
pub const SUBSCRIBABLE: &[&str] = &["permission_request", "will_navigate", "file_chooser", "auth", "dialog"];
/// Oldest protocol a client may ask for in `hello` (v1 clients get v1 behaviour: no
/// download flow; every v2 addition is otherwise additive).
pub const MIN_PROTOCOL: u32 = 1;

/// Frames larger than this are a protocol error (a capture of a 4K view is ~10 MB base64).
pub const MAX_FRAME: usize = 64 << 20;

/// Device pixels, relative to the parent window's client area.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub call: Call,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Call {
    Hello {
        protocol: u32,
        /// v3: questions the client answers (SUBSCRIBABLE).
        #[serde(default)]
        subscribe: Vec<String>,
    },
    CreateView {
        url: String,
        /// Child window of this HWND; absent or 0: no window (`target` shared_memory/headless).
        #[serde(default)]
        parent_hwnd: u64,
        rect: Rect,
        #[serde(default)]
        scale: Option<f32>,
        #[serde(default = "yes")]
        visible: bool,
        #[serde(default)]
        profile: Option<String>,
        /// v2: script run in the page's context before page scripts (see `set_preload`).
        #[serde(default)]
        preload: Option<String>,
        #[serde(default)]
        trusted: bool,
        #[serde(default)]
        user_agent: Option<String>,
        /// v3: "window" (default with a parent), "shared_memory" (frames in a mapped file,
        /// `frame_ready` events) or "headless" (capture only).
        #[serde(default)]
        target: Option<String>,
        /// v3: save the view under this key when the host exits and restore it here if a view
        /// was saved under it (`url` is then only the fallback).
        #[serde(default)]
        restore_key: Option<String>,
    },
    Navigate { view: String, url: String },
    GoBack { view: String },
    GoForward { view: String },
    Reload { view: String },
    Stop { view: String },
    SetRect {
        view: String,
        rect: Rect,
        #[serde(default)]
        scale: Option<f32>,
    },
    SetVisible { view: String, visible: bool },
    Focus { view: String },
    CloseView { view: String },
    HibernateView { view: String },
    ReviveView { view: String },
    CaptureView {
        view: String,
        #[serde(default)]
        path: Option<String>,
    },
    GetState {
        #[serde(default)]
        view: Option<String>,
    },
    Shutdown {},

    // ---- v2: page control.
    /// Result: `{value}` (JSON of the completion value; promises are awaited).
    ExecuteJavascript {
        view: String,
        code: String,
        #[serde(default = "yes")]
        await_promise: bool,
    },
    InsertCss { view: String, css: String },
    RemoveCss { view: String, key: String },
    SetZoom { view: String, factor: f32 },
    GetZoom { view: String },
    /// Without `view`: the profile's default.
    SetUserAgent {
        #[serde(default)]
        view: Option<String>,
        user_agent: String,
    },
    /// Without `view`: added to every request of the profile.
    SetExtraHeaders {
        #[serde(default)]
        view: Option<String>,
        headers: BTreeMap<String, String>,
    },
    FindInPage {
        view: String,
        text: String,
        #[serde(default)]
        match_case: bool,
        #[serde(default = "yes")]
        forward: bool,
        /// Start over even if `text` is the current search (otherwise it steps to the next
        /// or previous match).
        #[serde(default)]
        new_session: bool,
    },
    StopFindInPage { view: String },
    GetHtml { view: String },
    GetText { view: String },
    QuerySelector {
        view: String,
        selector: String,
        #[serde(default)]
        all: bool,
    },
    ScrollTo {
        view: String,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        selector: Option<String>,
    },

    // ---- v2: preload and IPC.
    SetPreload {
        view: String,
        #[serde(default)]
        preload: Option<String>,
        #[serde(default)]
        trusted: Option<bool>,
    },
    /// webContents.send: page listeners registered with sarko.ipc.on(channel).
    IpcSend {
        view: String,
        channel: String,
        #[serde(default)]
        args: Vec<Value>,
    },
    /// Answer to an `ipc_message` that carried an `invoke_id`.
    IpcReply {
        view: String,
        invoke_id: u64,
        #[serde(default = "yes")]
        ok: bool,
        #[serde(default)]
        value: Value,
        #[serde(default)]
        error: Option<String>,
    },

    // ---- v2: network.
    SetRequestFilter {
        /// Adblock Plus syntax subset, decided in the host without a round trip.
        #[serde(default)]
        rules: Vec<String>,
        /// Send a `request` event and wait for `request_decision` (for unmatched requests).
        #[serde(default)]
        intercept: bool,
        /// Resource types to intercept (empty = all).
        #[serde(default)]
        intercept_types: Vec<String>,
    },
    RequestDecision {
        id: u64,
        action: String,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    RegisterProtocol { scheme: String },
    UnregisterProtocol { scheme: String },
    ProtocolResponse {
        id: u64,
        #[serde(default = "ok_status")]
        status: u16,
        #[serde(default)]
        mime: Option<String>,
        #[serde(default)]
        body: Option<String>,
        #[serde(default)]
        body_base64: Option<String>,
        /// Serve a file from disk.
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        error: Option<String>,
    },
    SetProxy {
        #[serde(default)]
        proxy: Option<String>,
    },
    GetCookies {
        #[serde(default)]
        url: Option<String>,
    },
    SetCookie { url: String, cookie: String },
    RemoveCookies {
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        name: Option<String>,
    },

    // ---- v2: lifecycle.
    PermissionDecision {
        view: String,
        id: u64,
        granted: bool,
        #[serde(default)]
        data: Value,
    },
    /// `path` null cancels.
    DownloadDecision {
        id: u64,
        #[serde(default)]
        path: Option<String>,
    },
    DownloadUrl {
        #[serde(default)]
        view: Option<String>,
        url: String,
    },
    CancelDownload { id: u64 },
    CheckBeforeUnload { view: String },
    GetMemory {
        #[serde(default)]
        view: Option<String>,
    },
    /// policy: "auto" (host idle policy), "never" (pinned) or "now".
    SetHibernation {
        view: String,
        policy: String,
        #[serde(default)]
        idle_secs: Option<u64>,
    },
    SetAudioMuted { view: String, muted: bool },

    // ---- v3
    /// One input event (crate::api::InputEvent: type, x, y, button, dx, dy, key, code, text,
    /// ctrl, shift, alt); device px of the view.
    SendInput { view: String, event: crate::api::InputEvent },
    /// Answer to `will_navigate`: allow (optionally to another `url`) or cancel.
    NavigationDecision {
        id: u64,
        allow: bool,
        #[serde(default)]
        url: Option<String>,
    },
    /// Answer to `file_chooser` (empty = cancelled).
    FileChooserReply {
        id: u64,
        #[serde(default)]
        paths: Vec<String>,
    },
    /// Answer to `auth_required`; no `user` cancels.
    AuthReply {
        id: u64,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        password: Option<String>,
    },
    /// Declarative policy (decided in the host, no round trip); fields given replace the
    /// current ones.
    SetPolicy {
        /// origin ("*" = any) -> permission name -> granted.
        #[serde(default)]
        permissions: Option<BTreeMap<String, BTreeMap<String, bool>>>,
        /// URL prefixes page-initiated navigations may not load.
        #[serde(default)]
        block_navigation: Option<Vec<String>>,
        /// confirm() result.
        #[serde(default)]
        confirm: Option<bool>,
        /// prompt() result (until set: null, as if cancelled).
        #[serde(default)]
        prompt: Option<String>,
        #[serde(default)]
        subscribe: Option<Vec<String>>,
    },
    /// Without `view`: the profile default for later documents. Fields given replace.
    SetContentSettings {
        #[serde(default)]
        view: Option<String>,
        #[serde(default)]
        javascript: Option<bool>,
        #[serde(default)]
        images: Option<bool>,
        /// "light" or "dark" (prefers-color-scheme), view only.
        #[serde(default)]
        color_scheme: Option<String>,
        /// navigator.languages and Accept-Language, e.g. ["de-DE", "en"].
        #[serde(default)]
        languages: Option<Vec<String>>,
        /// false: window.open and target links are dropped instead of navigation_requested.
        #[serde(default)]
        popups: Option<bool>,
    },
    GetSavedViews {},
    DiscardSavedView { key: String },
}

fn ok_status() -> u16 {
    200
}

impl Call {
    /// The view a call targets, if any (used to attribute a crash).
    pub fn view(&self) -> Option<&str> {
        match self {
            Call::Navigate { view, .. }
            | Call::GoBack { view }
            | Call::GoForward { view }
            | Call::Reload { view }
            | Call::Stop { view }
            | Call::SetRect { view, .. }
            | Call::SetVisible { view, .. }
            | Call::Focus { view }
            | Call::CloseView { view }
            | Call::HibernateView { view }
            | Call::ReviveView { view }
            | Call::CaptureView { view, .. }
            | Call::ExecuteJavascript { view, .. }
            | Call::InsertCss { view, .. }
            | Call::RemoveCss { view, .. }
            | Call::SetZoom { view, .. }
            | Call::GetZoom { view }
            | Call::FindInPage { view, .. }
            | Call::StopFindInPage { view }
            | Call::GetHtml { view }
            | Call::GetText { view }
            | Call::QuerySelector { view, .. }
            | Call::ScrollTo { view, .. }
            | Call::SetPreload { view, .. }
            | Call::IpcSend { view, .. }
            | Call::IpcReply { view, .. }
            | Call::PermissionDecision { view, .. }
            | Call::CheckBeforeUnload { view }
            | Call::SetHibernation { view, .. }
            | Call::SetAudioMuted { view, .. }
            | Call::SendInput { view, .. } => Some(view),
            Call::GetState { view }
            | Call::SetContentSettings { view, .. } | Call::SetUserAgent { view, .. } | Call::SetExtraHeaders { view, .. } | Call::DownloadUrl { view, .. } | Call::GetMemory { view } => view.as_deref(),
            _ => None,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn ok(id: u64, result: serde_json::Value) -> Response {
        Response { id, ok: true, result: Some(result), error: None }
    }
    pub fn err(id: u64, error: impl Into<String>) -> Response {
        Response { id, ok: false, result: None, error: Some(error.into()) }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewState {
    pub view: String,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub hibernated: bool,
    pub crashed: bool,
    pub visible: bool,
    pub arena_bytes: usize,
    // v2
    /// 0..1 while loading (document, then sub-resources), 1 when done.
    pub progress: f32,
    pub zoom: f32,
    pub favicon: Option<String>,
    pub theme_color: Option<String>,
    /// Placeholder: the engine plays no audio yet.
    pub audible: bool,
    pub muted: bool,
    /// "auto" or "never".
    pub hibernation: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// First frame the host writes.
    Hello { protocol: u32, version: String, pid: u32, profile: String, features: Vec<String> },
    ViewState(ViewState),
    /// A link asked for a new window (target=_blank, middle click, ctrl+click). The host does
    /// not open it; the embedder decides (usually create_view in a new tab).
    NavigationRequested { view: String, url: String, disposition: String },
    LinkHover { view: String, url: Option<String> },
    Hibernated { view: String, ms: f64, bytes: usize, reason: String },
    Revived { view: String, ms: f64 },
    Crashed { view: String, reason: String },
    /// A key the view did not use (accelerators such as Ctrl+T belong to the embedder).
    /// `key` is the Windows virtual-key code (0 for injected events); v3 adds the DOM
    /// `dom_key` and `code`.
    UnhandledKey { view: String, key: u32, ctrl: bool, shift: bool, alt: bool, dom_key: String, code: String },

    // ---- v2
    /// level: log, warn or error.
    ConsoleMessage { view: String, level: String, message: String },
    /// An uncaught exception (or rejected promise) in page code.
    PageError { view: String, message: String },
    /// sarko.ipc.send / invoke from the page (`invoke_id` set: answer with ipc_reply).
    IpcMessage {
        view: String,
        channel: String,
        args: Vec<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        invoke_id: Option<u64>,
    },
    /// Intercepted request: answer with request_decision (allowed after 10 s).
    Request { id: u64, view: Option<String>, url: String, method: String, resource_type: String, initiator: Option<String> },
    /// A request for a registered custom scheme: answer with protocol_response.
    ProtocolRequest { id: u64, view: Option<String>, url: String, method: String },
    /// The document request failed (network error or blocked); the view shows an error page.
    LoadFailed { view: String, url: String, error: String },
    /// Answer with permission_decision.
    PermissionRequest { view: String, id: u64, permission: String, origin: String },
    Notification { view: String, title: String, body: String, icon: Option<String>, tag: Option<String> },
    /// Answer with download_decision (path, or null to cancel; cancelled after 120 s).
    DownloadStarted { id: u64, view: Option<String>, url: String, filename: String, mime: String, total: Option<u64> },
    DownloadProgress { id: u64, received: u64, total: Option<u64> },
    /// state: completed, cancelled or interrupted.
    DownloadDone { id: u64, state: String, path: Option<String>, error: Option<String> },
    /// The page kept the host busy this long in one go (script or render).
    Unresponsive { view: String, ms: f64 },

    // ---- v3
    /// A shared-memory view has a new frame: `width * height` 0x00RRGGBB pixels at byte
    /// `offset` of its frames file (frames.rs has the layout); `damage` = [x, y, width,
    /// height] of what changed since the previous frame; `copy_ms` = host time to store it.
    FrameReady { view: String, seq: u64, slot: u32, offset: u64, width: u32, height: u32, damage: [u32; 4], copy_ms: f64 },
    /// The CSS cursor over the view changed (offscreen views draw it themselves).
    CursorChanged { view: String, cursor: String },
    /// Subscribed: a page-initiated navigation waits for `navigation_decision` (allowed after 10 s).
    WillNavigate { id: u64, view: String, url: String },
    /// Subscribed: `<input type=file>` waits for `file_chooser_reply` (cancelled after 120 s).
    FileChooser { id: u64, view: String, multiple: bool },
    /// Subscribed: HTTP authentication, answer with `auth_reply` (cancelled after 120 s).
    AuthRequired { id: u64, view: String, url: String, realm: String, scheme: String },
    /// Subscribed: alert/confirm/prompt ran (answered from `set_policy`, the page did not wait).
    Dialog { view: String, kind: String, message: String },
}

pub fn read_frame(r: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("frame of {len} bytes")));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(Some(buf))
}

pub fn write_frame(w: &mut impl Write, msg: &impl Serialize) -> io::Result<()> {
    let body = serde_json::to_vec(msg)?;
    w.write_all(&(body.len() as u32).to_le_bytes())?;
    w.write_all(&body)?;
    w.flush()
}

/// Parse one request frame. On error, returns the request id if it could be read, so the
/// host can still answer it.
/// `params` may be omitted (or null) when a method takes none or only optional ones.
pub fn parse_request(frame: &[u8]) -> Result<Request, (Option<u64>, String)> {
    let mut v: serde_json::Value = serde_json::from_slice(frame).map_err(|e| (None, format!("bad request: {e}")))?;
    let id = v.get("id").and_then(|i| i.as_u64());
    if let Some(o) = v.as_object_mut() {
        if o.get("params").is_none_or(|p| p.is_null()) {
            o.insert("params".into(), serde_json::json!({}));
        }
    }
    serde_json::from_value::<Request>(v).map_err(|e| (id, format!("bad request: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_requests() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &serde_json::json!({"id": 7, "method": "go_back", "params": {"view": "v1"}})).unwrap();
        let frame = read_frame(&mut buf.as_slice()).unwrap().unwrap();
        let req = parse_request(&frame).unwrap();
        assert_eq!(req.id, 7);
        assert!(matches!(req.call, Call::GoBack { ref view } if view == "v1"));
        let req = parse_request(br#"{"id":8,"method":"shutdown"}"#).unwrap();
        assert!(matches!(req.call, Call::Shutdown {}));
        let req = parse_request(br#"{"id":8,"method":"shutdown","params":{}}"#).unwrap();
        assert!(matches!(req.call, Call::Shutdown {}));
        let req = parse_request(br#"{"id":8,"method":"get_state","params":null}"#).unwrap();
        assert!(matches!(req.call, Call::GetState { view: None }));
        let req = parse_request(br#"{"id":9,"method":"create_view","params":{"url":"about:blank","parent_hwnd":1,"rect":{"x":0,"y":0,"width":10,"height":10}}}"#).unwrap();
        assert!(matches!(req.call, Call::CreateView { visible: true, scale: None, .. }));
        assert_eq!(parse_request(br#"{"id":3,"method":"fly"}"#).unwrap_err().0, Some(3));
        assert!(read_frame(&mut &b""[..]).unwrap().is_none());
    }
}
