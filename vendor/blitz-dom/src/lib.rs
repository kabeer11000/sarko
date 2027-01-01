//! The core DOM abstraction in Blitz
//!
//! This crate implements a flexible headless DOM ([`BaseDocument`]), which is designed to emebedded in and "driven" by external code. Most users will want
//! to use a wrapper:
//!
//!  - [`HtmlDocument`](https://docs.rs/blitz-html/latest/blitz_html/struct.HtmlDocument.html) from the [blitz-html](https://docs.rs/blitz-html) crate.
//!    Allows you to parse HTML (or XHTML) into a Blitz [`BaseDocument`], and can be combined with a markdown-to-html converter like [comrak](https://docs.rs/comrak)
//!    or [pulldown-cmark](https://docs.rs/pulldown-cmark) to render/process markdown.
//!  - [`DioxusDocument`](https://docs.rs/dioxus-native/latest/dioxus_native/struct.DioxusDocument.html) from the [dioxus-native](https://docs.rs/dioxus-native) crate.
//!    Combines a [`BaseDocument`] with a Dioxus `VirtualDom` to enable dynamic rendering and event handling.
//!
//! It includes: A DOM tree respresentation, CSS parsing and resolution, layout and event handling. Additional functionality is available in
//! separate crates, including html parsing ([blitz-html](https://docs.rs/blitz-html)), networking ([blitz-net](https://docs.rs/blitz-html)),
//! rendering ([blitz-paint](https://docs.rs/blitz-paint)) and windowing ([blitz-shell](https://docs.rs/blitz-shell)).
//!
//! Most of the functionality in this crates is provided through the  struct.
//!
//! `blitz-dom` has a native Rust API that is designed for higher-level abstractions to be built on top (although it can also be used directly).
//!
//! The goal behind this crate is that any implementor can interact with the DOM and render it out using any renderer
//! they want.
//!

#![allow(clippy::collapsible_if)]

// TODO: Document features
// ## Feature flags
//  - `default`: Enables the features listed below.
//  - `tracing`: Enables tracing support.

// sarko patch: the predefined @counter-style rules ride along in the default UA sheet.
pub const DEFAULT_CSS: &str = concat!(
    include_str!("../assets/default.css"),
    "\n",
    include_str!("../assets/counter-styles.css")
);
pub const BULLET_FONT: &[u8] = include_bytes!("../assets/moz-bullet-font.otf");

/// The DOM implementation.
///
/// This is the primary entry point for this crate.
mod document;

/// The nodes themsleves, and their data.
pub mod node;

mod config;
/// CSSOM stylesheet access (`document.styleSheets`, `CSSStyleSheet`, `CSSRule`)
mod cssom;
mod debug;
mod events;
mod form;
mod html;
/// Loading of `<iframe>` elements into sub-documents.
mod iframe;
/// Integration of taffy and the DOM.
mod layout;
/// sarko patch: collapsed table borders, for the painter
pub use layout::{table::{TableCell, TableContext}, table_borders::{CollapsedBorders, CollapsedEdge}};
mod mutator;
mod query_selector;
pub use query_selector::SARKO_ALLOCATING_NEAR;
// sarko patch: parallel style with per-tab arenas (tasks/parallel.md).
pub use stylo::traversal::{SARKO_STYLE_ARENA, StyleArena, sarko_run_parallel};
mod resolve;
/// Computation of resolved CSS property values (`getComputedStyle()`)
mod resolved_style;
mod sarko_srcset; // sarko patch: responsive image source selection
/// Scrolling of nodes and the viewport, and scroll animations.
mod scrolling;
mod selection;
/// Implementations that interact with servo's style engine
mod stylo;
mod stylo_to_cursor_icon;
mod stylo_to_kurbo;
pub mod text;
/// White space collapsing and offset mapping for inline layout text.
pub mod traversal;
/// Versioned storage for the nodes of the DOM tree.
mod tree;

mod url;

pub use cssom::{CssRuleInfo, CssomError};
pub use resolved_style::{
    css_property_is_supported, parse_transform_matrix, resolved_style_property_names,
};
pub use stylo_taffy::CopyStyleGetters;
pub use stylo_to_kurbo::{backface_hidden, resolve_2d_transform};

pub mod net;
pub mod util;

