// webidl-gen: WebIDL -> sarko bindings (tasks/bindings.md).
//
//   node tools/webidl-gen/gen.mjs           regenerate spikes/blitz-arena/src/bindings/generated/*
//   node tools/webidl-gen/gen.mjs --check   exit 1 if the committed output is stale
//
// Reads every .webidl in spikes/blitz-arena/webidl/ and writes generated/<name>.rs: one Rust
// trait per interface (<Iface>Impl, implemented once in bindings/dom.rs) and, per member, a
// SpiderMonkey JIT op (argument conversion, call, result conversion through bindings/sm.rs),
// its JSJitInfo, and the JSPropertySpec/JSFunctionSpec tables installed on the prototypes.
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
        // A writable attribute gets a native setter too. Writable attributes are [CEReactions]
        // here: the setter is a hook point (see `hookCheck` below).
        if (!readonly && !mext.CEReactions) throw new Error(`${file}: ${name}.${mname}: writable attributes need [CEReactions]`);
        members.push({ kind: 'getter', name: mname, type: ty, ext: mext, args: [], readonly });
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
const isNode = (ty) => ty.name === 'Node' || ty.name === 'Element';
const isNodeList = (ty) => ty.name === 'NodeList' || (ty.name === 'sequence' && isNode(ty.inner));

// Rust parameter type of an argument.
function rustArg(ty) {
  if (ty.name === 'DOMString') return ty.nullable ? 'Option<&str>' : '&str';
  if (isNode(ty)) return ty.nullable ? 'Option<Id>' : 'Id';
  throw new Error('unsupported argument type ' + JSON.stringify(ty));
}
// Rust return type of the trait method (converted to JS by sm.rs ToJs).
function rustRet(ty) {
  const n = ty.name;
  if (n === 'undefined') return '()';
  if (n === 'boolean' && !ty.nullable) return 'bool';
  if (n === 'unsigned short' && !ty.nullable) return 'u16';
  if (n === 'unsigned long' && !ty.nullable) return 'u32';
  if (n === 'DOMString') return ty.nullable ? 'Option<String>' : 'String';
  if (isNode(ty)) return ty.nullable ? 'Option<Id>' : 'Id';
  if (isNodeList(ty) && !ty.nullable) return 'Vec<Id>';
  if (ty.name === 'HTMLCollection' && !ty.nullable) return 'Collection';
  throw new Error('unsupported return type ' + JSON.stringify(ty));
}
// JSJitInfo kind: getters of primitives are pure reads of DOM state (Ion may hoist and CSE
// them); anything returning nodes may run JS (reflector creation) and arguments may run JS
// (ToString), so those are effectful.
function jitKind(m) {
  if (m.kind !== 'getter' || m.ext.Throws) return 'Kind::Effectful';
  const n = m.type.name;
  if (n === 'unsigned short' && !m.type.nullable) return 'Kind::Pure(JSValueType::JSVAL_TYPE_INT32)';
  if (n === 'DOMString' && !m.type.nullable) return 'Kind::Pure(JSValueType::JSVAL_TYPE_STRING)';
  return 'Kind::Effectful';
}

// ---- emitter

