import { invoke } from "@tauri-apps/api/core";
import "./style.css";

type Row = Record<string, any>;

/* ---- CLI contract (mirrors gui/Sources/DplyLocal/DplyCLI.swift) ---------- */
const read = <T = any>(args: string[]) => invoke<T>("dpl_json", { args });
const run = (args: string[]) => invoke<string>("dpl_run", { args });
const errText = (e: unknown) => (typeof e === "string" ? e : (e as Error)?.message ?? String(e));

/* ---- tiny DOM helper (text only; never innerHTML, mail/dumps are untrusted) */
function h(tag: string, props: Record<string, any> = {}, ...kids: (Node | string | null | false)[]): HTMLElement {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "class") el.className = v;
    else if (v === true) el.setAttribute(k, "");
    else if (v !== false && v != null) el.setAttribute(k, String(v));
  }
  for (const k of kids) if (k) el.append(k);
  return el;
}
const btn = (label: string, onclick: () => void, o: { primary?: boolean; aria?: string } = {}) =>
  h("button", { class: "btn" + (o.primary ? " primary" : ""), type: "button", "aria-label": o.aria, onclick }, label);
const pill = (text: string, kind: "ok" | "warn" | "bad" | "dim") => h("span", { class: `pill ${kind}` }, text);

/* ---- shell ---------------------------------------------------------------- */
const screens: { id: string; label: string; render: (m: HTMLElement) => Promise<void> | void }[] = [
  { id: "sites", label: "Sites", render: sites },
  { id: "services", label: "Services", render: services },
  { id: "php", label: "PHP", render: php },
  { id: "mail", label: "Mail", render: mail },
  { id: "dumps", label: "Dumps", render: dumps },
  { id: "doctor", label: "Doctor", render: doctor },
];
let current = "sites";
let timer: number | undefined;
const app = document.getElementById("app")!;
const navEl = h("nav", { "aria-label": "Sections" });
const mainEl = h("main", { id: "main", tabindex: "-1" });
app.append(h("div", { class: "shell" }, navEl, mainEl));

function buildNav() {
  navEl.replaceChildren(h("h1", {}, "dply local"));
  screens.forEach((s, i) => {
    const b = h("button", { type: "button", "aria-current": s.id === current ? "page" : null, onclick: () => go(s.id) },
      s.label, h("span", { class: "hint", "aria-hidden": "true" }, String(i + 1)));
    navEl.append(b);
  });
}
async function go(id: string) {
  current = id;
  window.clearInterval(timer);
  buildNav();
  mainEl.replaceChildren(h("p", { class: "dim", role: "status" }, "Loading…"));
  const s = screens.find((x) => x.id === id)!;
  try { await s.render(mainEl); } catch (e) { mainEl.replaceChildren(h("div", { class: "banner", role: "alert" }, errText(e))); }
}
const reload = () => go(current);

// Keyboard: 1-6 jump to a screen; Up/Down move between nav items.
document.addEventListener("keydown", (e) => {
  const t = e.target as HTMLElement;
  if (/^(INPUT|SELECT|TEXTAREA)$/.test(t.tagName) || e.metaKey || e.ctrlKey || e.altKey) return;
  const n = Number(e.key);
  if (n >= 1 && n <= screens.length) { go(screens[n - 1].id); e.preventDefault(); }
  if (t.closest("nav") && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
    const items = [...navEl.querySelectorAll("button")];
    const i = items.indexOf(t as HTMLButtonElement) + (e.key === "ArrowDown" ? 1 : -1);
    items[(i + items.length) % items.length].focus();
    e.preventDefault();
  }
});

function header(title: string, ...actions: Node[]) {
  return h("div", { class: "head" }, h("h2", {}, title), ...actions);
}
/** Run a mutation, surface errors in a banner, then refresh. */
async function act(fn: () => Promise<unknown>) {
  try { await fn(); } catch (e) {
    mainEl.prepend(h("div", { class: "banner", role: "alert" }, errText(e)));
    return;
  }
  await reload();
}
const empty = (t: string) => h("div", { class: "empty" }, t);
const toArray = (v: any): Row[] => (Array.isArray(v) ? v : v ? [v] : []);

