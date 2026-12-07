/* The output pane: one feed in run order plus Queries / Mail / Logs / Warnings panels, an error view and run stats.
 * Untrusted text (values, SQL, stack frames, log lines) only ever goes through textContent; HTML bodies only
 * through `safeFrame`. */
import { h, btn, empty, pill, tabs, copy } from "../dom";
import { renderValue, safeFrame } from "./values";
import type { Ev, Run } from "./types";

type Of<T extends Ev["t"]> = Extract<Ev, { t: T }>;
export interface PanelCtx { goto: (line: number) => void; isRunning: () => boolean; runNow: () => void }

const SLOW_MS = 100;
const DUP_MIN = 3;

/** True when a stack frame points at the scratch code itself (so the editor can jump to it). */
export const isScratch = (file?: string) => !!file && /(^|[\\/])(scratch|tinker)(\.php)?$|eval\(\)'d code|paddock-tinker|\[paddock\]/i.test(file);

export function interpolate(sql: string, bindings: unknown[] = []): string {
  let i = 0;
  return sql.replace(/\?/g, () => {
    if (i >= bindings.length) return "?";
    const b = bindings[i++];
    if (b === null || b === undefined) return "NULL";
    if (typeof b === "number" || typeof b === "boolean") return String(b);
    return `'${String(b).replace(/'/g, "''")}'`;
  });
}
const norm = (sql: string) => sql.replace(/\s+/g, " ").trim();
export function duplicates(qs: Of<"query">[]): Map<string, number> {
  const m = new Map<string, number>();
  for (const q of qs) m.set(norm(q.sql), (m.get(norm(q.sql)) ?? 0) + 1);
  for (const [k, n] of m) if (n < DUP_MIN) m.delete(k);
  return m;
}
const fmtMs = (ms?: number) => (ms == null ? "" : ms >= 1000 ? `${(ms / 1000).toFixed(2)} s` : `${Math.round(ms * 10) / 10} ms`);
const fmtMem = (b?: number) => (b == null ? "" : `${(b / 1048576).toFixed(1)} MB`);
const lineTag = (line: number | null | undefined, off: number) => (line != null ? h("span", { class: "tk-ln" }, `L${line + off}`) : null);

/* ---- error ---------------------------------------------------------------------- */
function errorView(e: Of<"error">, ctx: PanelCtx, off: number): HTMLElement {
  return h("section", { class: "tk-error", role: "alert", "aria-label": "Error" },
    h("header", {}, pill("error", "bad"), h("b", { class: "tk-errclass" }, e.class ?? "Error")),
    h("p", { class: "tk-errmsg" }, e.message),
    e.file ? h("p", { class: "tk-meta" }, `${e.file}${e.line != null ? ":" + e.line : ""}`,
      isScratch(e.file) && e.line != null ? btn(`Go to line ${e.line + off}`, () => ctx.goto(e.line! + off), { small: true, kind: "ghost", icon: "chevron" }) : null) : null,
    e.trace?.length ? h("ol", { class: "tk-trace" }, ...e.trace.map((f) => {
      const here = isScratch(f.file) && f.line != null;
      const text = `${f.file ?? "{internal}"}${f.line != null ? ":" + f.line : ""}${f.call ? "  " + f.call : ""}`;
      return h("li", {}, here
        ? h("button", { type: "button", class: "tk-frame-link", onclick: () => ctx.goto(f.line! + off), title: "Jump to this line in the editor" }, text)
        : h("span", { class: "tk-frame-plain" }, text));
    })) : null);
}

/* ---- feed ------------------------------------------------------------------------ */
function feed(run: Run, ctx: PanelCtx): HTMLElement {
  const off = run.lineOffset;
  const out = h("div", { class: "tk-feed" });
  for (const e of run.events) {
    if (e.t === "stdout") out.append(h("div", { class: "tk-item stdout" }, lineTag(e.line, off), h("pre", { class: "tk-stdout" }, e.text)));
    else if (e.t === "result") out.append(h("div", { class: "tk-item result" }, h("div", { class: "tk-itemhead" }, pill("result", "accent"), lineTag(e.line, off), e.expr ? h("code", { class: "tk-expr" }, e.expr) : null), renderValue(e.value)));
    else if (e.t === "dump") out.append(h("div", { class: "tk-item dump" }, h("div", { class: "tk-itemhead" }, pill("dump", "info"), lineTag(e.line, off)), renderValue(e.value)));
    else if (e.t === "warning") out.append(h("div", { class: "tk-item warning" }, pill(e.severity ?? "warning", "warn"), h("span", {}, e.message), h("span", { class: "tk-meta" }, `${e.file ?? ""}${e.line != null ? ":" + e.line : ""}`)));
    else if (e.t === "error") out.append(errorView(e, ctx, off));
  }
  if (run.failure) out.append(h("section", { class: "tk-error", role: "alert" }, h("header", {}, pill("runner failed", "bad")), h("pre", { class: "tk-stdout" }, run.failure)));
  if (!out.childNodes.length) out.append(run.status === "running" ? h("p", { class: "tk-meta tk-pad", role: "status" }, "Running…") : run.status === "cancelled" ? h("p", { class: "tk-meta tk-pad" }, "Cancelled.") : h("p", { class: "tk-meta tk-pad" }, "No output."));
  return out;
}

