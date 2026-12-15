# Manifest lines for the WebGPU CTS subset (scripts/wpt/webgpu-cts.sh): one URL per CTS test
# (its cases are subtests) into tests/wpt/sarko-manifest-extra.txt and MANIFEST.txt.
# Run from spikes/blitz-arena/tests/wpt: python -I <this file>
import re, os, sys
root = 'sarko-webgpu/webgpu'
specs = []
for dp, dn, fn in os.walk(root):
    for f in fn:
        if f.endswith('.spec.js'):
            specs.append(os.path.join(dp, f).replace(chr(92), '/'))
specs.sort()
lines = []
for p in specs:
    rel = p[len(root) + 1:-len('.spec.js')].replace('/', ',')
    src = open(p, encoding='utf-8').read()
    for n in re.findall(r"^g\.test\(['\"]([^'\"]+)['\"]", src, re.M):
        lines.append(f"sarko-webgpu/cts.https.html?q=webgpu:{rel}:{n}:*\tlong")
def rewrite(fn, comment):
    raw = open(fn, encoding='utf-8', newline='').read()
    nl = '\r\n' if '\r\n' in raw else '\n'
    old = raw.splitlines()
    out = [l for l in old if 'sarko-webgpu/' not in l and not l.startswith('# WebGPU CTS subset')]
    if comment:
        out.append('# WebGPU CTS subset (scripts/wpt/webgpu-cts.sh): one URL per CTS test, its cases are subtests.')
    out += lines
    open(fn, 'w', encoding='utf-8', newline='').write(nl.join(out) + nl)
rewrite('sarko-manifest-extra.txt', True)
rewrite('MANIFEST.txt', False)
print(len(lines))
