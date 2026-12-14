// webidl-gen: WebIDL -> sarko bindings (tasks/bindings.md).
//
//   node tools/webidl-gen/gen.mjs           regenerate spikes/blitz-arena/src/bindings/generated/*
//   node tools/webidl-gen/gen.mjs --check   exit 1 if the committed output is stale
//
// Reads every .webidl in spikes/blitz-arena/webidl/ and writes, per file <name>.webidl:
//   generated/<name>.rs  one Rust trait per interface (<Iface>Impl, implemented once in
//                  bindings/dom.rs), one engine-neutral native per member
//                  (js::BindFn: (host, args) -> Ret) and the table registered with
//                  js::set_bindings;
//   generated/<name>.js  the JS side: brand check, WebIDL argument conversion and arity check, the
//                  native call, Node results mapped to their wrappers; installs the members on
//                  the existing prototypes with WebIDL property attributes.
// The output is committed (no build script): the build never runs node, and the generated
// diff is reviewable. Hand parser for the WebIDL subset in use; anything else is an error.

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const idlDir = path.join(repo, 'spikes/blitz-arena/webidl');
const outDir = path.join(repo, 'spikes/blitz-arena/src/bindings/generated');

// ---- parser

function tokenize(src) {
  src = src.replace(/\/\/[^\n]*|\/\*[\s\S]*?\*\//g, ' ');
  const out = [];
  const re = /\s*([A-Za-z_][A-Za-z0-9_]*|-?\d+(?:\.\d+)?|"[^"]*"|[{}()[\];:,<>?=])/y;
  let m, pos = 0;
  while ((m = re.exec(src))) { out.push(m[1]); pos = re.lastIndex; }
  if (src.slice(pos).trim()) throw new Error('webidl: cannot tokenize near: ' + src.slice(pos, pos + 40));
  return out;
}

function parse(src, file) {
  const t = tokenize(src);
  let i = 0;
  const peek = () => t[i];
  const next = () => t[i++];
  const expect = (x) => { const v = next(); if (v !== x) throw new Error(`${file}: expected '${x}', got '${v}' (token ${i})`); return v; };
  const extAttrs = () => {
    const out = {};
    if (peek() !== '[') return out;
    next();
    while (peek() !== ']') {
      const k = next();
      let v = true;
      if (peek() === '=') { next(); v = next(); }
      out[k] = v;
      if (peek() === ',') next();
    }
    next();
    return out;
  };
  const type = () => {
    let name = next();
    if (name === 'unsigned') name += ' ' + next();
    let inner = null;
    if (name === 'sequence') { expect('<'); inner = type(); expect('>'); }
    let nullable = false;
    if (peek() === '?') { next(); nullable = true; }
    return { name, inner, nullable };
  };
  const ifaces = [];
  while (i < t.length) {
    const ext = extAttrs();
    const kw = next();
    if (kw !== 'interface') throw new Error(`${file}: unsupported definition '${kw}'`);
    const name = next();
    let parent = null;
    if (peek() === ':') { next(); parent = next(); }
    expect('{');
    const members = [];
    while (peek() !== '}') {
      const mext = extAttrs();
      let readonly = false;
      if (peek() === 'readonly') { next(); readonly = true; }
      if (peek() === 'attribute') {
        next();
        const ty = type();
        const mname = next();
        expect(';');
        if (!readonly) throw new Error(`${file}: ${name}.${mname}: writable attributes are not supported yet`);
        members.push({ kind: 'getter', name: mname, type: ty, ext: mext, args: [] });
        continue;
      }
      const ty = type();
      const mname = next();
      expect('(');
      const args = [];
      while (peek() !== ')') {
        extAttrs();
        if (peek() === 'optional') throw new Error(`${file}: ${name}.${mname}: optional arguments are not supported yet`);
        args.push({ type: type(), name: next() });
        if (peek() === ',') next();
      }
      next();
      expect(';');
      members.push({ kind: 'method', name: mname, type: ty, ext: mext, args });
    }
    next();
    expect(';');
    ifaces.push({ name, parent, ext, members });
  }
  return ifaces;
}

// ---- types

const snake = (s) => s.replace(/[A-Z]/g, (c) => '_' + c.toLowerCase());
const isNode = (ty) => ty.name === 'Node';
const isNodeList = (ty) => ty.name === 'NodeList' || (ty.name === 'sequence' && isNode(ty.inner));

// Rust parameter type for an argument (the JS side has already converted it).
function rustArg(ty) {
  if (ty.name === 'DOMString' && !ty.nullable) return '&str';
  throw new Error('unsupported argument type ' + JSON.stringify(ty));
}
// Rust expression reading argument `k` (k >= 1; 0 is `this`).
function rustArgRead(ty, k) {
  if (ty.name === 'DOMString' && !ty.nullable) return `a.get(${k}).map_or("", Arg::str)`;
  throw new Error('unsupported argument type ' + JSON.stringify(ty));
}
// Rust return type of the trait method and the conversion of its result to `Ret`.
function rustRet(ty) {
  const n = ty.name;
  if (n === 'undefined') return ['()', (e) => `${e};
    Ret::Undef`];
  if (n === 'boolean' && !ty.nullable) return ['bool', (e) => `Ret::Bool(${e})`];
  if (n === 'unsigned short' && !ty.nullable) return ['u16', (e) => `Ret::Num(${e} as f64)`];
  if (n === 'DOMString') return ty.nullable ? ['Option<String>', (e) => `${e}.map_or(Ret::Null, Ret::Str)`] : ['String', (e) => `Ret::Str(${e})`];
  if (isNode(ty) && ty.nullable) return ['Option<Id>', (e) => `${e}.map_or(Ret::Null, Ret::Num)`];
  if (isNodeList(ty) && !ty.nullable) return ['Vec<Id>', (e) => `Ret::List(${e})`];
  throw new Error('unsupported return type ' + JSON.stringify(ty));
}
// JS: WebIDL conversion of an argument value.
function jsArg(ty, v) {
  if (ty.name === 'DOMString' && !ty.nullable) return '`${' + v + '}`'; // ToString; throws on Symbol
  throw new Error('unsupported argument type ' + JSON.stringify(ty));
}
// JS: result of the native call `e` mapped to the JS value.
function jsRet(ty, e) {
  if (isNode(ty)) return `wrap(${e})`;
  if (isNodeList(ty)) return `${e}.map(wrap)`;
  return e;
}

// ---- emitters

function emitRust(file, ifaces) {
  const L = [];
  L.push(`// Generated by tools/webidl-gen/gen.mjs from spikes/blitz-arena/webidl/${file}. Do not edit.`);
  L.push('');
  L.push('use super::super::{dom::Dom, illegal, this_id, Id};');
  L.push('use crate::js::{Arg, Binding, Ret};');
  L.push('use std::ffi::c_void;');
  const table = [];
  for (const I of ifaces) {
    L.push('');
    L.push(`/// interface ${I.name}${I.parent ? ' : ' + I.parent : ''}. \`this\` is the node's JS id (0 = the document).`);
    L.push(`pub trait ${I.name}Impl {`);
    for (const m of I.members) {
      const [rt] = rustRet(m.type);
      const params = ['&mut self', 'this: Id', ...m.args.map((a) => `${snake(a.name)}: ${rustArg(a.type)}`)].join(', ');
      L.push(`    /// ${idlLine(m)}`);
      L.push(`    fn ${snake(m.name)}(${params})${rt === '()' ? '' : ' -> ' + rt};`);
    }
    L.push('}');
  }
  for (const I of ifaces) {
    for (const m of I.members) {
      const fname = `${snake(I.name)}_${snake(m.name)}`.replace(/^_/, '');
      const [, conv] = rustRet(m.type);
      const call = `${I.name}Impl::${snake(m.name)}(&mut d, this${m.args.map((a, k) => ', ' + rustArgRead(a.type, k + 1)).join('')})`;
      L.push('');
      L.push(`fn ${fname}(h: *mut c_void, a: &[Arg]) -> Ret {`);
      L.push('    let Some(this) = a.first().and_then(this_id) else { return illegal() };');
      L.push('    let mut d = Dom::of(h);');
      L.push(`    ${conv(call)}`);
      L.push('}');
      table.push({ key: `${I.name}_${m.name}`, nargs: m.args.length + 1, fname });
    }
  }
  L.push('');
  L.push('/// Index = position of the native on the bindings object (js::set_bindings).');
  L.push(`pub static TABLE: [Binding; ${table.length}] = [`);
  for (const e of table) L.push(`    Binding { name: c"${e.key}", nargs: ${e.nargs}, f: ${e.fname} },`);
  L.push('];');
  return L.join('\n') + '\n';
}

function idlLine(m) {
  const ty = (t) => (t.inner ? `${t.name}<${ty(t.inner)}>` : t.name) + (t.nullable ? '?' : '');
  if (m.kind === 'getter') return `readonly attribute ${ty(m.type)} ${m.name}`;
  return `${ty(m.type)} ${m.name}(${m.args.map((a) => ty(a.type) + ' ' + a.name).join(', ')})`;
}

function emitJs(file, ifaces) {
  const L = [];
  L.push(`// Generated by tools/webidl-gen/gen.mjs from spikes/blitz-arena/webidl/${file}. Do not edit.`);
  L.push('// Installs the natively bound members on the existing prototypes (bindings/mod.rs runs it');
  L.push('// right after prelude.js: __sarko_bind(1) for everything, then __sarko_bind(2) after');
  L.push('// platform.js to re-apply accessors that platform.js redefines). Brand checks, WebIDL');
  L.push('// conversions and arity checks are here, in JS, where the JIT inlines them.');
  L.push('(function () {');
  L.push('  const B = globalThis.__sarko_b, wrap = globalThis.__sarko_dom.wrap;');
  L.push('  delete globalThis.__sarko_b;');
  L.push("  const illegal = () => new TypeError('Illegal invocation');");
  L.push('  const ifaces = [');
  for (const I of ifaces) {
    const below = (n) => ifaces.filter((J) => J.parent === n).flatMap((J) => [J.name, ...below(J.name)]);
    const subs = below(I.name).map((n) => `'${n}'`);
    L.push(`    ['${I.name}', [${subs.join(', ')}], {`);
    for (const m of I.members) {
      const key = `${I.name}_${m.name}`;
      const native = `B.${key}(${['id', ...m.args.map((a) => jsArg(a.type, a.name))].join(', ')})`;
      if (m.kind === 'getter') {
        L.push(`      get ${m.name}() { const id = this.__id; if (id === undefined) throw illegal(); return ${jsRet(m.type, native)}; },`);
      } else {
        const n = m.args.length;
        // Only a missing (undefined) last required argument can mean too few: the common path
        // never touches `arguments`.
        const arity = n ? `if (${m.args[n - 1].name} === undefined && arguments.length < ${n}) throw new TypeError("Failed to execute '${m.name}' on '${I.name}': ${n} argument${n > 1 ? 's' : ''} required, but only " + arguments.length + ' present.'); ` : '';
        L.push(`      ${m.name}(${m.args.map((a) => a.name).join(', ')}) { const id = this.__id; if (id === undefined) throw illegal(); ${arity}return ${jsRet(m.type, native)}; },`);
      }
    }
    L.push('    }],');
  }
  L.push('  ];');
  L.push('  // WebIDL: members are enumerable and configurable, operations writable. A member moves');
  L.push("  // to its interface's prototype: same-named own properties of sub-interface prototypes");
  L.push('  // (older boot JS versions) are removed so they do not shadow it.');
  L.push('  Object.defineProperty(globalThis, \'__sarko_bind\', { configurable: true, value: (phase) => {');
  L.push('    for (const [name, subs, members] of ifaces) {');
  L.push('      const P = globalThis[name].prototype;');
  L.push('      for (const [k, d] of Object.entries(Object.getOwnPropertyDescriptors(members))) {');
  L.push('        if (phase === 2 && !d.get) continue;');
  L.push('        d.enumerable = true;');
  L.push('        Object.defineProperty(P, k, d);');
  L.push('        for (const s of subs) if (Object.prototype.hasOwnProperty.call(globalThis[s].prototype, k)) delete globalThis[s].prototype[k];');
  L.push('      }');
  L.push('    }');
  L.push('    if (phase === 2) delete globalThis.__sarko_bind;');
  L.push('  } });');
  L.push('})();');
  return L.join('\n') + '\n';
}

// ---- main

const check = process.argv.includes('--check');
let stale = [];
const files = fs.readdirSync(idlDir).filter((f) => f.endsWith('.webidl')).sort();
for (const f of files) {
  const ifaces = parse(fs.readFileSync(path.join(idlDir, f), 'utf8'), f);
  const base = f.replace(/\.webidl$/, '');
  for (const [name, text] of [[base + '.rs', emitRust(f, ifaces)], [base + '.js', emitJs(f, ifaces)]]) {
    const p = path.join(outDir, name);
    const old = fs.existsSync(p) ? fs.readFileSync(p, 'utf8').replace(/\r\n/g, '\n') : null;
    if (old === text) continue;
    if (check) stale.push(name);
    else { fs.mkdirSync(outDir, { recursive: true }); fs.writeFileSync(p, text); console.log('wrote', path.relative(repo, p)); }
  }
}
if (check && stale.length) { console.error('webidl-gen: stale output (run node tools/webidl-gen/gen.mjs): ' + stale.join(', ')); process.exit(1); }
if (check) console.log('webidl-gen: output up to date');
