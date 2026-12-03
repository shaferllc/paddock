/* Renders protocol value nodes. Every string that came from the app under test is put in the DOM
 * with textContent (via `h`, which never uses innerHTML). HTML bodies only ever go through `safeFrame`. */
import { h, btn, copy, pill } from "../dom";
import type { Node_ } from "./types";

const short = (c?: string) => (c ?? "").split("\\").pop() || c || "";
const clip = (s: string, n: number) => (s.length > n ? s.slice(0, n - 1) + "…" : s);

/** One-line text for a node (table cells, inline editor results, AI context). */
export function summarize(n: Node_, max = 80): string {
  switch (n.k) {
    case "null": return "null";
    case "bool": return n.v ? "true" : "false";
    case "int": case "float": return String(n.v);
    case "string": return clip(JSON.stringify(n.v), max);
    case "array": return n.list ? `[${n.len ?? n.items.length}]` : `array(${n.len ?? n.items.length})`;
    case "object": return `${short(n.class)} {…}`;
    case "model": return `${short(n.class)}${n.attributes?.id ? " #" + summarize(n.attributes.id) : ""}`;
    case "collection": return `${short(n.class) || "Collection"}(${n.len ?? n.items.length})`;
    case "closure": return "Closure";
    case "resource": return `resource(${n.type ?? ""})`;
    case "enum": return `${short(n.class)}::${n.case}`;
    case "datetime": return n.iso;
    case "html": return "<html>";
    case "recursion": return "*RECURSION*";
    case "depth": return `${short(n.class)} …`;
  }
}

/** Plain JS for copy-as-JSON and table sorting. */
export function toPlain(n: Node_): unknown {
  switch (n.k) {
    case "null": return null;
    case "bool": case "int": case "float": case "string": case "html": return n.v;
    case "array": return n.list ? n.items.map((i) => toPlain(i.value)) : Object.fromEntries(n.items.map((i) => [String(i.key), toPlain(i.value)]));
    case "object": return Object.fromEntries(n.props.map((p) => [p.name, toPlain(p.value)]));
    case "model": return { ...Object.fromEntries(Object.entries(n.attributes ?? {}).map(([k, v]) => [k, toPlain(v)])), ...Object.fromEntries(Object.entries(n.relations ?? {}).map(([k, v]) => [k, toPlain(v)])) };
    case "collection": return n.items.map(toPlain);
    case "enum": return n.value ?? n.case;
    case "datetime": return n.iso;
    default: return summarize(n);
  }
}

/* ---- safe HTML ----------------------------------------------------------------- */
/** A sandboxed iframe: no scripts, no same-origin, CSP default-src 'none'. The only way HTML is shown. */
export function safeFrame(html: string, label: string, tall = false): HTMLElement {
  const csp = `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:"><base target="_blank">`;
  return h("iframe", { class: `tk-frame ${tall ? "tall" : ""}`, sandbox: "", srcdoc: csp + html, title: label, referrerpolicy: "no-referrer", loading: "lazy" });
}

/* ---- tree --------------------------------------------------------------------- */
function branch(label: Node | string, meta: string, kids: () => Node[], open: boolean): HTMLElement {
  const box = h("div", { class: "tk-branch" });
  const body = h("div", { class: "tk-kids" });
  const tog = h("button", { type: "button", class: "tk-tog", "aria-expanded": "false" }, h("i", { class: "tk-caret", "aria-hidden": "true" }), label, h("span", { class: "tk-meta" }, meta)) as HTMLButtonElement;
  let built = false;
  const set = (o: boolean) => {
    tog.setAttribute("aria-expanded", String(o));
    body.hidden = !o;
    if (o && !built) { built = true; body.append(...kids()); }
  };
  tog.addEventListener("click", () => set(tog.getAttribute("aria-expanded") !== "true"));
  box.append(tog, body);
  set(open);
  return box;
}
const keyEl = (k: string | number) => h("span", { class: "tk-key" }, String(k));
const row = (k: string | number | Node, v: Node, extra?: Node | null) => h("div", { class: "tk-row" }, typeof k === "object" ? k : keyEl(k), h("span", { class: "tk-sep" }, ": "), v, extra ?? null);

function stringView(n: Extract<Node_, { k: "string" }>): HTMLElement {
  const multi = n.v.includes("\n") || n.v.length > 120;
  const body = multi ? h("pre", { class: "tk-str multi" }, n.v) : h("span", { class: "tk-str" }, JSON.stringify(n.v));
  return h("span", { class: "tk-strwrap" }, body,
    n.binary ? pill("binary", "warn") : null,
    n.truncated ? pill(`truncated (${n.len ?? "?"} chars)`, "warn") : null,
    btn(null, () => copy(n.v, "String copied"), { icon: "copy", aria: "Copy string", kind: "ghost", small: true }));
}

