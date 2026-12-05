function (c) {
  // Paddock debug bar. Self-contained: no network, DOM built node by node, styles only through CSSOM.
  if (window.top !== window || document.getElementById('paddock-debugbar')) return;
  const host = document.createElement('div');
  host.id = 'paddock-debugbar';
  host.style.cssText = 'all:initial;position:fixed;right:12px;bottom:12px;z-index:2147483647;';
  const root = host.attachShadow({ mode: 'open' });
  const box = document.createElement('div');
  box.setAttribute('role', 'complementary');
  box.setAttribute('aria-label', 'Paddock debug bar');
  box.style.cssText = 'font:12px/1.4 ui-monospace,Menlo,monospace;color:#e6e6e6;background:#1b1d23;border:1px solid #3a3d46;border-radius:999px;padding:5px 12px;display:flex;gap:10px;align-items:center;box-shadow:0 2px 10px rgba(0,0,0,.35);max-width:calc(100vw - 24px);flex-wrap:wrap;';
  const chip = (text, warn) => {
    const s = document.createElement('span');
    s.textContent = text;
    s.style.cssText = 'white-space:nowrap;color:' + (warn ? '#ffb454' : '#e6e6e6') + ';';
    box.appendChild(s);
  };
  const num = (v) => (typeof v === 'number' && isFinite(v) ? v : null);
  chip(num(c.ms) === null ? '- ms' : Math.round(c.ms) + ' ms', num(c.ms) > 1000);
  chip(String(c.status), c.status >= 400);
  if (c.queries === null) {
    chip('queries -');
  } else {
    chip(c.queries + ' q' + (c.dbMs === null ? '' : ' / ' + c.dbMs.toFixed(1) + ' ms'), false);
    chip(c.dup + ' dup', c.dup > 0);
  }
  chip(c.exceptions + ' exc', c.exceptions > 0);
  if (num(c.memory) !== null) chip((c.memory / 1048576).toFixed(1) + ' MB');
  [['Timeline', c.timeline], ['Queries', c.queriesUrl], ['Exceptions', c.exceptionsUrl]].forEach(([label, href]) => {
    const a = document.createElement('a');
    a.textContent = label;
    a.href = href;
    a.target = '_blank';
    a.rel = 'noopener noreferrer';
    a.style.cssText = 'color:#7fb7ff;text-decoration:underline;white-space:nowrap;';
    box.appendChild(a);
  });
  const x = document.createElement('button');
  x.type = 'button';
  x.textContent = '×';
  x.setAttribute('aria-label', 'Hide the Paddock debug bar');
  x.style.cssText = 'all:unset;cursor:pointer;color:#9aa0ad;padding:0 2px;';
  x.onclick = () => host.remove();
  box.appendChild(x);
  root.appendChild(box);
  document.documentElement.appendChild(host);
}
