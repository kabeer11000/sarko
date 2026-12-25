//! Streamed document loads (experiment, tasks/first-load.md "Streaming"). SARKO_STREAM:
//! `preload` runs the preload scanner over the partial body, so stylesheets, scripts and
//! images are requested before the last byte; `paint` also shows a preview when the body is
//! slow. Unset: the document is delivered whole, as before.
//!
//! The preview is a throwaway document parsed from the prefix received so far: no scripts, no
//! history entry, no frames. The real document is still parsed once from the whole body and
//! replaces it, so script order, document.write and charset sniffing are what they were, and
//! no parser state outlives a call (nothing to snapshot; a loading tab does not hibernate).
//! ponytail: one preview per load, and the prefix is parsed twice; an incremental html5ever
//! parser in the arena is the upgrade if pages need to keep growing while they stream.

use crate::engine::App;
use crate::net;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Preload,
    Paint,
}

pub fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new(); // Copy, no heap
    *MODE.get_or_init(|| match std::env::var("SARKO_STREAM").as_deref() {
        Ok("preload") => Mode::Preload,
        Ok("paint" | "1") => Mode::Paint,
        _ => Mode::Off,
    })
}

/// How long a body must still be incomplete after its first bytes before it is previewed:
/// faster loads never pay for the second parse.
const PREVIEW_AFTER: Duration = Duration::from_millis(150);
/// The scanner rescans the whole prefix, so it stops here.
const SCAN_LIMIT: usize = 512 << 10;

/// The body of a document request received so far (system heap, on the tab).
pub struct Partial {
    req: u32,
    res: net::Response,
    first: Instant,
    scanned: usize,
    previewed: bool,
    /// Offset in the decoded prefix of the first parser-blocking script.
    blocking: Option<usize>,
}

impl App {
    /// A part of tab `i`'s streamed document request `req`.
    pub(crate) fn document_part(&mut self, i: usize, req: u32, part: net::Part) {
        let current = self.tabs[i].doc_req == Some(req);
        let slot = &mut self.tabs[i].load.stream;
        match part {
            net::Part::Head { url, status, content_type, headers } if current => {
                let res = net::Response { url, status, content_type, body: Vec::new(), headers };
                *slot = Some(Box::new(Partial { req, res, first: Instant::now(), scanned: 0, previewed: false, blocking: None }));
            }
            net::Part::Data(d) => {
                if let Some(p) = slot.as_mut().filter(|p| p.req == req) {
                    p.res.body.extend_from_slice(&d);
                }
            }
            net::Part::End(end) => {
                self.doc_reqs.remove(&req);
                let res = slot.take_if(|p| p.req == req).map(|p| p.res);
                if current {
                    let res = end.and_then(|()| res.ok_or_else(|| "empty response".to_string()));
                    self.document_arrived(i, &res);
                }
            }
            _ => {}
        }
    }

    /// Once per pump: scan what arrived, and preview a body that is taking long.
    pub(crate) fn stream_tick(&mut self) {
        for i in 0..self.tabs.len() {
            let tab = &mut self.tabs[i];
            let Some(p) = tab.load.stream.as_mut().filter(|p| tab.doc_req == Some(p.req)) else { continue };
            let ct = p.res.content_type.to_ascii_lowercase();
            if !ct.contains("text/html") || !p.res.url.starts_with("http") {
                continue;
            }
            let fresh = p.res.body.len() > p.scanned && p.scanned < SCAN_LIMIT;
            let due = mode() == Mode::Paint && !p.previewed && p.first.elapsed() >= PREVIEW_AFTER;
            if !fresh && !due {
                continue;
            }
            p.scanned = p.res.body.len();
            let (mut html, _) = crate::webstd::encoding::decode_document(&p.res.body, &ct, &p.res.url, None);
            // A tag still arriving would be read with half an URL.
            html.truncate(html.rfind('<').unwrap_or(0));
            let url = p.res.url.clone();
            if fresh {
                let blocking = self.preload(i, &html, &url);
                if let Some(p) = self.tabs[i].load.stream.as_mut() {
                    p.blocking = blocking;
                }
            }
            if !due || !self.tabs[i].load.css_arrived() {
                continue;
            }
            let Some(p) = self.tabs[i].load.stream.as_mut() else { continue };
            // Browsers paint nothing past a script the parser waits for.
            if let Some(at) = p.blocking {
                html.truncate(at);
            }
            if !html.to_ascii_lowercase().contains("<body") {
                continue;
            }
            p.previewed = true;
            // The prefix is already text: parse it as UTF-8 whatever the response said.
            let res = net::Response { url, status: p.res.status, content_type: "text/html; charset=utf-8".into(), body: html.into_bytes(), headers: Vec::new() };
            self.tabs[i].load.preview_next = true;
            self.document_arrived(i, &Ok(res));
        }
    }
}