/* ---- queries --------------------------------------------------------------------- */
function queriesPanel(qs: Of<"query">[]): HTMLElement {
  if (!qs.length) return empty("db", "No queries", "Queries run by your code show up here with their timings.");
  const dups = duplicates(qs);
  let interp = false;
  const list = h("div", { class: "tk-qlist" });
  const total = qs.reduce((a, q) => a + (q.ms || 0), 0);
  const paint = () => list.replaceChildren(...qs.map((q) => {
    const n = dups.get(norm(q.sql));
    const text = interp ? interpolate(q.sql, q.bindings) : q.sql;
    return h("div", { class: `tk-q ${q.ms >= SLOW_MS ? "slow" : ""}`, "data-slow": String(q.ms >= SLOW_MS) },
      h("div", { class: "tk-qhead" }, h("span", { class: "tk-qms" }, fmtMs(q.ms)),
        q.ms >= SLOW_MS ? pill("slow", "warn") : null, n ? pill(`N+1 ×${n}`, "bad") : null,
        q.connection ? h("span", { class: "tk-meta" }, q.connection) : null, q.line != null ? h("span", { class: "tk-ln" }, `L${q.line}`) : null,
        btn(null, () => copy(text, "SQL copied"), { icon: "copy", aria: "Copy SQL", kind: "ghost", small: true })),
      h("pre", { class: "tk-sql" }, text),
      !interp && q.bindings?.length ? h("div", { class: "tk-meta" }, "bindings: ", h("code", {}, JSON.stringify(q.bindings))) : null);
  }));
  paint();
  const toggle = h("label", { class: "tk-check" }, h("input", { type: "checkbox", onchange: (e: Event) => { interp = (e.target as HTMLInputElement).checked; paint(); } }), "Interpolate bindings");
  return h("div", {}, h("div", { class: "tk-qbar" }, h("b", {}, `${qs.length} quer${qs.length === 1 ? "y" : "ies"}`), h("span", { class: "tk-meta" }, `${fmtMs(total)} total`),
    dups.size ? pill(`${[...dups.values()].reduce((a, b) => a + b, 0)} duplicate queries (possible N+1)`, "bad") : null, toggle), list);
}

/* ---- mail ------------------------------------------------------------------------ */
function mailPanel(ms: Of<"mail">[]): HTMLElement {
  if (!ms.length) return empty("mail", "No mail", "Mail your code would send is captured here and never leaves your machine.");
  let sel = 0, view: "html" | "text" = "html";
  const host = h("div", { class: "tk-mail" });
  const paint = () => {
    const m = ms[sel];
    const hasHtml = !!m.html;
    const mode = hasHtml ? view : "text";
    host.replaceChildren(
      h("ul", { class: "tk-maillist", "aria-label": "Captured messages" }, ...ms.map((x, i) => h("li", {}, h("button", { type: "button", class: "tk-mailitem", "aria-current": String(i === sel), onclick: () => { sel = i; paint(); } }, h("b", {}, x.subject ?? "(no subject)"), h("span", { class: "tk-meta" }, `to ${(x.to ?? []).join(", ")}`))))),
      h("div", { class: "tk-mailview" },
        h("div", { class: "tk-meta" }, `From ${m.from ?? "?"} → ${(m.to ?? []).join(", ")}`),
        hasHtml ? h("div", { class: "tk-seg" }, btn("HTML", () => { view = "html"; paint(); }, { small: true, kind: mode === "html" ? "soft" : "ghost" }), btn("Text", () => { view = "text"; paint(); }, { small: true, kind: mode === "text" ? "soft" : "ghost" })) : null,
        mode === "html" ? safeFrame(m.html!, `Preview of ${m.subject ?? "mail"}`, true) : h("pre", { class: "tk-stdout" }, m.text ?? "(empty)")));
  };
  paint();
  return host;
}

