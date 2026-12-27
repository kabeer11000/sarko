// Unhandled promise rejections (HTML 8.1.5.7 "notify about rejected promises"). SpiderMonkey's
// rejection tracker (js_sm/mod.rs track_rejection) hands each promise to
// __sarko_rejection(promise, reason, handled) after the microtask checkpoint. A task later, the
// promises still unhandled fire a cancelable PromiseRejectionEvent "unhandledrejection" at the
// global, logged when not canceled; one handled after that fires "rejectionhandled".
// Shared by pages (after webstd/events.js) and workers (after web/worker_events.js).
(function (W) {
  'use strict';
  const wev = W.__sarko_wev; // workers: trusted dispatch (web/worker_events.js)
  const S = new WeakMap();
  const N = W.__sarko_webstd ? W.__sarko_webstd.N : W.__n;
  const log = (s) => N(1, 3, s); // 3 = js.rs UNCAUGHT: the local log, not the page's console.error
  class PromiseRejectionEvent extends W.Event {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeError("Failed to construct 'PromiseRejectionEvent': 2 arguments required, but only " + arguments.length + ' present.');
      if (init === null || typeof init !== 'object' || init.promise === undefined) throw new TypeError("Failed to construct 'PromiseRejectionEvent': Failed to read the 'promise' property from 'PromiseRejectionEventInit': Required member is undefined.");
      super(type, init);
      S.set(this, { promise: init.promise, reason: init.reason });
    }
    get promise() { return S.get(this).promise; }
    get reason() { return S.get(this).reason; }
  }
  for (const k of ['promise', 'reason']) Object.defineProperty(PromiseRejectionEvent.prototype, k, { enumerable: true });
  Object.defineProperty(PromiseRejectionEvent.prototype, Symbol.toStringTag, { value: 'PromiseRejectionEvent', configurable: true });
  Object.defineProperty(W, 'PromiseRejectionEvent', { value: PromiseRejectionEvent, writable: true, configurable: true });

  const fire = (type, promise, reason) => {
    const ev = new PromiseRejectionEvent(type, { cancelable: type === 'unhandledrejection', promise, reason });
    if (wev) return wev.fire(W, ev);
    ev.isTrusted = true;
    return W.dispatchEvent(ev);
  };
  const describe = (r) => { try { return String(r) + (r && r.stack ? '\n' + r.stack : ''); } catch (e) { return '<reason>'; } };
  const pending = new Map(); // rejected without a handler, not notified yet -> reason
  const outstanding = new WeakMap(); // "outstanding rejected promises weak set" -> reason
  let queued = false;
  const notify = () => {
    queued = false;
    const list = [...pending];
    pending.clear();
    for (const [p, reason] of list) {
      let notHandled = true;
      try { notHandled = fire('unhandledrejection', p, reason); } catch (e) { log(describe(e)); }
      if (notHandled) log('Uncaught (in promise) ' + describe(reason));
      outstanding.set(p, reason);
    }
  };
  Object.defineProperty(W, '__sarko_rejection', {
    value: (p, reason, handled) => {
      if (!handled) {
        pending.set(p, reason);
        if (!queued) { queued = true; setTimeout(notify, 0); }
      } else if (!pending.delete(p) && outstanding.has(p)) {
        outstanding.delete(p);
        setTimeout(() => fire('rejectionhandled', p, reason), 0);
      }
    },
    configurable: true,
  });
})(globalThis);
