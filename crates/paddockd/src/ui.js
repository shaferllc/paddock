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

/* ---- languages ---------------------------------------------------------------------------- */
const LANGS = {
  go: { label: 'Go', hue: '#00add8' }, rust: { label: 'Rust', hue: '#ff8a4c' }, php: { label: 'PHP', hue: '#8892ff' },
  node: { label: 'Node', hue: '#6cc24a' }, python: { label: 'Python', hue: '#f2c94c' }, ruby: { label: 'Ruby', hue: '#ff5f6d' },
};
const LANG_ALIAS = { golang: 'go', rs: 'rust', javascript: 'node', js: 'node', typescript: 'node', ts: 'node', py: 'python', rb: 'ruby', laravel: 'php', native: 'rust' };
const langOf = l => { const k = String(l || '').toLowerCase(); return LANGS[k] ? k : LANG_ALIAS[k] || null; };
// <span class="lang"> with a colored dot; null for unknown languages so callers can skip it.
function langBadge(l) { const k = langOf(l); if (!k) return null; const s = el('span', 'lang'); s.style.setProperty('--hue', LANGS[k].hue); s.append(el('i'), document.createTextNode(LANGS[k].label)); return s; }
// Best-effort language from a file path (stack frames).
const langOfPath = p => { const m = /\.(go|rs|php|[mc]?[jt]sx?|py|rb)(?::|$)/i.exec(String(p || '')); return m ? { go: 'go', rs: 'rust', php: 'php', py: 'python', rb: 'ruby' }[m[1].toLowerCase()] || 'node' : null; };

/* ---- light syntax highlighting (DOM nodes, never HTML) ------------------------------------- */
const SQL_KW = new Set('select from where and or not in is null like between join left right inner outer full cross on as group by order having limit offset insert into values update set delete create alter drop table index unique primary key references default distinct union all case when then else end exists with returning asc desc count sum avg min max over partition begin commit rollback'.split(' '));
function hlSql(sql) {
  const f = document.createDocumentFragment(), re = /(--[^\n]*|\/\*[\s\S]*?\*\/)|('(?:[^'\\]|\\.|'')*'|"(?:[^"\\]|\\.)*")|(\b\d+(?:\.\d+)?\b)|(`[^`]*`|[A-Za-z_][\w$]*)|(\?|\$\d+|:\w+)|([\s\S])/g;
  let m; while ((m = re.exec(String(sql))) !== null) {
    const [t, cmt, str, num, word, param] = m;
    if (cmt) f.append(el('span', 'hl-c', t)); else if (str) f.append(el('span', 'hl-s', t)); else if (num) f.append(el('span', 'hl-n', t));
    else if (param) f.append(el('span', 'hl-p', t)); else if (word) f.append(SQL_KW.has(word.toLowerCase()) ? el('span', 'hl-k', t) : t.startsWith('`') ? el('span', 'hl-i', t) : document.createTextNode(t));
    else f.append(document.createTextNode(t));
  }
  return f;
}
const CODE_KW = new Set('abstract and as async await begin break case catch class const continue def defer del do done elif else elsif end enum esac except export extends false fi final finally fn for foreach from func function go if impl import in interface is lambda let local loop match module mut my new nil not null nullptr or package pass pub public private raise require rescue return select self static struct super switch then this throw throws true try type undef unless until use var void when where while with yield None True False echo print puts println'.split(' '));
// Same classes as hlSql, for the other scratchpad languages (comments, strings, numbers, keywords).
function hlCode(code, lang) {
  if (lang === 'sql') return hlSql(code);
  const cmt = /^(python|ruby|bash|perl|elixir)$/.test(lang) ? '#[^\n]*' : lang === 'lua' ? '--[^\n]*' : '\\/\\/[^\n]*|\\/\\*[\\s\\S]*?\\*\\/';
  const re = new RegExp('(' + cmt + ')|("(?:[^"\\\\\n]|\\\\.)*"|\'(?:[^\'\\\\\n]|\\\\.)*\'|`[^`]*`)|(\\b\\d+(?:\\.\\d+)?\\b)|([A-Za-z_]\\w*)|([\\s\\S])', 'g');
  const f = document.createDocumentFragment();
  let m; while ((m = re.exec(String(code))) !== null) {
    const [t, c, s, n, w] = m;
    const cls = c ? 'hl-c' : s ? 'hl-s' : n ? 'hl-n' : w && CODE_KW.has(w) ? 'hl-k' : '';
    f.append(cls ? el('span', cls, t) : document.createTextNode(t));
  }
  return f;
}
// A stack frame line: dimmed directory, bold file, accent line number, muted function. frame = {file, line, fn, vendor}
function frameLine(fr) {
  const row = el('div', 'frame' + (fr.vendor ? ' vendor' : '')), file = String(fr.file || '?'), i = file.lastIndexOf('/');
  const l = langBadge(langOfPath(file)); if (l) row.append(l);
  row.append(el('span', 'ff-dir', i >= 0 ? file.slice(0, i + 1) : ''), el('span', 'ff-file', i >= 0 ? file.slice(i + 1) : file));
  if (fr.line) row.append(el('span', 'ff-line', ':' + fr.line));
  if (fr.fn) row.append(el('span', 'ff-fn', fr.fn));
  return row;
}

