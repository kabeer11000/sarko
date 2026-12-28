// The SVG DOM (https://svgwg.org/svg2-draft/types.html, filter-effects-1, css-masking-1): the
// SVGAnimated* reflections chart libraries read, their value and list types, getBBox/getCTM
// (native, vendor/blitz-dom/src/node/svg_hit.rs) and the create* methods of <svg>.
// Every value object is a view of the content attribute; nothing animates, so animVal is the
// read-only twin of baseVal. Runs after platform.js (the element interfaces).
(function () {
  const { N, OP } = globalThis.__sarko_webstd;
  const g = globalThis;
  const def = (o, k, d) => Object.defineProperty(o, k, Object.assign({ configurable: true, enumerable: true }, d));
  const expose = (name, C) => {
    def(g, name, { value: C, writable: true, enumerable: false });
    def(C.prototype, Symbol.toStringTag, { value: name, enumerable: false });
    return C;
  };
  const fail = (msg, name) => { throw new DOMException(msg, name); };
  const key = Symbol('SVG');
  const check = (k) => { if (k !== key) throw new TypeError('Illegal constructor'); };
  const NUM = '[+-]?(?:\\d*\\.)?\\d+(?:[eE][+-]?\\d+)?';
  const isNum = new RegExp(`^${NUM}$`);
  const parseNum = (s) => (isNum.test(s) && Number.isFinite(Math.fround(+s)) ? +s : null);
  const finite = (v) => {
    const n = Math.fround(Number(v));
    if (!Number.isFinite(n)) throw new TypeError('The provided float value is non-finite.');
    return n;
  };
  const split = (s) => s.trim().split(/[\s,]+/).filter(Boolean);
  const fmt = (n) => String(+Math.fround(n).toPrecision(7));
  const constants = (C, names) => names.forEach((n, i) => { for (const o of [C, C.prototype]) def(o, n, { value: i, configurable: false }); });
  const frozen = () => fail('The object is read-only.', 'NoModificationAllowedError');

  // ------------------------------------------------------------------ values
  // A backing is the string behind a value: an attribute, one list item, or a detached value.
  const detached = (s) => ({ get: () => s, set: (v) => { s = v; }, el: null });
  const readOnly = (b) => ({ get: b.get, set: frozen, el: b.el, ro: true, axis: b.axis, initial: b.initial, positive: b.positive });
  const NON_NEGATIVE = /^(width|height|r|rx|ry|fr|markerWidth|markerHeight|textLength)$/;
  const attr = (el, name, initial, axis) => ({
    el, axis, positive: NON_NEGATIVE.test(name),
    get: () => el.getAttribute(name),
    set: (v) => el.setAttribute(name, v),
    initial,
  });

  const UNITS = ['', '', '%', 'em', 'ex', 'px', 'cm', 'mm', 'in', 'pt', 'pc'];
  const ABSOLUTE = { '': 1, px: 1, cm: 96 / 2.54, mm: 96 / 25.4, q: 96 / 101.6, in: 96, pt: 4 / 3, pc: 16 };
  const lengthRe = new RegExp(`^\\s*(${NUM})(%|[a-zA-Z]+)?\\s*$`);
  const styleOf = (el) => (el && el.isConnected ? getComputedStyle(el) : null);
  const viewport = (el) => {
    for (let p = el && el.parentElement; p; p = p.parentElement) {
      if (p.localName !== 'svg') continue;
      const vb = p.getAttribute('viewBox');
      if (vb) { const v = split(vb).map(Number); if (v.length === 4) return [v[2], v[3]]; }
      const w = parseFloat(p.getAttribute('width')), h = parseFloat(p.getAttribute('height'));
      if (w >= 0 && h >= 0 && !/%/.test(p.getAttribute('width') + p.getAttribute('height'))) return [w, h];
      const r = p.getBoundingClientRect();
      return [r.width, r.height];
    }
    return el && el.isConnected ? [innerWidth, innerHeight] : [0, 0];
  };
  // User units per one of `unit`; null when the unit is not a length unit.
  const factor = (unit, b) => {
    unit = unit.toLowerCase();
    if (ABSOLUTE[unit] !== undefined) return ABSOLUTE[unit];
    if (unit === '%') {
      const [w, h] = viewport(b.el);
      return (b.axis === 'x' ? w : b.axis === 'y' ? h : Math.sqrt((w * w + h * h) / 2)) / 100;
    }
    const font = () => parseFloat(styleOf(b.el)?.fontSize) || 16;
    const root = () => parseFloat(styleOf(document.documentElement)?.fontSize) || 16;
    const line = (el) => { const s = styleOf(el); return parseFloat(s?.lineHeight) || (parseFloat(s?.fontSize) || 16) * 1.2; };
    switch (unit) {
      case 'em': return font();
      case 'ex': case 'ch': return font() / 2;
      case 'ic': return font();
      case 'lh': return line(b.el);
      case 'rem': return root();
      case 'rex': case 'rch': return root() / 2;
      case 'ric': return root();
      case 'rlh': return line(document.documentElement);
      case 'vw': return innerWidth / 100;
      case 'vh': return innerHeight / 100;
      case 'vmin': return Math.min(innerWidth, innerHeight) / 100;
      case 'vmax': return Math.max(innerWidth, innerHeight) / 100;
      default: return null;
    }
  };
  const parseLength = (s) => {
    const m = s === null ? null : lengthRe.exec(s);
    if (!m) return null;
    const unit = m[2] || '';
    const known = ABSOLUTE[unit.toLowerCase()] !== undefined || /^(%|r?(em|ex|ch|ic|lh)|v(w|h|min|max))$/i.test(unit);
    return known && Number.isFinite(Math.fround(+m[1])) ? [+m[1], unit] : null;
  };

  class SVGLength {
    #b;
    constructor(k, b) { check(k); this.#b = b; }
    #read() {
      const p = parseLength(this.#b.get());
      return p && !(this.#b.positive && p[0] < 0) ? p : parseLength(this.#b.initial ?? '0');
    }
    get unitType() { const u = this.#read()[1].toLowerCase(); return u === '' ? 1 : Math.max(UNITS.indexOf(u, 2), 0); }
    get value() { const [n, u] = this.#read(); return Math.fround(n * factor(u, this.#b)); }
    set value(v) {
      v = finite(v);
      if (this.#b.ro) frozen();
      const u = this.#read()[1], f = factor(u, this.#b);
      this.#b.set(f ? fmt(v / f) + u : fmt(v));
    }
    get valueInSpecifiedUnits() { return Math.fround(this.#read()[0]); }
    set valueInSpecifiedUnits(v) { v = finite(v); this.#b.set(fmt(v) + this.#read()[1]); }
    get valueAsString() { const [n, u] = this.#read(); return fmt(n) + u; }
    set valueAsString(v) {
      if (this.#b.ro) frozen();
      const p = parseLength(String(v));
      if (!p) fail(`'${v}' is not a valid length.`, 'SyntaxError');
      this.#b.set(fmt(p[0]) + p[1]);
    }
    newValueSpecifiedUnits(type, v) {
      if (arguments.length < 2) throw new TypeError('Not enough arguments.');
      v = finite(v);
      if (this.#b.ro) frozen();
      type = type & 0xffff;
      if (type < 1 || type > 10) fail('Unsupported unit type.', 'NotSupportedError');
      this.#b.set(fmt(v) + UNITS[type]);
    }
    convertToSpecifiedUnits(type) {
      if (arguments.length < 1) throw new TypeError('Not enough arguments.');
      if (this.#b.ro) frozen();
      type = type & 0xffff;
      if (type < 1 || type > 10) fail('Unsupported unit type.', 'NotSupportedError');
      const f = factor(UNITS[type], this.#b);
      if (!f) fail('Cannot convert to this unit.', 'NotSupportedError');
      this.#b.set(fmt(this.value / f) + UNITS[type]);
    }
  }
  expose('SVGLength', SVGLength);
  constants(SVGLength, ['UNKNOWN', 'NUMBER', 'PERCENTAGE', 'EMS', 'EXS', 'PX', 'CM', 'MM', 'IN', 'PT', 'PC'].map((n) => 'SVG_LENGTHTYPE_' + n));

  class SVGNumber {
    #b;
    constructor(k, b) { check(k); this.#b = b; }
    get value() { return Math.fround(parseNum((this.#b.get() ?? '').trim()) ?? +(this.#b.initial ?? 0)); }
    set value(v) { this.#b.set(fmt(finite(v))); }
  }
  expose('SVGNumber', SVGNumber);

  const angleRe = new RegExp(`^\\s*(${NUM})(deg|rad|grad|turn)?\\s*$`);
  const ANGLE = { '': 1, deg: 1, rad: 180 / Math.PI, grad: 0.9, turn: 360 };
  class SVGAngle {
    #b;
    constructor(k, b) { check(k); this.#b = b; }
    #read() { const m = angleRe.exec(this.#b.get() ?? ''); return m ? [+m[1], m[2] || ''] : [0, '']; }
    get unitType() { return { '': 1, deg: 2, rad: 3, grad: 4 }[this.#read()[1]] || 0; }
    get value() { const [n, u] = this.#read(); return Math.fround(n * ANGLE[u]); }
    set value(v) { v = finite(v); const u = this.#read()[1]; this.#b.set(fmt(v / ANGLE[u]) + u); }
    get valueInSpecifiedUnits() { return Math.fround(this.#read()[0]); }
    set valueInSpecifiedUnits(v) { v = finite(v); this.#b.set(fmt(v) + this.#read()[1]); }
    get valueAsString() { const [n, u] = this.#read(); return fmt(n) + u; }
    set valueAsString(v) {
      if (this.#b.ro) frozen();
      const m = angleRe.exec(String(v));
      if (!m) fail(`'${v}' is not a valid angle.`, 'SyntaxError');
      this.#b.set(fmt(+m[1]) + (m[2] || ''));
    }
    newValueSpecifiedUnits(type, v) {
      v = finite(v);
      type = type & 0xffff;
      if (type < 1 || type > 4) fail('Unsupported unit type.', 'NotSupportedError');
      this.#b.set(fmt(v) + ['', '', 'deg', 'rad', 'grad'][type]);
    }
    convertToSpecifiedUnits(type) {
      type = type & 0xffff;
      if (type < 1 || type > 4) fail('Unsupported unit type.', 'NotSupportedError');
      const u = ['', '', 'deg', 'rad', 'grad'][type];
      this.#b.set(fmt(this.value / ANGLE[u]) + u);
    }
  }
  expose('SVGAngle', SVGAngle);
  constants(SVGAngle, ['UNKNOWN', 'UNSPECIFIED', 'DEG', 'RAD', 'GRAD'].map((n) => 'SVG_ANGLETYPE_' + n));

  // The viewBox: a DOMRect (SVGRect) over four numbers.
  const boxOf = (b) => { const v = split(b.get() ?? '').map(Number); return v.length === 4 && v.every(Number.isFinite) && v[2] >= 0 && v[3] >= 0 ? v : null; };
  const liveRect = (b) => {
    const r = new DOMRect();
    ['x', 'y', 'width', 'height'].forEach((k, i) => def(r, k, {
      get: () => (boxOf(b) || [0, 0, 0, 0])[i],
      set: (v) => { const a = boxOf(b) || [0, 0, 0, 0]; a[i] = finite(v); b.set(a.map(fmt).join(' ')); },
    }));
    return r;
  };

  const ALIGN = ['', 'none', 'xMinYMin', 'xMidYMin', 'xMaxYMin', 'xMinYMid', 'xMidYMid', 'xMaxYMid', 'xMinYMax', 'xMidYMax', 'xMaxYMax'];
  class SVGPreserveAspectRatio {
    #b;
    constructor(k, b) { check(k); this.#b = b; }
    #read() {
      const [a, m, ...rest] = (this.#b.get() ?? '').trim().split(/\s+/);
      const align = ALIGN.indexOf(a), mos = m === undefined ? 1 : ['', 'meet', 'slice'].indexOf(m);
      return align > 0 && mos > 0 && !rest.length ? [align, mos] : [6, 1];
    }
    #write(a, m) { this.#b.set(a === 1 ? 'none' : ALIGN[a] + (m === 2 ? ' slice' : ' meet')); }
    get align() { return this.#read()[0]; }
    set align(v) { if (this.#b.ro) frozen(); v &= 0xffff; if (v < 1 || v > 10) fail('Invalid align.', 'NotSupportedError'); this.#write(v, this.#read()[1]); }
    get meetOrSlice() { return this.#read()[1]; }
    set meetOrSlice(v) { if (this.#b.ro) frozen(); v &= 0xffff; if (v < 1 || v > 2) fail('Invalid meetOrSlice.', 'NotSupportedError'); this.#write(this.#read()[0], v); }
  }
  expose('SVGPreserveAspectRatio', SVGPreserveAspectRatio);
  constants(SVGPreserveAspectRatio, ['UNKNOWN', 'NONE', 'XMINYMIN', 'XMIDYMIN', 'XMAXYMIN', 'XMINYMID', 'XMIDYMID', 'XMAXYMID', 'XMINYMAX', 'XMIDYMAX', 'XMAXYMAX'].map((n) => 'SVG_PRESERVEASPECTRATIO_' + n));
  constants(SVGPreserveAspectRatio, ['UNKNOWN', 'MEET', 'SLICE'].map((n) => 'SVG_MEETORSLICE_' + n));

  // ------------------------------------------------------------------ transforms
  const rad = (d) => (d * Math.PI) / 180;
  const TRANSFORMS = ['', 'matrix', 'translate', 'scale', 'rotate', 'skewX', 'skewY'];
  const ARITY = { matrix: [6], translate: [1, 2], scale: [1, 2], rotate: [1, 3], skewX: [1], skewY: [1] };
  const matrixOf = (name, v) => {
    switch (name) {
      case 'matrix': return v;
      case 'translate': return [1, 0, 0, 1, v[0], v[1] || 0];
      case 'scale': return [v[0], 0, 0, v[1] ?? v[0], 0, 0];
      case 'skewX': return [1, 0, Math.tan(rad(v[0])), 1, 0, 0];
      case 'skewY': return [1, Math.tan(rad(v[0])), 0, 1, 0, 0];
      default: {
        const c = Math.cos(rad(v[0])), s = Math.sin(rad(v[0])), [, x = 0, y = 0] = v;
        return [c, s, -s, c, x - c * x + s * y, y - s * x - c * y];
      }
    }
  };
  const parseTransforms = (s) => {
    const out = [], re = /[\s,]*(matrix|translate|scale|rotate|skewX|skewY)\s*\(([^)]*)\)[\s,]*/y;
    let m;
    while (re.lastIndex < s.length && (m = re.exec(s))) {
      const v = (m[2].match(new RegExp(NUM, 'g')) || []).map(Number);
      if (!ARITY[m[1]].includes(v.length)) return [];
      out.push(`${m[1]}(${v.map(fmt).join(' ')})`);
    }
    return re.lastIndex >= s.length || !s.trim() ? out : [];
  };
  class SVGTransform {
    #b; #matrix; #seen;
    constructor(k, b) { check(k); this.#b = b; }
    #read() { const m = /^(\w+)\(([^)]*)\)/.exec(this.#b.get() ?? ''); return m ? [m[1], split(m[2]).map(Number)] : ['matrix', [1, 0, 0, 1, 0, 0]]; }
    #write(name, v) { this.#b.set(`${name}(${v.map(fmt).join(' ')})`); }
    get type() { return Math.max(TRANSFORMS.indexOf(this.#read()[0]), 0); }
    get matrix() {
      const s = this.#b.get();
      if (s !== this.#seen) {
        const v = matrixOf(...this.#read());
        if (!this.#matrix) this.#matrix = new DOMMatrix(v);
        else [this.#matrix.a, this.#matrix.b, this.#matrix.c, this.#matrix.d, this.#matrix.e, this.#matrix.f] = v;
        this.#seen = s;
      }
      return this.#matrix;
    }
    get angle() { const [name, v] = this.#read(); return name === 'rotate' || name === 'skewX' || name === 'skewY' ? Math.fround(v[0]) : 0; }
    setMatrix(m) { m = m || {}; this.#write('matrix', [m.a ?? 1, m.b ?? 0, m.c ?? 0, m.d ?? 1, m.e ?? 0, m.f ?? 0].map(finite)); }
    setTranslate(x, y) { this.#write('translate', [finite(x), finite(y)]); }
    setScale(x, y) { this.#write('scale', [finite(x), finite(y)]); }
    setRotate(a, x, y) { this.#write('rotate', [finite(a), finite(x), finite(y)]); }
    setSkewX(a) { this.#write('skewX', [finite(a)]); }
    setSkewY(a) { this.#write('skewY', [finite(a)]); }
  }
  expose('SVGTransform', SVGTransform);
  constants(SVGTransform, ['UNKNOWN', 'MATRIX', 'TRANSLATE', 'SCALE', 'ROTATE', 'SKEWX', 'SKEWY'].map((n) => 'SVG_TRANSFORM_' + n));
  const newTransform = (m) => { const t = new SVGTransform(key, detached('matrix(1 0 0 1 0 0)')); if (m !== undefined) t.setMatrix(m); return t; };

  // ------------------------------------------------------------------ lists
  // The attribute is parsed again only when it changed, so items keep their identity. An item in
  // a list writes the whole attribute back; a removed one keeps its own string.
  const slots = new WeakMap(); // item -> { b: its current backing }
  const newItem = (Item, value) => {
    const slot = { b: detached(value) };
    const item = new Item(key, { get: () => slot.b.get(), set: (v) => slot.b.set(v), get el() { return slot.b.el; }, get ro() { return slot.b.ro; }, get axis() { return slot.b.axis; } });
    slots.set(item, slot);
    return item;
  };
  // kinds: [parse(string) -> strings, join, Item (null: the value itself is the string)]
  const makeList = (name, [parse, join, Item]) => {
    const C = class {
      #b; #items = []; #seen = null;
      constructor(k, b) { check(k); this.#b = b; }
      #sync() {
        const s = this.#b.get() ?? '';
        if (s !== this.#seen) {
          this.#seen = s;
          const values = parse(s);
          if (!Item) this.#items = values;
          else {
            const old = this.#items;
            for (const item of old.splice(values.length)) slots.get(item).b = detached(slots.get(item).b.get());
            values.forEach((v, i) => { if (old[i]) slots.get(old[i]).b.text = v; else old[i] = this.#adopt(newItem(Item, v), v); });
          }
        }
        return this.#items;
      }
      #adopt(item, value) {
        const list = this, b = this.#b;
        const own = {
          text: value, el: b.el, ro: b.ro, axis: b.axis,
          get() { list.#sync(); return own.text; },
          set(v) {
            if (b.ro) frozen();
            list.#sync();
            const now = slots.get(item).b;
            if (now !== own) return now.set(v); // the attribute dropped this item
            own.text = v;
            list.#commit();
          },
        };
        slots.get(item).b = own;
        return item;
      }
      #commit() {
        const s = join(this.#items.map((i) => (Item ? slots.get(i).b.text : i)));
        this.#seen = s;
        this.#b.set(s);
      }
      #take(item) {
        if (this.#b.ro) frozen();
        if (!Item) return String(item);
        if (!(item instanceof Item)) throw new TypeError('The object is of the wrong type.');
        // An item already in a list (or reflecting an attribute) is copied.
        const slot = slots.get(item);
        if (slot && !slot.b.el && slot.b.text === undefined) return this.#adopt(item, slot.b.get());
        const value = slot ? slot.b.get() : String(item.value ?? item.valueAsString);
        return this.#adopt(newItem(Item, value), value);
      }
      #drop(item) { if (Item) { const s = slots.get(item); s.b = detached(s.b.text); } return item; }
      #index(i, len) { i >>>= 0; if (i >= len) fail('The index is out of range.', 'IndexSizeError'); return i; }
      get numberOfItems() { return this.#sync().length; }
      get length() { return this.#sync().length; }
      clear() { if (this.#b.ro) frozen(); this.#sync().splice(0).forEach((i) => this.#drop(i)); this.#commit(); }
      initialize(item) { const it = this.#take(item); this.#sync().splice(0).forEach((i) => i !== it && this.#drop(i)); this.#items.push(it); this.#commit(); return it; }
      getItem(i) { const l = this.#sync(); return l[this.#index(i, l.length)]; }
      appendItem(item) { this.#sync(); const it = this.#take(item); this.#items.push(it); this.#commit(); return it; }
      insertItemBefore(item, i) { this.#sync(); const it = this.#take(item); this.#items.splice(Math.min(i >>> 0, this.#items.length), 0, it); this.#commit(); return it; }
      replaceItem(item, i) { i = this.#index(i, this.#sync().length); const it = this.#take(item); this.#drop(this.#items[i]); this.#items[i] = it; this.#commit(); return it; }
      removeItem(i) { const l = this.#sync(); i = this.#index(i, l.length); if (this.#b.ro) frozen(); const [it] = l.splice(i, 1); this.#drop(it); this.#commit(); return it; }
      [Symbol.iterator]() { return this.#sync().slice()[Symbol.iterator](); }
    };
    return expose(name, C);
  };
  // list[i]: the indexed getter and setter.
  const indexed = (list) => {
    const at = (p) => (typeof p === 'string' && /^(0|[1-9]\d*)$/.test(p) ? +p : -1);
    const bound = new Map();
    return new Proxy(list, {
      get(t, p) {
        const i = at(p);
        if (i >= 0) return i < t.length ? t.getItem(i) : undefined;
        const v = Reflect.get(t, p, t);
        if (typeof v !== 'function' || p === 'constructor') return v;
        if (!bound.has(p)) bound.set(p, v.bind(t));
        return bound.get(p);
      },
      set(t, p, v) { const i = at(p); if (i >= 0) { t.replaceItem(v, i); return true; } return Reflect.set(t, p, v, t); },
      has: (t, p) => (at(p) >= 0 ? at(p) < t.length : p in t),
    });
  };
  // Up to the first error: a bad token ends the list.
  const pairs = (s) => { const tokens = new RegExp(`[\\s,]*(${NUM})`, 'y'); const v = []; for (let m; (m = tokens.exec(s));) v.push(m[1]); const out = []; for (let i = 0; i + 1 < v.length; i += 2) out.push(`${v[i]},${v[i + 1]}`); return out; };
  const all = (ok) => (s) => { const v = split(s); const end = v.findIndex((x) => !ok(x)); return end < 0 ? v : v.slice(0, end); };
  // SVGPoint is DOMPoint; a list's points are DOMPoints over "x,y".
  class ListPoint extends DOMPoint {
    constructor(k, b) {
      super();
      ['x', 'y'].forEach((c, i) => def(this, c, {
        get: () => Math.fround(+(b.get() ?? '0,0').split(',')[i]),
        set: (v) => { const a = (b.get() ?? '0,0').split(','); a[i] = fmt(finite(v)); b.set(a.join(',')); },
      }));
    }
  }
  const spaced = (v) => v.join(' ');
  const lists = {
    length: makeList('SVGLengthList', [all(parseLength), spaced, SVGLength]),
    number: makeList('SVGNumberList', [all((x) => parseNum(x) !== null), spaced, SVGNumber]),
    transform: makeList('SVGTransformList', [parseTransforms, spaced, SVGTransform]),
    points: makeList('SVGPointList', [pairs, spaced, ListPoint]),
    extensions: makeList('SVGStringList', [split, spaced, null]),
  };
  const StringList = lists.extensions;
  lists.languages = makeList('SVGStringList', [(s) => s.split(',').map((x) => x.trim()).filter(Boolean), (v) => v.join(','), null]);
  Object.setPrototypeOf(lists.languages.prototype, StringList.prototype);
  def(g, 'SVGStringList', { value: StringList, writable: true, enumerable: false });
  def(lists.transform.prototype, 'createSVGTransformFromMatrix', { value: function (m) { return newTransform(m || {}); }, writable: true });
  def(lists.transform.prototype, 'consolidate', { value: function () {
    if (!this.length) return null;
    let m = new DOMMatrix();
    for (const t of this) m = m.multiply(t.matrix);
    return this.initialize(newTransform(m));
  }, writable: true });
  // Points given as SVGPoint (DOMPoint) objects rather than list items.
  const pointString = (p) => `${fmt(finite(p.x))},${fmt(finite(p.y))}`;
  for (const [name, at] of [['appendItem', 0], ['initialize', 0], ['insertItemBefore', 0], ['replaceItem', 0]]) {
    const f = lists.points.prototype[name];
    lists.points.prototype[name] = function (...a) {
      const p = a[at];
      if (p instanceof DOMPoint && !slots.has(p)) a[at] = newItem(ListPoint, pointString(p));
      return f.apply(this, a);
    };
  }

  // ------------------------------------------------------------------ SVGAnimated*
  const wrappers = {};
  const animatedType = (name, value) => {
    const C = class {
      #base; #anim; #el; #args;
      constructor(k, el, args) { check(k); this.#el = el; this.#args = args; }
      get baseVal() { return value ? (this.#base ??= value.object(this.#el, this.#args, false)) : null; }
      get animVal() { return value ? (this.#anim ??= value.object(this.#el, this.#args, true)) : null; }
    };
    return expose(name, C);
  };
  const objects = (Type, listed) => ({
    object(el, [a, initial, axis], ro) {
      let b = attr(el, a, initial, axis);
      if (ro) b = readOnly(b);
      return listed ? indexed(new Type(key, b)) : new Type(key, b);
    },
  });
  wrappers.length = animatedType('SVGAnimatedLength', objects(SVGLength));
  wrappers.angle = animatedType('SVGAnimatedAngle', objects(SVGAngle));
  wrappers.par = animatedType('SVGAnimatedPreserveAspectRatio', objects(SVGPreserveAspectRatio));
  wrappers.lengths = animatedType('SVGAnimatedLengthList', objects(lists.length, true));
  wrappers.numbers = animatedType('SVGAnimatedNumberList', objects(lists.number, true));
  wrappers.transforms = animatedType('SVGAnimatedTransformList', objects(lists.transform, true));
  wrappers.rect = animatedType('SVGAnimatedRect', null);
  {
    const made = new WeakMap();
    for (const [prop, ro] of [['baseVal', false], ['animVal', true]]) {
      def(wrappers.rect.prototype, prop, { get() {
        const el = elementOf.get(this), b = attr(el, 'viewBox');
        if (!boxOf(b)) return null;
        let m = made.get(this);
        if (!m) made.set(this, m = {});
        return m[prop] ??= ro ? Object.freeze(liveRect(readOnly(b))) : liveRect(b);
      } });
    }
  }
  const elementOf = new WeakMap();

  // Scalars: baseVal reads and writes the attribute.
  const scalar = (name, read, write) => {
    const C = expose(name, class { constructor(k) { check(k); } });
    def(C.prototype, 'baseVal', { get() { return read(elementOf.get(this), argsOf.get(this)); }, set(v) { write(elementOf.get(this), argsOf.get(this), v); } });
    def(C.prototype, 'animVal', { get() { return read(elementOf.get(this), argsOf.get(this)); } });
    return C;
  };
  const argsOf = new WeakMap();
  // "x [y]" attributes (stdDeviation, order, radius...) read as two numbers, index 0 and 1.
  const numbers = (integer) => (el, [a, initial, index]) => {
    const s = el.getAttribute(a);
    let v = s === null ? [] : split(s).map((x) => (integer ? (/^[+-]?\d+$/.test(x) ? +x : null) : parseNum(x)));
    if (index === undefined) v = v.length === 1 && s.trim() === s.trim().split(/[\s,]+/)[0] ? v : [];
    if (!v.length || v.length > 2 || v.includes(null)) return integer ? initial : Math.fround(initial);
    const n = v[index || 0] ?? v[0];
    return integer ? n : Math.fround(n);
  };
  const writeNumbers = (integer) => (el, [a, initial, index], value) => {
    const n = integer ? Number(value) | 0 : finite(value);
    if (index === undefined) return el.setAttribute(a, fmt(n));
    const pair = [0, 1].map((i) => numbers(integer)(el, [a, initial, i]));
    pair[index] = n;
    el.setAttribute(a, pair.map(fmt).join(' '));
  };
  wrappers.number = scalar('SVGAnimatedNumber', numbers(false), writeNumbers(false));
  wrappers.integer = scalar('SVGAnimatedInteger', numbers(true), writeNumbers(true));
  wrappers.boolean = scalar('SVGAnimatedBoolean',
    (el, [a, initial]) => { const s = el.getAttribute(a); return s === 'true' ? true : s === 'false' ? false : initial; },
    (el, [a], v) => el.setAttribute(a, v ? 'true' : 'false'));
  // Enumerations: [attribute, initial number, keywords]; keyword i is value i + 1.
  wrappers.enum = scalar('SVGAnimatedEnumeration',
    (el, [a, initial, words]) => {
      const s = el.getAttribute(a);
      if (a === 'orient') return s === null ? 2 : s === 'auto' ? 1 : s === 'auto-start-reverse' ? 0 : 2;
      const i = s === null ? -1 : words.indexOf(s);
      return i < 0 ? initial : i + 1;
    },
    (el, [a, , words], v) => {
      v = Number(v) & 0xffff;
      if (v < 1 || v > words.length) throw new TypeError('The enumeration value provided is invalid.');
      el.setAttribute(a, a === 'orient' && v === 2 ? (parseFloat(el.getAttribute(a)) || 0) + '' : words[v - 1]);
    });
  wrappers.string = scalar('SVGAnimatedString_', (el, [a]) => el.getAttribute(a) || '', (el, [a], v) => el.setAttribute(a, String(v)));
  delete g.SVGAnimatedString_;
  Object.setPrototypeOf(wrappers.string.prototype, g.SVGAnimatedString.prototype);
  def(wrappers.string.prototype, Symbol.toStringTag, { value: 'SVGAnimatedString', enumerable: false });

  // prop -> [type, attribute, initial, extra] on the interface's prototype.
  const made = new WeakMap();
  const reflect = (iface, members) => {
    const P = g[iface] && g[iface].prototype;
    if (!P) return;
    for (const [prop, [type, a, initial, extra]] of Object.entries(members)) {
      def(P, prop, { get() {
        if (!(this instanceof g[iface])) throw new TypeError('Illegal invocation');
        let m = made.get(this);
        if (m === undefined) made.set(this, m = Object.create(null));
        let w = m[prop];
        if (w === undefined) {
          const args = [a, initial, extra];
          w = m[prop] = new wrappers[type](key, this, args);
          elementOf.set(w, this);
          argsOf.set(w, args);
        }
        return w;
      } });
    }
  };
  const length = (a, initial = '0', axis = /^(x|cx|fx|width|refX|rx|markerWidth|x[12])$/.test(a) ? 'x' : /^(y|cy|fy|height|refY|ry|markerHeight|y[12])$/.test(a) ? 'y' : undefined) => ['length', a, initial, axis];
  const lengths = (names, initial = {}) => Object.fromEntries(names.split(' ').map((n) => [n, length(n, initial[n])]));
  const number = (a, initial = 0, index) => ['number', a, initial, index];
  const integer = (a, initial = 0, index) => ['integer', a, initial, index];
  const str = (a) => ['string', a];
  const enumeration = (a, words, initial = 1) => ['enum', a, initial, words.split(' ')];
  const units = (a, initial) => enumeration(a, 'userSpaceOnUse objectBoundingBox', initial);
  const viewBoxed = { viewBox: ['rect', 'viewBox'], preserveAspectRatio: ['par', 'preserveAspectRatio'] };

  reflect('SVGCircleElement', lengths('cx cy r'));
  reflect('SVGEllipseElement', lengths('cx cy rx ry'));
  reflect('SVGRectElement', lengths('x y width height rx ry'));
  reflect('SVGLineElement', lengths('x1 y1 x2 y2'));
  reflect('SVGGeometryElement', { pathLength: number('pathLength') });
  reflect('SVGImageElement', { ...lengths('x y width height'), preserveAspectRatio: viewBoxed.preserveAspectRatio, crossOrigin: str('crossorigin') });
  reflect('SVGForeignObjectElement', lengths('x y width height'));
  reflect('SVGUseElement', lengths('x y width height'));
  reflect('SVGSVGElement', { ...lengths('x y width height', { width: '100%', height: '100%' }), ...viewBoxed });
  reflect('SVGSymbolElement', viewBoxed);
  reflect('SVGViewElement', viewBoxed);
  reflect('SVGMarkerElement', {
    ...viewBoxed, ...lengths('refX refY markerWidth markerHeight', { markerWidth: '3', markerHeight: '3' }),
    markerUnits: enumeration('markerUnits', 'userSpaceOnUse strokeWidth', 2),
    orientType: ['enum', 'orient', 2, ['auto', 'angle']],
    orientAngle: ['angle', 'orient', '0'],
  });
  reflect('SVGClipPathElement', { clipPathUnits: units('clipPathUnits', 1), transform: ['transforms', 'transform'] });
  reflect('SVGMaskElement', { ...lengths('x y width height', { x: '-10%', y: '-10%', width: '120%', height: '120%' }), maskUnits: units('maskUnits', 2), maskContentUnits: units('maskContentUnits', 1) });
  reflect('SVGPatternElement', { ...viewBoxed, ...lengths('x y width height'), patternUnits: units('patternUnits', 2), patternContentUnits: units('patternContentUnits', 1), patternTransform: ['transforms', 'patternTransform'], href: str('href') });
  reflect('SVGGradientElement', { gradientUnits: units('gradientUnits', 2), gradientTransform: ['transforms', 'gradientTransform'], spreadMethod: enumeration('spreadMethod', 'pad reflect repeat') });
  reflect('SVGLinearGradientElement', lengths('x1 y1 x2 y2', { x1: '0%', y1: '0%', x2: '100%', y2: '0%' }));
  reflect('SVGRadialGradientElement', lengths('cx cy r fx fy fr', { cx: '50%', cy: '50%', r: '50%', fx: '50%', fy: '50%', fr: '0%' }));
  reflect('SVGStopElement', { offset: number('offset') });
  reflect('SVGGraphicsElement', { transform: ['transforms', 'transform'] });
  reflect('SVGTextContentElement', { textLength: length('textLength'), lengthAdjust: enumeration('lengthAdjust', 'spacing spacingAndGlyphs') });
  reflect('SVGTextPositioningElement', { x: ['lengths', 'x', '', 'x'], y: ['lengths', 'y', '', 'y'], dx: ['lengths', 'dx', '', 'x'], dy: ['lengths', 'dy', '', 'y'], rotate: ['numbers', 'rotate', ''] });
  reflect('SVGTextPathElement', { startOffset: length('startOffset'), method: enumeration('method', 'align stretch'), spacing: enumeration('spacing', 'auto exact', 2) });
  reflect('SVGFilterElement', { ...lengths('x y width height', { x: '-10%', y: '-10%', width: '120%', height: '120%' }), filterUnits: units('filterUnits', 2), primitiveUnits: units('primitiveUnits', 1) });

  // Filter primitives share x/y/width/height/result; FuncR..A share the transfer function.
  const Transfer = g.SVGComponentTransferFunctionElement
    || expose('SVGComponentTransferFunctionElement', class SVGComponentTransferFunctionElement extends SVGElement {});
  reflect('SVGComponentTransferFunctionElement', { type: enumeration('type', 'identity table discrete linear gamma'), tableValues: ['numbers', 'tableValues', ''], slope: number('slope', 1), intercept: number('intercept'), amplitude: number('amplitude', 1), exponent: number('exponent', 1), offset: number('offset') });
  for (const c of 'RGBA') {
    const C = g[`SVGFEFunc${c}Element`];
    Object.setPrototypeOf(C, Transfer);
    Object.setPrototypeOf(C.prototype, Transfer.prototype);
  }
  const primitive = { ...lengths('x y width height', { width: '100%', height: '100%' }), result: str('result') };
  const inputs = { in1: str('in'), in2: str('in2') };
  const channel = (a) => enumeration(a, 'R G B A', 4);
  const kernel = { kernelUnitLengthX: number('kernelUnitLength', 0, 0), kernelUnitLengthY: number('kernelUnitLength', 0, 1) };
  const deviation = (initial) => ({ stdDeviationX: number('stdDeviation', initial, 0), stdDeviationY: number('stdDeviation', initial, 1) });
  const blend = 'normal multiply screen darken lighten overlay color-dodge color-burn hard-light soft-light difference exclusion hue saturation color luminosity';
  for (const [name, members] of Object.entries({
    Blend: { ...inputs, mode: enumeration('mode', blend) },
    ColorMatrix: { in1: inputs.in1, type: enumeration('type', 'matrix saturate hueRotate luminanceToAlpha'), values: ['numbers', 'values', ''] },
    ComponentTransfer: { in1: inputs.in1 },
    Composite: { ...inputs, operator: enumeration('operator', 'over in out atop xor arithmetic lighter'), k1: number('k1'), k2: number('k2'), k3: number('k3'), k4: number('k4') },
    ConvolveMatrix: { in1: inputs.in1, orderX: integer('order', 3, 0), orderY: integer('order', 3, 1), kernelMatrix: ['numbers', 'kernelMatrix', ''], divisor: number('divisor', 1), bias: number('bias'), targetX: integer('targetX'), targetY: integer('targetY'), edgeMode: enumeration('edgeMode', 'duplicate wrap none'), ...kernel, preserveAlpha: ['boolean', 'preserveAlpha', false] },
    DiffuseLighting: { in1: inputs.in1, surfaceScale: number('surfaceScale', 1), diffuseConstant: number('diffuseConstant', 1), ...kernel },
    DisplacementMap: { ...inputs, scale: number('scale'), xChannelSelector: channel('xChannelSelector'), yChannelSelector: channel('yChannelSelector') },
    DropShadow: { in1: inputs.in1, dx: number('dx', 2), dy: number('dy', 2), ...deviation(2) },
    Flood: {},
    GaussianBlur: { in1: inputs.in1, ...deviation(0), edgeMode: enumeration('edgeMode', 'duplicate wrap none', 3) },
    Image: { preserveAspectRatio: viewBoxed.preserveAspectRatio, crossOrigin: str('crossorigin') },
    Merge: {},
    Morphology: { in1: inputs.in1, operator: enumeration('operator', 'erode dilate'), radiusX: number('radius', 0, 0), radiusY: number('radius', 0, 1) },
    Offset: { in1: inputs.in1, dx: number('dx'), dy: number('dy') },
    SpecularLighting: { in1: inputs.in1, surfaceScale: number('surfaceScale', 1), specularConstant: number('specularConstant', 1), specularExponent: number('specularExponent', 1), ...kernel },
    Tile: { in1: inputs.in1 },
    Turbulence: { baseFrequencyX: number('baseFrequency', 0, 0), baseFrequencyY: number('baseFrequency', 0, 1), numOctaves: integer('numOctaves', 1), seed: number('seed'), stitchTiles: enumeration('stitchTiles', 'stitch noStitch', 2), type: enumeration('type', 'fractalNoise turbulence', 2) },
  })) reflect(`SVGFE${name}Element`, { ...primitive, ...members });
  reflect('SVGFEMergeNodeElement', { in1: inputs.in1 });
  reflect('SVGFEDistantLightElement', { azimuth: number('azimuth'), elevation: number('elevation') });
  reflect('SVGFEPointLightElement', { x: number('x'), y: number('y'), z: number('z') });
  reflect('SVGFESpotLightElement', { x: number('x'), y: number('y'), z: number('z'), pointsAtX: number('pointsAtX'), pointsAtY: number('pointsAtY'), pointsAtZ: number('pointsAtZ'), specularExponent: number('specularExponent', 1), limitingConeAngle: number('limitingConeAngle') });

  if (g.SVGMarkerElement) {
    def(g.SVGMarkerElement.prototype, 'setOrientToAuto', { value: function setOrientToAuto() { this.setAttribute('orient', 'auto'); }, writable: true });
    def(g.SVGMarkerElement.prototype, 'setOrientToAngle', { value: function setOrientToAngle(a) { this.setAttribute('orient', a.valueAsString); }, writable: true });
  }

  // Unit type constants.
  const named = (iface, names) => { const C = g[iface]; if (C) names.forEach((n, i) => { for (const o of [C, C.prototype]) def(o, n, { value: i, configurable: false }); }); };
  const UNIT_TYPES = expose('SVGUnitTypes', class SVGUnitTypes { constructor() { throw new TypeError('Illegal constructor'); } });
  constants(UNIT_TYPES, ['UNKNOWN', 'USERSPACEONUSE', 'OBJECTBOUNDINGBOX'].map((n) => 'SVG_UNIT_TYPE_' + n));
  const prefixed = (iface, prefix, names) => named(iface, names.split(' ').map((n) => prefix + n));
  prefixed('SVGMarkerElement', 'SVG_MARKERUNITS_', 'UNKNOWN USERSPACEONUSE STROKEWIDTH');
  prefixed('SVGMarkerElement', 'SVG_MARKER_ORIENT_', 'UNKNOWN AUTO ANGLE');
  prefixed('SVGGradientElement', 'SVG_SPREADMETHOD_', 'UNKNOWN PAD REFLECT REPEAT');
  prefixed('SVGTextContentElement', 'LENGTHADJUST_', 'UNKNOWN SPACING SPACINGANDGLYPHS');
  prefixed('SVGTextPathElement', 'TEXTPATH_METHODTYPE_', 'UNKNOWN ALIGN STRETCH');
  prefixed('SVGTextPathElement', 'TEXTPATH_SPACINGTYPE_', 'UNKNOWN AUTO EXACT');
  prefixed('SVGComponentTransferFunctionElement', 'SVG_FECOMPONENTTRANSFER_TYPE_', 'UNKNOWN IDENTITY TABLE DISCRETE LINEAR GAMMA');
  prefixed('SVGFEBlendElement', 'SVG_FEBLEND_MODE_', 'UNKNOWN ' + blend.toUpperCase().replace(/-/g, '_'));
  prefixed('SVGFEColorMatrixElement', 'SVG_FECOLORMATRIX_TYPE_', 'UNKNOWN MATRIX SATURATE HUEROTATE LUMINANCETOALPHA');
  prefixed('SVGFECompositeElement', 'SVG_FECOMPOSITE_OPERATOR_', 'UNKNOWN OVER IN OUT ATOP XOR ARITHMETIC LIGHTER');
  prefixed('SVGFEConvolveMatrixElement', 'SVG_EDGEMODE_', 'UNKNOWN DUPLICATE WRAP NONE');
  prefixed('SVGFEGaussianBlurElement', 'SVG_EDGEMODE_', 'UNKNOWN DUPLICATE WRAP NONE');
  prefixed('SVGFEDisplacementMapElement', 'SVG_CHANNEL_', 'UNKNOWN R G B A');
  prefixed('SVGFEMorphologyElement', 'SVG_MORPHOLOGY_OPERATOR_', 'UNKNOWN ERODE DILATE');
  prefixed('SVGFETurbulenceElement', 'SVG_TURBULENCE_TYPE_', 'UNKNOWN FRACTALNOISE TURBULENCE');
  prefixed('SVGFETurbulenceElement', 'SVG_STITCHTYPE_', 'UNKNOWN STITCH NOSTITCH');

  // ------------------------------------------------------------------ lists on elements
  const listed = (iface, prop, type, a, ro) => {
    const made = new WeakMap();
    def(g[iface].prototype, prop, { get() {
      let l = made.get(this);
      if (!l) made.set(this, l = indexed(new lists[type](key, ro ? readOnly(attr(this, a)) : attr(this, a))));
      return l;
    } });
  };
  for (const iface of ['SVGPolylineElement', 'SVGPolygonElement']) {
    listed(iface, 'points', 'points', 'points');
    listed(iface, 'animatedPoints', 'points', 'points', true);
  }
  for (const iface of ['SVGGraphicsElement', 'SVGAnimationElement']) {
    listed(iface, 'requiredExtensions', 'extensions', 'requiredExtensions');
    listed(iface, 'systemLanguage', 'languages', 'systemLanguage');
  }

  // ------------------------------------------------------------------ geometry
  const geom = (el, mode) => N(OP.svgGeometry, el.__sarko_id, mode, 0);
  const method = (iface, name, value) => def(g[iface].prototype, name, { value, writable: true });
  // Text is measured with the canvas and the element's font; shaping is not SVG's.
  let measure = null;
  const textWidth = (el) => {
    if (!measure) measure = document.createElement('canvas').getContext('2d');
    const s = getComputedStyle(el);
    measure.font = `${s.fontStyle} ${s.fontWeight} ${s.fontSize} ${s.fontFamily}`;
    return [measure.measureText(el.textContent.replace(/\s+/g, ' ').trim()).width, parseFloat(s.fontSize) || 16, s.textAnchor || el.getAttribute('text-anchor')];
  };
  const coordinate = (el, name) => { const s = el.getAttribute(name); const p = s && parseLength(split(s)[0] || ''); return p ? p[0] * factor(p[1], { el, axis: name }) : 0; };
  method('SVGGraphicsElement', 'getBBox', function getBBox() {
    if ((this.localName === 'text' || this.localName === 'tspan') && !this.querySelector('[x],[y],[dy]')) {
      const [w, size, anchor] = textWidth(this);
      if (!w) return new DOMRect();
      const x = coordinate(this, 'x') + coordinate(this, 'dx') - (anchor === 'middle' ? w / 2 : anchor === 'end' ? w : 0);
      return new DOMRect(x, coordinate(this, 'y') + coordinate(this, 'dy') - 0.8 * size, w, 1.15 * size);
    }
    const [x, y, w, h] = geom(this, 2);
    return new DOMRect(x, y, w, h);
  });
  method('SVGGraphicsElement', 'getCTM', function getCTM() {
    const m = this.isConnected ? geom(this, 3) : null;
    return m && new DOMMatrix(m);
  });
  method('SVGGraphicsElement', 'getScreenCTM', function getScreenCTM() {
    const m = this.isConnected ? geom(this, 4) : null;
    if (!m) return null;
    let outer = this;
    while (outer.parentElement instanceof SVGElement) outer = outer.parentElement;
    const r = outer.getBoundingClientRect();
    m[4] += r.x;
    m[5] += r.y;
    return new DOMMatrix(m);
  });
  method('SVGTextContentElement', 'getNumberOfChars', function getNumberOfChars() { return this.textContent.length; });
  method('SVGTextContentElement', 'getComputedTextLength', function getComputedTextLength() { return Math.fround(textWidth(this)[0]); });
  method('SVGTextContentElement', 'getSubStringLength', function getSubStringLength(start, count) {
    const n = this.textContent.length;
    if (start >>> 0 >= n) fail('The index is out of range.', 'IndexSizeError');
    textWidth(this); // sets the font
    return Math.fround(measure.measureText(this.textContent.substr(start >>> 0, count >>> 0)).width);
  });
  const ownerSVG = function () {
    for (let p = this.parentElement; p; p = p.parentElement) if (p instanceof SVGSVGElement) return p;
    return null;
  };
  def(SVGElement.prototype, 'ownerSVGElement', { get: ownerSVG });
  def(SVGElement.prototype, 'viewportElement', { get: ownerSVG });

  const svg = 'SVGSVGElement';
  method(svg, 'createSVGPoint', function createSVGPoint() { return new DOMPoint(); });
  method(svg, 'createSVGMatrix', function createSVGMatrix() { return new DOMMatrix(); });
  method(svg, 'createSVGRect', function createSVGRect() { return new DOMRect(); });
  method(svg, 'createSVGNumber', function createSVGNumber() { return newItem(SVGNumber, '0'); });
  method(svg, 'createSVGLength', function createSVGLength() { return newItem(SVGLength, '0'); });
  method(svg, 'createSVGAngle', function createSVGAngle() { return new SVGAngle(key, detached('0')); });
  method(svg, 'createSVGTransform', function createSVGTransform() { return newItem(SVGTransform, 'matrix(1 0 0 1 0 0)'); });
  method(svg, 'createSVGTransformFromMatrix', function createSVGTransformFromMatrix(m) { const t = newItem(SVGTransform, 'matrix(1 0 0 1 0 0)'); t.setMatrix(m); return t; });
  method(svg, 'getElementById', function getElementById(id) { return id === '' ? null : this.querySelector('#' + CSS.escape(id)); });
  // No SMIL timeline yet: the clock only moves when a script sets it.
  const clocks = new WeakMap();
  const clock = (el) => { let c = clocks.get(el); if (!c) clocks.set(el, c = { t: 0, paused: false }); return c; };
  method(svg, 'pauseAnimations', function pauseAnimations() { clock(this).paused = true; });
  method(svg, 'unpauseAnimations', function unpauseAnimations() { clock(this).paused = false; });
  method(svg, 'animationsPaused', function animationsPaused() { return clock(this).paused; });
  method(svg, 'getCurrentTime', function getCurrentTime() { return clock(this).t; });
  method(svg, 'setCurrentTime', function setCurrentTime(t) { clock(this).t = Math.max(finite(t), 0); });
  // Legacy aliases of the geometry interfaces.
  for (const [name, of] of [['SVGPoint', 'DOMPoint'], ['SVGRect', 'DOMRect'], ['SVGMatrix', 'DOMMatrix']]) {
    def(g, name, { get: () => g[of], set(v) { def(g, name, { value: v, writable: true, enumerable: false }); }, enumerable: false });
  }
})();
