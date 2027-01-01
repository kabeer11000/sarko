// sarko's /resources/testdriver-vendor.js (served in place of upstream's by webstd/wpt/serve.rs):
// test_driver.click / send_keys / action_sequence (and bless, which clicks) become input steps
// that the WPT worker (webstd/wpt/child.rs) performs through the engine's input methods
// (input.rs App::pointer_*/key_*), never OS input. Everything else keeps upstream's "not
// implemented" rejection.
//
// Protocol with child.rs (numbers only, read through js::call): queued steps are 6 numbers
// [op, a, b, c, d, batch]; ops 1 move(x, y) 2 down(button) 3 up(button) 4 keydown(code point)
// 5 keyup(code point) 6 pause(ms) 7 wheel(x, y, dx, dy). x/y are viewport CSS pixels. After
// a step whose batch is not 0 the worker calls __sarko_td_done(batch).
(function () {
  var q = [], waiting = {}, nextBatch = 1;
  self.__sarko_td_len = function () { return q.length; };
  self.__sarko_td_at = function (i) { return q[i]; };
  self.__sarko_td_clear = function () { q = []; return 0; };
  self.__sarko_td_done = function (b) {
    var r = waiting[b];
    delete waiting[b];
    if (r) r();
    return 0;
  };
  // The worker reads only the test page's queue: a same-origin frame queues its steps there,
  // with pointer positions moved into the top viewport.
  function run(steps) {
    var host = null, ox = 0, oy = 0;
    try {
      for (var w = window; w !== w.parent && w.frameElement; w = w.parent) {
        var r = w.frameElement.getBoundingClientRect();
        ox += r.left + w.frameElement.clientLeft;
        oy += r.top + w.frameElement.clientTop;
        host = w.parent;
      }
    } catch (e) { host = null; }
    if (host && host.__sarko_td_run) {
      return host.__sarko_td_run(steps.map(function (s) { return s[0] === 1 || s[0] === 7 ? [s[0], s[1] + ox, s[2] + oy, s[3], s[4]] : s; }));
    }
    var b = nextBatch++;
    if (!steps.length) steps.push([6, 0, 0, 0, 0]);
    steps.forEach(function (s, i) { q.push(s[0], s[1], s[2], s[3], s[4], i === steps.length - 1 ? b : 0); });
    return new Promise(function (resolve) { waiting[b] = resolve; });
  }
  self.__sarko_td_run = run;
  function center(el) {
    var r = el.getBoundingClientRect();
    return [r.left + r.width / 2, r.top + r.height / 2];
  }
  function keySteps(keys) {
    var steps = [];
    for (var ch of String(keys)) {
      var cp = ch.codePointAt(0);
      steps.push([4, cp, 0, 0, 0], [5, cp, 0, 0, 0]);
    }
    return steps;
  }
  // WebDriver actions: sources run tick by tick; a tick lasts as long as its longest pause.
  function flatten(sources) {
    var steps = [], px = 0, py = 0, len = 0;
    sources.forEach(function (s) { len = Math.max(len, (s.actions || []).length); });
    for (var i = 0; i < len; i++) {
      var pause = 0;
      sources.forEach(function (src) {
        var a = (src.actions || [])[i];
        if (!a) return;
        if (a.type === 'pause') {
          pause = Math.max(pause, a.duration || 0);
        } else if (src.type === 'pointer' && a.type === 'pointerMove') {
          var x = a.x || 0, y = a.y || 0, o = a.origin;
          if (o === 'pointer') { x += px; y += py; }
          else if (o && o !== 'viewport') { var c = center(o); x += c[0]; y += c[1]; }
          px = x; py = y;
          steps.push([1, x, y, 0, 0]);
          pause = Math.max(pause, a.duration || 0);
        } else if (src.type === 'pointer' && (a.type === 'pointerDown' || a.type === 'pointerUp')) {
          steps.push([a.type === 'pointerDown' ? 2 : 3, a.button || 0, 0, 0, 0]);
        } else if (src.type === 'key' && (a.type === 'keyDown' || a.type === 'keyUp')) {
          steps.push([a.type === 'keyDown' ? 4 : 5, String(a.value).codePointAt(0), 0, 0, 0]);
        } else if (src.type === 'wheel' && a.type === 'scroll') {
          var wx = a.x || 0, wy = a.y || 0;
          if (a.origin && a.origin !== 'viewport') { var w = center(a.origin); wx += w[0]; wy += w[1]; }
          steps.push([7, wx, wy, a.deltaX || 0, a.deltaY || 0]);
        }
      });
      if (pause) steps.push([6, pause, 0, 0, 0]);
    }
    return steps;
  }
  var t = window.test_driver_internal;
  t.in_automation = true;
  // What the page itself can delete (no HttpOnly cookie, the default paths).
  t.delete_all_cookies = async function () {
    // Every path that can have shown a cookie here: each prefix of ours, with and without "/".
    var paths = ['/'], at = '';
    location.pathname.split('/').slice(1).forEach(function (part) { at += '/' + part; paths.push(at, at + '/'); });
    document.cookie.split('; ').forEach(function (c) {
      var eq = c.indexOf('='), name = eq < 0 ? '' : c.slice(0, eq);
      paths.forEach(function (p) { document.cookie = name + '=; Max-Age=0; path=' + p; });
    });
  };
  t.click = function (element, coords) {
    return run([[1, coords.x, coords.y, 0, 0], [2, 0, 0, 0, 0], [3, 0, 0, 0, 0]]);
  };
  t.send_keys = function (element, keys) {
    if (document.activeElement !== element) element.focus();
    return run(keySteps(keys));
  };
  t.action_sequence = function (actions, context) {
    if (context && context !== window) return Promise.reject(new Error('action_sequence: other browsing contexts are not supported'));
    return run(flatten(actions));
  };
})();
