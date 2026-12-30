use blitz_traits::node_id::NodeId;
use selectors::context::QuirksMode;
use std::sync::atomic::Ordering as Ao;
use std::{
    io::Cursor,
    sync::{Arc, Mutex, atomic::AtomicUsize, mpsc::Sender},
};
use style::{
    font_face::{FontFaceSourceFormat, FontFaceSourceFormatKeyword, Source, SourceList},
    media_queries::MediaList,
    servo_arc::Arc as ServoArc,
    shared_lock::SharedRwLock,
    shared_lock::{Locked, SharedRwLockReadGuard},
    stylesheets::{
        CssRule, DocumentStyleSheet, ImportRule, Origin, Stylesheet, StylesheetInDocument,
        StylesheetLoader as ServoStylesheetLoader, UrlExtraData,
        import_rule::{ImportLayer, ImportSheet, ImportSupportsCondition},
    },
    values::{CssUrl, SourceLocation},
};

use blitz_traits::net::{AbortSignal, Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::ShellProvider;

use parley::FontContext;
use url::Url;

use crate::text::FaceDescriptors;
pub use crate::text::FontFaceOverrides;
use crate::{document::DocumentEvent, util::ImageType};

pub(crate) fn stamped_request(url: Url, signal: Option<&AbortSignal>) -> Request {
    let mut req = Request::get(url);
    if let Some(sig) = signal {
        req = req.signal(sig.clone());
    }
    req
}

/// sarko patch: an image request. Its Accept (Fetch, destination "image") also tells the
/// embedder what it is: a URL without an extension says nothing.
pub(crate) fn sarko_image_request(mut request: Request) -> Request {
    let accept = "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8";
    request.headers.insert("accept", accept.parse().unwrap());
    request
}

/// sarko patch: marks the request of an `<img crossorigin>` ("anonymous" or "include"), which
/// the embedder makes a CORS request. Removed like the font-display header.
pub const SARKO_CROSSORIGIN_HEADER: &str = "x-sarko-crossorigin";

pub(crate) fn stylesheet_request(mut request: Request) -> Request {
    // Fetch's default Accept value for a request with the "style" destination.
    request
        .headers
        .insert("accept", "text/css,*/*;q=0.1".parse().unwrap());
    request
}

/// sarko patch: the embedder's net provider needs a font's `font-display` to decide how long
/// first paint may wait for it. Carried in a private request header the provider removes
/// before the request goes out (sarko engine.rs `TabNet::fetch`).
pub const SARKO_FONT_DISPLAY_HEADER: &str = "x-sarko-font-display";
/// sarko patch: marks a render-blocking stylesheet request (a `<link>` in `<head>` whose media
/// matches), so the embedder can hold first paint for its `@import`s too. Removed like the
/// font-display header.
pub const SARKO_BLOCKING_HEADER: &str = "x-sarko-blocking";
/// sarko patch: "1" when the font's `unicode-range` (or its absence) covers Latin letters, the
/// faces worth holding first paint for on Latin pages; "0" for other subsets.
pub const SARKO_FONT_LATIN_HEADER: &str = "x-sarko-font-latin";

fn font_request(
    mut request: Request,
    (display, latin): (Option<style::font_face::FontDisplay>, bool),
) -> Request {
    use style::font_face::FontDisplay;
    let value = match display {
        None | Some(FontDisplay::Auto) => "auto",
        Some(FontDisplay::Block) => "block",
        Some(FontDisplay::Swap) => "swap",
        Some(FontDisplay::Fallback) => "fallback",
        Some(FontDisplay::Optional) => "optional",
    };
    request
        .headers
        .insert(SARKO_FONT_DISPLAY_HEADER, value.parse().unwrap());
    request.headers.insert(
        SARKO_FONT_LATIN_HEADER,
        (if latin { "1" } else { "0" }).parse().unwrap(),
    );
    request
}

#[derive(Clone, Debug)]
pub enum Resource {
    Image(ImageType, u32, u32, Arc<Vec<u8>>),
    /// sarko patch: an image kept encoded (bytes, content key), decoded at paint time.
    EncodedImage(ImageType, u32, u32, Vec<u8>, u64),
    #[cfg(feature = "svg")]
    Svg(ImageType, crate::node::SvgImageData),
    Css(DocumentStyleSheet),
    /// Stylesheet loaded for an `@import` rule, to be attached to the rule on the document thread
    ImportedCss(ServoArc<Locked<ImportRule>>, ServoArc<Stylesheet>),
    Font(Bytes, FontFaceOverrides),
    /// HTML fetched for an `<iframe>` element's `src`
    DocumentSrc(String),
    None,
}

pub(crate) struct ResourceHandler<T: Send + Sync + 'static> {
    doc_id: usize,
    request_id: usize,
    node_id: Option<NodeId>,
    tx: Sender<DocumentEvent>,
    shell_provider: Arc<dyn ShellProvider>,
    data: T,
}

