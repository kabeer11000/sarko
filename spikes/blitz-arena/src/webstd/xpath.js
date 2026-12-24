// DOM XPath (https://dom.spec.whatwg.org/#xpath): the interfaces over the native engine
// (webstd/xpath.rs, op 1240).
(() => {
  const g = globalThis;
  const N = g.__sarko_xpath_native;
  delete g.__sarko_xpath_native;
  if (typeof N !== 'function' || !g.Document || !g.__sarko_wrap) return;
  const EVALUATE = 1240, PARSE_ONLY = -1;
  const wrap = g.__sarko_wrap;
  const illegal = Symbol('xpath');

  const TYPES = ['ANY_TYPE', 'NUMBER_TYPE', 'STRING_TYPE', 'BOOLEAN_TYPE', 'UNORDERED_NODE_ITERATOR_TYPE', 'ORDERED_NODE_ITERATOR_TYPE',
    'UNORDERED_NODE_SNAPSHOT_TYPE', 'ORDERED_NODE_SNAPSHOT_TYPE', 'ANY_UNORDERED_NODE_TYPE', 'FIRST_ORDERED_NODE_TYPE'];

  const native = (id, attr, expression) => {
    try { return N(EVALUATE, id, attr, expression); } catch (e) {
      throw new DOMException(`Failed to evaluate '${expression}': ${String(e && e.message || e)}`, 'SyntaxError');
    }
  };

  class XPathResult {
    #type; #number; #string; #bool; #nodes; #next = 0;
    constructor(key, reply, type) {
      if (key !== illegal) throw new TypeError('Illegal constructor');
      const tag = reply[0], rest = reply.slice(1);
      const natural = tag === 'n' ? 1 : tag === 's' ? 2 : tag === 'b' ? 3 : 4;
      this.#type = type === 0 ? natural : type;
      if (tag === 'N') {
        this.#nodes = rest.split('\n').slice(1).map((line) => {
          const [id, attr] = line.split('\u0001');
          return attr === undefined ? wrap(Number(id)) : wrap(Number(id)).getAttributeNode(attr);
        });
      } else if (this.#type > 3) {
        throw new TypeError('The result is not a node set.');
      }
      // Conversions of the value to the requested primitive type (XPath 1.0 4).
      const first = () => (this.#nodes && this.#nodes.length ? this.#nodes[0].textContent ?? '' : '');
      const value = this.#nodes ? first() : tag === 'n' ? Number(rest) : tag === 'b' ? rest === '1' : rest;
      if (this.#type === 1) this.#number = this.#nodes || tag === 's' ? (value.trim() === '' ? NaN : Number(value)) : Number(value);
      if (this.#type === 2) this.#string = String(value);
      if (this.#type === 3) this.#bool = this.#nodes ? this.#nodes.length > 0 : tag === 'n' ? value !== 0 && value === value : !!value;
    }
    get resultType() { return this.#type; }
    #only(value, ...types) {
      if (!types.includes(this.#type)) throw new TypeError(`The result type is ${TYPES[this.#type]}.`);
      return value;
    }
    get numberValue() { return this.#only(this.#number, 1); }
    get stringValue() { return this.#only(this.#string, 2); }
    get booleanValue() { return this.#only(this.#bool, 3); }
    get singleNodeValue() { this.#only(0, 8, 9); return this.#nodes[0] || null; }
    get snapshotLength() { return this.#only(this.#nodes, 6, 7).length; }
    snapshotItem(i) { return this.#only(this.#nodes, 6, 7)[i] || null; }
    // ponytail: a DOM change does not invalidate an iterator.
    get invalidIteratorState() { return false; }
    iterateNext() { return this.#only(this.#nodes, 4, 5)[this.#next++] || null; }
    get [Symbol.toStringTag]() { return 'XPathResult'; }
  }
  TYPES.forEach((name, value) => {
    for (const o of [XPathResult, XPathResult.prototype]) Object.defineProperty(o, name, { value, enumerable: true });
  });

  const run = (expression, context, type) => {
    if (!context || typeof context.nodeType !== 'number') throw new TypeError('The context is not a Node.');
    const attr = context.nodeType === 2;
    const node = attr ? context.ownerElement : context;
    const id = node && node !== document ? node.__sarko_id || 0 : 0;
    return new XPathResult(illegal, native(id, attr ? context.name : '', String(expression)), Number(type) || 0);
  };

  class XPathExpression {
    #expression;
    constructor(key, expression) {
      if (key !== illegal) throw new TypeError('Illegal constructor');
      native(PARSE_ONLY, '', expression);
      this.#expression = expression;
    }
    evaluate(context, type = 0) { return run(this.#expression, context, type); }
    get [Symbol.toStringTag]() { return 'XPathExpression'; }
  }

  // DOM XPathEvaluatorBase, on XPathEvaluator and Document. The resolver is accepted and not
  // called (xpath.rs knows the conventional prefixes).
  const base = {
    createExpression(expression) { return new XPathExpression(illegal, String(expression)); },
    createNSResolver(node) { return node; },
    evaluate(expression, context, resolver = null, type = 0) { return run(expression, context, type); },
  };
  class XPathEvaluator {}
  for (const P of [XPathEvaluator.prototype, g.Document.prototype]) {
    for (const [name, value] of Object.entries(base)) Object.defineProperty(P, name, { value, writable: true, enumerable: true, configurable: true });
  }
  for (const C of [XPathResult, XPathExpression, XPathEvaluator]) Object.defineProperty(g, C.name, { value: C, writable: true, configurable: true });
})();
