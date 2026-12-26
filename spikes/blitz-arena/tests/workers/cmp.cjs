// cmp.cjs <old.json> <new.json>: subtests that passed before and do not now, and per-directory totals that changed
const L=f=>{const m=new Map();for(const r of require(require('path').resolve(f)).results){const s=r.subtests||[];m.set(r.test,{st:r.status,s:new Map(s.length?s.map(x=>[x.name,x.status]):[['(file)',r.status]])})}return m};
const a=L(process.argv[2]),b=L(process.argv[3]);const d={};let lost=[],T=[0,0];
for(const [t,o] of a){const n=b.get(t);const dir=t.split('?')[0].split('/').slice(1,-1).join('/');const e=d[dir]||(d[dir]=[0,0]);const P=x=>[...x.s.values()].filter(v=>v==='PASS').length;e[0]+=P(o);if(n)e[1]+=P(n);
for(const [k,v] of o.s)if(v==='PASS'&&(!n||n.s.get(k)!=='PASS'))lost.push(t+' :: '+k+' => '+(n?(n.s.get(k)||'absent')+' ('+n.st+')':'no result'))}
for(const k in d){T[0]+=d[k][0];T[1]+=d[k][1];if(d[k][0]!==d[k][1])console.log(k,d[k].join(' -> '))}console.log('TOTAL',T.join(' -> '));console.log('LOST',lost.length);lost.forEach(x=>console.log('  '+x.slice(0,230)));
