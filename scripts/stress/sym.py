"""Symbolize 'CRASH fault' log lines with the linker map: python sym.py <map> <log>"""
import bisect, re, sys
syms = []; base = None
for l in open(sys.argv[1], errors="replace"):
    if base is None:
        m = re.search(r"Preferred load address is ([0-9a-f]+)", l)
        if m: base = int(m[1], 16)
        continue
    m = re.match(r"\s*[0-9a-f]{4}:[0-9a-f]{8}\s+(\S+)\s+([0-9a-f]{16})\s", l)
    if m: syms.append((int(m[2], 16) - base, m[1]))
syms.sort(); keys = [s[0] for s in syms]
def sym(a, image):
    r = a - image
    if not 0 <= r < 0x10000000: return hex(a)
    i = bisect.bisect_right(keys, r) - 1
    return f"{syms[i][1][:150]}+{r - keys[i]:#x}"
for l in open(sys.argv[2], errors="replace"):
    if "CRASH fault" in l:
        image = int(re.search(r"image (0x[0-9a-f]+)", l)[1], 16)
        print(l[:130])
        for a in re.findall(r"0x[0-9a-f]+", l.split("stack", 1)[1]): print("   ", sym(int(a, 16), image))
