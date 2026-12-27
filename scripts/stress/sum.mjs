// One line per run + failures: node sum.mjs [name filter]
import { readdirSync, readFileSync, existsSync } from 'node:fs';
const d = new URL('../../.verify/stress/', import.meta.url);
for (const r of readdirSync(d).filter(r => r.includes(process.argv[2] ?? '')).sort()) {
  const f = new URL(r + '/result.json', d); if (!existsSync(f)) { console.log(r, '(no result)'); continue; }
  const x = JSON.parse(readFileSync(f));
  console.log(r, `${x.seconds}s crashed=${x.crashed} exit=${x.exit} close=${x.closeMs} dump=${x.dump} sw=${x.switches} wake=${x.count.wake ?? 0} hib=${x.count.hibernate ?? 0}(err ${x.count['hibernate:err'] ?? 0}) show=${JSON.stringify(x.showMs)} ${JSON.stringify(x.kinds)} ${x.error ?? ''} ${x.dialog?.slice(0, 200) ?? ''}`);
  for (const f of x.fails.slice(0, 5)) console.log('   ', JSON.stringify(f).slice(0, 420));
}
