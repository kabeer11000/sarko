"""Test images for tests/render-quality.html (written next to it, committed):
  zone.jpg   800x600 zone plate + fine lines: aliases visibly when downscaled without mipmaps
  small.png  64x48 photo-like gradient with edges: shows upscale filtering
    python -I scripts/render-quality/make-images.py spikes/blitz-arena/tests/render-quality"""
import sys, math, os
import numpy as np
from PIL import Image, ImageDraw

out = sys.argv[1]
os.makedirs(out, exist_ok=True)

w, h = 800, 600
y, x = np.mgrid[0:h, 0:w].astype(np.float64)
r2 = (x - w / 2) ** 2 + (y - h / 2) ** 2
zone = 0.5 + 0.5 * np.cos(math.pi * r2 / 1400.0)
img = np.stack([zone * 255, zone * 200 + 30, 255 - zone * 180], -1).clip(0, 255).astype(np.uint8)
im = Image.fromarray(img)
d = ImageDraw.Draw(im)
for i in range(0, 120, 3):  # 1px lines, 3px pitch: moire when sampled at 4x down
    d.line([(20 + i, 20), (20 + i, 140)], fill=(0, 0, 0))
d.rectangle([600, 450, 780, 580], outline=(200, 0, 0), width=6)
im.save(os.path.join(out, "zone.jpg"), quality=92)

w, h = 64, 48
y, x = np.mgrid[0:h, 0:w].astype(np.float64)
r = (x / w * 255)
g = (y / h * 255)
b = np.where((x - 32) ** 2 + (y - 24) ** 2 < 15 ** 2, 230, 40)
Image.fromarray(np.stack([r, g, b], -1).astype(np.uint8)).save(os.path.join(out, "small.png"))
