import struct, sys, numpy as np
snap = sys.argv[1]; base, size = 0x140000000, 93_300_000
GRAN, PAGE = 65536, 4096
f = open(snap,'rb').read(); foot=len(f)-16; toff=struct.unpack_from('<Q',f,foot)[0]
t = struct.unpack_from('<%dI'%((foot-toff)//4),f,toff); n=t[0]; runs=[t[1+3*i:4+3*i] for i in range(n)]
m = t[1+3*n]; pages=[t[2+3*n+3*i:5+3*n+3*i] for i in range(m)]
def fileoff(a):
    for ac,nc,fc in runs:
        if ac*GRAN <= a < (ac+nc)*GRAN: return fc*GRAN + a - ac*GRAN
states = {}
for off,ln,st in pages: states[st] = states.get(st,0) + ln
print('page states (pages):', {hex(k): v for k,v in states.items()})
exe = [(off*PAGE, ln*PAGE) for off,ln,st in pages if st in (0x10,0x20,0x40,0x80)]
tot=al=un=0
for off,ln in exe:
    fo = fileoff(off)
    if fo is None: continue
    b = np.frombuffer(f[fo:fo+ln+7], dtype=np.uint8)
    tot += ln
    for k in range(8):
        w = np.frombuffer(b[k:k+((len(b)-k)//8)*8].tobytes(), dtype='<u8')
        c = int(((w >= base) & (w < base+size)).sum())
        if k == 0: al += c
        else: un += c
print('exec bytes %d KB, image imm64 aligned %d unaligned %d' % (tot//1024, al, un))
