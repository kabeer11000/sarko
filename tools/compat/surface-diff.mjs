// Diff two surface.js outputs (JSON files written by probe.mjs runs):
//   node tools/compat/surface-diff.mjs <edge.json> <sarko.json>
// Prints, per object, the names Edge has and sarko lacks (and the reverse, marked +).
import { readFileSync } from 'node:fs';
const [a, b] = process.argv.slice(2).map((f) => JSON.parse(readFileSync(f, 'utf8')));
for (const k of Object.keys(a)) {
  const A = new Set(a[k]), B = new Set(b[k] || []);
  const miss = [...A].filter((x) => !B.has(x) && !/^(webkit|on)/.test(x));
  const extra = [...B].filter((x) => !A.has(x) && !x.startsWith('__'));
  if (miss.length || extra.length) console.log(`${k}: missing ${miss.length}: ${miss.join(' ')}${extra.length ? `\n  + ${extra.join(' ')}` : ''}`);
}