impl<T: Send + Sync + 'static> ResourceHandler<T> {
    pub(crate) fn new(
        tx: Sender<DocumentEvent>,
        doc_id: usize,
        node_id: Option<NodeId>,
        shell_provider: Arc<dyn ShellProvider>,
        data: T,
    ) -> Self {
        static REQUEST_ID_COUNTER: AtomicUsize = AtomicUsize::new(0);
        Self {
            request_id: REQUEST_ID_COUNTER.fetch_add(1, Ao::Relaxed),
            doc_id,
            node_id,
            tx,
            shell_provider,
            data,
        }
    }

    pub(crate) fn boxed(
        tx: Sender<DocumentEvent>,
        doc_id: usize,
        node_id: Option<NodeId>,
        shell_provider: Arc<dyn ShellProvider>,
        data: T,
    ) -> Box<dyn NetHandler>
    where
        ResourceHandler<T>: NetHandler,
    {
        Box::new(Self::new(tx, doc_id, node_id, shell_provider, data)) as _
    }

    pub(crate) fn request_id(&self) -> usize {
        self.request_id
    }

    fn respond(&self, resolved_url: String, result: Result<Resource, String>) {
        let response = ResourceLoadResponse {
            request_id: self.request_id,
            node_id: self.node_id,
            resolved_url: Some(resolved_url),
            result,
        };
        let _ = self.tx.send(DocumentEvent::ResourceLoad(response));
        self.shell_provider.request_redraw();
    }
}

#[allow(unused)]
pub struct ResourceLoadResponse {
    pub request_id: usize,
    pub node_id: Option<NodeId>,
    pub resolved_url: Option<String>,
    pub result: Result<Resource, String>,
}

pub struct StylesheetHandler {
    pub source_url: Url,
    pub guard: SharedRwLock,
    pub net_provider: Arc<dyn NetProvider>,
    pub abort_signal: Option<AbortSignal>,
}

impl NetHandler for ResourceHandler<StylesheetHandler> {
    fn error(self: Box<Self>, url: String, _error: String) {
        // sarko patch: a sheet that failed to load still exists, empty, like in browsers
        // (`link.sheet`, `document.styleSheets`; the element gets its `error` event).
        self.bytes(url, Bytes::new());
    }

    fn bytes(self: Box<Self>, resolved_url: String, bytes: Bytes) {
        // NOTE(Nico): I don't *think* external stylesheets should have HTML entities escaped
        // let escaped_css = html_escape::decode_html_entities(css);

        let sheet = Stylesheet::from_bytes(
            &bytes,
            self.data.source_url.clone().into(),
            None,
            None,
            Origin::Author,
            ServoArc::new(self.data.guard.wrap(MediaList::empty())),
            self.data.guard.clone(),
            Some(&StylesheetLoader {
                tx: self.tx.clone(),
                doc_id: self.doc_id,
                net_provider: self.data.net_provider.clone(),
                shell_provider: self.shell_provider.clone(),
                abort_signal: self.data.abort_signal.clone(),
                import_depth: 0,
            }),
            None, // error_reporter
            QuirksMode::NoQuirks,
        );

        self.respond(
            resolved_url,
            Ok(Resource::Css(DocumentStyleSheet(ServoArc::new(sheet)))),
        );
    }
}

/// Maximum depth of nested `@import` rules. Imports nested deeper than this
/// are refused, preventing unbounded recursion (e.g. a stylesheet whose
/// resolved `@import` URL yields another stylesheet importing in turn, with
/// the URL growing geometrically at each level).
const MAX_IMPORT_DEPTH: usize = 16;

#[derive(Clone)]
pub(crate) struct StylesheetLoader {
    pub(crate) tx: Sender<DocumentEvent>,
    pub(crate) doc_id: usize,
    pub(crate) net_provider: Arc<dyn NetProvider>,
    pub(crate) shell_provider: Arc<dyn ShellProvider>,
    pub(crate) abort_signal: Option<AbortSignal>,
    /// Depth of `@import` nesting for the stylesheet this loader is parsing
    /// (0 for a top-level stylesheet)
    pub(crate) import_depth: usize,
}
impl ServoStylesheetLoader for StylesheetLoader {
    fn request_stylesheet(
        &self,
        url: CssUrl,
        location: SourceLocation,
        lock: &SharedRwLock,
        media: ServoArc<Locked<MediaList>>,
        supports: Option<ImportSupportsCondition>,
        layer: ImportLayer,
    ) -> ServoArc<Locked<ImportRule>> {
        // An `@import` whose URL does not parse (`url("http://[::1")`) has
        // nothing to fetch.
        let resolved = url.url().cloned();
        if self.import_depth >= MAX_IMPORT_DEPTH
            || !supports.as_ref().is_none_or(|s| s.enabled)
            || resolved.is_none()
        {
            return ServoArc::new(lock.wrap(ImportRule {
                url,
                stylesheet: ImportSheet::new_refused(),
                supports,
                layer,
                source_location: location,
            }));
        }

        let import = ImportRule {
            url,
            stylesheet: ImportSheet::new_pending(),
            supports,
            layer,
            source_location: location,
        };

        let url = resolved.expect("checked above");
        let import = ServoArc::new(lock.wrap(import));
        self.net_provider.fetch(
            self.doc_id,
            stylesheet_request(stamped_request(
                url.as_ref().clone(),
                self.abort_signal.as_ref(),
            )),
            ResourceHandler::boxed(
                self.tx.clone(),
                self.doc_id,
                None, // node_id
                self.shell_provider.clone(),
                NestedStylesheetHandler {
                    url: url.clone(),
                    loader: StylesheetLoader {
                        import_depth: self.import_depth + 1,
                        ..self.clone()
                    },
                    lock: lock.clone(),
                    media,
                    import_rule: import.clone(),
                    net_provider: self.net_provider.clone(),
                },
            ),
        );

        import
    }
}

