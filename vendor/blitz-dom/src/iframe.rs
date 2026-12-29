//! Loading of `<iframe>` elements into sub-documents.

use std::sync::Arc;
use std::sync::mpsc::Sender;

use blitz_traits::navigation::{NavigationOptions, NavigationProvider};
use blitz_traits::net::{AbortController, AbortSignal, Body, Url};
use blitz_traits::node_id::NodeId;
use blitz_traits::shell::ShellProvider;

use crate::document::DocumentEvent;
use crate::net::{DocumentSrcHandler, ResourceHandler, stamped_request};
use crate::{BaseDocument, DocumentConfig, UserAgentStylesheet, local_name};

/// Maximum nesting depth of documents-within-documents. Iframes nested deeper
/// than this are not loaded (this guards against infinitely recursive
/// self-embedding pages).
pub(crate) const MAX_SUBDOCUMENT_DEPTH: usize = 10;

/// Per-iframe load state: the abort controller covering the current
/// "generation" of the iframe's content (the HTML fetch and, once loaded, the
/// sub-document's own sub-resource fetches), plus the id of the in-flight HTML
/// request (if any) so stale responses can be discarded.
pub(crate) struct IframeLoad {
    pub(crate) request_id: Option<usize>,
    pub(crate) abort_controller: AbortController,
    /// sarko patch: the fragment of the URL being loaded. Fetch never sends it, so the response
    /// URL lacks it; the document's URL keeps it (HTML navigation), or hash routers see no hash.
    pub(crate) fragment: Option<String>,
}

/// A [`NavigationProvider`] given to iframe sub-documents. It routes
/// navigations (e.g. link clicks within the iframe) back to the parent
/// document, which reloads the iframe's sub-document with the new URL.
struct IframeNavigationProvider {
    node_id: NodeId,
    tx: Sender<DocumentEvent>,
    shell_provider: Arc<dyn ShellProvider>,
}

impl NavigationProvider for IframeNavigationProvider {
    fn navigate_to(&self, options: NavigationOptions) {
        let _ = self.tx.send(DocumentEvent::NavigateIframe {
            node_id: self.node_id,
            url: options.url,
        });
        self.shell_provider.request_redraw();
    }
}

impl BaseDocument {
    /// Build the [`DocumentConfig`] for an iframe sub-document, inheriting
    /// providers and settings from this (parent) document.
    fn iframe_document_config(
        &self,
        node_id: NodeId,
        base_url: Option<String>,
        abort_signal: AbortSignal,
    ) -> DocumentConfig {
        // sarko patch: the parent's device scale from the start (devicePixelRatio, screen and
        // media queries agree across frames before the first layout syncs the size), at the
        // iframe's laid-out size or the default 300x150 CSS px.
        let s = self.viewport.scale();
        // sarko patch: the frame's viewport is its content box (not border and padding).
        let size = self.get_node(node_id).map(|n| (n.final_layout().content_box_width(), n.final_layout().content_box_height())).filter(|z| z.0 > 0.0 && z.1 > 0.0);
        let (w, h) = size.unwrap_or((300.0, 150.0));
        let viewport = blitz_traits::shell::Viewport {
            color_scheme: self.viewport.color_scheme,
            window_size: ((w * s) as u32, (h * s) as u32),
            hidpi_scale: self.viewport.hidpi_scale,
            zoom: self.viewport.zoom,
        };
        DocumentConfig {
            viewport: Some(viewport),
            base_url,
            ua_stylesheets: vec![UserAgentStylesheet::default_sheet()],
            net_provider: Some(self.net_provider.clone()),
            navigation_provider: Some(Arc::new(IframeNavigationProvider {
                node_id,
                tx: self.tx.clone(),
                shell_provider: self.shell_provider.clone(),
            })),
            shell_provider: Some(self.shell_provider.clone()),
            html_parser_provider: Some(self.html_parser_provider.clone()),
            font_ctx: Some(self.font_ctx.lock().unwrap().clone()),
            media_type: Some(self.media_type.clone()),
            style_threading: self.style_threading,
            incremental: Some(self.incremental_layout),
            abort_signal: Some(abort_signal),
            subdocument_depth: self.subdocument_depth + 1,
            time_origin: self.frame_time,
            // A sub-document is a separate devtools target with its own provider
            #[cfg(feature = "devtools")]
            devtools_provider: None,
        }
    }

