// PNG decode/encode (8-bit RGB/RGBA, no interlace) and a perceptual diff with per-region
// scores, for the quality gates' screenshot checks (sarko vs Edge, revive vs before).
//
// Perception: both images are box-downscaled by SCALE (sub-pixel text antialiasing and
// hinting differences between rasterizers vanish, layout and colour differences stay), then
// compared per pixel by YIQ distance (as pixelmatch); a pixel differs above THRESHOLD of the
// maximum distance. A region's score is the share of its pixels that match (100 = identical).
// Pixels outside the overlap of two differently sized images count as different.
//
// CLI: node scripts/gate/pngdiff.mjs a.png b.png [diff.png]

import zlib from 'node:zlib';
import { readFileSync, writeFileSync } from 'node:fs';

export function decodePng(buf) {
  if (buf.readUInt32BE(0) !== 0x89504e47) throw new Error('not a PNG');
  let off = 8, w = 0, h = 0, type = 0, depth = 0, interlace = 0;
  const idat = [];
  while (off < buf.length) {
    const len = buf.readUInt32BE(off), kind = buf.toString('latin1', off + 4, off + 8), data = buf.subarray(off + 8, off + 8 + len);
    if (kind === 'IHDR') { w = data.readUInt32BE(0); h = data.readUInt32BE(4); depth = data[8]; type = data[9]; interlace = data[12]; }
    else if (kind === 'IDAT') idat.push(data);
    else if (kind === 'IEND') break;
    off += 12 + len;
  }
  if (depth !== 8 || interlace || ![2, 6].includes(type)) throw new Error(`unsupported PNG (depth ${depth}, type ${type}, interlace ${interlace})`);
  const bpp = type === 6 ? 4 : 3, stride = w * bpp;
  const raw = zlib.inflateSync(Buffer.concat(idat));
  const out = Buffer.alloc(w * h * 4);
  let prev = Buffer.alloc(stride), cur = Buffer.alloc(stride);
  for (let y = 0; y < h; y++) {
    const f = raw[y * (stride + 1)], line = raw.subarray(y * (stride + 1) + 1, (y + 1) * (stride + 1));
    for (let i = 0; i < stride; i++) {
      const a = i >= bpp ? cur[i - bpp] : 0, b = prev[i], c = i >= bpp ? prev[i - bpp] : 0;
      let v = line[i];
      if (f === 1) v += a;
      else if (f === 2) v += b;
      else if (f === 3) v += (a + b) >> 1;
      else if (f === 4) { const p = a + b - c, pa = Math.abs(p - a), pb = Math.abs(p - b), pc = Math.abs(p - c); v += pa <= pb && pa <= pc ? a : pb <= pc ? b : c; }
      cur[i] = v & 255;
    }
    for (let x = 0; x < w; x++) {
      const o = (y * w + x) * 4;
      out[o] = cur[x * bpp]; out[o + 1] = cur[x * bpp + 1]; out[o + 2] = cur[x * bpp + 2]; out[o + 3] = bpp === 4 ? cur[x * bpp + 3] : 255;
    }
    [prev, cur] = [cur, prev];
  }
  return { w, h, px: out };
}

const crcTable = Array.from({ length: 256 }, (_, n) => { let c = n; for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1; return c >>> 0; });
const crc32 = b => { let c = 0xffffffff; for (const x of b) c = crcTable[(c ^ x) & 255] ^ (c >>> 8); return (c ^ 0xffffffff) >>> 0; };

export function encodePng({ w, h, px }) {
  const raw = Buffer.alloc(h * (w * 4 + 1));
  for (let y = 0; y < h; y++) px.copy(raw, y * (w * 4 + 1) + 1, y * w * 4, (y + 1) * w * 4);
  const chunk = (kind, data) => {
    const b = Buffer.alloc(12 + data.length);
    b.writeUInt32BE(data.length, 0); b.write(kind, 4, 'latin1'); data.copy(b, 8);
    b.writeUInt32BE(crc32(b.subarray(4, 8 + data.length)), 8 + data.length);
    return b;
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0); ihdr.writeUInt32BE(h, 4); ihdr[8] = 8; ihdr[9] = 6;
  return Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk('IHDR', ihdr), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0))]);
}

export const SCALE = 2;
export const THRESHOLD = 0.1;
// 3 x 4 regions: header band, two content bands, bottom; left / centre-left / centre-right / right.
export const GRID = [4, 3];

// Box downscale by s, alpha composited over white.
function down({ w, h, px }, s) {
  const W = Math.floor(w / s), H = Math.floor(h / s), out = new Float32Array(W * H * 3);
  for (let y = 0; y < H; y++) for (let x = 0; x < W; x++) {
    let r = 0, g = 0, b = 0;
    for (let dy = 0; dy < s; dy++) for (let dx = 0; dx < s; dx++) {
      const o = ((y * s + dy) * w + x * s + dx) * 4, a = px[o + 3] / 255;
      r += px[o] * a + 255 * (1 - a); g += px[o + 1] * a + 255 * (1 - a); b += px[o + 2] * a + 255 * (1 - a);
    }
    const o = (y * W + x) * 3, n = s * s;
    out[o] = r / n; out[o + 1] = g / n; out[o + 2] = b / n;
  }
  return { w: W, h: H, px: out };
}