struct NestedStylesheetHandler {
    loader: StylesheetLoader,
    lock: SharedRwLock,
    url: ServoArc<Url>,
    media: ServoArc<Locked<MediaList>>,
    import_rule: ServoArc<Locked<ImportRule>>,
    net_provider: Arc<dyn NetProvider>,
}

impl NetHandler for ResourceHandler<NestedStylesheetHandler> {
    fn bytes(self: Box<Self>, resolved_url: String, bytes: Bytes) {
        // NOTE(Nico): I don't *think* external stylesheets should have HTML entities escaped
        // let escaped_css = html_escape::decode_html_entities(css);

        let sheet = ServoArc::new(Stylesheet::from_bytes(
            &bytes,
            UrlExtraData(self.data.url.clone()),
            None,
            None,
            Origin::Author,
            self.data.media.clone(),
            self.data.lock.clone(),
            Some(&self.data.loader),
            None, // error_reporter
            QuirksMode::NoQuirks,
        ));

        // Fetch @font-face fonts
        fetch_font_face(
            self.tx.clone(),
            self.doc_id,
            self.node_id,
            &sheet,
            &self.data.net_provider,
            &self.shell_provider,
            &self.data.lock.read(),
            self.data.loader.abort_signal.as_ref(),
        );

        let import_rule = self.data.import_rule.clone();
        self.respond(resolved_url, Ok(Resource::ImportedCss(import_rule, sheet)))
    }
}

struct FontFaceHandler {
    format: FontFaceSourceFormatKeyword,
    overrides: FontFaceOverrides,
}
impl NetHandler for ResourceHandler<FontFaceHandler> {
    fn bytes(mut self: Box<Self>, resolved_url: String, bytes: Bytes) {
        let result = self.data.parse(bytes);
        self.respond(resolved_url, result)
    }
}
impl FontFaceHandler {
    fn parse(&mut self, bytes: Bytes) -> Result<Resource, String> {
        match decode_font(self.format, bytes) {
            Some(bytes) => Ok(Resource::Font(bytes, std::mem::take(&mut self.overrides))),
            // Should this be an error?
            None => Ok(Resource::None),
        }
    }
}

/// sarko patch: the font data in `bytes` as an sfnt (WOFF / WOFF2 decompressed), the format
/// sniffed from its signature when `format` is `None`; None if the format is unknown. Shared
/// by `@font-face` loads and the CSS Font Loading API's `FontFace` (sarko webstd/fonts.rs).
pub fn decode_font(mut format: FontFaceSourceFormatKeyword, bytes: Bytes) -> Option<Bytes> {
    if format == FontFaceSourceFormatKeyword::None && bytes.len() >= 4 {
        format = match &bytes.as_ref()[0..4] {
            // WOFF (v1) files begin with 0x774F4646 ('wOFF' in ascii)
            // See: <https://w3c.github.io/woff/woff1/spec/Overview.html#WOFFHeader>
            #[cfg(feature = "woff")]
            b"wOFF" => FontFaceSourceFormatKeyword::Woff,
            // WOFF2 files begin with 0x774F4632 ('wOF2' in ascii)
            // See: <https://w3c.github.io/woff/woff2/#woff20Header>
            #[cfg(feature = "woff")]
            b"wOF2" => FontFaceSourceFormatKeyword::Woff2,
            // Opentype fonts with CFF data begin with 0x4F54544F ('OTTO' in ascii)
            // See: <https://learn.microsoft.com/en-us/typography/opentype/spec/otff#organization-of-an-opentype-font>
            b"OTTO" => FontFaceSourceFormatKeyword::Opentype,
            // Opentype fonts truetype outlines begin with 0x00010000
            // See: <https://learn.microsoft.com/en-us/typography/opentype/spec/otff#organization-of-an-opentype-font>
            &[0x00, 0x01, 0x00, 0x00] => FontFaceSourceFormatKeyword::Truetype,
            // Truetype fonts begin with 0x74727565 ('true' in ascii)
            // See: <https://developer.apple.com/fonts/TrueType-Reference-Manual/RM06/Chap6.html#ScalerTypeNote>
            b"true" => FontFaceSourceFormatKeyword::Truetype,
            _ => FontFaceSourceFormatKeyword::None,
        }
    }

    match format {
        // Use wuff crate to decompress font
        #[cfg(feature = "woff")]
        FontFaceSourceFormatKeyword::Woff => wuff::decompress_woff1(&bytes).ok().map(Bytes::from),
        #[cfg(feature = "woff")]
        FontFaceSourceFormatKeyword::Woff2 => wuff::decompress_woff2(&bytes).ok().map(Bytes::from),
        FontFaceSourceFormatKeyword::None => None,
        _ => Some(bytes),
    }
}

