import struct, sys, collections, bisect, re
snap, exe, mp = sys.argv[1:4]
excl = set(int(a,16) for a in sys.argv[4:])
GRAN, PAGE = 65536, 4096
pe = open(exe,'rb').read(); o = struct.unpack_from('<I',pe,0x3c)[0]; opt=o+24
base = struct.unpack_from('<Q',pe,opt+24)[0]; size=struct.unpack_from('<I',pe,opt+56)[0]
syms=[]
for line in open(mp, errors='replace'):
    p=line.split()
    if len(p)>=3 and re.fullmatch(r'[0-9a-f]{4}:[0-9a-f]{8}',p[0]) and re.fullmatch(r'[0-9a-f]{16}',p[2]):
        syms.append((int(p[2],16),p[1]))
syms.sort(); keys=[s[0] for s in syms]
def name(v):
    i=bisect.bisect_right(keys,v)-1; return syms[i][1]
f=open(snap,'rb').read(); foot=len(f)-16; toff=struct.unpack_from('<Q',f,foot)[0]
t=struct.unpack_from('<%dI'%((foot-toff)//4),f,toff); n=t[0]; runs=[t[1+3*i:4+3*i] for i in range(n)]
pages=set(); cnt=collections.Counter(); hits=0
for (ac,nc,fc) in runs:
    blob=f[fc*GRAN:(fc+nc)*GRAN]; words=struct.unpack('<%dQ'%(len(blob)//8),blob)
    for i,v in enumerate(words):
        if base<=v<base+size and v not in excl:
            hits+=1; pages.add((ac*GRAN+i*8)//PAGE); cnt[v]+=1
kinds=collections.Counter()
for v,c in cnt.items():
    s=name(v)
    k='cxx-vtable' if s.startswith('??_7') else 'rust-anon(vtable/str)' if s.startswith('anon.') else 'JSClass/js data' if ('Class' in s and '@js' in s) else 'other-cxx' if s.startswith('?') else 'rust-sym' if s.startswith('_R') else 'other'
    kinds[k]+=c
print('excluding sentinels: words %d, pages %d'%(hits,len(pages)))
print(dict(kinds))
print([(name(v)[:70],c) for v,c in cnt.most_common(25)])
