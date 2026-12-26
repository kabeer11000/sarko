// ImageData (HTML 4.12.5.1.16): the start of web/canvas.js, and of a worker's boot (web/worker.rs).
// ponytail: no argument checks beyond what the constructor needs, srgb only.
class ImageData {
  constructor(a, b, c) {
    if (typeof a === 'number') { this.width = a | 0; this.height = b | 0; this.data = new Uint8ClampedArray(this.width * this.height * 4); }
    else { this.data = a; this.width = b | 0; this.height = c === undefined ? (a.length / 4 / b) | 0 : c | 0; }
    this.colorSpace = 'srgb';
  }
  get [Symbol.toStringTag]() { return 'ImageData'; }
}