    /// Abort the current generation of the iframe's content (in-flight HTML
    /// fetch and/or the loaded sub-document's sub-resource fetches) and start
    /// a new generation.
    fn new_iframe_generation(&mut self, node_id: NodeId, request_id: Option<usize>) -> AbortSignal {
        if let Some(load) = self.iframe_loads.remove(&node_id) {
            load.abort_controller.abort();
        }
        let abort_controller = AbortController::default();
        let signal = abort_controller.signal.clone();
        self.iframe_loads.insert(
            node_id,
            IframeLoad {
                request_id,
                abort_controller,
                fragment: None,
            },
        );
        signal
    }

    /// Parse `html` and attach the resulting document as `node_id`'s
    /// sub-document.
    pub(crate) fn attach_iframe_document(
        &mut self,
        node_id: NodeId,
        html: &str,
        base_url: Option<String>,
        abort_signal: AbortSignal,
        // sarko patch: the URL to show is not `base_url`: 1 about:blank, 2 about:srcdoc.
        about: u8,
    ) {
        let config = self.iframe_document_config(node_id, base_url, abort_signal);
        let mut sub_doc = self
            .html_parser_provider
            .clone()
            .parse_document(html, config);
        sub_doc.inner_mut().sarko_about = about;
        self.set_sub_document(node_id, sub_doc);
        self.shell_provider.request_redraw();
    }

    /// Attach a sub-document parsed from the iframe's `srcdoc` attribute.
    /// Relative URLs within a `srcdoc` document resolve against the parent
    /// document's base URL.
    pub(crate) fn load_iframe_srcdoc(&mut self, node_id: NodeId, srcdoc: &str) {
        let signal = self.new_iframe_generation(node_id, None);
        let base_url = Some(self.url.to_string());
        self.attach_iframe_document(node_id, srcdoc, base_url, signal, 2);
    }

    /// Start fetching HTML for an iframe from `url`. The parsed document is
    /// attached when the response arrives (via [`DocumentEvent::ResourceLoad`]).
    pub(crate) fn start_iframe_load(&mut self, node_id: NodeId, url: Url) {
        self.fetch_iframe(node_id, url, None);
    }

    /// sarko patch: a form POSTed into an iframe (`post` = body and Content-Type).
    fn fetch_iframe(&mut self, node_id: NodeId, url: Url, post: Option<(Vec<u8>, String)>) {
        let handler = ResourceHandler::new(
            self.tx.clone(),
            self.id(),
            Some(node_id),
            self.shell_provider.clone(),
            DocumentSrcHandler,
        );
        let signal = self.new_iframe_generation(node_id, Some(handler.request_id()));
        if let Some(load) = self.iframe_loads.get_mut(&node_id) {
            load.fragment = url.fragment().map(str::to_string);
        }
        // sarko patch: a document request's Accept (Fetch, destination "iframe"); the embedder
        // also recognises iframe documents by it (charset sniffing, initiatorType).
        let mut request = stamped_request(url, Some(&signal));
        request.headers.insert(
            "accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".parse().unwrap(),
        );
        if let Some((body, content_type)) = post {
            request.method = "POST".parse().unwrap();
            request.body = Body::Bytes(body.into());
            let origin = self.url.origin().ascii_serialization();
            for (name, value) in [("content-type", content_type), ("origin", origin)] {
                if let Ok(v) = value.parse() {
                    request.headers.insert(name, v);
                }
            }
        }
        self.net_provider.fetch(self.id(), request, Box::new(handler));
    }