/// Fetch the fonts of all `@font-face` rules in `sheet`
#[allow(clippy::too_many_arguments)]
pub(crate) fn fetch_font_face(
    tx: Sender<DocumentEvent>,
    doc_id: usize,
    node_id: Option<NodeId>,
    sheet: &Stylesheet,
    network_provider: &Arc<dyn NetProvider>,
    shell_provider: &Arc<dyn ShellProvider>,
    read_guard: &SharedRwLockReadGuard,
    abort_signal: Option<&AbortSignal>,
) {
    fetch_font_face_rules(
        sheet.contents(read_guard).rules(read_guard).iter(),
        tx,
        doc_id,
        node_id,
        network_provider,
        shell_provider,
        read_guard,
        abort_signal,
    )
}

/// Fetch the fonts of the `@font-face` rules among `rules`
#[allow(clippy::too_many_arguments)]
pub(crate) fn fetch_font_face_rules<'a>(
    rules: impl Iterator<Item = &'a CssRule>,
    tx: Sender<DocumentEvent>,
    doc_id: usize,
    node_id: Option<NodeId>,
    network_provider: &Arc<dyn NetProvider>,
    shell_provider: &Arc<dyn ShellProvider>,
    read_guard: &SharedRwLockReadGuard,
    abort_signal: Option<&AbortSignal>,
) {
    rules
        .filter_map(|rule| match rule {
            CssRule::FontFace(font_face) => {
                let descriptor = &font_face.read_with(read_guard).descriptors;
                let family = descriptor.font_family.as_ref()?;
                let src = descriptor.src.as_ref()?;
                // Capture the @font-face descriptors so the text backend can
                // register the font under the CSS-declared family name (and
                // weight / style) rather than whatever metadata the TTF reports.
                let overrides = FontFaceOverrides {
                    family_name: Some(family.name.to_string()),
                    descriptors: FaceDescriptors::from_rule(descriptor),
                };
                // sarko patch: font-display travels with the request (font_request).
                let latin = descriptor.unicode_range.as_ref().is_none_or(|ranges| {
                    ranges.iter().any(|r| r.start <= 0x61 && r.end >= 0x7a)
                });
                // sarko patch: a face for characters outside ASCII only is fetched once the
                // document has one of them (CSS Fonts 4 section 4.5), see `SeenChars`.
                let only = descriptor.unicode_range.as_ref().filter(|ranges| ranges.iter().all(|r| r.start > 0x7f));
                let only: Option<Vec<(u32, u32)>> = only.map(|ranges| ranges.iter().map(|r| (r.start, r.end)).collect());
                Some((src, overrides, (descriptor.font_display, latin), only))
            }
            _ => None,
        })
        .for_each(|(source_list, overrides, display, only)| {
            if let Some((url, format)) = preferred_font_source(source_list) {
                let request = font_request(stamped_request(url, abort_signal), display);
                let handler = ResourceHandler::boxed(
                    tx.clone(),
                    doc_id,
                    node_id,
                    shell_provider.clone(),
                    FontFaceHandler { format, overrides },
                );
                match only {
                    Some(ranges) => {
                        let _ = tx.send(DocumentEvent::FontForRange(DeferredFont { ranges, request, handler }));
                    }
                    None => network_provider.fetch(doc_id, request, handler),
                }
            }
        })
}

/// sarko patch: an `@font-face` whose `unicode-range` the document has not needed yet.
pub struct DeferredFont {
    ranges: Vec<(u32, u32)>,
    request: Request,
    handler: Box<dyn NetHandler>,
}

/// sarko patch: the non-ASCII characters the document has laid out, one bit each, grown to the
/// highest one. Decides which faces with a `unicode-range` are fetched.
/// ponytail: text drawn on a canvas or typed into a field does not count; add it here if a
/// site's subset fonts are missed there.
#[derive(Default)]
pub(crate) struct SeenChars(Vec<u64>);

impl SeenChars {
    /// Note the characters of `text`; true when one of them is new.
    pub(crate) fn add(&mut self, text: &str) -> bool {
        let mut new = false;
        if text.is_ascii() {
            return new;
        }
        for c in text.chars().map(|c| c as usize).filter(|c| *c > 0x7f) {
            let (word, bit) = (c / 64, 1u64 << (c % 64));
            if word >= self.0.len() {
                self.0.resize(word + 1, 0);
            }
            new |= self.0[word] & bit == 0;
            self.0[word] |= bit;
        }
        new
    }

    fn any(&self, (start, end): (u32, u32)) -> bool {
        let (start, end) = (start as usize, end as usize);
        (start / 64..=end / 64).take_while(|word| *word < self.0.len()).any(|word| {
            let low = if word == start / 64 { u64::MAX << (start % 64) } else { u64::MAX };
            let high = if word == end / 64 { u64::MAX >> (63 - end % 64) } else { u64::MAX };
            self.0[word] & low & high != 0
        })
    }
}

