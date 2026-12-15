"""Compare sarko's window shot with Edge's for tests/render-quality.html (shoot.ps1).
    python -I scripts/render-quality/compare.py <sarko.png> <edge.png> <scale*zoom> [out_prefix]
The page content starts below sarko's chrome (first all-light row at the right edge). For each
fixture region (CSS px boxes below) prints the mean absolute difference (0-255) and the share
of pixels off by more than 48 against Edge; with out_prefix writes side-by-side crops x3."""
import sys
import numpy as np
from PIL import Image

REGIONS = {  # CSS px: x0, y0, x1, y1 (tests/render-quality.html)
    "box": (5, 5, 127, 77),
    "round": (135, 5, 257, 77),
    "pill": (265, 5, 387, 77),
    "thin-round": (395, 5, 517, 77),
    "shadow": (522, 2, 650, 85),
    "clip-img": (655, 5, 785, 105),
    "text": (8, 90, 390, 200),
    "img-down4": (400, 90, 600, 240),
    "img-down6": (610, 90, 743, 190),
    "img-up": (610, 200, 802, 344),
    "canvas-1x": (10, 250, 210, 350),
    "canvas-dpr": (220, 250, 420, 350),
}

s_img, e_img, k = Image.open(sys.argv[1]).convert("RGB"), Image.open(sys.argv[2]).convert("RGB"), float(sys.argv[3])
out = sys.argv[4] if len(sys.argv) > 4 else None
s, e = np.asarray(s_img).astype(np.int16), np.asarray(e_img).astype(np.int16)
x = s.shape[1] - 4
top = next(y for y in range(40, 400) if (s[y : y + 3, x] > 235).all())
total = []
for name, (x0, y0, x1, y1) in REGIONS.items():
    b = [round(v * k) for v in (x0, y0, x1, y1)]
    a = s[top + b[1] : top + b[3], b[0] : b[2]]
    c = e[b[1] : b[3], b[0] : b[2]]
    h, w = min(a.shape[0], c.shape[0]), min(a.shape[1], c.shape[1])
    d = np.abs(a[:h, :w] - c[:h, :w]).max(-1)
    total.append(d.mean())
    print(f"{name:12s} mean {d.mean():6.2f}  >48: {100 * (d > 48).mean():5.2f}%")
    if out:
        A = Image.fromarray(a[:h, :w].astype(np.uint8)).resize((w * 3, h * 3), Image.NEAREST)
        C = Image.fromarray(c[:h, :w].astype(np.uint8)).resize((w * 3, h * 3), Image.NEAREST)
        o = Image.new("RGB", (w * 6 + 6, h * 3), "white")
        o.paste(A, (0, 0))
        o.paste(C, (w * 3 + 6, 0))
        o.save(f"{out}-{name}.png")
print(f"{'all':12s} mean {np.mean(total):6.2f} (content top {top})")