/// sarko patch: process-wide `prefers-reduced-motion: reduce` setting, copied into each
/// document's media data when its device is (re)built (see `sarko_refresh_media`).
pub static SARKO_REDUCED_MOTION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// sarko patch: the screen the embedder runs on, in physical pixels ([width, height,
/// available width, available height]; 0 = unknown, the viewport stands in). Feeds media
/// queries (`device-width`, `device-height`) and `window.screen`. Process-wide like the
/// monitor; documents read it when their device is (re)built.
pub static SARKO_SCREEN: [std::sync::atomic::AtomicU32; 4] = [const { std::sync::atomic::AtomicU32::new(0) }; 4];

/// sarko patch: the screen size (`SARKO_SCREEN`), in physical pixels.
pub fn sarko_screen() -> Option<[f32; 4]> {
    use std::sync::atomic::Ordering::Relaxed;
    let v = SARKO_SCREEN.each_ref().map(|a| a.load(Relaxed) as f32);
    (v[0] > 0.0 && v[1] > 0.0).then_some(v)
}

#[cfg(feature = "accessibility")]
mod accessibility;

pub use crate::layout::LayoutPassState;
pub use crate::layout::multicol::{Fragment, Multicol}; // sarko patch
pub use crate::layout::paint_tree::{HoistedPaintChild, StackingContext, hoisted_child_position};
pub use crate::layout::replaced::IntrinsicSizes;
#[cfg(feature = "writing-mode")]
pub use crate::layout::writing_mode::VerticalLines; // sarko patch
pub use crate::layout::select; // sarko patch: drop-down <select> boxes, painted by blitz-paint
#[cfg(feature = "custom-widget")]
pub use crate::node::Widget;
pub use parley_web::{full_size_kana, full_width};
// sarko patch: for mapping between layout text offsets and DOM positions (TextOffsetMap).
pub use parley_web::Affinity as TextAffinity;

pub use blitz_traits::node_id::NodeId;
// Re-export taffy: it is part of blitz-dom's public API (e.g. `Node::style`,
// `Node::final_layout`)
pub use config::{DocumentConfig, StyleThreading};
pub use document::{BaseDocument, BoundingRect, DocGuard, DocGuardMut, Document, PlainDocument};
pub use markup5ever::{
    LocalName, Namespace, NamespaceStaticSet, Prefix, PrefixStaticSet, QualName, local_name,
    namespace_prefix, namespace_url, ns,
};
pub use mutator::DocumentMutator;
pub use node::{Attribute, DocumentData, ElementData, Node, NodeData, TextNodeData};
pub use parley::FontContext;
pub use scrolling::{ScrollBehavior, ScrollLogicalPosition};
pub use stylo::UserAgentStylesheet;
pub use tree::NodeTree;

/// Convert a Blitz [`NodeId`] into a [`taffy::NodeId`] (which wraps a `u64`).
#[inline]
pub fn taffy_node_id(id: NodeId) -> taffy::NodeId {
    taffy::NodeId::from(id.as_u64())
}

/// Convert a [`taffy::NodeId`] produced by [`taffy_node_id`] back into a Blitz [`NodeId`].
#[inline]
pub fn dom_node_id(id: taffy::NodeId) -> NodeId {
    NodeId::from_u64(u64::from(id))
}
pub use style::Atom;
pub use style::invalidation::element::restyle_hints::RestyleHint;
pub use style::media_queries::MediaType;
pub use style::stylist::RegisterCustomPropertyResult;
pub type SelectorList = selectors::SelectorList<style::selector_parser::SelectorImpl>;
pub use events::{EventDriver, EventHandler, NoopEventHandler};
pub use html::{DummyHtmlParserProvider, HtmlParserProvider};
pub use util::{Point, decode_font_bytes};

/// Convenience builder for the one-font case: produces a [`FontContext`] with
/// system-font discovery disabled and the supplied font registered as the
/// fallback for every generic family. The standard setup for WASM, where
/// browsers don't expose system fonts. WOFF/WOFF2 inputs are decoded
/// automatically.
pub fn build_single_font_ctx(font_data: &[u8]) -> FontContext {
    use parley::fontique::{Blob, Collection, CollectionOptions, GenericFamily, SourceCache};
    use std::sync::Arc;

    let mut ctx = FontContext {
        source_cache: SourceCache::new_shared(),
        collection: Collection::new(CollectionOptions {
            shared: false,
            system_fonts: false,
        }),
    };
    let decoded = decode_font_bytes(font_data).into_owned();
    let registered = ctx
        .collection
        .register_fonts(Blob::new(Arc::new(decoded) as _), None);
    let family_ids: Vec<_> = registered.iter().map(|(id, _)| *id).collect();
    for generic in [
        GenericFamily::SansSerif,
        GenericFamily::Serif,
        GenericFamily::Monospace,
        GenericFamily::SystemUi,
    ] {
        ctx.collection
            .append_generic_families(generic, family_ids.iter().copied());
    }
    ctx
}