function emitRust(file, ifaces) {
  const L = [];
  const depthOf = (I) => { let d = 0; for (let p = I.parent; ifaces.some((J) => J.name === p); p = ifaces.find((J) => J.name === p).parent) d++; return d; };
  const upper = (I) => snake(I.name).replace(/^_/, '').toUpperCase();
  // Hook points: every [CEReactions] member (operations and attribute setters), numbered in
  // file order. sm.rs keeps one JS hook function per number and realm (platform.js hook table).
  const hooks = [];
  for (const I of ifaces) for (const m of I.members) if (m.ext.CEReactions) hooks.push(`${I.name}.${m.name}`);
  const hookOf = (I, m) => hooks.indexOf(`${I.name}.${m.name}`);
  L.push(`// Generated by tools/webidl-gen/gen.mjs from spikes/blitz-arena/webidl/${file}. Do not edit.`);
  L.push('');
  L.push('use super::super::sm::{self as rt, Kind, MArgs, Table};');
  L.push('#[allow(unused_imports)]');
  L.push('use super::super::sm::{Collection, DomErr, Name};');
  L.push('use super::super::Id;');
  L.push('use mozjs::jsapi::{HandleObject, JSContext, JSFunctionSpec, JSJitGetterCallArgs, JSJitInfo, JSJitMethodCallArgs, JSJitSetterCallArgs, JSPropertySpec, JSValueType};');
  L.push('use mozjs::rooted;');
  L.push('use std::ffi::{c_void, CStr};');
  L.push('');
  L.push('/// The hook points ([CEReactions] members), by number: platform.js registers a JS function');
  L.push('/// per name (`__sarko_b.observe`), which the natives call while the realm is observed.');
  L.push(`pub static HOOK_NAMES: [&CStr; ${hooks.length}] = [${hooks.map((h) => `c"${h}"`).join(', ')}];`);
  for (const I of ifaces) {
    L.push('');
    L.push(`/// interface ${I.name}${I.parent ? ' : ' + I.parent : ''}. \`this\` is the node's JS id (0 = the document).`);
    L.push(`pub trait ${I.name}Impl {`);
    for (const m of I.members) {
      // [SarkoInterned] DOMString: a node name built from atoms, interned per realm (convert.rs Name).
      let rt = m.ext.SarkoInterned ? 'Name' : rustRet(m.type);
      if (m.ext.Throws) rt = `Result<${rt}, DomErr>`;
      const params = ['&mut self', 'this: Id', ...m.args.map((a) => `${snake(a.name)}: ${rustArg(a.type)}`)].join(', ');
      L.push(`    /// ${idlLine(m)}`);
      L.push(`    fn ${snake(m.name)}(${params})${rt === '()' ? '' : ' -> ' + rt};`);
      if (m.kind === 'getter' && !m.readonly) L.push(`    fn set_${snake(m.name)}(&mut self, this: Id, value: ${rustArg(m.type)});`);
    }
    L.push('}');
  }
  // What a hook point's reactions and records depend on (bindings/hooks.rs `needs`).
  const hookKind = (m) => 'rt::Hook::' + ({ textContent: 'Text', insertBefore: 'Insert', appendChild: 'Insert', removeChild: 'Remove' }[m.name] ?? 'Attr');
  // String argument conversion: rooted, linear; `nullable` maps null to None.
  const strArg = (k, v, nullable) => {
    if (!nullable) return [`        rooted!(in(cx) let s${k} = rt::str_arg(cx, ${v}));`, `        if s${k}.get().is_null() { return false; }`];
    return [`        let n${k} = ${v}.is_null_or_undefined();`, `        rooted!(in(cx) let s${k} = if n${k} { std::ptr::null_mut() } else { rt::str_arg(cx, ${v}) });`, `        if !n${k} && s${k}.get().is_null() { return false; }`];
  };
  const borrow = (k, name, nullable, body) => nullable
    ? `if n${k} { let ${name} = None; ${body} } else { rt::chars(cx, s${k}.get(), |${name}| { let ${name} = Some(${name}); ${body} }) }`
    : `rt::chars(cx, s${k}.get(), |${name}| ${body})`;
  for (const I of ifaces) {
    const proto = `rt::PROTO_${I.name.toUpperCase()}`, depth = depthOf(I);
    const props = [], methods = [];
    for (const m of I.members) {
      const base = `${snake(I.name)}_${snake(m.name)}`.replace(/^_/, '');
      const INFO = base.toUpperCase();
      const call = `${I.name}Impl::${snake(m.name)}(d, id${m.args.map((a) => ', ' + snake(a.name)).join('')})`;
      const h = hookOf(I, m);
      L.push('');
      if (m.kind === 'getter') {
        L.push(`unsafe extern "C" fn ${base}(cx: *mut JSContext, obj: HandleObject, this: *mut c_void, args: JSJitGetterCallArgs) -> bool {`);
        L.push(`    unsafe { rt::run(cx, obj, this, args.rval(), |d, id| ${call}) }`);
        L.push('}');
        L.push(`static ${INFO}: JSJitInfo = rt::getter_info(${base}, ${proto}, ${depth}, ${jitKind(m)});`);
        if (m.readonly) { props.push(`rt::prop(c"${m.name}", &${INFO}, true)`); continue; }
        // The setter: a hook point (rt::hooked_set), then the conversion and the native write.
        L.push(`unsafe extern "C" fn ${base}_set(cx: *mut JSContext, obj: HandleObject, this: *mut c_void, args: JSJitSetterCallArgs) -> bool {`);
        L.push('    unsafe {');
        L.push('        let v = args.get(0);');
        L.push(`        if let Some(ok) = rt::hooked_set(cx, obj, ${h}, ${hookKind(m)}, v) { return ok; }`);
        L.push(...strArg(0, 'v.get()', m.type.nullable));
        L.push(`        let r = ${borrow(0, 'value', m.type.nullable, `rt::apply(obj, this, |d, id| ${I.name}Impl::set_${snake(m.name)}(d, id, value))`)};`);
        L.push('        rt::finish_set(cx, obj, r)');
        L.push('    }');
        L.push('}');
        L.push(`static ${INFO}_SET: JSJitInfo = rt::setter_info(${base}_set, ${proto}, ${depth});`);
        props.push(`rt::prop_rw(c"${m.name}", &${INFO}, &${INFO}_SET, true)`);
        continue;
      }
      const n = m.args.length;
      L.push(`unsafe extern "C" fn ${base}(cx: *mut JSContext, obj: HandleObject, this: *mut c_void, args: *const JSJitMethodCallArgs) -> bool {`);
      L.push('    unsafe {');
      L.push('        let a = MArgs::of(args);');
      // A hook point: where something observes it, the JS hook runs instead (it calls back through B.raw).
      if (h >= 0) L.push(`        let raw = rt::take_raw(obj);`, `        if !raw && rt::needs(obj, ${hookKind(m)}, a.get(0)) { if let Some(ok) = rt::hooked(cx, obj, ${h}, &a) { return ok; } }`);
      if (n) L.push(`        if !rt::need(cx, &a, ${n}, "${m.name}", "${I.name}") { return false; }`);
      // WebIDL converts every argument, left to right, before the operation runs; strings are
      // rooted and linear, then borrowed (nothing can GC while they are borrowed).
      m.args.forEach((arg, k) => {
        if (arg.type.name === 'DOMString') {
          L.push(...strArg(k, `a.get(${k})`, arg.type.nullable));
        } else {
          const conv = arg.type.nullable ? 'node_arg' : 'node_arg_req';
          L.push(`        let Some(${snake(arg.name)}) = rt::${conv}(cx, a.get(${k}), "${m.name}", "${I.name}") else { return false };`);
          // A node of another document: the hook adopts it first (prelude.js adopt).
          if (h >= 0 && k === 0 && !arg.type.nullable) L.push(`        if !raw && ${snake(arg.name)} == rt::FOREIGN { if let Some(ok) = rt::hooked(cx, obj, ${h}, &a) { return ok; } }`);
        }
      });
      let body = `rt::apply(obj, this, |d, id| ${call})`;
      for (let k = n - 1; k >= 0; k--) {
        const arg = m.args[k];
        if (arg.type.name === 'DOMString') body = borrow(k, snake(arg.name), arg.type.nullable, body);
      }
      L.push(`        let r = ${body};`);
      if (h >= 0) L.push('        rt::mutated(obj);');
      L.push('        rt::finish(cx, r, a.rval())');
      L.push('    }');
      L.push('}');
      L.push(`static ${INFO}: JSJitInfo = rt::method_info(${base}, ${proto}, ${depth}, ${jitKind(m)});`);
      methods.push(`rt::method(c"${m.name}", &${INFO}, ${n})`);
    }
    L.push('');
    L.push(`static ${upper(I)}_PROPS: Table<[JSPropertySpec; ${props.length + 1}]> = Table([`);
    for (const p of props) L.push(`    ${p},`);
    L.push('    rt::PROP_END,');
    L.push(']);');
    L.push(`static ${upper(I)}_METHODS: Table<[JSFunctionSpec; ${methods.length + 1}]> = Table([`);
    for (const p of methods) L.push(`    ${p},`);
    L.push('    rt::FN_END,');
    L.push(']);');
  }
  L.push('');
  L.push('/// Installed on `globalThis[name].prototype` by sm.rs `install` (called by prelude.js).');
  L.push(`pub static INTERFACES: Table<[(&CStr, &[JSPropertySpec], &[JSFunctionSpec]); ${ifaces.length}]> = Table([`);
  for (const I of ifaces) L.push(`    (c"${I.name}", &${upper(I)}_PROPS.0, &${upper(I)}_METHODS.0),`);
  L.push(']);');
  return L.join('\n') + '\n';
}

