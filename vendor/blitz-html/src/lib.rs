#![allow(clippy::collapsible_if)]

mod html_document;
mod fast_inner; // sarko patch
mod html_sink;

pub use html_document::HtmlDocument;
pub use html_sink::DocumentHtmlParser;
pub use html_sink::HtmlProvider;

/// sarko patch: the HTML parser's scripting flag. With scripting on (page JS enabled), the
/// content of `<noscript>` is raw text, as in browsers; Blitz hard-coded it off, so pages with
/// JS also built (and loaded) their no-JS fallbacks, e.g. reCAPTCHA's fallback iframe. Set by
/// the embedder; a process-wide flag in the exe image (no arena data).
pub static SARKO_SCRIPTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
