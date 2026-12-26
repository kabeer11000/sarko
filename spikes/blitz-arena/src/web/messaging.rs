//! Messages between the realms of a tab (documents, workers): window.postMessage, a worker's
//! messages, MessagePorts whose ends live in different realms, BroadcastChannel. JS side:
//! webstd/messaging.js (`__sarko_mail`), frames.js. Ops 353..=369.
//!
//! One queue per tab (`WebState.mail`), delivered in order by `deliver` in the tab's tick: a
//! port that travels in a message is in its new realm before the messages sent to it. A port
//! has an id only once an end left its realm; the table names the realm that holds each end,
//! and only that realm may send through it or pass it on. Queue and table are arena data and
//! hibernate with the tab. BroadcastChannels of other tabs get their copy through `web::post`;
//! the registry of open channels is process-wide (system heap) and keyed by storage key.
//! ponytail: tabs in other processes (SARKO_PROCESS=1) do not hear each other's channels; that
//! needs a message to the browser process.

use super::{post, root, state, worker, Data, Key};
use crate::arena;
use crate::engine::Root;
use crate::js::{self, Arg, Ret};
use std::collections::HashMap;
use std::sync::Mutex;

/// A realm of a tab. The document pointer (`*mut Root`) is valid while listed anywhere:
/// `web::realm_gone` removes what names a document before its Root is freed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Realm {
    Doc(usize),
    Worker(u32),
}

/// The realm whose code is calling (`p` = its host).
pub(super) fn here(p: *mut Root) -> Realm {
    match worker::calling(p) {
        0 => Realm::Doc(p as usize),
        w => Realm::Worker(w),
    }
}

/// A message under way. `id`: what it is for, by `kind` (a port, channel, worker or frame id).
pub(crate) struct Msg {
    to: Realm,
    kind: &'static str,
    id: u32,
    origin: String,
    /// JSON of web/clone.js and the binary parts beside it.
    data: String,
    bytes: Vec<u8>,
    /// Transferred ports (MessageEvent.ports), owned by `to`'s realm since it was sent.
    ports: Vec<u32>,
}

/// One end of a channel across realms.
pub(crate) struct Port {
    owner: Realm,
    peer: u32,
    /// Messages its realm had not read when the port is about to move: they follow it.
    unread: Vec<Msg>,
}

/// An open BroadcastChannel: (its tab, id, storage key and name).
static CHANNELS: Mutex<Vec<(Key, u32, String)>> = Mutex::new(Vec::new());

/// Queue a message with no ports from the engine itself.
pub(super) fn notify(p: *mut Root, to: Realm, kind: &'static str, id: u32) {
    state(p).mail.push_back(Msg { to, kind, id, origin: String::new(), data: String::new(), bytes: Vec::new(), ports: Vec::new() });
}

/// Post from the calling realm to `to` (None: nobody, the ports it carries are lost and their
/// peers closed). `ports`: transferred port ids ("3,4"), each held by the caller.
pub(crate) fn send(p: *mut Root, to: Option<Realm>, kind: &'static str, id: u32, origin: String, data: &Arg, ports: &Arg, bytes: &Arg) -> Ret {
    let ports = match held(p, ports) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let s = state(p);
    let Some(to) = to else {
        ports.iter().for_each(|&i| close(p, i));
        return Ret::Undef;
    };
    let after = hand_over(s, &ports, to);
    s.mail.push_back(Msg { to, kind, id, origin, data: data.string(), bytes: bytes.bytes().to_vec(), ports });
    s.mail.extend(after);
    Ret::Undef
}