/* ---- environments ------------------------------------------------------------------------- */
// A row's environment (`local` when the source did not say). Staging/production rows come from remote ingest or a tagged app.
const envOf = r => String((r && (r.environment || (r.tags && !Array.isArray(r.tags) && r.tags.environment))) || 'local').toLowerCase();
function envBadge(r) { const e = typeof r === 'string' ? r : envOf(r); return el('span', 'env ' + (['local', 'staging', 'production'].includes(e) ? e : 'custom'), e, { title: 'Environment: ' + e }); }
// All / local / staging / production (+ any custom name seen) with counts. Mounts into the page's .toolbar and
// remembers the choice per page. ok(row) filters; update(rows) refreshes the counts; onChange() should re-render.
function envFilter(page, onChange) {
  const key = 'paddock.env.' + page, root = el('span', 'seg env-filter', null, { role: 'group', 'aria-label': 'Environment' });
  let cur = 'all', counts = {}, sig = '';
  try { cur = new URLSearchParams(location.search).get('env') || localStorage.getItem(key) || 'all'; } catch {}
  const draw = () => {
    const names = ['local', 'staging', 'production', ...Object.keys(counts).filter(n => !['local', 'staging', 'production'].includes(n)).sort()];
    root.replaceChildren();
    for (const n of ['all', ...names]) {
      const b = el('button', null, n === 'all' ? 'All' : n, { type: 'button', 'aria-pressed': String(cur === n), 'data-env': n });
      b.append(el('span', 'n', String(n === 'all' ? Object.values(counts).reduce((a, c) => a + c, 0) : counts[n] || 0)));
      b.onclick = () => { cur = n; try { localStorage.setItem(key, n); } catch {} draw(); onChange && onChange(); };
      root.append(b);
    }
  };
  const mount = () => { const t = document.querySelector('.toolbar') || document.querySelector('.topbar'); t ? t.append(root) : document.body.prepend(root); };
  draw(); if (document.readyState === 'loading') addEventListener('DOMContentLoaded', mount); else mount();
  return { el: root, get cur() { return cur; }, ok: r => cur === 'all' || envOf(r) === cur,
    update(rows) { counts = {}; for (const r of rows) { const e = envOf(r); counts[e] = (counts[e] || 0) + 1; } const s = JSON.stringify(counts) + cur; if (s !== sig) { sig = s; draw(); } } };
}

