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
        // A blob: URL has the origin it was made in (URL standard).
        "blob" if u.origin().is_tuple() => u.origin().ascii_serialization(),
        "file" => "file://".into(),
        _ => format!("opaque:{}", r.frame.id),
    }
}

/// The origin as pages see it (MessageEvent.origin, location.origin).
pub(crate) fn origin_str(p: *mut Root) -> String {
    let k = origin_key(p);
    if k.starts_with("opaque:") || k == "file://" { "null".into() } else { k }
}

/// The network's view of document `p` (net/cors.rs): its origin, a local page's kept apart from
/// an opaque one, and whether it is in a frame below another site's.
pub(crate) fn client(p: *mut Root) -> crate::net::cors::Client {
    let key = origin_key(p);
    let origin = if key.starts_with("opaque:") { "null".to_string() } else { key };
    let mut up = p;
    let mut embedded = false;
    while super::is_frame(up) {
        up = root(up).frame.parent as *mut Root;
        embedded |= site(up) != site(p);
    }
    crate::net::cors::Client { origin, embedded, ..Default::default() }
}

/// The site of document `p`: scheme and registrable domain.
fn site(p: *mut Root) -> String {
    let u = root(p).doc.url();
    format!("{}://{}", u.scheme(), crate::net::site_of(u.host_str().unwrap_or("")))
}

/// Whether document `p` may read the pixels of its element `node` ("is not origin-clean", HTML
/// canvas 2D "check the usability" and the WebGL/WebGPU uploads): an image from a CORS request,
/// a data: or blob: URL or its own origin. A local or embedder page reads its own scheme's.
pub(crate) fn image_readable(p: *mut Root, node: blitz_dom::NodeId) -> bool {
    let doc = &root(p).doc;
    match doc.sarko_image_origin(node) {
        // A canvas made by WebGL or WebGPU: those never hold what the page may not read.
        None => doc.get_node(node).is_some_and(|n| n.data.is_element_with_tag_name(&blitz_dom::local_name!("canvas"))),
        Some(None) => true,
        Some(Some(from)) => url::Url::parse(from).is_ok_and(|u| match u.scheme() {
            "data" | "blob" => true,
            "http" | "https" => u.origin().ascii_serialization() == origin_key(p),
            s => s == doc.url().scheme() && root(p).frame.sandbox & SAME_ORIGIN != 0,
        }),
    }
}

pub(super) fn same_origin(a: *mut Root, b: *mut Root) -> bool {
    origin_key(a) == origin_key(b)
}

/// What BroadcastChannel and SharedWorker are keyed by (Storage Standard "storage key"): the
/// document's origin and, in a frame of another site, the top page's site, so an embedded site
/// is not the same party under two embedders. Opaque origins match only their own realm;
/// `opaque_worker`: the id of the data: worker that asks.
pub(crate) fn storage_key(p: *mut Root, opaque_worker: Option<u32>) -> String {
    let own = origin_key(p);
    if own.starts_with("opaque:") || opaque_worker.is_some() {
        return format!("opaque:{:x}:{}", p as usize, opaque_worker.unwrap_or(0));
    }
    let (mine, top) = (site(p), site(super::top_of(p)));
    if mine == top { own } else { format!("{own}^{top}") }
}
