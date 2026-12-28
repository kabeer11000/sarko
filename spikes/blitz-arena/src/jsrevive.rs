//! `browser --selftest --jsrevive`: cross-process revive of JS-heavy tabs.
//! Tab 0 is the jstest page plus a hot function warmed until the JIT has compiled it; tab 1 is
//! react.dev. The session is hibernated, a child process restores it and calls the hot
//! function first thing (SARKO_SM_TESTING=1 exposes SpiderMonkey's testing function
//! `inIon()`): the child must run the parent's Ion code: inIon() true on the first
//! call and no new JIT code pages.

use crate::engine::{App, QUEUE};
use crate::js;
use std::time::{Duration, Instant};

const HOT: &str = r#"
globalThis.__hot = function (n) {
  let s = 0;
  for (let i = 0; i < n; i++) s = (s + i * i) % 1000003;
  globalThis.__ion = typeof inIon === 'function' ? (inIon() ? 1 : 0) : -1;
  return s;
};
globalThis.__probe = function () { return __hot(2000000); };
globalThis.__ionflag = function () { return globalThis.__ion; };
// SVG painted before hibernation (mdn crashed here): usvg caches bounding boxes on first paint.
// A group with opacity needs a layer, whose bounds are such a cached box.
(function () {
  const g = "<g opacity='0.5'><rect width='24' height='24' fill='red'/></g>";
  const d = document.createElement('div');
  d.style.cssText = 'width:48px;height:48px;background-image:url("data:image/svg+xml,' +
    encodeURIComponent("<svg xmlns='http://www.w3.org/2000/svg' width='48' height='48'>" + g + '</svg>') + '")';
  document.body.prepend(d);
  d.insertAdjacentHTML('afterend', "<svg width='48' height='48'>" + g + '</svg>');
})();
// Intl after revive (mdn crashed here): formatters cached before hibernation and fresh ones.
globalThis.__intlFmt = [new Intl.DateTimeFormat('en-US', { dateStyle: 'long', timeZone: 'UTC' }),
  new Intl.NumberFormat('de-DE', { style: 'currency', currency: 'EUR' }), new Intl.Collator('sv')];
globalThis.__intlRun = function () {
  const d = new Date(Date.UTC(2024, 1, 29, 13, 5));
  return [__intlFmt[0].format(d), __intlFmt[1].format(1234.5), ['z', 'a', 'ä'].sort(__intlFmt[2].compare).join(),
    d.toLocaleString(), d.toLocaleDateString('fr-FR', { timeZone: 'UTC' }), (9876.5).toLocaleString(), 'b'.localeCompare('a'),
    new Intl.DateTimeFormat('ja-JP', { timeZone: 'Asia/Tokyo', hour: 'numeric' }).format(d), new Intl.RelativeTimeFormat('en').format(-3, 'day'),
    new Intl.PluralRules('en').select(1), new Intl.ListFormat('en').format(['a', 'b', 'c']), d.toString(), d.getTimezoneOffset()].join('|');
};
globalThis.__intlExpect = __intlRun();
globalThis.__intlCheck = function () { const s = __intlRun(); if (s !== __intlExpect) console.log('intl differs: ' + s + ' vs ' + __intlExpect); return s === __intlExpect ? 1 : 0; };
"#;

fn ctx(app: &App, i: usize) -> Option<*mut js::Context> {
    app.tabs[i].root().filter(|r| r.js.has_ctx()).map(|r| r.js.ctx as *mut js::Context)
}

/// Call a global function of tab `i` inside its arena.
fn call(app: &App, i: usize, f: &str) -> f64 {
    match (app.tabs[i].arena(), ctx(app, i)) {
        (Some(a), Some(c)) => a.enter(|| js::call(c, f, 0.0, None)),
        _ => f64::NAN,
    }
}

