(async () => {
  const names = (await indexedDB.databases()).map((d) => d.name).join();
  const ws = new WebSocket('ws://localhost:8123/echo?from=xo-worker');
  await new Promise((r) => { ws.onopen = ws.onerror = r; });
  const h = await (await fetch('/headers')).text();
  let xo; try { new URL('x'); } catch (e) { xo = e.name; }
  postMessage({ databases: names || '(none: ok)', ws: ws.readyState, fetchHeaders: h });
})();
