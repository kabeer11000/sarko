// sarko's /resources/testharnessreport.js (served in place of upstream's by webstd/wpt/serve.rs and
// scripts/wpt/wptserve.sh): the results go into the page as JSON (#__wpt) for the runner.
setup({ output: false });
add_completion_callback(function (tests, status) {
  var pass = 0, out = [];
  var S = ['PASS', 'FAIL', 'TIMEOUT', 'NOTRUN', 'PRECONDITION_FAILED'];
  var H = ['OK', 'ERROR', 'TIMEOUT', 'PRECONDITION_FAILED'];
  for (var i = 0; i < tests.length; i++) {
    var t = tests[i];
    if (t.status === 0) pass++;
    out.push({ name: String(t.name), status: S[t.status] || 'FAIL', message: t.message == null ? null : String(t.message).slice(0, 500) });
  }
  var pre = document.createElement('pre');
  pre.id = '__wpt';
  pre.textContent = JSON.stringify({ status: H[status.status] || 'ERROR', message: status.message == null ? null : String(status.message).slice(0, 500), subtests: out });
  (document.body || document.documentElement).appendChild(pre);
  document.title = 'WPT DONE ' + pass + '/' + tests.length;
});
