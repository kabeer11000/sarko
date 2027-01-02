(function () {
  // CSS animation/transition events. Rust (anim/mod.rs) calls __sarko_anim(timeline ms, events json)
  // after each frame whose animations fired events. Web Animations (Animation,
  // KeyframeEffect, element.animate(), document.timeline) are anim/effect.js and waapi.js,
  // the CSSAnimation / CSSTransition objects of getAnimations() anim/css.js.
  if (globalThis.__sarko_anim) return;
  const node = globalThis.__sarko_wrap; // also for an element that left the document
  globalThis.__sarko_anim_node = node; // css.js

  // Called by Rust after each frame whose animations fired events: timeline time (ms) and
  // the events [[node id, type, name, elapsed s, pseudo], ...].
  globalThis.__sarko_anim = (t, json) => {
    if (!json) return 0;
    for (const [id, type, name, elapsed, pseudo] of JSON.parse(json)) {
      if (name.startsWith('__sarko_wa')) continue; // Web Animations samplers (anim/waapi.js)
      const el = node(id);
      if (!el) continue;
      globalThis.__sarko_css_event(id, type, name, pseudo);
      if (type === '__sarko_gone') continue;
      const trans = type.startsWith('transition');
      const ev = new (trans ? globalThis.TransitionEvent : globalThis.AnimationEvent)(type, Object.assign(trans ? { bubbles: true, propertyName: name } : { bubbles: true, animationName: name }, { elapsedTime: elapsed, pseudoElement: pseudo }));
      ev.isTrusted = true;
      try { el.dispatchEvent(ev); } catch (e) { console.error(String(e)); }
    }
    return 0;
  };
})();
