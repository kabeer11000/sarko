import sys, bisect, re
m = sys.argv[1]; addrs = [int(a, 16) for a in sys.argv[2:]]
syms = []
for line in open(m, errors='replace'):
    p = line.split()
    if len(p) >= 3 and re.fullmatch(r'[0-9a-f]{4}:[0-9a-f]{8}', p[0]) and re.fullmatch(r'[0-9a-f]{16}', p[2]):
        syms.append((int(p[2], 16), p[1]))
syms.sort(); keys = [s[0] for s in syms]
for a in addrs:
    i = bisect.bisect_right(keys, a) - 1
    print(hex(a), '+%#x' % (a - syms[i][0]), syms[i][1][:160])