export function renderValue(n: Node_, depth = 0): HTMLElement {
  switch (n.k) {
    case "null": return h("span", { class: "tk-null" }, "null");
    case "bool": return h("span", { class: "tk-bool" }, n.v ? "true" : "false");
    case "int": case "float": return h("span", { class: "tk-num" }, String(n.v));
    case "string": return stringView(n);
    case "datetime": return h("span", { class: "tk-date" }, h("time", { datetime: n.iso }, n.iso), n.human ? h("span", { class: "tk-human" }, ` (${n.human})`) : null, n.class ? h("span", { class: "tk-meta" }, short(n.class)) : null);
    case "enum": return h("span", { class: "tk-enum" }, `${short(n.class)}::${n.case}`, n.value != null ? h("span", { class: "tk-meta" }, ` = ${JSON.stringify(n.value)}`) : null);
    case "closure": return h("span", { class: "tk-closure" }, "Closure", n.file ? h("span", { class: "tk-meta" }, ` ${n.file}:${n.line ?? ""}`) : null);
    case "resource": return h("span", { class: "tk-meta" }, `resource(${n.type ?? "unknown"})`);
    case "recursion": return h("span", { class: "tk-meta" }, `*RECURSION* ${n.ref ?? ""}`);
    case "depth": return h("span", { class: "tk-meta" }, `${short(n.class)} … (max depth reached)`);
    case "html": return htmlView(n.v);
    case "model": return modelCard(n, depth);
    case "object": return branch(h("span", { class: "tk-class" }, short(n.class)), `${n.id ?? ""}${n.truncated ? " …" : ""}`,
      () => n.props.map((p) => row(h("span", { class: `tk-key vis-${p.vis ?? "public"}` }, p.name, p.vis && p.vis !== "public" ? h("sup", {}, p.vis[0]) : null), renderValue(p.value, depth + 1))), depth < 1);
    case "array": case "collection": return listView(n, depth);
  }
}

function htmlView(html: string): HTMLElement {
  return h("div", { class: "tk-html" }, safeFrame(html, "HTML preview"),
    h("details", {}, h("summary", {}, "Source"), h("pre", { class: "tk-str multi" }, html)));
}

function modelCard(n: Extract<Node_, { k: "model" }>, depth: number): HTMLElement {
  const dirty = new Set(n.dirty ?? []);
  const attrs = Object.entries(n.attributes ?? {});
  const rels = Object.entries(n.relations ?? {});
  return h("section", { class: "tk-model", "aria-label": `${short(n.class)} model` },
    h("header", {}, h("b", {}, short(n.class)), n.table ? h("span", { class: "tk-meta" }, n.table) : null,
      pill(n.exists === false ? "new" : "saved", n.exists === false ? "info" : "ok"),
      dirty.size ? pill(`${dirty.size} dirty`, "warn") : null),
    h("div", { class: "tk-attrs" }, ...attrs.map(([k, v]) => h("div", { class: `tk-attr ${dirty.has(k) ? "dirty" : ""}` }, h("span", { class: "tk-key" }, k), h("div", {}, renderValue(v, depth + 1)), dirty.has(k) ? pill("dirty", "warn") : null))),
    rels.length ? h("div", { class: "tk-rels" }, ...rels.map(([k, v]) => branch(h("span", { class: "tk-key" }, k), summarize(v), () => [renderValue(v, depth + 1)], false))) : null);
}

/* ---- arrays and collections: tree, or a table when the items are records ---------- */
interface Tabular { columns: string[]; rows: Record<string, Node_>[]; raw: Node_[] }
function tabular(n: Extract<Node_, { k: "array" | "collection" }>): Tabular | null {
  const raw: Node_[] = n.k === "collection" ? n.items : n.items.map((i) => i.value);
  if (raw.length < 2) return null;
  const rows: Record<string, Node_>[] = [];
  for (const r of raw) {
    if (r.k === "model") rows.push(r.attributes ?? {});
    else if (r.k === "array" && !r.list) rows.push(Object.fromEntries(r.items.map((i) => [String(i.key), i.value])));
    else return null;
  }
  const columns: string[] = [];
  for (const r of rows) for (const k of Object.keys(r)) if (!columns.includes(k)) columns.push(k);
  return columns.length ? { columns, rows, raw } : null;
}

