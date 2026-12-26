// A SharedWorker that counts its connections and fetches for each (through whichever document hosts it).
let n = 0;
onconnect = async (e) => { const at = ++n; const r = await fetch('/slow').then((r) => r.text(), String); e.ports[0].postMessage({ n: at, fetched: r }); };
