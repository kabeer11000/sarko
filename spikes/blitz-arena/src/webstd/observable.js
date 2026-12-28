// Observable (https://wicg.github.io/observable/), as Chromium ships it: the constructor,
// Subscriber, Observable.from, the operators and EventTarget.prototype.when.
(function () {
  'use strict';
  const g = globalThis;
  const report = (e) => g.reportError(e);
  const attempt = (f, ...a) => { try { f(...a); } catch (e) { report(e); } };
  const isObject = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  const callback = (f, what) => { if (typeof f !== 'function') throw new TypeError(what + ' is not a function.'); return f; };
  const dict = (o, what) => {
    if (o === undefined || o === null) return {};
    if (!isObject(o)) throw new TypeError(what + ' is not an object.');
    return o;
  };
  const signalOf = (options) => {
    const signal = dict(options, 'The options').signal;
    if (signal !== undefined && !(signal instanceof AbortSignal)) throw new TypeError('signal is not an AbortSignal.');
    return signal;
  };
  // Runs `f` once `signal` aborts; returns the function that forgets it.
  const onAbort = (signal, f) => {
    signal.addEventListener('abort', f, { once: true });
    return () => signal.removeEventListener('abort', f);
  };
  // ToUint64 of the take/drop amounts (WebIDL `unsigned long long`, not enforced).
  const amount = (n) => { n = Math.trunc(Number(n)); if (!Number.isFinite(n)) return 0; return n < 0 ? n + 18446744073709552000 : n; };
  const inactiveDocument = () => !!g.frameElement && !g.frameElement.isConnected;

  const SUBSCRIBER = Symbol();
  let subscriberState, subscribeTo;
  class Subscriber {
    #observers = [];
    #teardowns = [];
    #active = true;
    #controller = new AbortController();
    #algorithms = new Set(); // abort algorithms: run before the signal's abort event
    constructor() { if (arguments[0] !== SUBSCRIBER) throw new TypeError('Illegal constructor'); }
    static {
      subscriberState = (s) => ({ observers: s.#observers, algorithms: s.#algorithms, close: (reason) => s.#close(reason) });
    }
    get active() { return this.#active; }
    get signal() { return this.#controller.signal; }
    next(value) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'next' on 'Subscriber': 1 argument required.");
      if (!this.#active || inactiveDocument()) return;
      for (const o of this.#observers.slice()) attempt(o.next, value);
    }
    error(error) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'error' on 'Subscriber': 1 argument required.");
      if (inactiveDocument()) return;
      if (!this.#active) return report(error);
      const observers = this.#observers.slice();
      this.#close(error);
      for (const o of observers) attempt(o.error, error);
    }
    complete() {
      if (!this.#active || inactiveDocument()) return;
      const observers = this.#observers.slice();
      this.#close(undefined);
      for (const o of observers) attempt(o.complete);
    }
    addTeardown(teardown) {
      callback(teardown, 'The teardown');
      if (inactiveDocument()) return;
      if (this.#active) this.#teardowns.push(teardown);
      else attempt(teardown);
    }
    #close(reason) {
      if (!this.#active) return;
      this.#active = false;
      for (const run of this.#algorithms) attempt(run, reason);
      this.#algorithms.clear();
      this.#controller.abort(reason);
      while (this.#teardowns.length) attempt(this.#teardowns.pop());
    }
  }

  class Observable {
    #subscribe;
    #subscriber = null; // shared by the subscriptions made while it is active
    constructor(subscribe) {
      this.#subscribe = callback(subscribe, "Failed to construct 'Observable': parameter 1");
    }
    static {
      // `internal`: {next, error, complete} functions. `owner`: the AbortSignal, or the
      // downstream Subscriber, that ends the subscription.
      subscribeTo = (observable, internal, owner) => {
        if (inactiveDocument()) return;
        let subscriber = observable.#subscriber;
        const fresh = !subscriber || !subscriber.active;
        if (fresh) subscriber = observable.#subscriber = new Subscriber(SUBSCRIBER);
        const state = subscriberState(subscriber);
        state.observers.push(internal);
        if (owner) {
          const leave = (reason) => {
            if (!subscriber.active) return;
            const i = state.observers.indexOf(internal);
            if (i >= 0) state.observers.splice(i, 1);
            if (!state.observers.length) state.close(reason);
          };
          if (owner instanceof Subscriber) {
            if (!owner.active) leave(owner.signal.reason);
            else {
              const { algorithms } = subscriberState(owner);
              algorithms.add(leave);
              subscriber.addTeardown(() => algorithms.delete(leave));
            }
          } else if (owner.aborted) leave(owner.reason);
          else subscriber.addTeardown(onAbort(owner, () => leave(owner.reason)));
        }
        if (!fresh) return;
        try { observable.#subscribe.call(undefined, subscriber); }
        catch (e) { subscriber.error(e); }
      };
    }

    subscribe(observer = {}, options = undefined) {
      const signal = signalOf(options);
      const internal = { next: () => {}, error: report, complete: () => {} };
      if (typeof observer === 'function') internal.next = (v) => observer(v);
      else {
        const o = dict(observer, 'The observer');
        for (const k of ['complete', 'error', 'next']) {
          const f = o[k];
          if (f !== undefined) { callback(f, 'observer.' + k); internal[k] = (...a) => f(...a); }
        }
      }
      subscribeTo(this, internal, signal);
    }

    static from(value) {
      if (value instanceof Observable) return value;
      if (!isObject(value)) throw new TypeError("Failed to execute 'from' on 'Observable': value is not an object.");
      const asyncIterator = value[Symbol.asyncIterator];
      if (asyncIterator !== undefined && asyncIterator !== null) {
        callback(asyncIterator, '@@asyncIterator');
        return fromIterable(value, asyncIterator, true);
      }
      const iterator = value[Symbol.iterator];
      if (iterator !== undefined && iterator !== null) {
        callback(iterator, '@@iterator');
        return fromIterable(value, iterator, false);
      }
      if (typeof value.then === 'function') {
        return new Observable((subscriber) => {
          Promise.resolve(value).then((v) => { subscriber.next(v); subscriber.complete(); }, (e) => subscriber.error(e));
        });
      }
      throw new TypeError("Failed to execute 'from' on 'Observable': value cannot be converted to an Observable.");
    }

    takeUntil(value) {
      const notifier = Observable.from(value);
      return new Observable((subscriber) => {
        const stop = () => subscriber.complete();
        subscribeTo(notifier, { next: stop, error: stop, complete: () => {} }, subscriber);
        if (subscriber.active) pipe(this, subscriber, {});
      });
    }
    map(mapper) {
      callback(mapper, 'The mapper');
      return new Observable((subscriber) => {
        let index = 0;
        pipe(this, subscriber, { next: (v) => { let out; try { out = mapper(v, index++); } catch (e) { return subscriber.error(e); } subscriber.next(out); } });
      });
    }
    filter(predicate) {
      callback(predicate, 'The predicate');
      return new Observable((subscriber) => {
        let index = 0;
        pipe(this, subscriber, { next: (v) => { let keep; try { keep = predicate(v, index++); } catch (e) { return subscriber.error(e); } if (keep) subscriber.next(v); } });
      });
    }
    take(count) {
      count = amount(count);
      return new Observable((subscriber) => {
        let left = count;
        if (!left) return subscriber.complete();
        pipe(this, subscriber, { next: (v) => { subscriber.next(v); if (--left === 0) subscriber.complete(); } });
      });
    }
    drop(count) {
      count = amount(count);
      return new Observable((subscriber) => {
        let left = count;
        pipe(this, subscriber, { next: (v) => { if (left > 0) left--; else subscriber.next(v); } });
      });
    }
    flatMap(mapper) {
      callback(mapper, 'The mapper');
      return new Observable((subscriber) => {
        const queue = [];
        let busy = false, done = false, index = 0;
        const start = (value) => {
          busy = true;
          let inner;
          try { inner = Observable.from(mapper(value, index++)); } catch (e) { return subscriber.error(e); }
          pipe(inner, subscriber, {
            complete: () => {
              if (queue.length) return start(queue.shift());
              busy = false;
              if (done) subscriber.complete();
            },
          });
        };
        pipe(this, subscriber, {
          next: (v) => { if (busy) queue.push(v); else start(v); },
          complete: () => { done = true; if (!busy && !queue.length) subscriber.complete(); },
        });
      });
    }
    switchMap(mapper) {
      callback(mapper, 'The mapper');
      return new Observable((subscriber) => {
        let current = null, done = false, index = 0;
        pipe(this, subscriber, {
          next: (v) => {
            if (current) current.abort();
            const own = current = new AbortController();
            let inner;
            try { inner = Observable.from(mapper(v, index++)); } catch (e) { return subscriber.error(e); }
            subscribeTo(inner, {
              next: (x) => subscriber.next(x),
              error: (e) => subscriber.error(e),
              complete: () => { if (current !== own) return; current = null; if (done) subscriber.complete(); },
            }, AbortSignal.any([own.signal, subscriber.signal]));
          },
          complete: () => { done = true; if (!current) subscriber.complete(); },
        });
      });
    }
    inspect(inspector = {}) {
      const i = typeof inspector === 'function' ? { next: inspector } : dict(inspector, 'The inspector');
      const fns = {};
      for (const k of ['abort', 'complete', 'error', 'next', 'subscribe']) {
        const f = i[k];
        if (f !== undefined) fns[k] = callback(f, 'inspector.' + k);
      }
      return new Observable((subscriber) => {
        if (fns.subscribe) { try { fns.subscribe(); } catch (e) { return subscriber.error(e); } }
        const forget = fns.abort ? onAbort(subscriber.signal, () => attempt(fns.abort, subscriber.signal.reason)) : () => {};
        const tap = (k, v) => {
          if (!fns[k]) return true;
          try { fns[k](v); return true; } catch (e) { forget(); subscriber.error(e); return false; }
        };
        pipe(this, subscriber, {
          next: (v) => { if (tap('next', v)) subscriber.next(v); },
          error: (e) => { forget(); if (tap('error', e)) subscriber.error(e); },
          complete: () => { forget(); if (tap('complete')) subscriber.complete(); },
        });
      });
    }
    catch(handler) {
      callback(handler, 'The callback');
      return new Observable((subscriber) => {
        pipe(this, subscriber, {
          error: (error) => {
            let inner;
            try { inner = Observable.from(handler(error)); } catch (e) { return subscriber.error(e); }
            pipe(inner, subscriber, {});
          },
        });
      });
    }
    finally(handler) {
      callback(handler, 'The callback');
      return new Observable((subscriber) => {
        subscriber.addTeardown(() => handler());
        pipe(this, subscriber, {});
      });
    }

    toArray(options = undefined) {
      return consume(this, options, (resolve) => {
        const values = [];
        return { next: (v) => { values.push(v); }, complete: () => resolve(values) };
      });
    }
    forEach(visitor, options = undefined) {
      return consume(this, options, (resolve, reject, stop) => {
        callback(visitor, 'The callback');
        let index = 0;
        return { next: (v) => { try { visitor(v, index++); } catch (e) { reject(e); stop(e); } }, complete: () => resolve() };
      });
    }
    every(predicate, options = undefined) { return search(this, predicate, options, false, () => false, true); }
    find(predicate, options = undefined) { return search(this, predicate, options, true, (v) => v, undefined); }
    some(predicate, options = undefined) { return search(this, predicate, options, true, () => true, false); }
    first(options = undefined) {
      return consume(this, options, (resolve, reject, stop) => ({
        next: (v) => { resolve(v); stop(); },
        complete: () => reject(new RangeError('No values in Observable')),
      }));
    }
    last(options = undefined) {
      return consume(this, options, (resolve, reject) => {
        let has = false, last;
        return { next: (v) => { has = true; last = v; }, complete: () => (has ? resolve(last) : reject(new RangeError('No values in Observable'))) };
      });
    }
    reduce(reducer, initialValue = undefined, options = undefined) {
      const seeded = arguments.length > 1;
      return consume(this, options, (resolve, reject, stop) => {
        callback(reducer, 'The reducer');
        let has = seeded, total = initialValue, index = 0;
        return {
          next: (v) => {
            if (!has) { has = true; total = v; index++; return; }
            try { total = reducer(total, v, index++); } catch (e) { reject(e); stop(e); }
          },
          complete: () => (has ? resolve(total) : reject(new TypeError('Reduce of empty Observable with no initial value'))),
        };
      });
    }
  }

  // Subscribes `subscriber`'s operator to `source`: what `handlers` leave out passes through.
  const pipe = (source, subscriber, handlers) => subscribeTo(source, {
    next: (v) => subscriber.next(v),
    error: (e) => subscriber.error(e),
    complete: () => subscriber.complete(),
    ...handlers,
  }, subscriber);

  // The promise-returning operators: `make(resolve, reject, unsubscribe)` gives the observer.
  const consume = (source, options, make) => new Promise((resolve, reject) => {
    const signal = signalOf(options);
    const controller = new AbortController();
    const combined = signal ? AbortSignal.any([controller.signal, signal]) : controller.signal;
    if (signal) {
      if (signal.aborted) return reject(signal.reason);
      onAbort(combined, () => reject(combined.reason));
    }
    const observer = make(resolve, reject, (reason) => controller.abort(reason));
    subscribeTo(source, { error: reject, ...observer }, combined);
  });
  const search = (source, predicate, options, when, result, otherwise) => consume(source, options, (resolve, reject, stop) => {
    callback(predicate, 'The predicate');
    let index = 0;
    return {
      next: (v) => {
        let hit;
        try { hit = !!predicate(v, index++); } catch (e) { reject(e); return stop(e); }
        if (hit === when) { resolve(result(v)); stop(); }
      },
      complete: () => resolve(otherwise),
    };
  });

  const fromIterable = (value, method, isAsync) => new Observable(async (subscriber) => {
    // No await on the sync path: a sync iterable emits during subscribe().
    if (subscriber.signal.aborted) return;
    let iterator;
    try {
      iterator = method.call(value);
      if (!isObject(iterator)) throw new TypeError('The iterator is not an object.');
    } catch (e) { return subscriber.error(e); }
    if (subscriber.signal.aborted) return;
    subscriber.signal.addEventListener('abort', () => {
      const r = iterator.return;
      if (r === undefined || r === null) return;
      try {
        const out = r.call(iterator, subscriber.signal.reason);
        if (isAsync) Promise.resolve(out).then((v) => { if (!isObject(v)) throw new TypeError('return() did not give an object.'); }).catch(report);
        else if (!isObject(out)) throw new TypeError('return() did not give an object.');
      } catch (e) { report(e); }
    }, { once: true });
    const next = iterator.next;
    while (subscriber.active) {
      let step, done, v;
      try {
        step = next.call(iterator);
        if (isAsync) step = await step;
        if (!isObject(step)) throw new TypeError('next() did not give an object.');
        done = !!step.done;
        if (!done) v = step.value;
      } catch (e) { return subscriber.error(e); }
      if (done) return subscriber.complete();
      subscriber.next(v);
    }
  });

  const def = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, configurable: true });
  def(g, 'Observable', Observable);
  def(g, 'Subscriber', Subscriber);
  if (g.EventTarget) {
    const when = function (type, options = undefined) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'when' on 'EventTarget': 1 argument required.");
      const target = this ?? g;
      type = String(type);
      const o = dict(options, 'The options');
      const capture = !!o.capture, passive = o.passive === undefined ? undefined : !!o.passive;
      return new Observable((subscriber) => {
        if (subscriber.signal.aborted) return;
        target.addEventListener(type, (e) => subscriber.next(e), { capture, passive, signal: subscriber.signal });
      });
    };
    Object.defineProperty(g.EventTarget.prototype, 'when', { value: when, writable: true, enumerable: true, configurable: true });
  }
})();