/// Ports `first` now belong to realm `to`, and with them the ports their undelivered messages
/// carry, and so on. The messages, each after the one that brings its port: what a port's old
/// realm had not read, then what is under way to it.
fn hand_over(s: &mut super::WebState, first: &[u32], to: Realm) -> Vec<Msg> {
    let of_port = |m: &Msg| matches!(m.kind, "port" | "portclose");
    let mut order = first.to_vec();
    let mut moved: HashMap<u32, Vec<Msg>> = HashMap::new();
    // The ports in the messages under way, by the port those are for; listed only if a message
    // for a moved port is among them.
    let mut carried: Option<HashMap<u32, Vec<u32>>> = None;
    let mut done = 0;
    loop {
        while let Some(&i) = order.get(done) {
            done += 1;
            let Some(port) = s.ports.get_mut(&i).filter(|_| !moved.contains_key(&i)) else { continue };
            port.owner = to;
            let unread = std::mem::take(&mut port.unread);
            order.extend(unread.iter().flat_map(|m| m.ports.iter().copied()));
            order.extend(carried.as_mut().and_then(|c| c.remove(&i)).unwrap_or_default());
            moved.insert(i, unread);
        }
        // Most sends move one port with nothing under way: comparing beats hashing there.
        let hit = |m: &Msg| of_port(m) && if order.len() < 8 { order.contains(&m.id) } else { moved.contains_key(&m.id) };
        if carried.is_some() || !s.parked.iter().chain(&s.mail).any(hit) {
            break;
        }
        let mut c: HashMap<u32, Vec<u32>> = HashMap::new();
        for m in s.parked.iter().chain(&s.mail).filter(|m| of_port(m)) {
            c.entry(m.id).or_default().extend(&m.ports);
        }
        for k in 0..order.len() {
            order.extend(c.remove(&order[k]).unwrap_or_default());
        }
        carried = Some(c);
    }
    if carried.is_some() {
        for q in [&mut s.parked, &mut s.mail] {
            for m in std::mem::take(q) {
                match moved.get_mut(&m.id).filter(|_| of_port(&m)) {
                    Some(v) => v.push(m),
                    None => q.push_back(m),
                }
            }
        }
    }
    order.iter().filter_map(|i| moved.remove(i)).flatten().map(|m| Msg { to, ..m }).collect()
}

/// The port ids of a transfer: all different and held by the calling realm.
fn held(p: *mut Root, ids: &Arg) -> Result<Vec<u32>, Ret> {
    let (me, s) = (here(p), state(p));
    let mut out: Vec<u32> = Vec::new();
    for i in ids.str().split(',').filter(|i| !i.is_empty()) {
        match i.parse::<u32>().ok().filter(|i| !out.contains(i) && s.ports.get(i).is_some_and(|x| x.owner == me)) {
            Some(i) => out.push(i),
            None => return Err(Ret::Throw("DataCloneError: a port in the transfer list is not this realm's".into())),
        }
    }
    Ok(out)
}

/// A channel with one end in each realm.
pub(super) fn channel(p: *mut Root, a: Realm, b: Realm) -> (u32, u32) {
    let (i, j) = (super::next_id(), super::next_id());
    let s = state(p);
    s.ports.insert(i, Port { owner: a, peer: j, unread: Vec::new() });
    s.ports.insert(j, Port { owner: b, peer: i, unread: Vec::new() });
    (i, j)
}

/// Document `me` connects to shared worker `id`: its `connect` event brings one end of a new
/// channel; the other is returned.
pub(super) fn connect(p: *mut Root, me: Realm, id: u32) -> u32 {
    let (mine, its) = channel(p, me, Realm::Worker(id));
    notify(p, Realm::Worker(id), "connect", 0);
    if let Some(m) = state(p).mail.back_mut() {
        m.ports.push(its);
    }
    mine
}

/// Port `i` closes. The other end stays its realm's, to be told after the messages sent before:
/// it may be on its way to another realm by then.
fn close(p: *mut Root, i: u32) {
    let s = state(p);
    let Some(port) = s.ports.remove(&i) else { return };
    if let Some(peer) = s.ports.get(&port.peer) {
        notify(p, peer.owner, "portclose", port.peer);
    }
}