impl crate::BaseDocument {
    /// sarko patch: fetch the held-back faces the document's text needs by now.
    pub(crate) fn sarko_fetch_needed_fonts(&mut self) {
        let seen = &self.sarko_seen_chars;
        let needed = self.sarko_deferred_fonts.extract_if(.., |font| font.ranges.iter().any(|r| seen.any(*r)));
        for font in needed.collect::<Vec<_>>() {
            self.net_provider.fetch(self.id(), font.request, font.handler);
        }
    }
}

#[cfg(test)]
#[test]
fn seen_chars_ranges() {
    let mut seen = SeenChars::default();
    assert!(!seen.add("plain") && !seen.any((0x80, 0x10ffff)));
    assert!(seen.add("don\u{2019}t") && !seen.add("\u{2019}"));
    assert!(seen.any((0x2019, 0x2019)) && seen.any((0x100, 0x2fff)) && seen.any((0x2000, 0x2019)));
    assert!(!seen.any((0x2020, 0x20ff)) && !seen.any((0x100, 0x2018)) && !seen.any((0x4e00, 0x9fff)));
}

/// The first source in an `@font-face` `src` list that is in a format we
/// support, with its resolved url and format.
fn preferred_font_source(source_list: &SourceList) -> Option<(Url, FontFaceSourceFormatKeyword)> {
    source_list.0.iter().find_map(|source| {
        let url_source = match source {
            Source::Url(url_source) => url_source,
            // TODO: support local fonts in @font-face
            Source::Local(_) => return None,
        };

        // A relative url with no base url to resolve against
        // yields None; skip the source instead of panicking
        let Some(url) = url_source.url.url() else {
            #[cfg(feature = "tracing")]
            tracing::warn!("Skipping @font-face source with unresolvable url");
            return None;
        };

        let format = match &url_source.format_hint {
            Some(FontFaceSourceFormat::Keyword(keyword)) => *keyword,
            Some(FontFaceSourceFormat::String(string)) => font_format_from_string(string),
            None => font_format_from_extension(url),
        };

        let supported = match format {
            FontFaceSourceFormatKeyword::None
            | FontFaceSourceFormatKeyword::Collection
            | FontFaceSourceFormatKeyword::Opentype
            | FontFaceSourceFormatKeyword::Truetype => true,
            FontFaceSourceFormatKeyword::Woff | FontFaceSourceFormatKeyword::Woff2 => {
                cfg!(feature = "woff")
            }
            FontFaceSourceFormatKeyword::EmbeddedOpentype
            | FontFaceSourceFormatKeyword::Svg
            | FontFaceSourceFormatKeyword::Unknown => false,
        };
        if !supported {
            #[cfg(feature = "tracing")]
            tracing::warn!("Skipping unsupported font of type {:?}", format);
            return None;
        }

        Some((url.as_ref().clone(), format))
    })
}

/// Map a `format("...")` string hint to a format. Besides the keywords, this
/// accepts the legacy `-variations` strings and the `ttf`/`otf` extensions.
fn font_format_from_string(format: &str) -> FontFaceSourceFormatKeyword {
    const FORMATS: &[(&str, FontFaceSourceFormatKeyword)] = &[
        ("collection", FontFaceSourceFormatKeyword::Collection),
        (
            "embedded-opentype",
            FontFaceSourceFormatKeyword::EmbeddedOpentype,
        ),
        ("opentype", FontFaceSourceFormatKeyword::Opentype),
        ("opentype-variations", FontFaceSourceFormatKeyword::Opentype),
        ("otf", FontFaceSourceFormatKeyword::Opentype),
        ("svg", FontFaceSourceFormatKeyword::Svg),
        ("truetype", FontFaceSourceFormatKeyword::Truetype),
        ("truetype-variations", FontFaceSourceFormatKeyword::Truetype),
        ("ttf", FontFaceSourceFormatKeyword::Truetype),
        ("woff", FontFaceSourceFormatKeyword::Woff),
        ("woff-variations", FontFaceSourceFormatKeyword::Woff),
        ("woff2", FontFaceSourceFormatKeyword::Woff2),
        ("woff2-variations", FontFaceSourceFormatKeyword::Woff2),
    ];
    FORMATS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(format))
        .map_or(FontFaceSourceFormatKeyword::Unknown, |(_, format)| *format)
}

/// Guess a font's format from the file extension of its url's path. Urls
/// with no known extension, such as `data:` urls, get
/// `FontFaceSourceFormatKeyword::None` and are sniffed from their bytes once
/// fetched.
fn font_format_from_extension(url: &Url) -> FontFaceSourceFormatKeyword {
    const EXTENSIONS: &[(&str, FontFaceSourceFormatKeyword)] = &[
        ("eot", FontFaceSourceFormatKeyword::EmbeddedOpentype),
        ("otf", FontFaceSourceFormatKeyword::Opentype),
        ("svg", FontFaceSourceFormatKeyword::Svg),
        ("ttc", FontFaceSourceFormatKeyword::Collection),
        ("ttf", FontFaceSourceFormatKeyword::Truetype),
        ("woff", FontFaceSourceFormatKeyword::Woff),
        ("woff2", FontFaceSourceFormatKeyword::Woff2),
    ];
    if url.cannot_be_a_base() {
        return FontFaceSourceFormatKeyword::None;
    }
    let file_name = url.path().rsplit('/').next().unwrap_or_default();
    let Some((_, extension)) = file_name.rsplit_once('.') else {
        return FontFaceSourceFormatKeyword::None;
    };
    EXTENSIONS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(extension))
        .map_or(FontFaceSourceFormatKeyword::None, |(_, format)| *format)
}