/* ---- Sites ---------------------------------------------------------------- */
async function sites(m: HTMLElement) {
  const [list, phps] = await Promise.all([read(["sites"]).then(toArray), read(["php"]).then(toArray).catch(() => [] as Row[])]);
  const versions: string[] = phps.map((p) => p.version).filter(Boolean);
  const path = h("input", { type: "text", "aria-label": "Project directory", placeholder: "/path/to/project" }) as HTMLInputElement;
  const name = h("input", { type: "text", "aria-label": "Site name (optional)", placeholder: "name (optional)", style: "min-width:140px" }) as HTMLInputElement;
  const form = h("div", { class: "form", role: "group", "aria-label": "Add sites" }, path, name,
    btn("Link", () => path.value && act(() => run(["link", path.value, ...(name.value ? ["--name", name.value] : [])]))),
    btn("Park", () => path.value && act(() => run(["park", path.value])), { aria: "Park directory" }));
  const card = h("div", { class: "card" });
  if (!list.length) card.append(empty("No sites yet. Link a project directory or park a folder of projects."));
  for (const s of list) {
    const sel = h("select", { "aria-label": `PHP version for ${s.name}`,
      onchange: (e: Event) => act(() => run(["use", (e.target as HTMLSelectElement).value, s.name])) },
      h("option", { value: "" , disabled: true, selected: !s.php }, s.php ? "" : "default"),
      ...versions.map((v) => h("option", { value: v, selected: v === s.php }, v)));
    card.append(h("div", { class: "row" },
      h("div", { class: "grow" }, h("div", { class: "name" }, s.name), h("div", { class: "dim mono" }, s.path ?? s.url ?? "")),
      s.serving ? pill("running", "ok") : null,
      sel,
      h("label", { class: "check" },
        h("input", { type: "checkbox", checked: !!s.secure, "aria-label": `Secure ${s.name} with HTTPS`,
          onchange: (e: Event) => act(() => run([(e.target as HTMLInputElement).checked ? "secure" : "unsecure", s.name])) }), "HTTPS"),
      btn("Open", () => run(["open", s.name]).catch((e) => mainEl.prepend(h("div", { class: "banner", role: "alert" }, errText(e)))),
        { aria: `Open ${s.name} in browser` }),
      btn("Unlink", () => act(() => run(["unlink", s.name])), { aria: `Unlink ${s.name}` })));
  }
  m.replaceChildren(header("Sites", btn("Refresh", reload)), form, card);
}

/* ---- Services ------------------------------------------------------------- */
async function services(m: HTMLElement) {
  const list = toArray(await read(["services"]));
  const card = h("div", { class: "card" });
  if (!list.length) card.append(empty("No services configured."));
  for (const s of list) {
    const running = s.running === true;
    card.append(h("div", { class: "row" },
      h("div", { class: "grow" }, h("div", { class: "name" }, s.name),
        h("div", { class: "dim" }, [s.engine, s.version, s.port ? `port ${s.port}` : ""].filter(Boolean).join(" · "))),
      pill(running ? "running" : "stopped", running ? "ok" : "dim"),
      btn(running ? "Stop" : "Start", () => act(() => run(["service", running ? "stop" : "start", s.name])),
        { aria: `${running ? "Stop" : "Start"} ${s.name}` }),
      running ? btn("Restart", () => act(() => run(["service", "restart", s.name])), { aria: `Restart ${s.name}` }) : null));
  }
  m.replaceChildren(header("Services", btn("Refresh", reload)), card);
}

/* ---- PHP ------------------------------------------------------------------ */
async function php(m: HTMLElement) {
  const list = toArray(await read(["php"]));
  const card = h("div", { class: "card" });
  if (!list.length) card.append(empty("No PHP versions installed."));
  for (const p of list) {
    card.append(h("div", { class: "row" },
      h("div", { class: "grow" }, h("div", { class: "name" }, `PHP ${p.version}`), h("div", { class: "dim mono" }, p.binary ?? "")),
      p.default ? pill("default", "ok") : btn("Make default", () => act(() => run(["use", p.version, "--default"])), { aria: `Make PHP ${p.version} the default` })));
  }
  m.replaceChildren(header("PHP", btn("Refresh", reload)), card);
}

/* ---- Mail ----------------------------------------------------------------- */
async function mail(m: HTMLElement) {
  const list = toArray(await read(["mail", "list"]));
  const listCard = h("div", { class: "card", role: "list", "aria-label": "Messages" });
  const detail = h("div", { class: "card", "aria-live": "polite" }, empty("Select a message."));
  if (!list.length) listCard.append(empty("No mail captured."));
  for (const msg of list) {
    listCard.append(h("div", { class: "row", role: "listitem" },
      h("button", { class: "btn grow", type: "button", style: "text-align:left", onclick: async () => {
        detail.replaceChildren(h("p", { class: "dim", style: "padding:14px" }, "Loading…"));
        try {
          const full = await read<Row>(["mail", "show", String(msg.id)]);
          detail.replaceChildren(
            h("div", { class: "row" }, h("div", { class: "grow" }, h("div", { class: "name" }, full.subject ?? "(no subject)"),
              h("div", { class: "dim" }, `From ${full.from ?? ""} → ${full.to ?? ""}`))),
            h("pre", { class: "body" }, full.text ?? (full.html ? "(HTML-only message)" : "(empty)")));
        } catch (e) { detail.replaceChildren(h("div", { class: "banner", role: "alert" }, errText(e))); }
      } }, h("div", { class: "name" }, msg.subject || "(no subject)"), h("div", { class: "dim" }, `${msg.from ?? ""} · ${msg.date ?? ""}`))));
  }
  m.replaceChildren(header("Mail", btn("Refresh", reload), btn("Clear all", () => act(() => run(["mail", "clear"])))),
    h("div", { class: "split" }, listCard, detail));
}

