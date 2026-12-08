(function () {
  var left = 100, busy = false, send = window.fetch && window.fetch.bind(window);
  if (!send) return;
  function text(v) {
    if (typeof v === "string") return v;
    if (v instanceof Error) return v.name + ": " + v.message;
    try { return JSON.stringify(v) || String(v); } catch (e) { return String(v); }
  }
  function report(level, args, stack, source) {
    if (left <= 0 || busy) return;
    left--; busy = true;
    try {
      send("/__paddock/js", { method: "POST", keepalive: true, body: JSON.stringify({
        level: level, message: Array.prototype.map.call(args, text).join(" ").slice(0, 4000),
        stack: String(stack || "").slice(0, 6000), source: String(source || "").slice(0, 500),
        url: (location.origin + location.pathname).slice(0, 500)
      }) }).catch(function () {});
    } catch (e) {}
    busy = false;
  }
  ["log", "info", "warn", "error", "debug"].forEach(function (level) {
    var real = console[level];
    console[level] = function () {
      var err = Array.prototype.find.call(arguments, function (a) { return a instanceof Error; });
      report(level, arguments, err && err.stack);
      return real.apply(console, arguments);
    };
  });
  window.addEventListener("error", function (e) {
    var t = e.target;
    if (t && t !== window) report("error", ["Failed to load " + (t.src || t.href || t.tagName)]);
    else report("error", [e.message], e.error && e.error.stack, e.filename + ":" + e.lineno + ":" + e.colno);
  }, true);
  window.addEventListener("unhandledrejection", function (e) {
    report("error", ["Unhandled rejection:", e.reason], e.reason && e.reason.stack);
  });
})();