/// Handles HTML fetched for an `<iframe>` element's `src`
pub(crate) struct DocumentSrcHandler;

impl NetHandler for ResourceHandler<DocumentSrcHandler> {
    fn bytes(self: Box<Self>, resolved_url: String, bytes: Bytes) {
        // sarko patch: a BOM picks the encoding (UTF-8/UTF-16), as in the HTML encoding sniffing
        // algorithm; without one, UTF-8. ponytail: no charset header or <meta> for iframes.
        let html = match encoding_rs::Encoding::for_bom(&bytes) {
            Some((enc, bom)) => enc.decode_without_bom_handling(&bytes[bom..]).0.into_owned(),
            None => String::from_utf8_lossy(&bytes).into_owned(),
        };
        self.respond(resolved_url, Ok(Resource::DocumentSrc(html)));
    }

    // sarko patch: a frame that could not be fetched is an error page (here an empty one) and
    // still fires `load`, like in browsers; the parent's `load` waits for it.
    fn error(self: Box<Self>, url: String, _error: String) {
        self.respond(url, Ok(Resource::DocumentSrc(String::new())));
    }
}

pub struct ImageHandler {
    kind: ImageType,
    /// The document's font context, which SVG text uses
    #[cfg_attr(not(feature = "svg"), allow(dead_code))]
    font_ctx: Arc<Mutex<FontContext>>,
    /// sarko patch: what the image is keyed by in front of its URL (sarko_cors_key).
    pub(crate) sarko_cors: &'static str,
}
impl ImageHandler {
    pub fn new(kind: ImageType, font_ctx: Arc<Mutex<FontContext>>) -> Self {
        Self { kind, font_ctx, sarko_cors: "" }
    }
}

impl NetHandler for ResourceHandler<ImageHandler> {
    // sarko patch: report failures (the trait default dropped them): the waiting `<img>`
    // elements become broken and fire `error` (Document::load_resource).
    fn error(self: Box<Self>, url: String, error: String) {
        self.respond(format!("{}{url}", self.data.sarko_cors), Err(error));
    }

    // sarko patch: `resolved_url` is the request URL, after the response's and a newline if the
    // two differ; the result keeps that form with the image's key as the request URL.
    fn bytes(self: Box<Self>, resolved_url: String, bytes: Bytes) {
        let cors = self.data.sarko_cors;
        let key = match resolved_url.split_once('\n') {
            Some((from, url)) => format!("{from}\n{cors}{url}"),
            None => format!("{cors}{resolved_url}"),
        };
        let result = self.data.parse(bytes);
        self.respond(key, result)
    }
}

