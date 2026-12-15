// DOM Standard (https://dom.spec.whatwg.org/), the members sarko binds natively. Member
// lines are copied from the spec IDL (mixin members such as ParentNode's are listed on the
// interface that includes them); interfaces list only what is generated today
// (tools/webidl-gen, tasks/bindings.md). Everything else on these interfaces is still
// implemented in boot JS (prelude.js, platform.js). A writable [CEReactions] attribute gets a
// native getter; its setter stays in boot JS, where the custom element and MutationObserver
// hooks wrap it. NodeList and HTMLCollection are snapshots (Arrays), as before.

[Exposed=Window]
interface Node : EventTarget {
  readonly attribute unsigned short nodeType;
  readonly attribute DOMString nodeName;

  readonly attribute Node? parentNode;
  readonly attribute Element? parentElement;
  boolean hasChildNodes();
  [SameObject] readonly attribute NodeList childNodes;
  readonly attribute Node? firstChild;
  readonly attribute Node? lastChild;
  readonly attribute Node? previousSibling;
  readonly attribute Node? nextSibling;

  [CEReactions] attribute DOMString? textContent;

  boolean contains(Node? other);
};

[Exposed=Window]
interface Element : Node {
  readonly attribute DOMString? prefix;
  readonly attribute DOMString localName;
  readonly attribute DOMString tagName;

  [CEReactions] attribute DOMString id;
  [CEReactions] attribute DOMString className;

  DOMString? getAttribute(DOMString qualifiedName);
  [CEReactions] undefined setAttribute(DOMString qualifiedName, DOMString value);
  [CEReactions] undefined removeAttribute(DOMString qualifiedName);
  boolean hasAttribute(DOMString qualifiedName);

  [Throws] boolean matches(DOMString selectors);

  // ParentNode
  [SameObject] readonly attribute HTMLCollection children;
  readonly attribute Element? firstElementChild;
  readonly attribute Element? lastElementChild;
  readonly attribute unsigned long childElementCount;
  [Throws] Element? querySelector(DOMString selectors);
  [Throws] NodeList querySelectorAll(DOMString selectors);

  // NonDocumentTypeChildNode
  readonly attribute Element? previousElementSibling;
  readonly attribute Element? nextElementSibling;
};
