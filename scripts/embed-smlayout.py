#!/usr/bin/env python3
"""Embed the SpiderMonkey statics layout into an exe, so it ships as one file.

Usage: python -I scripts/embed-smlayout.py <exe> [<exe> ...]

For each exe: runs `<exe> --write-smlayout` (parses the linker map beside it in the build dir and
writes `<exe>.smlayout`), checks the layout belongs to this exact image (PE timestamp and
SizeOfImage, the key js_sm/statics.rs checks at runtime), and writes it into the EMBEDDED block
after its 16-byte marker. Patching changes neither the file size nor the PE header, so the
image key stays valid. Sign the exe after this step, never before.
"""
import os, struct, subprocess, sys, time

MARK = b"sarkoSMLayoutEmb"
EMBED_WORDS = 256  # js_sm/statics.rs EMBED_WORDS, marker included
MAGIC = 0x7361_726B_6F53_4D33  # js_sm/statics.rs CACHE_MAGIC


def pe_key(img: bytes):
    pe = struct.unpack_from("<I", img, 0x3C)[0]
    if img[pe:pe + 4] != b"PE\0\0":
        sys.exit("not a PE image")
    return struct.unpack_from("<I", img, pe + 8)[0], struct.unpack_from("<I", img, pe + 24 + 56)[0]


def embed(exe: str):
    layout_path = os.path.splitext(exe)[0] + ".smlayout"
    with open(exe, "rb") as f:
        img = bytearray(f.read())
    at = img.find(MARK)
    if at < 0 or img.find(MARK, at + 1) >= 0:
        sys.exit(f"{exe}: embed marker missing or not unique")
    words_at = at + len(MARK)
    head = struct.unpack_from("<3Q", img, words_at)
    if head != (0, 0, 0):
        if head == (MAGIC, *pe_key(img)):
            print(f"{exe}: already embedded")  # cargo did not relink since the last run
            return
        sys.exit(f"{exe}: block holds a foreign layout {head}")
    r = subprocess.run([os.path.abspath(exe), "--write-smlayout"], capture_output=True, text=True, timeout=120)
    if r.returncode != 0:
        sys.exit(f"{exe} --write-smlayout failed ({r.returncode}): {r.stderr[-2000:]}")
    with open(layout_path, "rb") as f:
        layout = f.read()
    w = struct.unpack(f"<{len(layout) // 8}Q", layout)
    stamp, size = pe_key(img)
    if len(w) < 7 or w[0] != MAGIC or (w[1], w[2]) != (stamp, size):
        sys.exit(f"{layout_path}: stale or foreign layout (key {w[1:3]} vs exe {(stamp, size)})")
    if len(w) > EMBED_WORDS - 2:
        sys.exit(f"{layout_path}: {len(w)} words, block holds {EMBED_WORDS - 2}; raise EMBED_WORDS")
    img[words_at:words_at + len(layout)] = layout
    tmp = exe + ".embed-tmp"
    with open(tmp, "wb") as f:
        f.write(img)
    # The exe just ran (--write-smlayout); Windows may hold it a moment longer while the process
    # exits or antivirus scans the image.
    for attempt in range(50):
        try:
            os.replace(tmp, exe)
            break
        except PermissionError:
            if attempt == 49:
                raise
            time.sleep(0.2)
    print(f"{exe}: embedded {len(w)} words")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    for e in sys.argv[1:]:
        embed(e)
