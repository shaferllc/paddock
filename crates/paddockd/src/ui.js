// Paddock viewer helpers (inline; pages have a strict CSP). All DOM building, never innerHTML.
const $ = id => document.getElementById(id);
const el = (tag, cls, text, attrs) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text !== undefined && text !== null) e.textContent = text; if (attrs) for (const k in attrs) e.setAttribute(k, attrs[k]); return e; };
const TOKEN = (location.hash || '').replace(/^#/, '');
const authed = () => /^[0-9a-f]{16,}$/i.test(TOKEN);
const api = (path, opts = {}) => fetch(path, { ...opts, headers: { ...(opts.headers || {}), ...(authed() ? { 'x-paddock-tinker': TOKEN } : {}) } });
function toast(msg, ms = 2400) { const t = el('div', 'toast', msg); document.body.append(t); setTimeout(() => t.remove(), ms); }
const ago = ms => { const s = Math.max(0, (Date.now() - ms) / 1000); return s < 60 ? Math.floor(s) + 's' : s < 3600 ? Math.floor(s / 60) + 'm' : s < 86400 ? Math.floor(s / 3600) + 'h' : Math.floor(s / 86400) + 'd'; };
const fmtMs = ms => ms < 1 ? '<1 ms' : ms < 1000 ? Math.round(ms) + ' ms' : (ms / 1000).toFixed(2) + ' s';
const fmtBytes = n => n < 1024 ? n + ' B' : n < 1048576 ? (n / 1024).toFixed(1) + ' KB' : (n / 1048576).toFixed(1) + ' MB';
const copy = async (text, label = 'Copied') => { try { await navigator.clipboard.writeText(text); toast(label); } catch { toast('Copy failed'); } };
// A searchable single/multi site picker: replaces walls of checkboxes. onChange(Set<string>).
function sitePicker({ label = 'Sites', multi = true, onChange }) {
  const root = el('div', 'pick'), sel = new Set(); let names = [];
  const btn = el('button', 'btn', label, { type: 'button', 'aria-haspopup': 'listbox' });
  const pop = el('div', 'pop'); pop.hidden = true;
  const q = el('input', null, null, { type: 'search', placeholder: 'Filter sites…' }), opts = el('div', 'opts');
  pop.append(q, opts); root.append(btn, pop);
  const text = () => { btn.textContent = sel.size === 0 ? label : sel.size === 1 ? [...sel][0] : `${sel.size} sites`; };
  const draw = () => { opts.replaceChildren(); for (const n of names.filter(n => n.includes(q.value.toLowerCase()))) {
    const o = el('label', 'opt'), c = el('input', null, null, { type: multi ? 'checkbox' : 'radio' }); c.checked = sel.has(n);
    c.onchange = () => { if (!multi) sel.clear(); c.checked ? sel.add(n) : sel.delete(n); text(); onChange && onChange(new Set(sel)); if (!multi) pop.hidden = true; };
    o.append(c, el('span', null, n)); opts.append(o); } };
  btn.onclick = () => { pop.hidden = !pop.hidden; if (!pop.hidden) { draw(); q.focus(); } };
  q.oninput = draw; document.addEventListener('click', e => { if (!root.contains(e.target)) pop.hidden = true; });
  return { el: root, set(list) { names = [...list].sort(); draw(); }, selected: () => new Set(sel), clear() { sel.clear(); text(); } };
}
// Deep links from other tools (the request timeline): `?q=text` pre-fills the page's search box.
addEventListener('load', () => { const q = new URLSearchParams(location.search).get('q'), i = $('q'); if (q && i && i.tagName === 'INPUT') { i.value = q; i.dispatchEvent(new Event('input')); } });
