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
