// DOM Standard (https://dom.spec.whatwg.org/), the members sarko binds natively. Member
// lines are copied from the spec IDL; interfaces list only what is generated today
// (tools/webidl-gen, tasks/bindings.md). Everything else on these interfaces is still
// implemented in boot JS (prelude.js, platform.js).

[Exposed=Window]
interface Node : EventTarget {
  readonly attribute unsigned short nodeType;
  readonly attribute DOMString nodeName;

  readonly attribute Node? parentNode;
  [SameObject] readonly attribute NodeList childNodes;
  readonly attribute Node? firstChild;
  readonly attribute Node? lastChild;
  readonly attribute Node? previousSibling;
  readonly attribute Node? nextSibling;
};

[Exposed=Window]
interface Element : Node {
  DOMString? getAttribute(DOMString qualifiedName);
  [CEReactions] undefined setAttribute(DOMString qualifiedName, DOMString value);
  [CEReactions] undefined removeAttribute(DOMString qualifiedName);
  boolean hasAttribute(DOMString qualifiedName);
};
