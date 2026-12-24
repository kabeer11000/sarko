# Census of pointers into the exe image inside a sarko snapshot (v5 layout).
import struct, sys, collections
snap, exe = sys.argv[1], sys.argv[2]
GRAN, PAGE = 65536, 4096
pe = open(exe, 'rb').read()
o = struct.unpack_from('<I', pe, 0x3c)[0]
nsec = struct.unpack_from('<H', pe, o + 6)[0]
optsz = struct.unpack_from('<H', pe, o + 20)[0]
opt = o + 24
base = struct.unpack_from('<Q', pe, opt + 24)[0]
size = struct.unpack_from('<I', pe, opt + 56)[0]
secs = []
for i in range(nsec):
    s = opt + optsz + 40 * i
    name = pe[s:s+8].rstrip(b'\0').decode()
    vsz, va = struct.unpack_from('<II', pe, s + 8)
    secs.append((base + va, base + va + vsz, name))
def sec(v):
    for a, b, n in secs:
        if a <= v < b: return n
    return '?'
f = open(snap, 'rb').read()
code_addr = struct.unpack_from('<Q', f, 32)[0]
foot = len(f) - 16
toff = struct.unpack_from('<Q', f, foot)[0]
t = struct.unpack_from('<%dI' % ((foot - toff) // 4), f, toff)
n = t[0]; runs = [t[1+3*i:4+3*i] for i in range(n)]
total = sum(r[1] for r in runs) * GRAN
hits = 0; pages = set(); bysec = collections.Counter(); targets = collections.Counter()
for (ac, nc, fc) in runs:
    blob = f[fc*GRAN:(fc+nc)*GRAN]
    words = struct.unpack('<%dQ' % (len(blob)//8), blob)
    for i, v in enumerate(words):
        if base <= v < base + size:
            hits += 1
            off = ac*GRAN + i*8
            pages.add(off // PAGE)
            bysec[sec(v)] += 1
            targets[v] += 1
print('image %#x size %.1f MB, code_addr %#x' % (base, size/1e6, code_addr))
print('stored %.1f MB = %d pages; image words %d; pages with any %d (%.1f%%)' % (total/1e6, total//PAGE, hits, len(pages), 100*len(pages)/(total//PAGE)))
print('by section', dict(bysec))
print('distinct targets', len(targets), 'top', [(hex(a), c, sec(a)) for a, c in targets.most_common(8)])