// pixelmatch's YIQ colour distance (Kotsarenko & Ramos), max 35215.
function yiq(r1, g1, b1, r2, g2, b2) {
  const y = (r, g, b) => r * 0.29889531 + g * 0.58662247 + b * 0.11448223;
  const i = (r, g, b) => r * 0.59597799 - g * 0.2741761 - b * 0.32180189;
  const q = (r, g, b) => r * 0.21147017 - g * 0.52261711 + b * 0.31114694;
  const dy = y(r1, g1, b1) - y(r2, g2, b2), di = i(r1, g1, b1) - i(r2, g2, b2), dq = q(r1, g1, b1) - q(r2, g2, b2);
  return 0.5053 * dy * dy + 0.299 * di * di + 0.1957 * dq * dq;
}

// { score, regions: [[...cols] per row], identical (bytes equal outside the mask), size: [w, h],
// diff (image) }
// `mask`: [x, y, w, h] rectangles in device pixels left out of the score (video, canvas and
// iframes: what they show depends on decode and timing, not on layout or paint).
export function diff(a, b, { scale = SCALE, threshold = THRESHOLD, grid = GRID, mask = [] } = {}) {
  const identical = a.w === b.w && a.h === b.h && (a.px.equals(b.px) || equalOutside(a, b, mask));
  const A = down(a, scale), B = down(b, scale);
  const W = Math.max(A.w, B.w), H = Math.max(A.h, B.h), [gc, gr] = grid;
  const bad = new Uint32Array(gc * gr), all = new Uint32Array(gc * gr);
  const vis = Buffer.alloc(W * H * 4);
  const max = 35215 * threshold * threshold;
  for (let y = 0; y < H; y++) for (let x = 0; x < W; x++) {
    const cell = Math.min(gr - 1, Math.floor(y * gr / H)) * gc + Math.min(gc - 1, Math.floor(x * gc / W));
    const o = (y * W + x) * 4;
    if (mask.some(([mx, my, mw, mh]) => x * scale >= mx && x * scale < mx + mw && y * scale >= my && y * scale < my + mh)) {
      vis[o] = 90; vis[o + 1] = 90; vis[o + 2] = 200; vis[o + 3] = 255;
      continue;
    }
    all[cell]++;
    let differs = true, grey = 255;
    if (x < A.w && y < A.h && x < B.w && y < B.h) {
      const oa = (y * A.w + x) * 3, ob = (y * B.w + x) * 3;
      differs = yiq(A.px[oa], A.px[oa + 1], A.px[oa + 2], B.px[ob], B.px[ob + 1], B.px[ob + 2]) > max;
      grey = 160 + (A.px[oa] + A.px[oa + 1] + A.px[oa + 2]) / 3 * 95 / 255;
    }
    if (differs) bad[cell]++;
    vis[o] = differs ? 230 : grey; vis[o + 1] = differs ? 30 : grey; vis[o + 2] = differs ? 30 : grey; vis[o + 3] = 255;
  }
  const regions = [];
  for (let r = 0; r < gr; r++) regions.push(Array.from({ length: gc }, (_, c) => round1(100 * (1 - bad[r * gc + c] / Math.max(1, all[r * gc + c])))));
  const score = round1(100 * (1 - bad.reduce((s, v) => s + v, 0) / Math.max(1, W * H)));
  return { score, worst: Math.min(...regions.flat()), regions, identical, size: [a.w, a.h, b.w, b.h], diff: { w: W, h: H, px: vis } };
}

// Exact comparison of the pixels no mask rectangle covers.
function equalOutside(a, b, mask) {
  if (!mask.length || a.px.length !== b.px.length) return false;
  const n = a.px.length / (a.w * a.h);
  for (let y = 0; y < a.h; y++) for (let x = 0; x < a.w; x++) {
    const o = (y * a.w + x) * n;
    if (a.px.compare(b.px, o, o + n, o, o + n) === 0) continue;
    if (!mask.some(([mx, my, mw, mh]) => x >= mx && x < mx + mw && y >= my && y < my + mh)) return false;
  }
  return true;
}

const round1 = x => Math.round(x * 10) / 10;

export const diffFiles = (pa, pb) => diff(decodePng(readFileSync(pa)), decodePng(readFileSync(pb)));

if (process.argv[1]?.replaceAll('\\', '/').endsWith('scripts/gate/pngdiff.mjs')) {
  const [a, b, out] = process.argv.slice(2);
  if (!b) { console.error('usage: node scripts/gate/pngdiff.mjs a.png b.png [diff.png]'); process.exit(2); }
  const d = diffFiles(a, b);
  if (out) writeFileSync(out, encodePng(d.diff));
  console.log(JSON.stringify({ score: d.score, worst: d.worst, identical: d.identical, size: d.size, regions: d.regions }));
}