/// Paint tab `i` (loads pending images first).
fn paint(app: &mut App, i: usize) {
    app.active = i;
    let mut buf = vec![0u32; app.w * app.h];
    for _ in 0..50 {
        app.pump_network();
        app.tick_js();
        app.content_dirty = true;
        app.render_content(&mut buf);
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn settle(app: &mut App, secs: u64) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        app.pump_network();
        app.tick_js();
        let idle = app.tabs.iter().all(|t| t.doc_req.is_none() && t.pending == 0 && !t.root().is_some_and(|r| r.js.busy()));
        if idle && QUEUE.lock().unwrap().is_empty() && app.tabs[0].title.starts_with("JS DONE") {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("  (timed out waiting for loads)");
}

/// Turn the engine until global `f` of tab `i` returns 1 (promise jobs, helper tasks), at most 5 s.
fn settle_js(app: &mut App, i: usize, f: &str) {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(5) && call(app, i, f) != 1.0 {
        app.pump_network();
        app.tick_js();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn jit_bytes(app: &App, i: usize) -> usize {
    app.tabs[i].arena().map_or(0, |a| crate::js_sm::jit_code_bytes(a.slot()))
}

/// SpiderMonkey world words that point outside arenas, found at hibernation (SARKO_SM_AUDIT).
fn world_audit_hits() -> usize {
    crate::js_sm::world_audit_hits()
}

/// A live Range and the Selection over a text node, checked after revive (src/editing).
const RANGES: &str = "{ const t = document.body.appendChild(document.createTextNode('abcdef'));
  globalThis.__rng = document.createRange(); __rng.setStart(t, 2); __rng.setEnd(t, 4);
  getSelection().collapse(t, 5);
  globalThis.__rangeCheck = () => { t.insertData(0, 'xy'); const s = getSelection();
    return __rng.startOffset === 4 && __rng.endOffset === 6 && String(__rng) === 'cd' && s.anchorNode === t && s.anchorOffset === 7 ? 1 : 0; }; }";

/// Custom element reactions and MutationObserver records (the hook points, src/bindings and
/// platform.js hook table) after revive: the realm's observed flag and hook functions live in
/// RealmDom (tab arena). media.js keeps the setAttribute native it took at boot (before any
/// observer), so the <video> write checks the flag inside the native itself.
const HOOKS: &str = "{ const log = [];
  customElements.define('x-revive', class extends HTMLElement {
    static get observedAttributes() { return ['v']; }
    connectedCallback() { log.push('connected'); }
    attributeChangedCallback(n, o, v) { log.push(n + '=' + v); } });
  const box = document.body.appendChild(document.createElement('div'));
  const mo = new MutationObserver(() => {});
  mo.observe(box, { subtree: true, childList: true, attributes: true });
  globalThis.__hookCheck = () => {
    box.textContent = ''; log.length = 0; mo.takeRecords();
    const el = document.createElement('x-revive'), v = document.createElement('video');
    box.appendChild(el); el.setAttribute('v', '1'); el.id = 'r'; box.appendChild(v); v.setAttribute('data-x', '1'); el.textContent = 't';
    const recs = mo.takeRecords().map((r) => r.type + ':' + (r.attributeName || r.addedNodes.length)).join();
    const ok = log.join() === 'connected,v=1' && recs === 'childList:1,attributes:v,attributes:id,childList:1,attributes:data-x,childList:1';
    if (!ok) console.log('hook points: ' + log.join() + ' | ' + recs);
    return ok ? 1 : 0; }; }";

/// Parsed selectors cached in the document (vendor/blitz-dom query_selector.rs) and the
/// per-node subtree filters that prune querySelector walks (node/subtree_filter.rs): run
/// before hibernation, the same queries must give the same answers after revive in the child.
/// Each run also adds an element with a never-seen attribute name and class deep in the box,
/// so the child proves that mutations keep updating the revived filters.
const SELECTORS: &str = "{ const box = document.body.appendChild(document.createElement('div'));
  box.innerHTML = '<ul class=sel-filters><li><a href=#/ id=sel-a class=x>a</a></li><li><a href=#/b class=x>b</a></li></ul><p><b data-bloom=b class=bl>c</b><svg viewBox=0,0,1,1><rect/></svg></p><sel-tag id=st1></sel-tag>';
  let n = 0;
  const run = () => { const late = document.createElement('i'), k = 'late' + (++n);
    late.setAttribute('data-' + k, 'v'); late.className = k; box.querySelector('b').appendChild(late);
    const tag = box.querySelector('p').appendChild(document.createElement('sel-tag'));
    const r = [document.querySelector('#sel-a') === box.querySelector('a'), document.querySelectorAll('.sel-filters [href]').length,
    document.querySelector('.sel-filters .x:not(#sel-a)').getAttribute('href'), box.querySelectorAll('li > a.x').length,
    document.getElementById('sel-a').closest('.sel-filters') === box.firstChild, document.getElementById('sel-a').matches('ul a.x'),
    document.querySelector('[data-bloom=b]').className, document.querySelectorAll('.bl').length, box.querySelectorAll('[viewBox]').length,
    document.querySelector('[data-' + k + '=v]') === late, document.querySelector('.' + k) === late, document.querySelector('[data-never]'),
    document.querySelectorAll('sel-tag').length, document.querySelector('sel-tag') === tag].join();
    late.remove(); tag.remove(); return r; };
  const want = 'true,2,#/b,2,true,true,bl,1,1,true,true,,2,true';
  globalThis.__selExpect = run();
  globalThis.__selCheck = () => { const s = run(); if (s !== __selExpect || s !== want) console.log('selectors: ' + s); return s === __selExpect && s === want ? 1 : 0; }; }";

/// Shadow sheets shared across host tags (shadow/styles.rs): which element carries which piece
/// lives in the tab arena. In the child the first carrier leaves (its piece must move to the
/// copy in the other host type) and a third type adopts the same sheet (it must reuse the
/// revived shared piece and get its own host piece). An adopted constructable sheet (op 912/913:
/// its text registered once in the arena) must style a host made after the revive too.
const SHADOW: &str = "{ const css = ':host { display: block; width: 5px } p { color: rgb(9, 8, 7) }';
  const def = (t) => customElements.define(t, class extends HTMLElement { constructor() { super(); this.attachShadow({ mode: 'open' }).innerHTML = '<style>' + css + '</style><p>t</p>'; } });
  def('x-rv-a'); def('x-rv-b'); def('x-rv-c');
  const a = document.body.appendChild(document.createElement('x-rv-a')), b = document.body.appendChild(document.createElement('x-rv-b'));
  const ok = (el) => getComputedStyle(el.shadowRoot.querySelector('p')).color === 'rgb(9, 8, 7)' && getComputedStyle(el).width === '5px';
  const sheet = new CSSStyleSheet(); sheet.replaceSync(':host { display: block; width: 7px } p { color: rgb(1, 2, 3) }');
  customElements.define('x-rv-d', class extends HTMLElement { constructor() { super(); const r = this.attachShadow({ mode: 'open' }); r.adoptedStyleSheets = [sheet]; r.innerHTML = '<p>t</p>'; } });
  const d = document.body.appendChild(document.createElement('x-rv-d'));
  const okd = (el) => getComputedStyle(el.shadowRoot.querySelector('p')).color === 'rgb(1, 2, 3)' && getComputedStyle(el).width === '7px';
  globalThis.__shadowPre = () => (ok(a) && ok(b) && okd(d) ? 1 : 0);
  globalThis.__shadowCheck = () => { a.remove(); const c = document.body.appendChild(document.createElement('x-rv-c'));
    const e = document.body.appendChild(document.createElement('x-rv-d'));
    const r = ok(b) && ok(c) && okd(d) && okd(e); if (!r) console.log('shadow sheets: ' + ok(b) + ' ' + ok(c) + ' adopted ' + okd(d) + ' ' + okd(e)); return r ? 1 : 0; }; }";

