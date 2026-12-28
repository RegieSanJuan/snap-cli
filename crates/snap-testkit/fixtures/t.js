// Out-of-band ground truth for the benchmark.
//
// With a `t` query parameter, a page records input events and handler calls.
// Frames pass theirs up to the top document, which alone talks to the fixture
// server. A request per frame would use up the browser's connections to the
// host and stall the page's own loading. There are two ways to hand the log
// over:
//
// - By default the top document holds one pending request, started at load,
//   and sends the log each time the harness asks. Used where the harness must
//   read the log while the page is still open.
// - With `d=leave` the page makes no request at all while it is in use and
//   sends the log once, as it is left. Used for latency measurements, so that
//   nothing but the measured command's own work is on the network.
//
// Without `t` nothing is recorded.
(function () {
  var q = new URLSearchParams(location.search), T = q.get('t'), F = q.get('f') || 'top', L = [];
  var top = window === window.top;
  function record(entry) {
    if (top) L.push(entry); else window.parent.postMessage({ snapEvent: entry }, '*');
  }
  window.ev = function (name) { if (T) record(F + ':' + name); };
  window.snapToken = T || '';
  if (!T) return;
  // Relay what child frames report, at every level, until it reaches the top.
  window.addEventListener('message', function (e) {
    if (e.data && typeof e.data.snapEvent === 'string') record(e.data.snapEvent);
  });
  ['click', 'input', 'change', 'keydown', 'submit'].forEach(function (kind) {
    document.addEventListener(kind, function (e) {
      var target = e.target, id = target.id || target.tagName.toLowerCase();
      record(F + ':' + kind + ':' + id);
      // A field marked `data-witness` also reports what it now holds, so each
      // separate input can be told from the one before it.
      if ((kind === 'input' || kind === 'change') && target.hasAttribute && target.hasAttribute('data-witness')) {
        var value = target.type === 'checkbox' ? String(target.checked) : String(target.value);
        record(F + ':value:' + id + ':' + value.replace(/[^A-Za-z0-9_-]/g, '_'));
      }
    }, true);
  });
  if (!top) { record(F + ':loaded'); return; }
  var who = 't=' + encodeURIComponent(T) + '&f=top';
  if (q.get('d') === 'leave') {
    window.addEventListener('pagehide', function () {
      navigator.sendBeacon('/log?' + who + '&g=leave', L.join(','));
    });
    return;
  }
  var pending = null, hidden = false;
  function poll() {
    if (hidden) return;
    pending = new AbortController();
    fetch('/poll?' + who, { signal: pending.signal }).then(function (r) { return r.text(); }).then(function (answer) {
      if (answer.indexOf('flush:') !== 0) return;
      // The reply names the request it answers, so a late or repeated reply
      // cannot be taken for the answer to a newer request.
      var generation = answer.slice(6);
      // Let reports already on their way up from child frames arrive first.
      return new Promise(function (done) { setTimeout(done, 30); }).then(function () {
        return fetch('/log?' + who + '&g=' + generation, { method: 'POST', body: L.join(',') });
      });
    }).then(poll, function () { if (!hidden) setTimeout(poll, 500); });
  }
  // A page that is navigated away from may be kept in the back/forward cache.
  // Its pending request would then keep a connection to the host, and a few
  // such pages would use up every connection and stall the next navigation.
  window.addEventListener('pagehide', function () { hidden = true; if (pending) pending.abort(); });
  window.addEventListener('pageshow', function (e) { if (e.persisted) { hidden = false; poll(); } });
  // A pending fetch can prevent the first BFCache admission.
  if (q.get('d') !== 'restore') poll();
})();
