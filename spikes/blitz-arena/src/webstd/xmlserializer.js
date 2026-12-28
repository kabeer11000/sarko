// XMLSerializer (https://w3c.github.io/DOM-Parsing/#xml-serialization): a walk over the logical
// tree with the namespace prefix map. Not the "require well-formed" mode (serializeToString
// never asks for it).
(function () {
  const W = globalThis;
  if (!W.document) return;
  const HTML = 'http://www.w3.org/1999/xhtml';
  const XML = 'http://www.w3.org/XML/1998/namespace';
  const XMLNS = 'http://www.w3.org/2000/xmlns/';
  const VOID = new Set(['area', 'base', 'basefont', 'bgsound', 'br', 'col', 'embed', 'frame', 'hr', 'img', 'input', 'keygen', 'link', 'menuitem', 'meta', 'param', 'source', 'track', 'wbr']);
  const TEXT = { '&': '&amp;', '<': '&lt;', '>': '&gt;' };
  const ATTR = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', '\t': '&#9;', '\n': '&#10;', '\r': '&#13;' };
  const attrValue = (v) => String(v).replace(/[&<>"\t\n\r]/g, (c) => ATTR[c]);

  // The prefix map: namespace -> candidate prefixes, the last added preferred.
  const copy = (map) => new Map(Array.from(map, ([k, v]) => [k, v.slice()]));
  const add = (map, ns, prefix) => { const l = map.get(ns); if (l) l.push(prefix); else map.set(ns, [prefix]); };
  const found = (map, ns, prefix) => !!map.get(ns)?.includes(prefix);
  const preferred = (map, ns, prefix) => { const l = map.get(ns); return l ? (l.includes(prefix) ? prefix : l[l.length - 1]) : null; };

  function serialize(node, contextNs, map, index) {
    switch (node.nodeType) {
      case 1: return element(node, contextNs, map, index);
      case 3: return node.data.replace(/[&<>]/g, (c) => TEXT[c]);
      case 4: return '<![CDATA[' + node.data + ']]>';
      case 7: return '<?' + node.target + ' ' + node.data + '?>';
      case 8: return '<!--' + node.data + '-->';
      case 9: case 11: {
        let out = '';
        for (const c of Array.from(node.childNodes)) out += serialize(c, contextNs, map, index);
        return out;
      }
      case 10: {
        let out = '<!DOCTYPE ' + node.name;
        if (node.publicId) out += ' PUBLIC "' + node.publicId + '"';
        else if (node.systemId) out += ' SYSTEM';
        if (node.systemId) out += ' "' + node.systemId + '"';
        return out + '>';
      }
      case 2: return '';
      default: throw new TypeError("Failed to execute 'serializeToString' on 'XMLSerializer': parameter 1 is not of type 'Node'.");
    }
  }

  function element(el, contextNs, prefixMap, index) {
    const map = copy(prefixMap);
    const local = el.localName;
    const ns = el.namespaceURI;
    const prefix = el.prefix;
    const attrs = Array.from(el.attributes);
    // Record the namespace declarations of this element.
    const localPrefixes = new Map();
    let localDefault = null;
    for (const a of attrs) {
      if (a.namespaceURI !== XMLNS) continue;
      if (a.prefix === null) { localDefault = a.value; continue; }
      const def = a.value === '' ? null : a.value;
      if (def === XML || found(map, def, a.localName)) continue;
      add(map, def, a.localName);
      localPrefixes.set(a.localName, def === null ? '' : def);
    }

    let qualified, out = '<', inherited = contextNs, ignoreDefault = false;
    if (contextNs === ns) {
      if (localDefault !== null) ignoreDefault = true;
      qualified = ns === XML ? 'xml:' + local : local;
      out += qualified;
    } else {
      let candidate = preferred(map, ns, prefix);
      if (prefix === 'xmlns') candidate = 'xmlns';
      if (candidate !== null) {
        qualified = candidate + ':' + local;
        if (localDefault !== null && localDefault !== XML) inherited = localDefault === '' ? null : localDefault;
        out += qualified;
      } else if (prefix !== null) {
        let p = prefix;
        if (localPrefixes.has(p)) { p = 'ns' + index.n++; add(map, ns, p); } else add(map, ns, p);
        qualified = p + ':' + local;
        out += qualified + ' xmlns:' + p + '="' + attrValue(ns ?? '') + '"';
        if (localDefault !== null) inherited = localDefault === '' ? null : localDefault;
      } else if (localDefault === null || (localDefault || null) !== ns) {
        ignoreDefault = true;
        qualified = local;
        inherited = ns;
        out += qualified + ' xmlns="' + attrValue(ns ?? '') + '"';
      } else {
        qualified = local;
        inherited = ns;
        out += qualified;
      }
    }

    for (const a of attrs) {
      const ans = a.namespaceURI;
      let p = null;
      if (ans !== null) {
        p = preferred(map, ans, a.prefix);
        if (ans === XMLNS) {
          if (a.value === XML) continue;
          if (a.prefix === null && ignoreDefault) continue;
          if (a.prefix !== null && (localPrefixes.has(a.localName) ? localPrefixes.get(a.localName) !== a.value : true) && found(map, a.value, a.localName)) continue;
          p = a.prefix === 'xmlns' ? 'xmlns' : null;
        } else if (ans === XML) {
          p = 'xml';
        } else if (p === null) {
          if (a.prefix !== null && !localPrefixes.has(a.prefix)) p = a.prefix;
          else p = 'ns' + index.n++;
          add(map, ans, p);
          out += ' xmlns:' + p + '="' + attrValue(ans) + '"';
        }
      }
      out += ' ' + (p !== null ? p + ':' : '') + a.localName + '="' + attrValue(a.value) + '"';
    }

    const kids = ns === HTML && local === 'template' ? el.content.childNodes : el.childNodes;
    if (ns === HTML && kids.length === 0 && VOID.has(local)) return out + ' />';
    if (ns !== HTML && kids.length === 0) return out + '/>';
    out += '>';
    for (const c of Array.from(kids)) out += serialize(c, inherited, map, index);
    return out + '</' + qualified + '>';
  }

  class XMLSerializer {
    serializeToString(root) {
      if (arguments.length < 1 || root === null || typeof root !== 'object' || typeof root.nodeType !== 'number') throw new TypeError("Failed to execute 'serializeToString' on 'XMLSerializer': parameter 1 is not of type 'Node'.");
      return serialize(root, null, new Map([[XML, ['xml']]]), { n: 1 });
    }
  }
  Object.defineProperty(XMLSerializer.prototype, 'serializeToString', { enumerable: true });
  Object.defineProperty(W, 'XMLSerializer', { value: XMLSerializer, writable: true, configurable: true });
})();
