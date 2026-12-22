// Minimal Chrome DevTools Protocol client (flat sessions) shared by the gate driver for both
// browsers: sarko (src/devtools) and Edge. Node 22+ (global WebSocket).

export async function connect(port, { timeoutMs = 15000 } = {}) {
  const v = await (await fetch(`http://127.0.0.1:${port}/json/version`)).json();
  const ws = new WebSocket(v.webSocketDebuggerUrl);
  await new Promise((ok, bad) => {
    ws.addEventListener('open', ok, { once: true });
    ws.addEventListener('error', () => bad(new Error('CDP websocket failed')), { once: true });
  });
  let nextId = 1;
  const pending = new Map();
  const listeners = [];
  let closed = false;
  ws.addEventListener('message', e => {
    const m = JSON.parse(e.data);
    if (m.id !== undefined && pending.has(m.id)) {
      const { ok, bad, timer } = pending.get(m.id);
      pending.delete(m.id);
      clearTimeout(timer);
      m.error ? bad(new Error(`${m.error.message}`)) : ok(m.result);
    } else if (m.method) {
      for (const l of [...listeners]) if (l.method === m.method && (l.session === undefined || l.session === m.sessionId)) l.fn(m.params, m.sessionId);
    }
  });
  ws.addEventListener('close', () => {
    closed = true;
    for (const { bad, timer } of pending.values()) { clearTimeout(timer); bad(new Error('CDP connection closed')); }
    pending.clear();
  });
  const c = {
    version: v,
    get closed() { return closed; },
    // A command; rejects after `ms` (a hang: the gate counts it).
    send(method, params = {}, sessionId, ms = timeoutMs) {
      if (closed) return Promise.reject(new Error('CDP connection closed'));
      return new Promise((ok, bad) => {
        const id = nextId++;
        const timer = setTimeout(() => { pending.delete(id); bad(new Error(`CDP timeout: ${method} (${ms} ms)`)); }, ms);
        pending.set(id, { ok, bad, timer });
        ws.send(JSON.stringify({ id, method, params, sessionId }));
      });
    },
    on(method, fn, session) {
      const l = { method, fn, session };
      listeners.push(l);
      return () => { const i = listeners.indexOf(l); if (i >= 0) listeners.splice(i, 1); };
    },
    once(method, session, ms = 30000) {
      return new Promise(done => {
        let off;
        const timer = setTimeout(() => { off(); done(null); }, ms);
        off = c.on(method, p => { clearTimeout(timer); off(); done(p ?? {}); }, session);
      });
    },
    close() { try { ws.close(); } catch {} },
  };
  return c;
}

// Evaluate an expression in a session's page (awaits promises, returns by value).
export async function evaluate(c, s, expression, ms) {
  const r = await c.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, s, ms);
  if (r.exceptionDetails) throw new Error(`evaluate: ${r.exceptionDetails.text || JSON.stringify(r.exceptionDetails).slice(0, 200)}`);
  return r.result?.value;
}

export const sleep = ms => new Promise(r => setTimeout(r, ms));
