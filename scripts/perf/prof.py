"""Symbolize src/prof.rs samples with the exe's linker map and print self / inclusive tops.

python -I scripts/perf/prof.py <exe.map> <samples.txt> [top N] [--focus substring]

--focus keeps only samples whose stack contains a frame matching the substring and prints
the callees of that frame (inclusive), so one call can be broken down.
"""
import bisect
import re
import sys
from collections import Counter

IDENT = re.compile(r'(\d+)')


def demangle(sym):
    """Readable path from a Rust v0 (_R...) or legacy (_ZN...) symbol: its identifiers joined
    with ::. Not a full demangler; generic arguments and hashes are dropped."""
    if sym.startswith('_R') or sym.startswith('_ZN'):
        # Crate disambiguators (Cs<base62>_) are not identifiers.
        out, i, s = [], 2, re.sub(r'Cs[0-9A-Za-z]+_(?=\d)', '', sym)
        while i < len(s):
            m = IDENT.match(s, i)
            if not m:
                i += 1
                continue
            n = int(m.group(1))
            j = m.end()
            if j < len(s) and s[j] == '_':
                j += 1
            word = s[j:j + n]
            if n > 0 and len(word) == n and re.fullmatch(r'[A-Za-z_][A-Za-z0-9_]*', word) and not re.fullmatch(r'h[0-9a-f]{16}', word):
                out.append(word)
                i = j + n
            else:
                i = m.end()
        # Generic instantiations (_RI) put the function path first, then the type arguments.
        keep = out[:4] if sym.startswith('_RI') else out[-4:]
        return '::'.join(keep) or sym
    return sym


def load_map(path):
    addrs, names = [], []
    for line in open(path, encoding='utf-8', errors='replace'):
        p = line.split()
        if len(p) >= 4 and ':' in p[0] and re.fullmatch(r'[0-9a-fA-F]{16}', p[2]) and p[0].startswith('0001:'):
            addrs.append(int(p[2], 16))
            names.append(p[1])
    order = sorted(range(len(addrs)), key=addrs.__getitem__)
    return [addrs[i] for i in order], [names[i] for i in order]


def main():
    args = sys.argv[1:]
    focus = None
    if '--focus' in args:
        k = args.index('--focus')
        focus = args[k + 1]
        del args[k:k + 2]
    addrs, names = load_map(args[0])
    top = int(args[2]) if len(args) > 2 else 30
    cache = {}

    def sym(a):
        if a not in cache:
            i = bisect.bisect_right(addrs, a) - 1
            cache[a] = demangle(names[i]) if i >= 0 and a - addrs[i] < 1 << 20 else f'?{a:x}'
        return cache[a]

    selfc, incl, n = Counter(), Counter(), 0
    base = 0x140000000
    for line in open(args[1]):
        if line.startswith('base '):
            base = int(line.split()[1], 16)
            continue
        # Exe addresses back to the map's preferred base; DLL and JIT addresses stay as they are.
        st = [sym(a - base + 0x140000000 if base <= a < base + (1 << 30) else a) for a in (int(x, 16) for x in line.split())]
        if not st:
            continue
        if focus:
            k = next((i for i, f in enumerate(st) if focus in f), None)
            if k is None:
                continue
            st = st[:k + 1]
        n += 1
        selfc[st[0]] += 1
        for f in set(st):
            incl[f] += 1
    print(f'{n} samples (~1 ms each)' + (f' with {focus} on the stack' if focus else ''))
    for title, c in (('self', selfc), ('inclusive', incl)):
        print(f'\n{title}:')
        for f, k in c.most_common(top):
            print(f'{k * 100 / max(n, 1):6.1f}%  {f}')


main()