    /// sarko patch: submit a POST form into an iframe.
    pub fn sarko_post_iframe(&mut self, node_id: NodeId, url: Url, body: Vec<u8>, content_type: String) {
        self.fetch_iframe(node_id, url, Some((body, content_type)));
    }

    /// Handle a navigation originating from within an iframe's sub-document
    /// (e.g. a link click) by loading the new URL into the iframe.
    pub(crate) fn navigate_iframe(&mut self, node_id: NodeId, url: Url) {
        let Some(node) = self.get_node(node_id) else {
            return;
        };
        if !node.flags.is_in_document() {
            return;
        }
        self.start_iframe_load(node_id, url);
    }

    /// sarko patch: give an iframe without a document an initial about:blank one (what
    /// `contentWindow` sees while its `src` loads, or for good without `src`), keeping any
    /// load in flight: its response replaces this document when it arrives.
    pub fn sarko_blank_iframe(&mut self, node_id: NodeId) {
        if self.subdoc(node_id).is_some() {
            return;
        }
        let is_iframe = self
            .get_node(node_id)
            .filter(|n| n.flags.is_in_document())
            .and_then(|n| n.element_data())
            .is_some_and(|el| el.name.local == local_name!("iframe"));
        if !is_iframe || self.subdocument_depth >= MAX_SUBDOCUMENT_DEPTH {
            return;
        }
        let signal = match self.iframe_loads.get(&node_id) {
            Some(load) => load.abort_controller.signal.clone(),
            None => self.new_iframe_generation(node_id, None),
        };
        let base_url = Some(self.url.to_string());
        self.attach_iframe_document(node_id, "", base_url, signal, 1);
    }

    /// sarko patch: the document of this iframe is still being fetched.
    pub fn sarko_iframe_loading(&self, node_id: NodeId) -> bool {
        self.iframe_loads.get(&node_id).is_some_and(|l| l.request_id.is_some())
    }

    /// sarko patch: navigate an iframe (script-initiated: `location` in the frame, a named
    /// target, `history.back()` in the frame).
    pub fn sarko_navigate_iframe(&mut self, node_id: NodeId, url: Url) {
        if url.scheme() == "about" {
            // about:blank and friends: an empty document inheriting this one's base URL.
            let signal = self.new_iframe_generation(node_id, None);
            let base_url = Some(self.url.to_string());
            self.attach_iframe_document(node_id, "", base_url, signal, 1);
            return;
        }
        self.navigate_iframe(node_id, url);
    }

    /// Apply fetched iframe HTML, discarding stale responses (the iframe may
    /// have been removed or re-navigated since the request was issued).
    pub(crate) fn apply_iframe_html(
        &mut self,
        node_id: NodeId,
        request_id: usize,
        resolved_url: Option<String>,
        html: &str,
    ) {
        let is_current = self
            .iframe_loads
            .get(&node_id)
            .is_some_and(|load| load.request_id == Some(request_id));
        if !is_current {
            return;
        }
        let load = self.iframe_loads.get_mut(&node_id).unwrap();
        load.request_id = None;
        let signal = load.abort_controller.signal.clone();
        // sarko patch: the response URL takes the request URL's fragment when it has none.
        let resolved_url = match (resolved_url, load.fragment.take()) {
            (Some(u), Some(frag)) => Some(match Url::parse(&u) {
                Ok(mut parsed) if parsed.fragment().is_none() => {
                    parsed.set_fragment(Some(&frag));
                    parsed.to_string()
                }
                _ => u,
            }),
            (u, _) => u,
        };

        let node_is_iframe = self
            .get_node(node_id)
            .and_then(|node| node.element_data())
            .is_some_and(|el| el.name.local == local_name!("iframe"));
        if !node_is_iframe {
            return;
        }

        self.attach_iframe_document(node_id, html, resolved_url, signal, 0);
    }
}