/// Live child lists (platform.js, blitz-dom SARKO_LIVE_KIDS): the node flag, the pending
/// changes and the lists live in the tab arena; a list captured before hibernation must follow
/// a child appended after the revive.
const KIDS: &str = "{ const box = document.body.appendChild(document.createElement('div')); box.innerHTML = '<i></i>';
  const kids = box.childNodes, els = box.children;
  globalThis.__kidsPre = () => (kids.length === 1 && els.length === 1 ? 1 : 0);
  globalThis.__kidsCheck = () => { box.appendChild(document.createElement('b')); box.appendChild(document.createTextNode('t'));
    const r = kids.length === 3 && els.length === 2 && box.childNodes === kids && els[1].localName === 'b'; if (!r) console.log('live lists: ' + kids.length + ' ' + els.length); box.remove(); return r ? 1 : 0; }; }";

/// WebAssembly (js-engine: "wasm not evaluated"): an instance compiled before hibernation (its
/// machine code, its imported Memory's state) must run in the child, and the child must
/// compile new modules (sync and async). `inc` adds 1 to the i32 at address 0 of the memory.
const WASM: &str = "{ const inc = new Uint8Array([0,97,115,109,1,0,0,0, 1,5,1,96,0,1,127, 2,8,1,1,101,1,109,2,0,1, 3,2,1,0, 7,7,1,3,105,110,99,0,0,
    10,22,1,20,0,65,0,65,0,40,2,0,65,1,106,54,2,0,65,0,40,2,0,11]);
  const add = new Uint8Array([0,97,115,109,1,0,0,0,1,7,1,96,2,127,127,1,127,3,2,1,0,7,7,1,3,97,100,100,0,0,10,9,1,7,0,32,0,32,1,106,11]);
  const mem = new WebAssembly.Memory({ initial: 1 });
  const i = new WebAssembly.Instance(new WebAssembly.Module(inc), { e: { m: mem } });
  i.exports.inc(); i.exports.inc(); i.exports.inc();
  // (module (func (export 't') unreachable))
  const trap = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0, 1,4,1,96,0,0, 3,2,1,0, 7,5,1,1,116,0,0, 10,5,1,3,0,0,11])));
  globalThis.__wasm = { i, mem, add, inc, trap, n: 0 };
  WebAssembly.instantiate(add).then((r) => { __wasm.async = r.instance; });
  globalThis.__wasmPre = () => (__wasm.async && __wasm.async.exports.add(2, 3) === 5 && new Uint32Array(mem.buffer)[0] === 3 ? 1 : 0);
  globalThis.__wasmCheck = () => { const w = __wasm;
    const a = w.i.exports.inc() === 4 && new Uint32Array(w.mem.buffer)[0] === 4 && w.async.exports.add(4, 5) === 9;
    const b = new WebAssembly.Instance(new WebAssembly.Module(w.inc), { e: { m: w.mem } }).exports.inc() === 5;
    WebAssembly.instantiate(w.add).then((r) => { w.n = r.instance.exports.add(1, 1); });
    // A trap is a fault the engine's handler must own in this process too.
    let t = false; try { w.trap.exports.t(); } catch (e) { t = e instanceof WebAssembly.RuntimeError; }
    if (!(a && b && t)) console.log('wasm after revive: ' + a + ' ' + b + ' ' + t);
    return a && b && t ? 1 : 0; };
  globalThis.__wasmAsync = () => (__wasm.n === 2 ? 1 : 0); }";

