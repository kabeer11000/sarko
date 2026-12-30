#![allow(clippy::module_inception)]

mod attributes;
#[cfg(feature = "custom-widget")]
mod custom_widget;
mod element;
mod image_map;
mod node;
pub(crate) mod scrollbar;
mod serialize;
mod stylo_data;
pub(crate) mod subtree_filter;
#[cfg(feature = "svg")]
mod svg;
// sarko patch
mod svg_hit;
pub use svg_hit::{svg_bbox, svg_ctm, svg_path};
mod text;

pub use crate::text::parley::{INLINE_BOX_CHAR, TextBrush, TextLayout, TextOffsetMap};
pub(crate) use crate::text::parley::{InlineLayoutBox, InlineLayoutBoxKind};
pub use attributes::{Attribute, Attributes};
#[cfg(feature = "custom-widget")]
pub use custom_widget::{
    ComputedStyles, CustomWidgetData, CustomWidgetStatus, ProxyRenderContext, Widget,
};
pub(crate) use element::parse_classes;
pub use element::{
    CanvasData, DocumentData, ElementData, FirstLetter, ImageData, ImageResourceData, LayoutData,
    ListItemLayout, ListItemLayoutPosition, Marker, RasterImageData, SarkoControl, SpecialElementData,
    SpecialElementType, Status,
};
pub use node::*;
pub use parley_web::Affinity;
pub use scrollbar::{ScrollbarColor, ScrollbarRef, ScrollbarWidth};
pub use stylo_data::ComputedStyleRef;
#[cfg(feature = "svg")]
pub use svg::{SvgImageData, SvgIntrinsicDimensions};
pub use text::{GeneratedTextInputEvent, TextInputData};