function idlLine(m) {
  const ty = (t) => (t.inner ? `${t.name}<${ty(t.inner)}>` : t.name) + (t.nullable ? '?' : '');
  if (m.kind === 'getter') return `${m.readonly ? 'readonly ' : ''}attribute ${ty(m.type)} ${m.name}`;
  return `${ty(m.type)} ${m.name}(${m.args.map((a) => ty(a.type) + ' ' + a.name).join(', ')})`;
}

// ---- HTML reflected attributes (webidl/html-reflect.json, from import-reflect.mjs)

// HTML Standard: the interface of each element (tags not listed use HTMLElement).
const IFACE = {
  a: "HTMLAnchorElement", area: "HTMLAreaElement", audio: "HTMLAudioElement", base: "HTMLBaseElement", blockquote: "HTMLQuoteElement",
  q: "HTMLQuoteElement", body: "HTMLBodyElement", br: "HTMLBRElement", button: "HTMLButtonElement", canvas: "HTMLCanvasElement",
  caption: "HTMLTableCaptionElement", col: "HTMLTableColElement", colgroup: "HTMLTableColElement", data: "HTMLDataElement",
  datalist: "HTMLDataListElement", del: "HTMLModElement", ins: "HTMLModElement", details: "HTMLDetailsElement", dialog: "HTMLDialogElement",
  dir: "HTMLDirectoryElement", div: "HTMLDivElement", dl: "HTMLDListElement", embed: "HTMLEmbedElement", fieldset: "HTMLFieldSetElement",
  font: "HTMLFontElement", form: "HTMLFormElement", frame: "HTMLFrameElement", frameset: "HTMLFrameSetElement", h1: "HTMLHeadingElement",
  h2: "HTMLHeadingElement", h3: "HTMLHeadingElement", h4: "HTMLHeadingElement", h5: "HTMLHeadingElement", h6: "HTMLHeadingElement",
  head: "HTMLHeadElement", hr: "HTMLHRElement", html: "HTMLHtmlElement", iframe: "HTMLIFrameElement", img: "HTMLImageElement",
  input: "HTMLInputElement", label: "HTMLLabelElement", legend: "HTMLLegendElement", li: "HTMLLIElement", link: "HTMLLinkElement",
  map: "HTMLMapElement", marquee: "HTMLMarqueeElement", menu: "HTMLMenuElement", meta: "HTMLMetaElement", meter: "HTMLMeterElement",
  object: "HTMLObjectElement", ol: "HTMLOListElement", optgroup: "HTMLOptGroupElement", option: "HTMLOptionElement", output: "HTMLOutputElement",
  p: "HTMLParagraphElement", param: "HTMLParamElement", picture: "HTMLPictureElement", pre: "HTMLPreElement", progress: "HTMLProgressElement",
  script: "HTMLScriptElement", select: "HTMLSelectElement", slot: "HTMLSlotElement", source: "HTMLSourceElement", span: "HTMLSpanElement",
  style: "HTMLStyleElement", table: "HTMLTableElement", tbody: "HTMLTableSectionElement", tfoot: "HTMLTableSectionElement",
  thead: "HTMLTableSectionElement", td: "HTMLTableCellElement", th: "HTMLTableCellElement", template: "HTMLTemplateElement",
  textarea: "HTMLTextAreaElement", time: "HTMLTimeElement", title: "HTMLTitleElement", tr: "HTMLTableRowElement", track: "HTMLTrackElement",
  ul: "HTMLUListElement", video: "HTMLVideoElement", undefinedelement: "HTMLUnknownElement",
};