/// sarko patch: the key of an image's encoded bytes (fixed-key SipHash: the same in every
/// process, so a revived document finds its pixels by it).
fn content_key(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

impl ImageHandler {
    /// sarko patch: pixels the image crate could not produce (native decoder, embedder cache):
    /// with lazy images on, hand them to the embedder's pixel cache and keep only the encoded
    /// bytes in the document (crate::SARKO_IMAGE_PRIME); else the pixels as before.
    fn decoded(&self, bytes: &[u8], width: u32, height: u32, rgba: Vec<u8>) -> Resource {
        if let (Some(prime), Some(_)) = (crate::SARKO_IMAGE_PRIME.get(), crate::SARKO_IMAGE_PIXELS.get()) {
            let key = content_key(bytes);
            prime(key, width, height, &rgba);
            return Resource::EncodedImage(self.kind, width, height, bytes.to_vec(), key);
        }
        Resource::Image(self.kind, width, height, Arc::new(rgba))
    }

    fn parse(&self, bytes: Bytes) -> Result<Resource, String> {
        // sarko patch: common formats stay encoded in the document; the size comes from the
        // header and pixels are decoded at paint time, at the size drawn, outside the arena
        // (crate::SARKO_IMAGE_PIXELS). ponytail: a file whose header parses but whose data does
        // not decode loads (load event) and then paints nothing, instead of firing error.
        if crate::SARKO_IMAGE_PIXELS.get().is_some() {
            use image::ImageFormat as F;
            let reader = image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format().expect("IO errors impossible with Cursor");
            if matches!(reader.format(), Some(F::Png | F::Jpeg | F::Gif | F::WebP)) {
                if let Ok((width, height)) = crate::sarko_oriented_dimensions(&bytes) {
                    return Ok(Resource::EncodedImage(self.kind, width, height, bytes.to_vec(), content_key(&bytes)));
                }
            }
            if let Some((width, height)) = crate::SARKO_IMAGE_SIZE.get().and_then(|size| size(&bytes)) {
                return Ok(Resource::EncodedImage(self.kind, width, height, bytes.to_vec(), content_key(&bytes)));
            }
        }
        // sarko patch: decoded images are cached by the embedder (crate::SARKO_IMAGE_CACHE).
        let cache = crate::SARKO_IMAGE_CACHE.get();
        if let Some((width, height, rgba)) = cache.and_then(|(get, _)| get(&bytes)) {
            return Ok(self.decoded(&bytes, width, height, rgba));
        }
        let image_err = match crate::sarko_decode_oriented(&bytes) {
            Ok(image) => {
                let width = image.width();
                let height = image.height();
                let raw_rgba8_data = image.into_rgba8().into_raw();
                if let Some((_, put)) = cache {
                    put(&bytes, width, height, &raw_rgba8_data);
                }
                return Ok(Resource::Image(
                    self.kind,
                    width,
                    height,
                    Arc::new(raw_rgba8_data),
                ));
            }
            Err(e) => e.to_string(),
        };

        // sarko patch: formats the image crate lacks (AVIF from YouTube's thumbnail CDN) go to
        // the embedder's native decoder (crate::SARKO_IMAGE_DECODER).
        if std::env::var_os("SARKO_LOG_IMAGES").is_some() {
            eprintln!("[image] {} bytes: image crate: {image_err}", bytes.len());
        }
        if let Some((width, height, rgba)) = crate::SARKO_IMAGE_DECODER.get().and_then(|decode| decode(&bytes)) {
            if let Some((_, put)) = cache {
                put(&bytes, width, height, &rgba);
            }
            return Ok(self.decoded(&bytes, width, height, rgba));
        }

        #[cfg(feature = "svg")]
        let svg_err = {
            use crate::util::parse_svg;
            match parse_svg(&bytes, &self.font_ctx, None) {
                // sarko patch: filters need a raster (crate::util::rasterize_filtered_svg).
                Ok(svg) => match crate::util::rasterize_filtered_svg(&svg.tree) {
                    Some((width, height, rgba)) => return Ok(Resource::Image(self.kind, width, height, Arc::new(rgba))),
                    None => return Ok(Resource::Svg(self.kind, svg)),
                },
                Err(e) => e.to_string(),
            }
        };
        #[cfg(not(feature = "svg"))]
        let svg_err = "svg feature disabled";

        Err(format!(
            "Could not parse image ({} bytes): image-crate error: {image_err}; svg fallback error: {svg_err}",
            bytes.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use style::stylesheets::AllowImportRules;

    /// The source picked from the `src` list of each `@font-face` rule in `css`
    fn preferred_sources(css: &str) -> Vec<Option<(String, FontFaceSourceFormatKeyword)>> {
        let lock = SharedRwLock::new();
        let base_url = Url::parse("https://example.com/css/style.css").unwrap();
        let sheet = Stylesheet::from_str(
            css,
            UrlExtraData(ServoArc::new(base_url)),
            Origin::Author,
            ServoArc::new(lock.wrap(MediaList::empty())),
            lock.clone(),
            None,
            None,
            QuirksMode::NoQuirks,
            AllowImportRules::No,
        );
        let guard = lock.read();
        sheet
            .contents(&guard)
            .rules(&guard)
            .iter()
            .filter_map(|rule| match rule {
                CssRule::FontFace(font_face) => font_face.read_with(&guard).descriptors.src.clone(),
                _ => None,
            })
            .map(|src| preferred_font_source(&src).map(|(url, format)| (url.to_string(), format)))
            .collect()
    }

    /// Counts the requests it is asked to make, and makes none.
    #[derive(Default)]
    struct CountingNetProvider(AtomicUsize);
    impl NetProvider for CountingNetProvider {
        fn fetch(&self, _doc_id: usize, _request: Request, _handler: Box<dyn NetHandler>) {
            self.0.fetch_add(1, Ao::SeqCst);
        }
    }

    #[test]
    fn linked_and_imported_stylesheets_advertise_css() {
        use crate::{Attribute, BaseDocument, DocumentConfig, qual_name};
        use std::sync::Mutex;

        #[derive(Default)]
        struct RecordingNetProvider(Mutex<Vec<Request>>);

        impl NetProvider for RecordingNetProvider {
            fn fetch(&self, _doc_id: usize, request: Request, _handler: Box<dyn NetHandler>) {
                self.0.lock().unwrap().push(request);
            }
        }

        let net = Arc::new(RecordingNetProvider::default());
        let mut doc = BaseDocument::new(DocumentConfig {
            base_url: Some("https://example.com/".into()),
            net_provider: Some(net.clone()),
            ..Default::default()
        });
        let root = doc.root_node().id;
        {
            let mut mutator = doc.mutate();
            let html = mutator.create_element(qual_name!("html", html), vec![]);
            let link = mutator.create_element(
                qual_name!("link", html),
                vec![
                    Attribute {
                        name: qual_name!("rel"),
                        value: "stylesheet".into(),
                    },
                    Attribute {
                        name: qual_name!("href"),
                        value: "linked.css".into(),
                    },
                ],
            );
            mutator.append_children(root, &[html]);
            mutator.append_children(html, &[link]);
        }
        doc.make_stylesheet(r#"@import "imported.css";"#, Origin::Author);

        let requests = net.0.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for (request, path) in requests.iter().zip(["/linked.css", "/imported.css"]) {
            assert_eq!(request.url.path(), path);
            assert_eq!(
                request
                    .headers
                    .get("accept")
                    .map(|value| value.to_str().unwrap()),
                Some("text/css,*/*;q=0.1"),
            );
        }
    }

    #[test]
    fn import_with_unparsable_url_is_refused() {
        // `http://[::1` does not parse, so the rule has no resolved URL.
        let net = Arc::new(CountingNetProvider::default());
        let (tx, _rx) = std::sync::mpsc::channel();
        let loader = StylesheetLoader {
            tx,
            doc_id: 0,
            net_provider: net.clone(),
            shell_provider: Arc::new(blitz_traits::shell::DummyShellProvider),
            abort_signal: None,
            import_depth: 0,
        };
        let lock = SharedRwLock::new();
        let base_url = Url::parse("https://example.com/style.css").unwrap();
        Stylesheet::from_str(
            r#"@import url("http://[::1"); @import "ok.css";"#,
            UrlExtraData(ServoArc::new(base_url)),
            Origin::Author,
            ServoArc::new(lock.wrap(MediaList::empty())),
            lock.clone(),
            Some(&loader),
            None,
            QuirksMode::NoQuirks,
            AllowImportRules::Yes,
        );
        assert_eq!(
            net.0.load(Ao::SeqCst),
            1,
            "only the valid import is fetched"
        );
    }

    #[test]
    fn bootstrap_glyphicons_skip_eot_source() {
        let sources = preferred_sources(
            "@font-face {
                font-family: 'Glyphicons Halflings';
                src: url('../fonts/glyphicons-halflings-regular.eot');
                src: url('../fonts/glyphicons-halflings-regular.eot?#iefix') format('embedded-opentype'),
                    url('../fonts/glyphicons-halflings-regular.woff2') format('woff2'),
                    url('../fonts/glyphicons-halflings-regular.woff') format('woff'),
                    url('../fonts/glyphicons-halflings-regular.ttf') format('truetype'),
                    url('../fonts/glyphicons-halflings-regular.svg#glyphicons_halflingsregular') format('svg');
            }",
        );
        let expected = if cfg!(feature = "woff") {
            (
                "https://example.com/fonts/glyphicons-halflings-regular.woff2",
                FontFaceSourceFormatKeyword::Woff2,
            )
        } else {
            (
                "https://example.com/fonts/glyphicons-halflings-regular.ttf",
                FontFaceSourceFormatKeyword::Truetype,
            )
        };
        assert_eq!(sources, [Some((expected.0.to_string(), expected.1))]);
    }

    #[test]
    fn format_strings_map_to_formats() {
        use FontFaceSourceFormatKeyword as Kw;
        for (string, format) in [
            ("collection", Kw::Collection),
            ("embedded-opentype", Kw::EmbeddedOpentype),
            ("opentype", Kw::Opentype),
            ("OpenType", Kw::Opentype),
            ("opentype-variations", Kw::Opentype),
            ("otf", Kw::Opentype),
            ("svg", Kw::Svg),
            ("truetype", Kw::Truetype),
            ("truetype-variations", Kw::Truetype),
            ("ttf", Kw::Truetype),
            ("woff", Kw::Woff),
            ("woff-variations", Kw::Woff),
            ("woff2", Kw::Woff2),
            ("woff2-variations", Kw::Woff2),
            ("x-unknown", Kw::Unknown),
        ] {
            assert_eq!(font_format_from_string(string), format, "{string}");
        }
    }

    #[test]
    fn extension_ignores_query_and_fragment() {
        use FontFaceSourceFormatKeyword as Kw;
        for (url, format) in [
            ("https://example.com/a.eot?#iefix", Kw::EmbeddedOpentype),
            ("https://example.com/a.svg#font", Kw::Svg),
            ("https://example.com/a.TTF?v=4.7.0", Kw::Truetype),
            ("https://example.com/a.otf", Kw::Opentype),
            ("https://example.com/a.woff2?v=1#x", Kw::Woff2),
            ("https://example.com/fonts.v2/font", Kw::None),
            ("https://example.com/font?name=a.ttf", Kw::None),
            ("data:font/ttf;base64,AAEAAA.ttf", Kw::None),
        ] {
            let url = Url::parse(url).unwrap();
            assert_eq!(font_format_from_extension(&url), format, "{url}");
        }
    }

    #[test]
    fn unsupported_sources_are_skipped() {
        use FontFaceSourceFormatKeyword as Kw;
        let sources = preferred_sources(
            "@font-face { font-family: a; src: url(a.ttf) format('x-unknown'), url(a.otf); }
            @font-face { font-family: b; src: url(b.svg#b), url(b.eot), url(b.ttf?v=1#x); }
            @font-face { font-family: c; src: url(c.eot) format(embedded-opentype); }
            @font-face { font-family: d; src: url(d.eot) format(truetype); }",
        );
        assert_eq!(
            sources,
            [
                Some(("https://example.com/css/a.otf".to_string(), Kw::Opentype)),
                Some((
                    "https://example.com/css/b.ttf?v=1#x".to_string(),
                    Kw::Truetype
                )),
                None,
                Some(("https://example.com/css/d.eot".to_string(), Kw::Truetype)),
            ]
        );
    }
}