/// Realm `r` ended: its mail, ports and channels.
pub(super) fn realm_gone(p: *mut Root, r: Realm) {
    let s = state(p);
    // Ports in messages it never read go with it: they are its own since the send.
    let ports: Vec<u32> = s.ports.iter().filter(|(_, x)| x.owner == r).map(|(&i, _)| i).collect();
    ports.into_iter().for_each(|i| close(p, i));
    s.parked.retain(|m| m.to != r);
    s.mail.retain(|m| m.to != r);
    let gone: Vec<u32> = s.channels.iter().filter(|c| c.1 == r).map(|c| c.0).collect();
    gone.into_iter().for_each(|i| close_channel(p, i));
}

fn close_channel(p: *mut Root, id: u32) {
    let s = state(p);
    s.channels.retain(|c| c.0 != id);
    let key = s.key();
    if let Ok(mut all) = CHANNELS.lock() {
        all.retain(|c| (c.0, c.1) != (key, id));
    }
}

/// Tell the process of the tab's open channels: a new one, or all of them after a revive (the
/// tab has a new key then).
pub(super) fn register(p: *mut Root, from: usize) {
    let s = state(p);
    let key = s.key();
    let open = &s.channels[from.min(s.channels.len())..];
    arena::outside(|| {
        if let Ok(mut all) = CHANNELS.lock() {
            all.extend(open.iter().map(|c| (key, c.0, c.2.as_str().to_owned())));
        }
    });
}

/// Tabs that closed or hibernated hear nothing (App::tick_js).
pub(super) fn sweep(live: &[Key]) {
    if let Ok(mut all) = CHANNELS.lock() {
        all.retain(|c| live.contains(&c.0));
    }
}

/// A message from another tab for channel `id` (web::tick, freezing: it waits with the tab).
pub(super) fn from_tab(p: *mut Root, id: u32, origin: &str, data: &str, bytes: &[u8]) {
    let s = state(p);
    if let Some(to) = s.channels.iter().find(|c| c.0 == id).map(|c| c.1) {
        s.mail.push_back(Msg { to, kind: "bc", id, origin: origin.to_string(), data: data.to_string(), bytes: bytes.to_vec(), ports: Vec::new() });
    }
}

/// Selftest: the registry has entries and none of its memory is in an arena.
pub(crate) fn channels_outside() -> bool {
    let out = |p: usize| arena::slot_of(p).is_none();
    CHANNELS.lock().is_ok_and(|all| !all.is_empty() && out(all.as_ptr() as usize) && all.iter().all(|c| out(c.2.as_ptr() as usize)))
}

/// Where a message goes now.
enum At {
    Gone,
    /// The realm's scripts have not run yet: its mail waits.
    Later,
    Now(*mut js::Context, *mut Root),
}

fn at(top: *mut Root, r: Realm) -> At {
    match r {
        Realm::Doc(host) => {
            let host = host as *mut Root;
            // A removed frame's Root stays readable until `realm_gone`, but its page is dead.
            if crate::frames::find(top, root(host).frame.id) != Some(host) {
                return At::Gone;
            }
            if !crate::frames::started(host) {
                return At::Later;
            }
            let ctx = crate::jsdom::ensure_ctx(host);
            if ctx.is_null() { At::Gone } else { At::Now(ctx, host) }
        }
        Realm::Worker(id) => worker::at(top, id).map_or(At::Gone, |(ctx, host)| if ctx.is_null() { At::Later } else { At::Now(ctx, host) }),
    }
}

/// Whether some message can be delivered now.
pub(super) fn due(top: *mut Root) -> bool {
    let ready = |r: Realm| match r {
        Realm::Doc(host) => crate::frames::started(host as *mut Root),
        Realm::Worker(id) => worker::at(top, id).is_none_or(|(ctx, _)| !ctx.is_null()),
    };
    state(top).mail.iter().any(|m| ready(m.to))
}