/* ---- components ---------------------------------------------------------------------------- */
// stat strip: statStrip([{label, value, sub, tone:'ok|warn|bad'}])
function statStrip(items) {
  const s = el('div', 'stats');
  for (const it of items) { const c = el('div', 'stat' + (it.tone ? ' ' + it.tone : '')); c.append(el('div', 'k', it.label), el('div', 'v', it.value)); if (it.sub) c.append(el('div', 's', it.sub)); s.append(c); }
  return s;
}
// inline SVG sparkline from numbers
function spark(vals, { w = 88, h = 24, tone = '' } = {}) {
  const NS = 'http://www.w3.org/2000/svg', svg = document.createElementNS(NS, 'svg'); svg.setAttribute('viewBox', `0 0 ${w} ${h}`); svg.setAttribute('width', w); svg.setAttribute('height', h); svg.setAttribute('class', 'spark ' + tone); svg.setAttribute('aria-hidden', 'true');
  if (!vals || vals.length < 2) return svg;
  const max = Math.max(...vals, 1e-9), min = Math.min(...vals, 0), pts = vals.map((v, i) => [(i / (vals.length - 1)) * (w - 2) + 1, h - 2 - ((v - min) / (max - min || 1)) * (h - 4)]);
  const line = document.createElementNS(NS, 'polyline'); line.setAttribute('points', pts.map(p => p.join(',')).join(' ')); svg.append(line); return svg;
}
// language tabs of copyable snippets: snippetTabs({go: '...', rust: '...'})
function snippetTabs(map, initial) {
  const root = el('div', 'snip'), tabs = el('div', 'seg'), code = el('pre', 'code'), keys = Object.keys(map);
  const pick = k => { for (const b of tabs.children) b.setAttribute('aria-pressed', b.dataset.k === k ? 'true' : 'false'); code.textContent = map[k]; try { localStorage.setItem('paddock-lang', k); } catch {} };
  for (const k of keys) { const b = el('button', null, LANGS[k] ? LANGS[k].label : k, { type: 'button', 'data-k': k }); b.onclick = () => pick(k); tabs.append(b); }
  const cp = el('button', 'btn sm', 'Copy', { type: 'button' }); cp.onclick = () => copy(code.textContent, 'Snippet copied');
  root.append(el('div', 'snip-bar', null), code); root.firstChild.append(tabs, el('span', 'grow'), cp);
  let saved = null; try { saved = localStorage.getItem('paddock-lang'); } catch {}
  pick(map[initial] ? initial : map[saved] ? saved : keys[0]); return root;
}
const SNIP_DUMPS = 'http://127.0.0.1:9912/', SNIP_OTLP = 'http://127.0.0.1:4318';
const SNIPPETS = {
  dump: {
    go: `body, _ := json.Marshal(map[string]any{"type": "dump", "label": "order", "color": "green", "value": order})\nhttp.Post("${SNIP_DUMPS}", "application/json", bytes.NewReader(body))`,
    rust: `ureq::post("${SNIP_DUMPS}").send_json(ureq::json!({"type": "dump", "label": "order", "color": "green", "value": order}))?;`,
    php: `@file_get_contents('${SNIP_DUMPS}', false, stream_context_create(['http' => ['method' => 'POST',\n  'header' => 'Content-Type: application/json', 'content' => json_encode(['type' => 'dump', 'label' => 'order', 'value' => $order])]]));`,
    node: `await fetch("${SNIP_DUMPS}", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ type: "dump", label: "order", value: order }) });`,
    python: `requests.post("${SNIP_DUMPS}", json={"type": "dump", "label": "order", "value": order})`,
    ruby: `Net::HTTP.post(URI("${SNIP_DUMPS}"), { type: "dump", label: "order", value: order }.to_json, "Content-Type" => "application/json")`,
  },
  query: {
    go: `body, _ := json.Marshal(map[string]any{"type": "query", "site": "myapp", "request": reqID, "sql": q, "bindings": args, "time_ms": ms})\nhttp.Post("${SNIP_DUMPS}", "application/json", bytes.NewReader(body))`,
    rust: `ureq::post("${SNIP_DUMPS}").send_json(ureq::json!({"type": "query", "site": "myapp", "request": req_id, "sql": q, "bindings": args, "time_ms": ms}))?;`,
    php: `// Laravel: DB::listen(fn ($q) => paddock_query($q->sql, $q->bindings, $q->time));\n@file_get_contents('${SNIP_DUMPS}', false, stream_context_create(['http' => ['method' => 'POST', 'header' => 'Content-Type: application/json',\n  'content' => json_encode(['type' => 'query', 'site' => 'myapp', 'sql' => $sql, 'bindings' => $bindings, 'time_ms' => $ms])]]));`,
    node: `await fetch("${SNIP_DUMPS}", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ type: "query", site: "myapp", request: reqId, sql, bindings, time_ms: ms }) });`,
    python: `requests.post("${SNIP_DUMPS}", json={"type": "query", "site": "myapp", "request": req_id, "sql": sql, "bindings": params, "time_ms": ms})`,
    ruby: `Net::HTTP.post(URI("${SNIP_DUMPS}"), { type: "query", site: "myapp", request: req_id, sql: sql, bindings: binds, time_ms: ms }.to_json, "Content-Type" => "application/json")`,
  },
  error: {
    go: `sentry.Init(sentry.ClientOptions{Dsn: "http://public@127.0.0.1:4318/1"})\ndefer sentry.Flush(2 * time.Second)\ndefer sentry.Recover()`,
    rust: `let _guard = sentry::init(("http://public@127.0.0.1:4318/1", sentry::ClientOptions { release: sentry::release_name!(), ..Default::default() }));`,
    php: `\\Sentry\\init(['dsn' => 'http://public@127.0.0.1:4318/1']); // Laravel: SENTRY_LARAVEL_DSN in .env`,
    node: `Sentry.init({ dsn: "http://public@127.0.0.1:4318/1" });`,
    python: `sentry_sdk.init(dsn="http://public@127.0.0.1:4318/1")`,
    ruby: `Sentry.init { |c| c.dsn = "http://public@127.0.0.1:4318/1" }`,
  },
  trace: {
    go: `exp, _ := otlptracehttp.New(ctx, otlptracehttp.WithEndpoint("127.0.0.1:4318"), otlptracehttp.WithInsecure())\notel.SetTracerProvider(sdktrace.NewTracerProvider(sdktrace.WithBatcher(exp)))`,
    rust: `let exp = opentelemetry_otlp::SpanExporter::builder().with_http().with_endpoint("${SNIP_OTLP}/v1/traces").build()?;`,
    php: `// .env or php-fpm env\nOTEL_PHP_AUTOLOAD_ENABLED=true\nOTEL_EXPORTER_OTLP_ENDPOINT=${SNIP_OTLP}`,
    node: `new NodeSDK({ traceExporter: new OTLPTraceExporter({ url: "${SNIP_OTLP}/v1/traces" }) }).start();`,
    python: `provider.add_span_processor(BatchSpanProcessor(OTLPSpanExporter(endpoint="${SNIP_OTLP}/v1/traces")))`,
    ruby: `# OTEL_EXPORTER_OTLP_ENDPOINT=${SNIP_OTLP}\nOpenTelemetry::SDK.configure { |c| c.use_all }`,
  },
};
// empty state that teaches: teach({title, body, kind:'dump'|'query'|'error'|'trace', cmd})
function teach({ title, body, kind, cmd, icon }) {
  const e = el('div', 'empty');
  if (icon) e.append(el('div', 'empty-ico', icon));
  e.append(el('b', null, title)); if (body) e.append(el('p', null, body));
  if (cmd) { const c = el('div', 'cmdline'); c.append(el('code', null, cmd)); const b = el('button', 'btn sm', 'Copy', { type: 'button' }); b.onclick = () => copy(cmd); c.append(b); e.append(c); }
  if (kind && SNIPPETS[kind]) e.append(snippetTabs(SNIPPETS[kind]));
  return e;
}
// Jump menu to every other tool (the pages stand alone in a browser tab).
const TOOL_NAV = [['Manage', '/dashboard'], ['Queries', '/queries'], ['Exceptions', '/exceptions'], ['Live logs', '/logs'], ['Performance', '/performance'], ['Requests', '/requests'], ['Timeline', '/timeline'], ['Dumps', '/dumps-view'], ['Traces', '/traces'], ['Pulse', '/pulse'], ['Webhooks', '/webhooks'], ['Mail', '/mail'], ['Mocks', '/mocks'], ['Queues', '/queues'], ['Database', '/database'], ['Redis', '/redis'], ['Storage', '/storage'], ['Outbound', '/outbound'], ['API client', '/api'], ['Cron', '/cron'], ['Processes', '/processes'], ['Load test', '/loadtest'], ['Page speed', '/lighthouse'], ['Frontend', '/frontend'], ['Flags', '/flags'], ['Snapshots', '/snapshots'], ['Tinker', '/tinker']];
addEventListener('DOMContentLoaded', () => {
  const bar = document.querySelector('.topbar'); if (!bar || bar.querySelector('.toolnav')) return;
  const root = el('div', 'pick toolnav'), b = el('button', 'btn sm ghost', 'Tools ▾', { type: 'button', 'aria-haspopup': 'menu' }), pop = el('div', 'pop menu'); pop.hidden = true;
  const here = location.pathname.replace(/\/$/, '') || '/';
  for (const [n, p] of TOOL_NAV) { const a = el('a', 'opt' + (p === here ? ' cur' : ''), n, { href: p + location.hash }); pop.append(a); }
  root.append(b, pop); b.onclick = () => { pop.hidden = !pop.hidden; }; document.addEventListener('click', e => { if (!root.contains(e.target)) pop.hidden = true; });
  const h1 = bar.querySelector('h1'); h1 && h1.after(root);
});