/* ---- Dumps ---------------------------------------------------------------- */
const seen = new Map<number, Row>();
function dumpSummary(d: Row): string {
  if (d.sql) return d.sql;
  if (d.message) return `${d.level ?? "log"}: ${d.message}`;
  if (d.subject) return `mail: ${d.subject}`;
  const v = d.values?.[0];
  return v ? JSON.stringify(v.value ?? v.children?.length ?? v.type) : (d.label ?? d.type ?? "dump");
}
async function dumps(m: HTMLElement) {
  const list = h("div", { class: "card", role: "log", "aria-label": "Dumps" });
  const paint = () => {
    const rows = [...seen.values()].sort((a, b) => b.id - a.id).slice(0, 300);
    list.replaceChildren(...(rows.length ? rows.map((d) => h("div", { class: "row" },
      pill(d.type ?? "dump", "dim"),
      h("div", { class: "grow" }, h("div", { class: "mono" }, dumpSummary(d)),
        h("div", { class: "dim" }, [d.site, d.file && `${d.file}${d.line ? ":" + d.line : ""}`].filter(Boolean).join(" · "))))) : [empty("Waiting for dumps. Use dump() or dd() in a linked site.")]));
  };
  const poll = async () => {
    try {
      for (const d of await invoke<Row[]>("dumps_snapshot")) if (typeof d.id === "number") seen.set(d.id, d);
      document.getElementById("dump-err")?.remove();
    } catch (e) {
      if (!document.getElementById("dump-err")) m.prepend(h("div", { id: "dump-err", class: "banner", role: "alert" }, errText(e)));
    }
    paint();
  };
  m.replaceChildren(header("Dumps", btn("Clear view", () => { seen.clear(); paint(); })), list);
  paint();
  await poll();
  timer = window.setInterval(poll, 2000);
}

/* ---- Doctor --------------------------------------------------------------- */
async function doctor(m: HTMLElement) {
  const rep = await read<Row>(["doctor"]);
  const checks: Row[] = rep.checks ?? [];
  const sum = rep.summary ?? {};
  const kind = (s: string) => (s === "pass" ? "ok" : s === "warn" ? "warn" : s === "fail" ? "bad" : "dim");
  const label = (s: string) => ({ pass: "Healthy", warn: "Warning", fail: "Problem", info: "Info" } as Row)[s] ?? s;
  const out: Node[] = [header("Doctor", btn("Re-run", reload, { primary: true })),
    h("p", { class: "dim", role: "status" }, `${sum.pass ?? 0} passed, ${sum.warn ?? 0} warning(s), ${sum.fail ?? 0} problem(s)`)];
  for (const cat of rep.categories ?? [...new Set(checks.map((c) => c.category))]) {
    const rows = checks.filter((c) => c.category === cat);
    if (!rows.length) continue;
    const card = h("div", { class: "card" });
    for (const c of rows) {
      const fix = c.fix;
      const runnable = fix && !fix.sudo && !fix.placeholder && !String(fix.command).includes("<") && String(fix.command).split(/\s+/)[0] === "dpl";
      card.append(h("div", { class: "row" },
        pill(label(c.status), kind(c.status)),
        h("div", { class: "grow" }, h("div", { class: "name" }, c.title), h("div", { class: "dim" }, c.detail), c.hint ? h("div", { class: "dim" }, c.hint) : null,
          fix?.command ? h("div", { class: "dim mono" }, fix.command) : null),
        fix && c.status !== "pass" ? (runnable
          ? btn(fix.label || "Fix", () => act(() => invoke("run_fix", { command: fix.command, sudo: !!fix.sudo, placeholder: !!fix.placeholder })), { aria: `Fix: ${c.title}` })
          : btn("Copy command", async (/* needs terminal */) => { await navigator.clipboard?.writeText(fix.command); }, { aria: `Copy fix command for ${c.title}` })) : null));
    }
    out.push(h("h3", { class: "cat" }, cat), card);
  }
  m.replaceChildren(...out);
}

buildNav();
go(current);
