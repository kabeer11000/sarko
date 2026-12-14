"""Measure 1px-line crispness in a screenshot of tests/crisp.html (scripts/win-shot.ps1).
    python scripts/crisp-check.py shot.png <scale> [content_top_css]
Every line of the fixture is 1 CSS px, so at any scale it must be solid ink rows/columns with
no grey neighbours. Prints the grey/ink counts along a cut through the horizontal lines,
the vertical lines and the boxes; exit 1 when any line is soft."""
import sys
from PIL import Image

img = Image.open(sys.argv[1]).convert("L")
s = float(sys.argv[2])
top = round(float(sys.argv[3]) * s) if len(sys.argv) > 3 else round(94 * s)
px = img.load()


def classify(vals):
    ink = sum(v < 60 for v in vals)
    grey = sum(60 <= v <= 230 for v in vals)
    return ink, grey


def cut(name, vals, lines):
    ink, grey = classify(vals)
    # A 1px line covers 1.25 device px at 125%: like Chrome, its edges snap to whole device
    # pixels, so it is 1 or 2 px of ink depending on position, never grey.
    soft = grey > 0 or ink < lines
    print(f"{name}: ink {ink} grey {grey} (want grey 0, ink >= {lines}) values {vals}")
    return soft


bad = False
# Horizontal lines: column at x = 150 CSS, rows 0..32 CSS of the content.
bad |= cut("h-lines", [px[round(150 * s), top + y] for y in range(round(32 * s))], 8)
# Vertical lines: row at y = 30 CSS, columns 320..352 CSS.
bad |= cut("v-lines", [px[round(320 * s) + x, top + round(30 * s)] for x in range(round(32 * s))], 8)
# Boxes at top 41/42/43 CSS: their top edges in columns through each box (x = 20, 70, 120 CSS).
for i, x in enumerate((20, 70, 120)):
    bad |= cut(f"box{i} top edge", [px[round(x * s), top + y] for y in range(round(38 * s), round(48 * s))], 1)
sys.exit(1 if bad else 0)
