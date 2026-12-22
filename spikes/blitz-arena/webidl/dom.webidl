// DOM Standard (https://dom.spec.whatwg.org/), the members sarko binds natively. Member
// lines are copied from the spec IDL (mixin members such as ParentNode's are listed on the
// interface that includes them); interfaces list only what is generated today
// (tools/webidl-gen, tasks/bindings.md). Everything else on these interfaces is still
// implemented in boot JS (prelude.js, platform.js). Every [CEReactions] member (operations and
// attribute setters) is a hook point: while the realm has custom element definitions or
// MutationObservers its native calls the JS hook (platform.js hook table), which queues the
// reactions and records around the native operation. NodeList and HTMLCollection are
// snapshots (Arrays), as before.

[Exposed=Window]
interface Node : EventTarget {
  readonly attribute unsigned short nodeType;
  [SarkoInterned] readonly attribute DOMString nodeName;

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

  [CEReactions, Throws] Node insertBefore(Node node, Node? child);
  [CEReactions, Throws] Node appendChild(Node node);
  [CEReactions, Throws] Node removeChild(Node child);
};

[Exposed=Window]
interface Element : Node {
  readonly attribute DOMString? prefix;
  [SarkoInterned] readonly attribute DOMString localName;
  [SarkoInterned] readonly attribute DOMString tagName;

  [CEReactions] attribute DOMString id;
  [CEReactions] attribute DOMString className;

  DOMString? getAttribute(DOMString qualifiedName);
  [CEReactions] undefined setAttribute(DOMString qualifiedName, DOMString value);
  [CEReactions] undefined removeAttribute(DOMString qualifiedName);
  boolean hasAttribute(DOMString qualifiedName);

  [Throws] boolean matches(DOMString selectors);
  [Throws] Element? closest(DOMString selectors);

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
