import mmap, time, struct, sys, random
f = open(sys.argv[1], 'rb'); n = int(sys.argv[2])
size = (len(f.read()) // 4096) * 4096; f.seek(0)
pages = random.Random(1).sample(range(size // 4096), n)
for trial in range(3):
    m = mmap.mmap(f.fileno(), size, access=mmap.ACCESS_COPY)
    t = time.perf_counter()
    for p in sorted(pages):
        o = p * 4096 + 64
        m[o:o+8] = struct.pack('<Q', struct.unpack_from('<Q', m, o)[0] + 1)
    print('%d COW page patches: %.2f ms' % (n, (time.perf_counter() - t) * 1e3))
    m.close()