/// sarko patch: the embedder's native image decoder, tried when the `image` crate cannot decode
/// a response (AVIF, HEIF, JPEG XL through the OS codecs). Returns (width, height, RGBA8). A fn
/// pointer into the exe image (built without ASLR), set once at start-up outside arenas.
pub type SarkoImageDecoder = fn(&[u8]) -> Option<(u32, u32, Vec<u8>)>;
pub static SARKO_IMAGE_DECODER: std::sync::OnceLock<SarkoImageDecoder> = std::sync::OnceLock::new();

/// sarko patch: the embedder's cache of decoded images, keyed by the encoded bytes (reloads,
/// revisits and other tabs skip decoding). `get` copies the pixels into the caller's
/// allocation context (the tab arena); `put` copies them out. Fn pointers into the exe image,
/// set once at start-up outside arenas.
/// sarko patch: pixels of an image kept encoded in the document (`RasterImageData::encoded`):
/// (encoded bytes, content key, natural size, mip level) -> (RGBA8 at natural size / 2^level,
/// width, height, premultiplied). Decoded on demand into the embedder's cache outside arenas;
/// the blob is outside every arena. A fn pointer into the exe image, set once at start-up.
pub type SarkoImagePixels = fn(&[u8], u64, u32, u32, u32) -> Option<(linebender_resource_handle::Blob<u8>, u32, u32, bool)>;
pub static SARKO_IMAGE_PIXELS: std::sync::OnceLock<SarkoImagePixels> = std::sync::OnceLock::new();

/// sarko patch: give the embedder's pixel cache an image decoded at arrival (formats the image
/// crate lacks): (content key, width, height, RGBA8 at natural size). The bytes are copied out.
pub type SarkoImagePrime = fn(u64, u32, u32, &[u8]);
pub static SARKO_IMAGE_PRIME: std::sync::OnceLock<SarkoImagePrime> = std::sync::OnceLock::new();

/// sarko patch: the natural size of an image in a format the `image` crate lacks, read from its
/// header without decoding (WIC frame size), so it stays encoded and decodes off the page thread
/// like the common formats. A fn pointer into the exe image, set once at start-up.
pub type SarkoImageSize = fn(&[u8]) -> Option<(u32, u32)>;
pub static SARKO_IMAGE_SIZE: std::sync::OnceLock<SarkoImageSize> = std::sync::OnceLock::new();

/// sarko patch: decode with the EXIF orientation applied (`image-orientation: from-image`, the
/// initial value: phone photos are stored sideways). Shared by net.rs and the embedder's
/// paint-time decode, so the size and the pixels agree.
/// ponytail: `image-orientation: none` is not supported.
pub fn sarko_decode_oriented(bytes: &[u8]) -> image::ImageResult<image::DynamicImage> {
    use image::ImageDecoder as _;
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = image::DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

/// sarko patch: the oriented size of an image, from its header.
pub(crate) fn sarko_oriented_dimensions(bytes: &[u8]) -> image::ImageResult<(u32, u32)> {
    use image::ImageDecoder as _;
    use image::metadata::Orientation as O;
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
    let (w, h) = decoder.dimensions();
    Ok(match decoder.orientation() {
        Ok(O::Rotate90 | O::Rotate270 | O::Rotate90FlipH | O::Rotate270FlipH) => (h, w),
        _ => (w, h),
    })
}

/// sarko patch: the image a CSS image value stands for: `image-set()` is its selected option.
pub fn sarko_used_image(image: &style::values::computed::image::Image) -> &style::values::computed::image::Image {
    use style::values::computed::image::Image;
    match image {
        Image::ImageSet(set) => set.items.get(set.selected_index).map_or(image, |item| &item.image),
        _ => image,
    }
}

pub type SarkoImageCache = (fn(&[u8]) -> Option<(u32, u32, Vec<u8>)>, fn(&[u8], u32, u32, &[u8]));
pub static SARKO_IMAGE_CACHE: std::sync::OnceLock<SarkoImageCache> = std::sync::OnceLock::new();

/// sarko patch: rasterize SVG source if it uses filters (see util::rasterize_filtered_svg); for
/// the embedder's tests. None when the SVG does not parse or has no filters.
#[cfg(feature = "svg")]
pub fn sarko_rasterize_svg(source: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let tree = usvg::Tree::from_data(source, &usvg::Options::default(), &usvg::Resolvers::default()).ok()?;
    util::rasterize_filtered_svg(&tree)
}