function logsPanel(ls: Of<"log">[]): HTMLElement {
  if (!ls.length) return empty("file", "No log lines", "Framework log output from this run is tailed here.");
  return h("div", { class: "tk-logs" }, ...ls.map((l) => h("div", { class: "tk-log" }, pill(l.level ?? "info", /err|crit|alert|emerg/i.test(l.level ?? "") ? "bad" : /warn/i.test(l.level ?? "") ? "warn" : "dim"), h("span", {}, l.message),
    l.context ? h("code", { class: "tk-meta" }, JSON.stringify(l.context)) : null)));
}
function warningsPanel(ws: Of<"warning">[]): HTMLElement {
  if (!ws.length) return empty("check", "No warnings", "Notices, warnings and deprecations land here.");
  return h("div", { class: "tk-logs" }, ...ws.map((w) => h("div", { class: "tk-log" }, pill(w.severity ?? "warning", "warn"), h("span", {}, w.message), h("span", { class: "tk-meta" }, `${w.file ?? ""}${w.line != null ? ":" + w.line : ""}`))));
}

/* ---- stats ----------------------------------------------------------------------- */
export function statsBar(run: Run): HTMLElement {
  const start = run.events.find((e): e is Of<"start"> => e.t === "start");
  const end = run.events.find((e): e is Of<"end"> => e.t === "end");
  const q = run.events.filter((e) => e.t === "query").length;
  const bits: Node[] = [];
  const tone = run.status === "ok" ? "ok" : run.status === "error" ? "bad" : run.status === "running" ? "info" : "dim";
  bits.push(pill(run.status === "idle" ? "ready" : run.status, tone, true));
  if (start) bits.push(h("span", { class: "tk-meta" }, `${start.driver ?? "?"} · ${start.runtime ?? `PHP ${start.php || "?"}`}`));
  if (end?.ms != null) bits.push(h("span", { class: "tk-stat", "data-stat": "ms" }, fmtMs(end.ms)));
  if (end?.memory_peak != null) bits.push(h("span", { class: "tk-stat", "data-stat": "mem" }, fmtMem(end.memory_peak)));
  if (end || q) bits.push(h("span", { class: "tk-stat", "data-stat": "queries" }, `${end?.queries ?? q} quer${(end?.queries ?? q) === 1 ? "y" : "ies"}`));
  return h("div", { class: "tk-stats", "aria-label": "Run statistics" }, ...bits);
}

/* ---- the pane ---------------------------------------------------------------------- */
export class OutputPane {
  el = h("div", { class: "tk-output" });
  private tab = "out";
  private run: Run | null = null;
  constructor(private ctx: PanelCtx) { this.update(null); }
  update(run: Run | null) {
    this.run = run;
    if (!run || (run.status === "idle" && !run.events.length)) {
      this.el.replaceChildren(empty("php", "Nothing run yet", "Press Cmd/Ctrl+Enter to run this tab. Results, queries, mail and logs show up here."), h("div", { class: "tk-stats" }, pill("ready", "dim", true)));
      return;
    }
    const by = <T extends Ev["t"]>(t: T) => run.events.filter((e): e is Of<T> => e.t === t);
    const q = by("query"), m = by("mail"), l = by("log"), w = by("warning");
    const items = [{ id: "out", label: "Output" }, ...(q.length ? [{ id: "queries", label: "Queries", count: q.length }] : []),
      ...(m.length ? [{ id: "mail", label: "Mail", count: m.length }] : []), ...(l.length ? [{ id: "logs", label: "Logs", count: l.length }] : []),
      ...(w.length ? [{ id: "warnings", label: "Warnings", count: w.length }] : [])];
    if (!items.some((i) => i.id === this.tab)) this.tab = "out";
    const body = this.tab === "queries" ? queriesPanel(q) : this.tab === "mail" ? mailPanel(m) : this.tab === "logs" ? logsPanel(l) : this.tab === "warnings" ? warningsPanel(w) : feed(run, this.ctx);
    const scroller = h("div", { class: "tk-body", tabindex: "0", "aria-label": "Output" }, body);
    const prev = this.el.querySelector(".tk-body") as HTMLElement | null;
    const keep = prev?.scrollTop ?? 0;
    this.el.replaceChildren(items.length > 1 ? tabs(items, this.tab, (id) => { this.tab = id; this.update(this.run); }) : h("span", {}), scroller, statsBar(run));
    scroller.scrollTop = this.tab === "out" && run.status === "running" ? scroller.scrollHeight : keep;
  }
}