function listView(n: Extract<Node_, { k: "array" | "collection" }>, depth: number): HTMLElement {
  const t = tabular(n);
  const total = n.len ?? (n.k === "collection" ? n.items.length : n.items.length);
  const label = n.k === "collection" ? short(n.class) || "Collection" : n.list ? "array" : "array";
  const tree = () => branch(h("span", { class: "tk-class" }, label), `${total} item${total === 1 ? "" : "s"}${n.truncated ? " (truncated)" : ""}`,
    () => (n.k === "collection" ? n.items.map((v, i) => row(i, renderValue(v, depth + 1))) : n.items.map((it) => row(it.key, renderValue(it.value, depth + 1)))), depth < 1);
  if (!t) return tree();
  const host = h("div", { class: "tk-listview" });
  let mode: "table" | "tree" = "table";
  const paint = () => {
    host.replaceChildren(
      h("div", { class: "tk-viewbar" }, h("span", { class: "tk-meta" }, `${label} · ${total} rows`),
        btn(mode === "table" ? "Tree" : "Table", () => { mode = mode === "table" ? "tree" : "table"; paint(); }, { small: true, kind: "ghost", aria: `Show as ${mode === "table" ? "tree" : "table"}` })),
      mode === "table" ? tableView(t) : tree());
  };
  paint();
  return host;
}

const csvCell = (v: unknown) => {
  let s = v == null ? "" : typeof v === "object" ? JSON.stringify(v) : String(v);
  if (/^[=+\-@\t\r]/.test(s)) s = "'" + s; // spreadsheet formula injection
  return /[",\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
};

function tableView(t: Tabular): HTMLElement {
  let sortCol = -1, dir: 1 | -1 = 1, q = "";
  const MAX = 200;
  const tbody = h("tbody");
  const status = h("span", { class: "tk-meta", role: "status" });
  const heads = t.columns.map((c, i) => {
    const b = h("button", { type: "button", class: "tk-sort", onclick: () => { if (sortCol === i) dir = dir === 1 ? -1 : 1; else { sortCol = i; dir = 1; } paint(); } }, c);
    return h("th", { scope: "col", "aria-sort": "none" }, b);
  });
  const cellText = (r: Record<string, Node_>, c: string) => (r[c] ? summarize(r[c], 400) : "");
  const plain = (r: Record<string, Node_>, c: string) => (r[c] ? toPlain(r[c]) : null);
  const visible = () => {
    let idx = t.rows.map((_, i) => i).filter((i) => !q || t.columns.some((c) => cellText(t.rows[i], c).toLowerCase().includes(q)));
    if (sortCol >= 0) {
      const c = t.columns[sortCol];
      idx = idx.sort((a, b) => {
        const x = plain(t.rows[a], c), y = plain(t.rows[b], c);
        const r = typeof x === "number" && typeof y === "number" ? x - y : String(x ?? "").localeCompare(String(y ?? ""), undefined, { numeric: true });
        return r * dir;
      });
    }
    return idx;
  };
  const paint = () => {
    const idx = visible();
    heads.forEach((th, i) => th.setAttribute("aria-sort", i === sortCol ? (dir === 1 ? "ascending" : "descending") : "none"));
    tbody.replaceChildren(...idx.slice(0, MAX).map((i) => h("tr", {}, ...t.columns.map((c) => h("td", {}, t.rows[i][c] ? cell(t.rows[i][c]) : "")))));
    status.textContent = `${idx.length} of ${t.rows.length} rows${idx.length > MAX ? `, showing ${MAX}` : ""}`;
  };
  const search = h("input", { type: "search", class: "input tk-search", placeholder: "Filter rows", "aria-label": "Filter rows", spellcheck: "false" }) as HTMLInputElement;
  search.addEventListener("input", () => { q = search.value.toLowerCase(); paint(); });
  const rowsPlain = () => visible().map((i) => Object.fromEntries(t.columns.map((c) => [c, plain(t.rows[i], c)])));
  paint();
  return h("div", { class: "tk-table-wrap" },
    h("div", { class: "tk-tools" }, search, status,
      btn("Copy JSON", () => copy(JSON.stringify(rowsPlain(), null, 2), "JSON copied"), { small: true, kind: "ghost", icon: "copy" }),
      btn("Copy CSV", () => copy([t.columns.map(csvCell).join(","), ...rowsPlain().map((r) => t.columns.map((c) => csvCell(r[c])).join(","))].join("\n"), "CSV copied"), { small: true, kind: "ghost", icon: "copy" })),
    h("div", { class: "tk-scroll" }, h("table", { class: "tk-table" }, h("thead", {}, h("tr", {}, ...heads)), tbody)));
}

function cell(n: Node_): Node {
  switch (n.k) {
    case "string": return h("span", { class: "tk-str" }, clip(n.v, 160));
    case "null": return h("span", { class: "tk-null" }, "null");
    case "bool": return h("span", { class: "tk-bool" }, String(n.v));
    case "int": case "float": return h("span", { class: "tk-num" }, String(n.v));
    case "datetime": return h("time", { datetime: n.iso, title: n.human ?? n.iso }, n.iso.slice(0, 19).replace("T", " "));
    default: return h("span", { class: "tk-meta" }, summarize(n));
  }
}
