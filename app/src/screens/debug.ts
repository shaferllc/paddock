import { h, btn, pill, select, input, card, pageHead, empty, toggle, confirmDialog, copy, mono, type Tone } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, toArray, lines, dumpsSnapshot, friendly, type Row } from "../lib/api";
import { act, app } from "../lib/ctx";
import type { Screen } from "../lib/types";

const ago = (iso: string) => {
  const s = (Date.now() - Date.parse(iso)) / 1000;
  if (!Number.isFinite(s)) return iso ?? "";
  if (s < 60) return "just now"; if (s < 3600) return `${Math.floor(s / 60)}m ago`; if (s < 86400) return `${Math.floor(s / 3600)}h ago`; return `${Math.floor(s / 86400)}d ago`;
};

/* ========================== Mail ========================== */
async function mailScreen(): Promise<Node> {
  const [list, boxes] = await Promise.all([json(["mail", "list"]).then(toArray), json(["mail", "mailboxes"]).then(toArray).catch(() => [] as Row[])]);
  let box = "all", sel: string | null = list[0]?.id ?? null;
  const listEl = h("div", { class: "rows", role: "listbox", "aria-label": "Messages" });
  const detail = h("section", { class: "card", "aria-live": "polite" });
  const paintList = () => {
    const rows = list.filter((m) => box === "all" || m.mailbox === box);
    listEl.replaceChildren(...(rows.length ? rows.map((m) => h("div", { class: "item click", role: "option", tabindex: "0", "aria-selected": String(m.id === sel), style: m.id === sel ? "background:var(--surface-3)" : "",
      onclick: () => pick(m.id), onkeydown: (e: KeyboardEvent) => { if (e.key === "Enter") pick(m.id); } },
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, m.subject || "(no subject)")), h("div", { class: "d" }, `${m.from}  ·  ${ago(m.date)}`)),
      m.mailbox && m.mailbox !== "-" ? pill(m.mailbox, "dim") : null)) : [empty("mail", "No mail", "Anything your sites send lands here instead of the internet.")]));
  };
  const pick = async (id: string) => {
    sel = id; paintList();
    detail.replaceChildren(h("div", { class: "mail-body" }, h("div", { class: "skel skel-row" }), h("div", { class: "skel skel-row" })));
    try {
      const m = await json<Row>(["mail", "show", id]);
      detail.replaceChildren(
        h("div", { class: "item", style: "align-items:flex-start" }, h("div", { class: "main" }, h("div", { class: "t", style: "font-size:15px" }, m.subject || "(no subject)"),
          h("div", { class: "d", style: "white-space:normal" }, `From ${m.from} to ${m.to}${m.cc ? `, cc ${m.cc}` : ""}  ·  ${ago(m.date)}`))),
        h("div", { class: "mail-body" },
          m.links?.length ? h("div", { style: "display:grid;gap:6px" }, h("span", { class: "label dimmer", style: "font-size:11px;font-weight:600;text-transform:uppercase;letter-spacing:.06em" }, "Links"),
            ...m.links.map((l: string) => h("div", { class: "cmd" }, h("code", {}, l), btn(null, () => copy(l, "Link copied"), { icon: "copy", aria: "Copy link", small: true, kind: "ghost" })))) : null,
          h("pre", {}, m.text ?? (m.html ? "(HTML-only message. Open in the browser to view it.)" : "(empty)")),
          m.attachments?.length ? h("div", { class: "dim" }, `${m.attachments.length} attachment${m.attachments.length > 1 ? "s" : ""}: ${m.attachments.map((a: Row) => a.filename).join(", ")}`) : null));
    } catch (e) { detail.replaceChildren(empty("alert", "Couldn't open message", friendly(e).message)); }
  };
  const mailboxSel = select({ aria: "Mailbox", value: "all", options: [{ value: "all", label: `All mailboxes (${list.length})` }, ...boxes.map((b) => ({ value: b.name, label: `${b.name} (${b.count})` }))], onchange: (v) => { box = v; paintList(); } });
  paintList();
  if (sel) pick(sel); else detail.replaceChildren(empty("mail", "Select a message"));
  return h("div", {},
    pageHead("Mail", "A local SMTP sink on :1025. Point your apps at it and read everything they send here.",
      btn("Send test", () => act(() => run(["mail", "send"]), "Test message sent"), { icon: "mail" }),
      btn("Clear all", async () => { if (await confirmDialog({ title: "Delete all captured mail?", message: `${list.length} messages will be removed.`, confirm: "Clear", danger: true })) act(() => run(["mail", "clear"]), "Mail cleared"); }, { icon: "trash", kind: "danger", disabled: !list.length })),
    list.length ? h("div", { class: "toolbar" }, mailboxSel) : null,
    list.length ? h("div", { class: "split" }, card(listEl), detail) : card(empty("mail", "Inbox zero", "Nothing captured yet. Send a test message to see the viewer in action.", btn("Send test message", () => act(() => run(["mail", "send"]), "Test message sent"), { kind: "primary", icon: "mail" }))));
}