/// Deliver the messages queued so far, one task each.
pub(super) fn deliver(top: *mut Root) {
    for _ in 0..state(top).mail.len() {
        let Some(m) = state(top).mail.pop_front() else { break };
        match at(top, m.to) {
            At::Later => state(top).parked.push_back(m),
            At::Gone => m.ports.iter().for_each(|&i| close(top, i)),
            At::Now(ctx, host) => {
                let ports: Vec<String> = m.ports.iter().map(u32::to_string).collect();
                let text = format!("{}\n{}\n{}\n{}", m.kind, ports.join(","), m.origin, m.data);
                state(top).reading = Some((m.to, m.bytes));
                crate::jsdom::repaint_if_changed(host, || js::call(ctx, "__sarko_mail", m.id as f64, Some(&text)));
                state(top).reading = None;
                if let Realm::Worker(id) = m.to {
                    worker::settle(top, id);
                }
            }
        }
    }
    let s = state(top);
    while let Some(m) = s.parked.pop_back() {
        s.mail.push_front(m);
    }
}

pub(super) fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    let id = arg(0).num() as u32;
    let s = state(p);
    // A port the caller does not hold is as good as closed.
    let mine = |s: &super::WebState| s.ports.get(&id).filter(|x| x.owner == here(p)).map(|x| x.peer);
    match op {
        353 => {
            let me = here(p);
            let (a, b) = channel(p, me, me);
            Ret::List(vec![a as f64, b as f64])
        }
        354 => {
            // (port, data, ports, bytes): to the other end.
            let peer = mine(s).and_then(|i| Some((i, s.ports.get(&i)?.owner)));
            let to = peer.map_or(0, |x| x.0);
            send(p, peer.map(|x| x.1), "port", to, String::new(), arg(1), arg(2), arg(3))
        }
        355 => {
            // (port, data, ports, bytes): a message the port's realm had not read, before the
            // port moves. Ports in it stay the caller's until then.
            let ports = match held(p, arg(2)) {
                Ok(v) => v,
                Err(e) => return e,
            };
            if mine(s).is_some() {
                let m = Msg { to: here(p), kind: "port", id, origin: String::new(), data: arg(1).string(), bytes: arg(3).bytes().to_vec(), ports };
                if let Some(x) = s.ports.get_mut(&id) {
                    x.unread.push(m);
                }
            }
            Ret::Undef
        }
        356 => {
            if mine(s).is_some() {
                close(p, id);
            }
            Ret::Undef
        }
        357 => {
            // new BroadcastChannel(name) -> id
            let id = super::next_id();
            let key = format!("{}\n{}", crate::frames::storage_key(p, worker::opaque(p).then(|| worker::calling(p))), arg(0).string());
            s.channels.push((id, here(p), key));
            register(p, s.channels.len() - 1);
            Ret::Num(id as f64)
        }
        358 => {
            // (channel, data, bytes): to every other channel of that name and storage key.
            let me = here(p);
            let Some((_, _, name)) = s.channels.iter().find(|c| c.0 == id && c.1 == me) else { return Ret::Undef };
            let origin = worker::origin(p);
            for c in s.channels.iter().filter(|c| c.0 != id && c.2 == *name) {
                s.mail.push_back(Msg { to: c.1, kind: "bc", id: c.0, origin: origin.clone(), data: arg(1).string(), bytes: arg(2).bytes().to_vec(), ports: Vec::new() });
            }
            let (key, data, bytes) = (s.key(), arg(1).str(), arg(2).bytes());
            arena::outside(|| {
                let tabs: Vec<(Key, u32)> = CHANNELS.lock().map(|all| all.iter().filter(|c| c.0 != key && c.2 == *name).map(|c| (c.0, c.1)).collect()).unwrap_or_default();
                for (k, i) in tabs {
                    post(k, i, "bc", Data::Mail(origin.as_str().to_owned(), data.to_owned(), bytes.to_owned()));
                }
            });
            Ret::Undef
        }
        359 => {
            if s.channels.iter().any(|c| c.0 == id && c.1 == here(p)) {
                close_channel(p, id);
            }
            Ret::Undef
        }
        360 => match s.reading.take() {
            // The binary part of the message being delivered, for its receiver.
            Some((to, bytes)) if to == here(p) && !bytes.is_empty() => Ret::Bytes(bytes),
            _ => Ret::Undef,
        },
        _ => Ret::Throw(format!("unknown messaging op {op}")),
    }
}
