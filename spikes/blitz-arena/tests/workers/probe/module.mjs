import { value, metaUrl } from './dep.mjs';
import './tests.js';
onmessage = async (e) => { const r = await __runProbe(e.data); r.static_import = value === 42 ? 'ok' : 'FAIL'; r.meta = metaUrl; r.importScripts = (() => { try { importScripts('echo.js'); return 'FAIL did not throw'; } catch (x) { return x instanceof TypeError ? 'ok' : 'FAIL ' + x; } })(); postMessage(r); };