function emitReflect() {
  const p = path.join(idlDir, "html-reflect.json");
  if (!fs.existsSync(p)) return null;
  const d = JSON.parse(fs.readFileSync(p, "utf8"));
  const tags = {};
  for (const [tag, attrs] of Object.entries(d.tags)) {
    // Attributes of tags whose interface is HTMLElement itself would land on every element.
    if (!IFACE[tag] && Object.keys(attrs).length) throw new Error("reflect: no interface for <" + tag + "> with attributes");
    if (IFACE[tag]) tags[tag] = attrs;
  }
  return "// Generated by tools/webidl-gen/gen.mjs from spikes/blitz-arena/webidl/html-reflect.json. Do not edit.\n" +
    "// HTML reflected IDL attributes, installed by src/bindings/reflect.js.\n" +
    "globalThis.__sarko_reflect = " + JSON.stringify({ iface: IFACE, global: d.global, tags }) + ";\n";
}

// ---- main

const check = process.argv.includes('--check');
let stale = [];
const files = fs.readdirSync(idlDir).filter((f) => f.endsWith('.webidl')).sort();
for (const f of files) {
  const ifaces = parse(fs.readFileSync(path.join(idlDir, f), 'utf8'), f);
  const base = f.replace(/\.webidl$/, '');
  for (const [name, text] of [[base + '.rs', emitRust(f, ifaces)]].concat(f === files[0] && emitReflect() ? [['reflect-data.js', emitReflect()]] : [])) {
    const p = path.join(outDir, name);
    const old = fs.existsSync(p) ? fs.readFileSync(p, 'utf8').replace(/\r\n/g, '\n') : null;
    if (old === text) continue;
    if (check) stale.push(name);
    else { fs.mkdirSync(outDir, { recursive: true }); fs.writeFileSync(p, text); console.log('wrote', path.relative(repo, p)); }
  }
}
if (check && stale.length) { console.error('webidl-gen: stale output (run node tools/webidl-gen/gen.mjs): ' + stale.join(', ')); process.exit(1); }
if (check) console.log('webidl-gen: output up to date');
