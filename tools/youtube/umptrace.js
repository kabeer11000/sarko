// Diagnostic preload: logs the UMP parts of every googlevideo SABR response; window.__ump keeps
// "request#:bytes:part58 payload" (58 = STREAM_PROTECTION_STATUS: 0801 ok, 0802 pending, 0803 required).
(() => {
  const rv = (b, i) => { const x = b[i]; if (x < 128) return [x, 1]; if (x < 192) return [(x & 0x3f) + 64 * b[i + 1], 2]; if (x < 224) return [(x & 0x1f) + 32 * (b[i + 1] + 256 * b[i + 2]), 3]; if (x < 240) return [(x & 0x0f) + 16 * (b[i + 1] + 256 * (b[i + 2] + 256 * b[i + 3])), 4]; return [(b[i + 1] | b[i + 2] << 8 | b[i + 3] << 16) + b[i + 4] * 16777216, 5]; };
  const hex = (u) => Array.from(u.slice(0, 24), (x) => x.toString(16).padStart(2, '0')).join('');
  const of = window.fetch; let n = 0;
  window.fetch = function (input) {
    const url = typeof input === 'string' ? input : input && input.url;
    const p = of.apply(this, arguments);
    if (url && /googlevideo\.com\/videoplayback/.test(url)) {
      const k = ++n;
      p.then((r) => r.clone().arrayBuffer()).then((ab) => {
        const b = new Uint8Array(ab); const extra = []; let i = 0;
        while (i < b.length) { const [ty, a] = rv(b, i); i += a; if (i >= b.length) break; const [sz, c] = rv(b, i); i += c; if (ty === 58 || ty === 44 || ty === 43 || ty === 46) extra.push(ty + ':' + hex(b.subarray(i, i + sz))); i += sz; }
        (window.__ump = window.__ump || []).push(k + ':' + b.length + ':' + extra.join(' '));
      }).catch(() => {});
    }
    return p;
  };
})();
