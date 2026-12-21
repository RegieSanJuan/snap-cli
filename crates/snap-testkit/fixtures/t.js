// Out-of-band ground truth for the benchmark.
//
// With a `t` query parameter, a page records input events and handler calls.
// Frames pass theirs up to the top document, and the top document hands the
// whole log to the fixture server when the harness asks. Only the top document
// talks to the server: it holds one pending request, started at load, and
// makes no request during an action. A request per frame would use up the
// browser's connections to the host and stall the page's own loading.
// Without `t` nothing is recorded, so latency pages are not perturbed.
(function () {
  var q = new URLSearchParams(location.search), T = q.get('t'), F = q.get('f') || 'top', L = [];
  var top = window === window.top;
  function record(entry) {
    if (top) L.push(entry); else window.parent.postMessage({ snapEvent: entry }, '*');
  }
  window.ev = function (name) { if (T) record(F + ':' + name); };
  if (!T) return;
  // Relay what child frames report, at every level, until it reaches the top.
  window.addEventListener('message', function (e) {
    if (e.data && typeof e.data.snapEvent === 'string') record(e.data.snapEvent);
  });
  ['click', 'input', 'change', 'keydown', 'submit'].forEach(function (kind) {
    document.addEventListener(kind, function (e) {
      var target = e.target;
      record(F + ':' + kind + ':' + (target.id || target.tagName.toLowerCase()));
    }, true);
  });
  if (!top) { record(F + ':loaded'); return; }
  var who = 't=' + encodeURIComponent(T) + '&f=top', pending = null, hidden = false;
  function poll() {
    if (hidden) return;
    pending = new AbortController();
    fetch('/poll?' + who, { signal: pending.signal }).then(function (r) { return r.text(); }).then(function (answer) {
      if (answer !== 'flush') return;
      // Let reports already on their way up from child frames arrive first.
      return new Promise(function (done) { setTimeout(done, 30); }).then(function () {
        return fetch('/log?' + who + '&e=' + encodeURIComponent(L.join(',')));
      });
    }).then(poll, function () { if (!hidden) setTimeout(poll, 500); });
  }
  // A page that is navigated away from may be kept in the back/forward cache.
  // Its pending request would then keep a connection to the host, and a few
  // such pages would use up every connection and stall the next navigation.
  window.addEventListener('pagehide', function () { hidden = true; if (pending) pending.abort(); });
  window.addEventListener('pageshow', function (e) { if (e.persisted) { hidden = false; poll(); } });
  poll();
})();