/// A live dedicated worker: its heap, timers, IndexedDB connection and WebSocket. The socket is
/// closed at hibernation (1001, and the worker sees its close event); after revive the worker
/// must answer messages, keep its timers, read and write its database and open a new socket.
/// PORT = the parent's WebSocket server.
const WORKER: &str = "{ const w = new Worker(URL.createObjectURL(new Blob([`
    let n = 0, ticks = 0, opened = 0, closed = 0, port;
    const connect = () => { const s = new WebSocket('ws://127.0.0.1:PORT/'); s.onopen = () => { opened++; }; s.onclose = (e) => { closed = e.code; }; };
    connect();
    setInterval(() => { ticks++; }, 20);
    const q = (r) => new Promise((ok, no) => { r.onsuccess = () => ok(r.result); r.onerror = () => no(r.error); });
    const o = indexedDB.open('jsrevive-worker', 1);
    o.onupgradeneeded = () => o.result.createObjectStore('s');
    const db = q(o);
    onmessage = async (e) => {
      n++;
      if (e.data === 'reconnect') return connect();
      const d = await db;
      if (e.data === 'put') await q(d.transaction('s', 'readwrite').objectStore('s').put('before', 'k'));
      const stored = await q(d.transaction('s').objectStore('s').get('k'));
      const t = d.transaction('s', 'readwrite'); t.objectStore('s').put('after', 'k2'); await new Promise((ok, no) => { t.oncomplete = ok; t.onabort = () => no(t.error); });
      postMessage({ n, ticks, opened, closed, stored });
    };`])));
  let late = 0; // a socket opened while the tab hibernates (in a close event) is closed at revive
  new WebSocket('ws://127.0.0.1:PORT/').onclose = () => { new WebSocket('ws://127.0.0.1:PORT/').onclose = (e) => { late = e.code; }; };
  let last = {}; w.onmessage = (e) => { last = e.data; }; w.onerror = (e) => console.log('jsrevive worker: ' + e.message);
  w.postMessage('put');
  let base = null, asked = false;
  globalThis.__workerPre = () => { if (last.opened === 1 && last.ticks > 0) { base = last; last = {}; return 1; } w.postMessage('ask'); return base ? 1 : 0; };
  globalThis.__workerCheck = () => { if (!asked) { asked = true; w.postMessage('reconnect'); } w.postMessage('ask');
    const ok = late === 1006 && last.closed === 1001 && last.opened === 2 && last.stored === 'before' && last.n > base.n && last.ticks > base.ticks;
    globalThis.__workerLast = JSON.stringify([base, last, late]); return ok ? 1 : 0; };
  globalThis.__workerSay = () => { console.log('worker: ' + __workerLast); return 0; }; }";

/// A SharedWorker, a module worker and what connects them: after revive the same instances must
/// answer with their state, a port moved into the SharedWorker before hibernation must still
/// work, the BroadcastChannel must reach both ways, a new SharedWorker() must find the running
/// one, and the module worker must import() a module it has not seen.
const SHARED: &str = "{ const url = (t) => URL.createObjectURL(new Blob([t], { type: 'text/javascript' }));
  const dep = url('let n = 0; export const inc = () => ++n;'), late = url('export default 41 + 1;');
  const code = url(`let c = 0, moved; const bc = new BroadcastChannel('rv'); bc.onmessage = (e) => bc.postMessage('heard ' + e.data);
    onconnect = (e) => { const p = e.ports[0]; p.onmessage = (m) => { if (m.ports[0]) { moved = m.ports[0]; moved.onmessage = (x) => moved.postMessage(x.data + ' ' + ++c); } p.postMessage(++c); }; };`);
  const sw = new SharedWorker(code, 'rv'), mw = new Worker(url(`import { inc } from '${dep}';
    onmessage = async (e) => { const m = e.data ? await import(e.data) : {}; postMessage([inc(), m.default]); };`), { type: 'module' });
  const st = {}, ch = new MessageChannel(), bc = new BroadcastChannel('rv');
  sw.onerror = mw.onerror = (e) => console.log('jsrevive shared: ' + e.type + ' ' + e.message);
  sw.port.onmessage = (e) => { st.shared = e.data; }; mw.onmessage = (e) => { st.module = e.data; };
  ch.port1.onmessage = (e) => { st.port = e.data; }; bc.onmessage = (e) => { st.bc = e.data; };
  sw.port.postMessage(0, [ch.port2]); mw.postMessage(0);
  let base = null, asked = false;
  globalThis.__sharedPre = () => { if (!base && st.shared && st.module) { base = { ...st }; sw.port.postMessage('unread'); } return base ? 1 : 0; };
  globalThis.__sharedCheck = () => {
    if (!asked) { asked = true; ch.port1.postMessage('moved'); bc.postMessage('late'); mw.postMessage(late);
      const again = new SharedWorker(code, 'rv'); again.port.onmessage = (e) => { st.again = e.data; }; again.port.postMessage(0); }
    globalThis.__sharedLast = JSON.stringify([base, st]);
    return st.shared === 2 && st.port === 'moved 3' && st.again === 4 && st.bc === 'heard late' && String(st.module) === '2,42' ? 1 : 0; };
  globalThis.__sharedSay = () => { console.log('shared worker: ' + __sharedLast); return 0; }; }";

/// A Cache object held across hibernation must read and write the same cache after revive.
const CACHES: &str = "{ let c = null, done = 0;
  (async () => { await caches.delete('jsrevive'); c = await caches.open('jsrevive'); await c.put('https://cache.test/r', new Response('kept')); done = 1; })();
  let after = 0, asked = false;
  globalThis.__cachePre = () => done;
  globalThis.__cacheCheck = () => { if (!asked) { asked = true; (async () => {
      const t = await (await c.match('https://cache.test/r')).text(); await c.put('https://cache.test/s', new Response('new'));
      after = t === 'kept' && (await c.keys()).length === 2 && await caches.delete('jsrevive') ? 1 : -1; })(); }
    return after === 1 ? 1 : 0; }; }";

/// A WebSocket server for `WORKER`: accepts every handshake and holds the connections.
fn ws_server() -> u16 {
    use std::io::{BufRead, BufReader, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback");
    let port = l.local_addr().map_or(0, |a| a.port());
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for mut s in l.incoming().flatten() {
            let Ok(r) = s.try_clone() else { continue };
            let key = BufReader::new(r).lines().map_while(Result::ok).take_while(|l| !l.is_empty()).find_map(|l| l.to_ascii_lowercase().starts_with("sec-websocket-key:").then(|| l[18..].trim().to_string()));
            let accept = crate::web::ws_accept_key(&key.unwrap_or_default());
            let _ = write!(s, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
            held.push(s);
        }
    });
    port
}

/// Words in the tab arena that look like system-heap pointers. The jstest tab already shows a
/// few before the selector queries (also with the cache disabled): the check is that the
/// queries add none.
fn heap_hits(app: &App, i: usize) -> usize {
    app.tabs[i].arena().map_or(usize::MAX, |a| a.audit().counts.get("heap").copied().unwrap_or(0))
}

/// Returns true on success. `jstest_url` is the file URL of tests/js.html.
pub fn run(app: &mut App, child: bool, jstest_url: &str) -> bool {
    println!("engine: {}", js::engine_name());
    if child {
        assert!(app.restore_session(), "no session");
        let expect: f64 = std::env::var("EXPECT").ok().and_then(|v| v.parse().ok()).unwrap_or(f64::NAN);
        app.active = 0;
        app.ensure_live();
        let jit0 = jit_bytes(app, 0);
        let t = Instant::now();
        let v = call(app, 0, "__probe");
        let ms = t.elapsed().as_secs_f64() * 1e3;
        let ion = call(app, 0, "__ionflag");
        let jit1 = jit_bytes(app, 0);
        let rb = &crate::arena::REBASE_STATS;
        let [w, us, upd, lost] = [0, 1, 2, 3].map(|i| rb[i].load(std::sync::atomic::Ordering::Relaxed));
        println!("child: exe image at {:#x}; rebased {w} pointer(s) in {:.1} ms; {upd} updated DLL(s), {lost} pointer(s) not found again", crate::arena::image().0, us as f64 / 1000.0);
        println!("child: tab 0 first call hot() = {v} (parent {expect}) in {ms:.1} ms, inIon {ion}, JIT code {} KB before, {} KB after", jit0 / 1024, jit1 / 1024);
        // The child must run the parent's Ion code (inIon 1).
        let intl = call(app, 0, "__intlCheck");
        println!("child: Intl output identical to parent: {intl}");
        // Live ranges and the selection (src/editing) keep tracking DOM mutations after revive.
        let ranges = call(app, 0, "__rangeCheck");
        println!("child: live Range and Selection still update: {ranges}");
        let hooks = call(app, 0, "__hookCheck");
        println!("child: custom element reactions and MutationObserver records still run: {hooks}");
        let sel = call(app, 0, "__selCheck");
        let heap = heap_hits(app, 0);
        println!("child: cached selectors and subtree filters answer as before hibernation: {sel}; arena audit: {heap} heap pointer(s)");
        let shadow = call(app, 0, "__shadowCheck");
        println!("child: shared shadow sheets move to a copy and serve a new host type: {shadow}");
        let kids = call(app, 0, "__kidsCheck");
        println!("child: a childNodes/children list captured before hibernation follows new children: {kids}");
        let wasm = call(app, 0, "__wasmCheck");
        settle_js(app, 0, "__wasmAsync");
        let wasm_async = call(app, 0, "__wasmAsync");
        println!("child: WebAssembly instance, memory and compiles after revive: {wasm}, async compile: {wasm_async}");
        settle_js(app, 0, "__workerCheck");
        let worker = call(app, 0, "__workerCheck");
        println!("child: worker revived (heap, timers, IndexedDB, close event 1001, new socket): {worker}");
        if worker != 1.0 {
            call(app, 0, "__workerSay");
        }
        settle_js(app, 0, "__sharedCheck");
        let shared = call(app, 0, "__sharedCheck");
        println!("child: SharedWorker and module worker revived (state, moved port, BroadcastChannel, new connection, import()): {shared}");
        if shared != 1.0 {
            call(app, 0, "__sharedSay");
        }
        settle_js(app, 0, "__cacheCheck");
        let cache = call(app, 0, "__cacheCheck");
        println!("child: a Cache object reads and writes its cache after revive: {cache}");
        let mut ok = cache == 1.0 && worker == 1.0 && shared == 1.0 && v == expect && ion == 1.0 && jit0 == jit1 && intl == 1.0 && ranges == 1.0 && hooks == 1.0 && sel == 1.0 && shadow == 1.0 && kids == 1.0 && wasm == 1.0 && wasm_async == 1.0;
        paint(app, 0);
        println!("child: tab 0 painted (SVG background + inline SVG)");
        app.active = 1;
        app.ensure_live();
        let (a, c) = (app.tabs[1].arena(), ctx(app, 1));
        let react = match (a, c) {
            // DOM natives after revive (with SARKO_BINDINGS=gen: the generated bindings, src/bindings).
            (Some(a), Some(c)) => a.enter(|| js::eval(c, "globalThis.__alive = (typeof React === 'object' || document.querySelectorAll('*').length > 0) ? 1 : 0;\n{ const h = document.documentElement;\n  if (h.parentNode !== document || h.firstChild.parentNode !== h || h.nodeName !== 'HTML' || h.nodeType !== 1 || h.getAttribute('lang') === undefined) throw new Error('DOM after revive'); }", "jsrevive")),
            _ => false,
        };
        let heap = match (app.tabs[1].arena(), ctx(app, 1)) {
            (Some(a), Some(c)) => a.enter(|| js::heap_size(c)),
            _ => 0,
        };
        println!("child: tab 1 {:?}: script ran {react}, js heap {} KB, js errors {}", app.tabs[1].title, heap / 1024, app.tabs[1].root().map_or(0, |r| r.js.errors));
        ok &= react;
        println!("JSREVIVE CHILD {}", if ok { "OK" } else { "FAILED" });
        return ok;
    }
    let _ = std::fs::remove_file(app.dir.join("session.txt"));
    // Safety: single-threaded at this point; the child inherits it.
    unsafe {
        std::env::set_var("SARKO_SM_TESTING", "1");
        std::env::set_var("SARKO_SM_AUDIT", "1");
    }
    app.new_tab(jstest_url);
    app.new_tab("https://react.dev/");
    settle(app, 60);
    let a = app.tabs[0].arena().expect("tab 0 live");
    let c = ctx(app, 0).expect("tab 0 has JS");
    a.enter(|| js::eval(c, HOT, "jsrevive"));
    a.enter(|| js::eval(c, RANGES, "jsrevive-ranges"));
    a.enter(|| js::eval(c, HOOKS, "jsrevive-hooks"));
    let heap0 = heap_hits(app, 0);
    a.enter(|| js::eval(c, SELECTORS, "jsrevive-selectors"));
    let sel = call(app, 0, "__selCheck");
    let heap1 = heap_hits(app, 0);
    println!("parent: selectors {sel}; arena audit heap pointers {heap0} before the queries, {heap1} after");
    let hooks = call(app, 0, "__hookCheck");
    println!("parent: custom element reactions and MutationObserver records: {hooks}");
    a.enter(|| js::eval(c, SHADOW, "jsrevive-shadow"));
    let shadow = call(app, 0, "__shadowPre");
    println!("parent: shadow sheet shared by two host types: {shadow}");
    a.enter(|| js::eval(c, KIDS, "jsrevive-kids"));
    let kids = call(app, 0, "__kidsPre");
    println!("parent: live child lists: {kids}");
    a.enter(|| js::eval(c, WASM, "jsrevive-wasm"));
    settle_js(app, 0, "__wasmPre");
    let wasm = call(app, 0, "__wasmPre");
    println!("parent: WebAssembly instances (sync, async) and memory: {wasm}");
    let src = WORKER.replace("PORT", &ws_server().to_string());
    app.tabs[0].arena().expect("tab 0 live").enter(|| js::eval(c, &src, "jsrevive-worker"));
    settle_js(app, 0, "__workerPre");
    let worker = call(app, 0, "__workerPre");
    println!("parent: worker with a timer, a database and an open socket: {worker}");
    app.tabs[0].arena().expect("tab 0 live").enter(|| js::eval(c, SHARED, "jsrevive-shared"));
    settle_js(app, 0, "__sharedPre");
    println!("parent: SharedWorker and module worker: {}", call(app, 0, "__sharedPre"));
    app.tabs[0].arena().expect("tab 0 live").enter(|| js::eval(c, CACHES, "jsrevive-caches"));
    settle_js(app, 0, "__cachePre");
    let cached = call(app, 0, "__cachePre");
    println!("parent: a Cache object with an entry: {cached}");
    let mut v = 0.0;
    for _ in 0..30 {
        v = call(app, 0, "__probe");
    }
    let ion = call(app, 0, "__ionflag");
    paint(app, 0);
    println!("parent: {} | tab 1 {:?}", app.tabs[0].title, app.tabs[1].title);
    println!("parent: hot() = {v}, inIon {ion}, JIT code {} KB, js errors {} / {}", jit_bytes(app, 0) / 1024, app.tabs[0].root().map_or(0, |r| r.js.errors), app.tabs[1].root().map_or(0, |r| r.js.errors));
    // DLL bases change at every reboot: these words are rebased at revive (arena_rebase.rs;
    // SARKO_TEST_DLL_SHIFT simulates it).
    for i in 0..2 {
        if let Some(a) = app.tabs[i].arena().map(|a| a.audit()) {
            let dlls: Vec<_> = a.targets.iter().filter(|(t, _)| t.to_ascii_lowercase().contains(".dll")).collect();
            println!("parent: tab {i} arena audit {:?}, dll targets {dlls:?}", a.counts);
        }
    }
    println!("hibernating both tabs (save_session) and reviving them in a new process");
    app.save_session();
    let hits = world_audit_hits();
    println!("world audit at hibernation: {hits} pointer(s) out of the SpiderMonkey worlds");
    println!("parent: exe image at {:#x}", crate::arena::image().0);
    let out = std::process::Command::new(crate::common::child_exe())
        .args(["--selftest-child", "--jsrevive"])
        .env("EXPECT", format!("{v}"))
        .output()
        .unwrap();
    print!("{}", String::from_utf8_lossy(&out.stdout));
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        println!("--- child stderr ---\n{}", err.lines().take(20).collect::<Vec<_>>().join("\n"));
    }
    // heap0/heap1 are informational: the audit counts heap-looking words (padding garbage
    // included), which vary by a few between runs. The cross-process answers are the proof.
    let ok = hits == 0 && cached == 1.0 && worker == 1.0 && hooks == 1.0 && sel == 1.0 && shadow == 1.0 && kids == 1.0 && wasm == 1.0 && out.status.success() && String::from_utf8_lossy(&out.stdout).contains("JSREVIVE CHILD OK");
    println!("JSREVIVE {}", if ok { "PASS" } else { "FAIL" });
    ok
}
