//! Origins of frame documents.

use super::{root, SAME_ORIGIN};
use crate::engine::Root;

/// Origin key for same-origin checks: sandboxed frames without allow-same-origin get a
/// unique opaque origin; about:blank/srcdoc documents carry their parent's URL already.
fn origin_key(p: *mut Root) -> String {
    let r = root(p);
    if r.frame.sandbox & SAME_ORIGIN == 0 {
        return format!("opaque:{}", r.frame.id);
    }
    let u = r.doc.url();
    match u.scheme() {
        "http" | "https" => u.origin().ascii_serialization(),
        "file" => "file://".into(),
        _ => format!("opaque:{}", r.frame.id),
    }
}

/// The origin as pages see it (MessageEvent.origin, location.origin).
pub(crate) fn origin_str(p: *mut Root) -> String {
    let k = origin_key(p);
    if k.starts_with("opaque:") || k == "file://" { "null".into() } else { k }
}

pub(super) fn same_origin(a: *mut Root, b: *mut Root) -> bool {
    origin_key(a) == origin_key(b)
}
