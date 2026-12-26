importScripts('tests.js');
onmessage = async (e) => postMessage(await __runProbe(e.data));
