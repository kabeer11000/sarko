// Import the HTML reflected IDL attributes (tasks/bindings.md "Attribute reflection").
//
//   node tools/webidl-gen/import-reflect.mjs
//
// The data source is the HTML Standard's reflection data as transcribed by WPT
// (tests/wpt/html/dom/elements-*.js: per element, IDL attribute -> reflection type with
// keywords, defaults, ranges), plus the global HTMLElement attributes of reflection.js.
// Writes spikes/blitz-arena/webidl/html-reflect.json (committed); gen.mjs turns it into
// src/bindings/generated/reflect.js. Rerun after a WPT import.

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const dir = path.join(repo, 'spikes/blitz-arena/tests/wpt/html/dom');
const out = path.join(repo, 'spikes/blitz-arena/webidl/html-reflect.json');

const elements = {};
const sandbox = {
  mergeElements(src) { for (const k of Object.keys(src)) elements[k] = Object.assign({}, elements[k], src[k]); },
  extraTests: { push() {} },
};
for (const f of fs.readdirSync(dir).filter((f) => /^elements-.*\.js$/.test(f)).sort()) {
  new Function('mergeElements', 'extraTests', fs.readFileSync(path.join(dir, f), 'utf8'))(sandbox.mergeElements, sandbox.extraTests);
}
// reflection.js: on every HTML element (HTMLElement), not per tag.
const global = {
  title: 'string', lang: 'string', dir: { type: 'enum', keywords: ['ltr', 'rtl', 'auto'] }, autofocus: 'boolean',
  hidden: 'boolean', inert: 'boolean', accessKey: 'string', tabIndex: { type: 'long', defaultVal: null },
};
// Normalize: every entry an object; drop what the importer cannot express.
const norm = (d) => (typeof d === 'string' ? { type: d } : d);
const tags = {};
for (const [tag, attrs] of Object.entries(elements).sort()) {
  tags[tag] = {};
  for (const [name, d] of Object.entries(attrs || {}).sort()) tags[tag][name] = norm(d);
}
for (const [k, v] of Object.entries(global)) global[k] = norm(v);
fs.writeFileSync(out, JSON.stringify({ source: 'WPT html/dom elements-*.js + reflection.js', global, tags }, null, 1) + '\n');
console.log('wrote', path.relative(repo, out), Object.keys(tags).length, 'elements');