/* ========================== Dumps ========================== */
const seen = new Map<number, Row>();
const TONE: Record<string, Tone> = { dump: "info", query: "accent", log: "warn", mail: "ok", job: "dim" };
function summary(d: Row): string {
  if (d.sql) return d.sql;
  if (d.message) return String(d.message);
  if (d.subject) return `Mail: ${d.subject}`;
  const v = d.values?.[0];
  return v ? (v.value !== undefined ? JSON.stringify(v.value) : v.children ? `${v.type}(${v.children.length})` : String(v.type)) : (d.label ?? d.type ?? "dump");
}
async function dumpsScreen(): Promise<Node> {
  let type = "all", paused = false;
  const list = h("div", { role: "log", "aria-label": "Dumps", "aria-live": "off" });
  const status = h("span", { class: "dim" });
  const paint = () => {
    const rows = [...seen.values()].filter((d) => type === "all" || d.type === type).sort((a, b) => b.id - a.id).slice(0, 300);
    list.replaceChildren(...(rows.length ? rows.map((d) => h("div", { class: "dump" },
      h("div", { style: "display:flex;gap:8px;align-items:center" }, pill(d.type ?? "dump", TONE[d.type] ?? "dim"), d.level ? pill(d.level, d.level === "error" ? "bad" : "warn") : null, d.site ? mono(d.site) : null, d.time ? h("span", { class: "dim" }, `${d.time} ms`) : null),
      h("div", { class: "body" }, summary(d)), d.file ? h("div", { class: "where mono" }, `${d.file}${d.line ? ":" + d.line : ""}`) : null)) :
      [empty("bug", "Waiting for dumps", "Call dump() or dd() in a linked site, or run a query, and it shows up here live.")]));
  };
  const poll = async () => {
    if (paused) return;
    try { for (const d of await dumpsSnapshot()) if (typeof d.id === "number") seen.set(d.id, d); status.textContent = "Live"; }
    catch (e) { status.textContent = friendly(e).down ? "Daemon off" : "Disconnected"; }
    paint();
  };
  const t = window.setInterval(poll, 2000);
  app.onLeave(() => clearInterval(t));
  await poll();
  const types = ["all", "dump", "query", "log", "mail"];
  const seg = h("div", { class: "seg", role: "group", "aria-label": "Filter by type" });
  const segPaint = () => seg.replaceChildren(...types.map((x) => h("button", { type: "button", "aria-pressed": String(type === x), onclick: () => { type = x; segPaint(); paint(); } }, x === "all" ? "All" : x)));
  segPaint();
  return h("div", {},
    pageHead("Dumps", "dump(), dd(), queries, logs and mail from every site, streamed from the daemon.", btn("Clear view", () => { seen.clear(); paint(); }, { icon: "trash" })),
    h("div", { class: "toolbar" }, seg, h("span", { class: "grow" }), status, h("span", { class: "dim" }, "Pause"), toggle(false, "Pause stream", (v) => { paused = v; })),
    card(list));
}

/* ========================== Request logs ========================== */
async function logsScreen(): Promise<Node> {
  const sites = toArray(await json("sites"));
  if (!sites.length) return h("div", {}, pageHead("Logs", "Request logs per site."), card(empty("list", "No sites to read logs from")));
  const site = select({ aria: "Site", value: sessionStorage.getItem("log-site") ?? sites[0].name, options: sites.map((s) => s.name), onchange: () => { sessionStorage.setItem("log-site", site.value); load(); } });
  let n = 200, q = "", text = "";
  const view = h("pre", { class: "code log-view", style: "max-height:calc(100vh - 260px)", tabindex: "0", "aria-label": "Request log" });
  const paint = () => {
    const ls = lines(text).filter((l) => l.toLowerCase().includes(q));
    view.replaceChildren(...(ls.length ? ls.map((l) => h("span", { class: `log-line ${/ 5\d\d \d+ms/.test(l) ? "err" : / 4\d\d \d+ms/.test(l) ? "warn" : ""}` }, l)) : [h("span", { class: "dim" }, "No log lines.")]));
    view.scrollTop = view.scrollHeight;
  };
  const load = async () => { try { text = await run(["logs", site.value, "-n", String(n)]); } catch (e) { text = friendly(e).message; } paint(); };
  let timer = 0;
  app.onLeave(() => clearInterval(timer));
  load();
  return h("div", {},
    pageHead("Logs", "Tail the request log of any site. 4xx lines are amber, 5xx red."),
    h("div", { class: "toolbar" }, site, select({ aria: "Lines", value: "200", options: ["100", "200", "500", "2000"].map((v) => ({ value: v, label: `Last ${v}` })), onchange: (v) => { n = Number(v); load(); } }),
      h("div", { class: "search-wrap grow" }, icon("search", 14), input({ aria: "Filter log lines", placeholder: "Filter lines", oninput: (v) => { q = v.toLowerCase(); paint(); } })),
      btn("Refresh", load, { icon: "refresh" }), h("span", { class: "dim" }, "Follow"), toggle(false, "Follow log", (on) => { clearInterval(timer); if (on) timer = window.setInterval(load, 2500); })),
    card(view));
}
export const debugScreens: Screen[] = [
  { id: "mail", title: "Mail", group: "Debug", icon: "mail", keywords: "smtp inbox messages", render: mailScreen },
  { id: "dumps", title: "Dumps", group: "Debug", icon: "bug", keywords: "dd dump queries", render: dumpsScreen },
  { id: "logs", title: "Logs", group: "Debug", icon: "list", keywords: "requests tail access", render: logsScreen },
];
