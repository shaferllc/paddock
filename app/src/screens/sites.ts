import { h, btn, pill, toggle, select, input, field, card, pageHead, empty, tabs, dialog, confirmDialog, promptDialog, toast, copy, sectionTitle, mono, type Kid } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, toArray, lines, has, type Row, friendly } from "../lib/api";
import { act, app, daemonDown } from "../lib/ctx";
import type { Screen } from "../lib/types";

let cache: Row[] = [];
export const sitesCache = () => cache;
export const primeSites = () => json("sites").then((l) => { cache = toArray(l); }).catch(() => {});

const PHP_MODES = ["off", "debug", "debug,develop", "profile", "trace"];
const RUNTIMES = [{ value: "fpm", label: "PHP-FPM" }, { value: "octane-swoole", label: "Octane (Swoole)" }, { value: "octane-roadrunner", label: "Octane (RoadRunner)" }, { value: "octane-frankenphp", label: "Octane (FrankenPHP)" }];
const initials = (n: string) => n.replace(/[^a-z0-9]/gi, "").slice(0, 2) || "?";
const isPhp = (s: Row) => !!s.php;

/* ========================== Sites list ========================== */
async function sitesScreen(): Promise<Node> {
  const [list, phps] = await Promise.all([json("sites").then(toArray), json("php").then(toArray).catch(() => [] as Row[])]);
  cache = list;
  const versions: string[] = phps.map((p) => p.version);
  let q = "", filter = "all";
  const rowsEl = h("div", { class: "rows" });
  const matches = (s: Row) => {
    if (q && !`${s.name} ${s.host} ${s.framework ?? ""} ${(s.tags ?? []).join(" ")}`.toLowerCase().includes(q)) return false;
    if (filter === "serving") return s.serving;
    if (filter === "secure") return s.secure;
    if (filter === "php") return s.kind === "php";
    if (filter === "node") return s.kind === "node" || s.dev;
    if (filter === "stopped") return !s.serving;
    return true;
  };
  const paint = () => {
    const rows = list.filter(matches);
    rowsEl.replaceChildren(...(rows.length ? rows.map(row) : [empty("search", "No matching sites", "Try a different search or clear the filter.", btn("Clear filters", () => { q = ""; filter = "all"; search.value = ""; segPaint(); paint(); }))]));
  };
  const row = (s: Row) => h("div", { class: "item click", tabindex: "0", role: "button", "aria-label": `${s.name}, open details`,
    onclick: (e: Event) => { if (!(e.target as HTMLElement).closest(".acts")) openSite(s.name); },
    onkeydown: (e: KeyboardEvent) => { if ((e.key === "Enter" || e.key === " ") && e.target === e.currentTarget) { e.preventDefault(); openSite(s.name); } } },
    h("div", { class: `site-ico ${s.serving ? "on" : ""}` }, initials(s.name)),
    h("div", { class: "main" },
      h("div", { class: "t" }, h("span", {}, s.name), s.secure ? h("span", { title: "HTTPS", style: "color:var(--ok);display:inline-flex" }, icon("lock", 13)) : null,
        ...(s.tags ?? []).slice(0, 3).map((t: string) => h("span", { class: "chip" }, t))),
      h("div", { class: "d mono" }, s.host + (s.source === "parked" ? "  ·  parked" : ""))),
    h("div", { class: "meta" },
      s.site_type_label ? pill(s.site_type_label, "accent") : s.framework ? pill(s.framework, "dim") : null,
      s.suggested_type ? pill(`${s.suggested_label}? not enabled`, "dim") : null,
      s.php ? pill(`PHP ${s.php}`, "info", false) : null,
      s.runtime ? pill(String(s.runtime).replace("octane-", "octane "), "accent") : null,
      s.dev_running ? pill(s.dev_port ? `dev :${s.dev_port}` : "dev", "ok", true) : null,
      s.serving ? pill("serving", "ok", true) : pill("stopped", "dim", true)),
    h("div", { class: "acts" },
      btn(null, () => act(() => run(["open", s.name]), undefined, { reload: false }), { icon: "external", aria: `Open ${s.name} in browser`, kind: "ghost", small: true }),
      btn(null, () => openSite(s.name), { icon: "chevron", aria: `Details for ${s.name}`, kind: "ghost", small: true })));
  const search = input({ aria: "Search sites", placeholder: "Search by name, framework or tag", oninput: (v) => { q = v.trim().toLowerCase(); paint(); } });
  const seg = h("div", { class: "seg", role: "group", "aria-label": "Filter sites" });
  const FILTERS: [string, string][] = [["all", "All"], ["serving", "Serving"], ["stopped", "Stopped"], ["secure", "HTTPS"], ["php", "PHP"], ["node", "Node"]];
  const segPaint = () => seg.replaceChildren(...FILTERS.map(([id, l]) => h("button", { type: "button", "aria-pressed": String(filter === id), onclick: () => { filter = id; segPaint(); paint(); } }, l)));
  segPaint(); paint();

  const link = () => linkDialog(versions);
  document.addEventListener("dpl:link", link, { once: true });
  app.onLeave(() => document.removeEventListener("dpl:link", link));

  const serving = list.filter((s) => s.serving).length, secure = list.filter((s) => s.secure).length;
  const stats = h("div", { class: "stats" },
    stat("Sites", String(list.length)), stat("Serving", String(serving), `of ${list.length}`), stat("HTTPS", String(secure)), stat("PHP versions", String(new Set(list.map((s) => s.php).filter(Boolean)).size)));
  return h("div", {},
    pageHead("Sites", "Every project dpl serves on a .test domain. Click a site for runtime, debugging, worktrees and logs.",
      btn("Park folder", () => parkDialog(), { icon: "folder" }), btn("Link project", link, { kind: "primary", icon: "plus" })),
    list.length ? stats : null,
    list.length ? h("div", { class: "toolbar" }, h("div", { class: "search-wrap grow" }, icon("search", 14), search), seg) : null,
    list.length ? card(rowsEl) : card(empty("globe", "No sites yet", "Link a project directory to serve it at name.test, or park a folder and every project inside becomes a site.",
      btn("Link project", link, { kind: "primary", icon: "plus" }), btn("Park folder", () => parkDialog(), { icon: "folder" }))));
}
const stat = (k: string, v: string, sub?: string) => h("div", { class: "stat" }, h("div", { class: "k" }, k), h("div", { class: "v" }, v, sub ? h("small", {}, sub) : null));

function linkDialog(_versions: string[]) {
  const path = input({ aria: "Project directory", placeholder: "/Users/you/Projects/my-app", mono: true });
  const name = input({ aria: "Site name", placeholder: "defaults to the folder name" });
  const d = dialog({ title: "Link a project", sub: "Serve one directory as <name>.test.", body: h("div", { class: "grid" },
    field("Project directory", path, "Absolute path to the project root."), field("Site name (optional)", name)),
    actions: [btn("Cancel", () => d.close(), { kind: "ghost" }), btn("Link", async () => {
      if (!path.value.trim()) { toast("Enter a project directory.", "bad"); return; }
      if (await act(() => run(["link", path.value.trim(), ...(name.value.trim() ? ["--name", name.value.trim()] : [])]), "Project linked")) d.close();
    }, { kind: "primary" })] });
  path.focus();
}
function parkDialog() {
  const path = input({ aria: "Folder to park", placeholder: "/Users/you/Sites", mono: true });
  const d = dialog({ title: "Park a folder", sub: "Each subdirectory becomes a <name>.test site automatically.", body: field("Folder", path),
    actions: [btn("Cancel", () => d.close(), { kind: "ghost" }), btn("Park", async () => { if (path.value.trim() && await act(() => run(["park", path.value.trim()]), "Folder parked")) d.close(); }, { kind: "primary" })] });
  path.focus();
}

/* ========================== Site detail drawer ========================== */
export function openSite(name: string, startTab = "overview") {
  let tab = startTab;
  const body = h("div", { class: "grid" });
  const dlg = dialog({ title: name, side: true, body });
  const titleEl = dlg.el.querySelector(".dlg-head > div") as HTMLElement;
  const paint = async () => {
    let s: Row | undefined;
    try { s = toArray(await json(["sites"])).find((x) => x.name === name); }
    catch (e) { const err = friendly(e); body.replaceChildren(err.down ? daemonDown("Site details") : empty("alert", "Couldn't load site", err.message, btn("Retry", paint))); return; }
    if (!s) { body.replaceChildren(empty("globe", "Site not found", "It may have been unlinked.", btn("Close", () => dlg.close()))); return; }
    titleEl.replaceChildren(h("h2", {}, s.name), h("p", { class: "sub mono" }, s.url));
    const tabEl = tabs([{ id: "overview", label: "Overview" }, { id: "tools", label: "Tools" }, { id: "worktrees", label: "Worktrees" }, { id: "logs", label: "Logs" }], tab, (id) => { tab = id; paint(); });
    const panel = h("div", { class: "grid" });
    body.replaceChildren(tabEl, panel);
    const dact = async (fn: () => Promise<unknown>, msg?: string) => { if (await act(fn, msg, { reload: false })) { await paint(); app.reload(); } };
    if (tab === "overview") panel.replaceChildren(...(await overview(s, dact)));
    else if (tab === "tools") panel.replaceChildren(...(await tools(s, dact)));
    else if (tab === "worktrees") panel.replaceChildren(...(await worktrees(s, dact)));
    else panel.replaceChildren(...logs(s));
  };
  body.replaceChildren(h("div", { class: "skel skel-row" }), h("div", { class: "skel skel-row" }));
  paint();
}
app.openSite = (n) => openSite(n);
type DAct = (fn: () => Promise<unknown>, msg?: string) => Promise<void>;
const pathRow = (label: string, v: string) => [h("div", { class: "k" }, label), h("div", { class: "v mono" }, h("span", { style: "flex:1;min-width:0" }, v), btn(null, () => copy(v, "Path copied"), { icon: "copy", aria: `Copy ${label}`, kind: "ghost", small: true }))];

async function overview(s: Row, dact: DAct): Promise<Node[]> {
  const [phps, adapters] = await Promise.all([json("php").then(toArray).catch(() => [] as Row[]), json("adapters").then(toArray).catch(() => [] as Row[])]);
  // Detected by the daemon from the project's files. Never enabled for you: a site type runs the repo's own commands.
  const suggested = s.suggested_type ? adapters.find((a) => a.name === s.suggested_type) ?? { name: s.suggested_type, label: s.suggested_label, command: "" } : undefined;
  const enable = async (a: Row) => {
    if (await confirmDialog({ title: `Enable ${a.label} for ${s.name}?`, message: `dpl will run this project's own start command on the first visit: ${a.command || a.name}. Only enable it for code you trust.`, confirm: "Enable" })) dact(() => run(["adapter", "set", s.name, a.name]), `Type set to ${a.label}`);
  };
  const tagInput = input({ aria: "Add tag", placeholder: "add tag", width: "110px", onenter: () => addTag() });
  const addTag = () => { const t = tagInput.value.trim(); if (t) dact(() => run(["tags", "add", s.name, t]), `Tagged ${t}`); };
  const typeVal = s.site_type ?? "";
  return [
    h("div", { class: "toolbar", style: "margin:0" },
      btn("Open in browser", () => act(() => run(["open", s.name]), undefined, { reload: false }), { icon: "external", kind: "primary" }),
      btn("Copy tinker command", () => copy(`dpl tinker ${s.name}`, "Tinker command copied"), { icon: "terminal", title: "Tinker needs a terminal; paste it there" }),
      btn("Relink", async () => { const p = await promptDialog({ title: "Relink site", label: "New project directory", value: s.path, mono: true, confirm: "Relink" }); if (p) dact(() => run(["relink", s.name, p]), "Site relinked"); }, { icon: "link" }),
      btn("Unlink", async () => { if (await confirmDialog({ title: `Unlink ${s.name}?`, message: "dpl stops serving it. Your project files are untouched.", confirm: "Unlink", danger: true })) { await act(() => run(["unlink", s.name]), "Site unlinked"); document.querySelector<HTMLDialogElement>("dialog.side")?.close(); } }, { icon: "unlink", kind: "danger" })),
    card(h("div", { class: "kv" },
      h("div", { class: "k" }, "Status"), h("div", { class: "v" }, s.serving ? pill("serving", "ok", true) : pill("stopped", "dim", true), pill(s.source, "dim"), s.site_type_label ? pill(s.site_type_label, "accent") : s.framework ? pill(s.framework, "dim") : null),
      h("div", { class: "k" }, "HTTPS"), h("div", { class: "v" }, toggle(!!s.secure, `HTTPS for ${s.name}`, (on) => dact(() => run([on ? "secure" : "unsecure", s.name]), on ? "HTTPS enabled" : "HTTPS disabled")), h("span", { class: "dim" }, s.secure ? "Served over TLS with the local CA" : "Plain HTTP")),
      ...(isPhp(s) ? [
        h("div", { class: "k" }, "PHP"), h("div", { class: "v" }, select({ aria: "PHP version", value: s.php, options: phps.map((p) => p.version), onchange: (v) => dact(() => run(["use", v, s.name]), `PHP ${v} pinned`) }), s.requires_php ? h("span", { class: "dim" }, `requires ${s.requires_php}`) : null),
        h("div", { class: "k" }, "Runtime"), h("div", { class: "v" }, select({ aria: "Runtime", value: s.runtime ?? "fpm", options: RUNTIMES, onchange: (v) => dact(() => run(["runtime", s.name, v]), "Runtime changed") })),
      ] : []),
      h("div", { class: "k" }, "Site type"), h("div", { class: "v" },
        select({ aria: "Site type", value: typeVal, options: [{ value: "", label: isPhp(s) ? "PHP / static (default)" : "Choose type" }, ...adapters.map((a) => ({ value: a.name, label: a.label }))],
          onchange: (v) => dact(() => run(v ? ["adapter", "set", s.name, v] : ["adapter", "clear", s.name]), v ? `Type set to ${v}` : "Type cleared") }),
        suggested && typeVal !== suggested.name ? btn(`Enable ${suggested.label}`, () => enable(suggested), { small: true, icon: "sparkle", kind: "primary", title: "Detected from the project; not enabled until you choose it" }) : null,
        suggested && typeVal !== suggested.name ? h("span", { class: "dim" }, `Looks like ${suggested.label}`) : null),
      h("div", { class: "k" }, "Tags"), h("div", { class: "v", style: "flex-wrap:wrap" },
        ...(s.tags ?? []).map((t: string) => h("span", { class: "chip" }, t, h("button", { type: "button", "aria-label": `Remove tag ${t}`, onclick: () => dact(() => run(["tags", "rm", s.name, t])) }, icon("x", 11)))), tagInput, btn(null, addTag, { icon: "plus", aria: "Add tag", small: true, kind: "ghost" })),
      ...pathRow("Directory", s.path), ...pathRow("Docroot", s.docroot))),
    ...(s.node_agent || s.node ? [sectionTitle("Node"), card(h("div", { class: "kv" },
      h("div", { class: "k" }, "Version"), h("div", { class: "v" }, s.node ? mono(s.node) : h("span", { class: "dim" }, "not pinned"), s.node_source ? pill(s.node_source, "dim") : null,
        btn("Pin version", async () => { const v = await promptDialog({ title: `Pin Node for ${s.name}`, label: "Node version", placeholder: "22", confirm: "Pin", hint: "Writes .nvmrc in the project." }); if (v) dact(() => run(["node", "use", v, s.name]), "Node pinned"); }, { small: true })),
      h("div", { class: "k" }, "Package manager"), h("div", { class: "v" }, s.node_agent ? mono(s.node_agent) : "none", s.node_framework ? pill(s.node_framework, "dim") : null)))] : []),
    ...(s.database || s.db_branch ? [sectionTitle("Branch database"), card(h("div", { class: "kv" },
      h("div", { class: "k" }, "Database"), h("div", { class: "v" }, mono(s.database ?? "none"), s.db_branch ? pill(`branch ${s.db_branch}`, "accent") : null),
      h("div", { class: "k" }, "Actions"), h("div", { class: "v" },
        btn("Switch to branch", () => dact(() => run(["db", "switch", s.name]), "Switched database to current branch"), { small: true, icon: "branch" }),
        btn("Detach", () => dact(() => run(["db", "detach", s.name]), "Branch database detached"), { small: true, kind: "ghost" }))))]
      : [sectionTitle("Branch database"), card(h("div", { class: "kv" }, h("div", { class: "k" }, "Database"), h("div", { class: "v" }, h("span", { class: "dim" }, "Give every git branch its own database copy."),
        btn("Attach", () => dact(() => run(["db", "attach", s.name]), "Branch database attached"), { small: true, icon: "branch" }))))]),
  ];
}

async function tools(s: Row, dact: DAct): Promise<Node[]> {
  const sections: Node[] = [];
  if (isPhp(s)) {
    sections.push(sectionTitle("PHP debugging"), card(h("div", { class: "kv" },
      h("div", { class: "k" }, "Xdebug"), h("div", { class: "v" }, select({ aria: "Xdebug mode", value: s.xdebug, options: PHP_MODES, onchange: (v) => dact(() => run(["xdebug", "mode", v, s.name]), `Xdebug: ${v}`) }), !s.xdebug_installed ? h("span", { class: "dim" }, "extension installs on first enable") : null),
      h("div", { class: "k" }, "SPX profiler"), h("div", { class: "v" }, toggle(!!s.profile, "SPX profiler", (on) => dact(() => run(["profile", on ? "on" : "off", s.name]), on ? "Profiler on" : "Profiler off")),
        s.profile ? btn("Open flame graphs", () => act(() => run(["profile", "open", s.name]), undefined, { reload: false }), { small: true, icon: "external" }) : null),
      h("div", { class: "k" }, "Opcache preload"), h("div", { class: "v" }, toggle(!!s.preload, "Opcache preload", (on) => dact(() => run(["preload", on ? "on" : "off", s.name]), on ? "Preload on" : "Preload off")), s.preload ? mono(s.preload) : h("span", { class: "dim" }, "off")),
      h("div", { class: "k" }, "Octane watch"), h("div", { class: "v" }, s.runtime?.startsWith("octane") ? toggle(!!s.watch, "Reload on save", (on) => dact(() => run(["octane", "watch", s.name, on ? "on" : "off"]), "Updated")) : h("span", { class: "dim" }, "Only for Octane runtimes")))));
  }
  if (s.site_type && FRAMEWORKS[s.site_type]) sections.push(...(await frameworkTools(s, dact)));
  if (s.node_agent) {
    sections.push(sectionTitle("Dev server"), card(h("div", { class: "kv" },
      h("div", { class: "k" }, "Supervised"), h("div", { class: "v" }, toggle(!!s.dev_running, "Run dev server", (on) => dact(() => run(["dev", on ? "on" : "off", s.name]), on ? "Dev server started" : "Dev server stopped")),
        s.dev_running ? pill(s.dev_port ? `listening :${s.dev_port}` : "running", "ok", true) : h("span", { class: "dim" }, s.dev ? `npm run ${s.dev}` : "no dev script"),
        s.dev_running ? btn("Restart", () => dact(() => run(["dev", "restart", s.name]), "Dev server restarted"), { small: true, icon: "refresh" }) : null))));
  }
  const label = input({ aria: "Share label", placeholder: `${s.name}-you`, value: "", width: "170px" });
  let share: Row | undefined;
  try { share = toArray((await json(["share"])).shares).find((x) => x.site === s.name); } catch { /* optional */ }
  sections.push(sectionTitle("Share"), card(h("div", { class: "kv" },
    h("div", { class: "k" }, "Public URL"), h("div", { class: "v", style: "flex-wrap:wrap" },
      share?.running ? [pill("live", "ok", true), h("a", { class: "link mono", href: share.url, target: "_blank", rel: "noreferrer" }, share.url), btn("Stop", () => dact(() => run(["share", "off", s.name]), "Sharing stopped"), { small: true })]
        : [label, btn("Share via Jetty", () => label.value.trim() ? dact(() => run(["share", "on", s.name, label.value.trim()]), "Sharing started") : toast("Pick a label for the public URL.", "bad"), { small: true, icon: "share" }),
          share?.detail ? h("div", { class: "dim", style: "flex-basis:100%;font-size:12px" }, share.detail) : null]))));
  return sections;
}

/* Framework-specific actions for Go and Rust site types. */
interface Framework { label: string; console?: (site: string, args: string[]) => string[]; quick: string[]; install: { label: string; args: string[]; note: string }[]; db?: boolean }
const FRAMEWORKS: Record<string, Framework> = {
  "laravel-go": { label: "Laravel Go", console: (n, a) => ["laravel", "console", "--site", n, ...a], quick: ["list", "route:list", "migrate"], db: true,
    install: [{ label: "Install Laravel CLI", args: ["laravel", "install", "--yes"], note: "Runs the official installer: curl -fsSL https://laravel.com/install.sh | sh" }, { label: "Check Go toolchain", args: ["go", "install", "--no-air"], note: "Laravel Go needs Go 1.27+." }] },
  "laravel-rust": { label: "Laravel Rust", console: (n, a) => ["laravel", "console", "--site", n, ...a], quick: ["list", "route:list", "migrate"], db: true,
    install: [{ label: "Install Laravel CLI", args: ["laravel", "install", "--yes"], note: "Runs the official installer: curl -fsSL https://laravel.com/install.sh | sh" }, { label: "Install Rust toolchain", args: ["rust", "install"], note: "rustup + a stable toolchain. Laravel Rust needs Rust 1.99+." }] },
  goravel: { label: "Goravel", console: (n, a) => ["goravel", "artisan", "--site", n, ...a], quick: ["list", "migrate", "key:generate"], db: true,
    install: [{ label: "Install air + check Go", args: ["go", "install"], note: "go install github.com/air-verse/air@latest for hot reload." }] },
  ruskit: { label: "Ruskit", console: (n, a) => ["rust", "kit", "--site", n, ...a], quick: ["migrate", "db:seed"], db: true,
    install: [{ label: "Install Rust + cargo-kit", args: ["rust", "install", "--with", "ruskit"], note: "cargo install --locked ruskit" }] },
  renox: { label: "Renox", console: (n, a) => ["rust", "rnx", "--site", n, ...a], quick: ["route:list", "migrate", "doctor"],
    install: [{ label: "Install Rust + rnx", args: ["rust", "install", "--with", "renox"], note: "cargo install --locked renox-cli" }] },
  go: { label: "Go", quick: [], install: [{ label: "Install air + check Go", args: ["go", "install"], note: "go install github.com/air-verse/air@latest" }] },
  rust: { label: "Rust", quick: [], install: [{ label: "Install Rust toolchain", args: ["rust", "install"], note: "rustup + a stable toolchain." }] },
};

async function frameworkTools(s: Row, dact: DAct): Promise<Node[]> {
  const f = FRAMEWORKS[s.site_type];
  const out: Node[] = [sectionTitle(`${f.label} tools`)];
  const rows: Node[] = [];
  if (f.console) {
    const cmd = input({ aria: "Console command", placeholder: f.quick[0] ? `e.g. ${f.quick[1] ?? f.quick[0]}` : "command", mono: true, width: "240px" });
    const outEl = h("pre", { class: "code log-view", "aria-live": "polite", style: "display:none;margin-top:8px" });
    const exec = async (text: string) => {
      const args = text.trim().split(/\s+/).filter(Boolean);
      if (!args.length) return;
      outEl.style.display = ""; outEl.textContent = `$ ${s.site_type === "goravel" ? "artisan" : "console"} ${text.trim()}\n…`;
      try { outEl.textContent = `$ ${text.trim()}\n${await run(f.console!(s.name, args))}`; }
      catch (e) { outEl.textContent = `$ ${text.trim()}\n${friendly(e).message}`; }
    };
    cmd.addEventListener?.("keydown", (e: Event) => { if ((e as KeyboardEvent).key === "Enter") exec(cmd.value); });
    rows.push(h("div", { class: "k" }, s.site_type === "goravel" ? "Artisan" : "Console"),
      h("div", { class: "v", style: "flex-wrap:wrap" }, cmd, btn("Run", () => exec(cmd.value), { small: true, icon: "terminal" }), ...f.quick.map((q) => btn(q, () => { cmd.value = q; exec(q); }, { small: true, kind: "ghost" })), outEl));
  }
  if (f.db) {
    rows.push(h("div", { class: "k" }, "Database"), h("div", { class: "v" },
      h("span", { class: "dim" }, "dpl points DATABASE_URL / DB_* at a running local service unless your .env already chose one."),
      btn("Create database", async () => {
        const svcs = (await json("services").then(toArray).catch(() => [] as Row[])).filter((x) => x.running && /postgres|mysql|mariadb/.test(String(x.engine)));
        if (!svcs.length) { toast("Start a Postgres or MySQL service first (Services).", "bad"); return; }
        const db = s.name.replace(/-/g, "_");
        dact(() => run(["services", "create-db", svcs[0].name, db]), `Database ${db} created on ${svcs[0].name}`);
      }, { small: true, icon: "plus" })));
  }
  rows.push(h("div", { class: "k" }, "Toolchain"), h("div", { class: "v", style: "flex-wrap:wrap" },
    ...f.install.map((i) => btn(i.label, async () => {
      if (await confirmDialog({ title: i.label, message: i.note, confirm: "Run" })) dact(() => run(i.args), `${i.label}: done`);
    }, { small: true, icon: "download", title: i.note })),
    ...(f.console && s.site_type.startsWith("laravel") ? [btn("Check CLI", async () => { try { toast((await run(["laravel", "status"])).split("\n")[0], "ok"); } catch (e) { toast(friendly(e).message, "bad"); } }, { small: true, kind: "ghost" })] : [])));
  out.push(card(h("div", { class: "kv" }, ...rows)));
  return out;
}

async function worktrees(s: Row, dact: DAct): Promise<Node[]> {
  let list: Row[] = [];
  try { list = toArray(await json(["worktree", "list", "--site", s.name])); } catch (e) { return [empty("branch", "No git worktrees", friendly(e).message)]; }
  const branch = input({ aria: "Branch name", placeholder: "feature/my-branch", mono: true, onenter: () => add() });
  const add = () => branch.value.trim() && dact(() => run(["worktree", "add", "--site", s.name, branch.value.trim()]), "Worktree created and served");
  return [
    h("div", { class: "form-row" }, field("New worktree", branch, "Creates the branch if needed and serves it at <branch>.<site>.test"), btn("Add worktree", add, { kind: "primary", icon: "plus" })),
    card(list.length ? h("div", { class: "rows" }, list.map((w) => h("div", { class: "item" },
      icon("branch", 16),
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, w.branch), w.main ? pill("main", "accent") : null, w.locked ? pill("locked", "warn") : null), h("div", { class: "d mono" }, w.url ?? w.path)),
      h("div", { class: "acts" },
        w.url ? btn(null, () => act(() => run(["worktree", "open", "--site", s.name, w.branch]), undefined, { reload: false }), { icon: "external", aria: `Open ${w.branch}`, kind: "ghost", small: true }) : null,
        w.main ? null : btn(null, async () => { if (await confirmDialog({ title: `Remove worktree ${w.branch}?`, message: "Removes the checkout and unlinks its site.", confirm: "Remove", danger: true })) dact(() => run(["worktree", "remove", "--site", s.name, w.branch]), "Worktree removed"); }, { icon: "trash", aria: `Remove ${w.branch}`, kind: "ghost", small: true }))))) : empty("branch", "No worktrees", "This repo has only its main checkout.")),
  ];
}

function logs(s: Row): Node[] {
  const view = h("pre", { class: "code log-view", tabindex: "0", "aria-label": `${s.name} request log` });
  let n = 100, timer = 0, follow = false;
  const load = async () => {
    try {
      const t = await run(["logs", s.name, "-n", String(n)]);
      const ls = lines(t);
      view.replaceChildren(...(ls.length ? ls.map((l) => h("span", { class: `log-line ${/ 5\d\d \d+ms/.test(l) ? "err" : / 4\d\d \d+ms/.test(l) ? "warn" : ""}` }, l)) : [h("span", { class: "dim" }, "No requests logged yet.")]));
      view.scrollTop = view.scrollHeight;
    } catch (e) { view.textContent = friendly(e).message; }
  };
  const dlg = document.querySelector("dialog.side");
  dlg?.addEventListener("close", () => clearInterval(timer), { once: true });
  load();
  return [h("div", { class: "toolbar", style: "margin:0" },
    select({ aria: "Lines", value: "100", options: ["50", "100", "300", "1000"].map((v) => ({ value: v, label: `Last ${v}` })), onchange: (v) => { n = Number(v); load(); } }),
    btn("Refresh", load, { icon: "refresh" }),
    h("span", { class: "grow" }), h("span", { class: "dim" }, "Live"), toggle(false, "Follow log", (on) => { follow = on; clearInterval(timer); if (follow) timer = window.setInterval(load, 2500); })), view];
}

/* ========================== Proxies ========================== */
async function proxiesScreen(): Promise<Node> {
  const list = toArray(await json("proxies"));
  const name = input({ aria: "Host name", placeholder: "api" }), target = input({ aria: "Target", placeholder: "3000 or http://localhost:3000", mono: true });
  const cmd = input({ aria: "Start command", placeholder: "npm run dev -- --port {port}  (optional, starts on first visit)", mono: true });
  let secure = false;
  const add = () => name.value.trim() && target.value.trim() && act(() => run(["proxy", name.value.trim(), target.value.trim(), ...(secure ? ["--secure"] : []), ...(cmd.value.trim() ? ["--command", cmd.value.trim()] : [])]), "Proxy added");
  return h("div", {},
    pageHead("Proxies", "Point a .test hostname at any local service: Docker, Vite, a bare port. Optionally start it on the first visit."),
    card(h("div", { class: "card pad", style: "border:0;box-shadow:none" }, h("div", { class: "form-row" }, field("Host (name.test)", name), field("Target", target), btn("Add proxy", add, { kind: "primary", icon: "plus" })),
      h("div", { class: "form-row", style: "margin-top:12px" }, field("Start command", cmd), h("label", { class: "field" }, h("span", { class: "label" }, "HTTPS"), toggle(false, "Serve over HTTPS", (v) => { secure = v; }))))),
    sectionTitle("Active proxies"),
    card(list.length ? h("div", { class: "rows" }, list.map((p) => h("div", { class: "item" }, icon("route", 18),
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, p.host ?? `${p.name}.test`), p.secure ? pill("HTTPS", "ok") : null), h("div", { class: "d mono" }, `→ ${p.target ?? p.url ?? ""}${p.command ? `  ·  starts: ${p.command}` : ""}`)),
      btn(null, () => act(() => run(["unproxy", p.name ?? String(p.host).replace(/\.\w+$/, "")]), "Proxy removed"), { icon: "trash", aria: `Remove proxy ${p.host ?? p.name}`, kind: "ghost", small: true })))) :
      empty("route", "No proxies", "Add one above, e.g. send storybook.test to port 6006.")));
}

/* ========================== Sharing ========================== */
async function sharingScreen(): Promise<Node> {
  const [shares, ss] = await Promise.all([json("share").then((r) => toArray(r.shares)), json("sites").then(toArray)]);
  const site = select({ aria: "Site to share", options: ss.map((s) => s.name) }), label = input({ aria: "Public label", placeholder: "my-demo" });
  return h("div", {},
    pageHead("Sharing", "Give a site a permanent public URL through a Jetty tunnel. The label stays reserved so the URL is stable."),
    card(h("div", { class: "card pad", style: "border:0;box-shadow:none" }, h("div", { class: "form-row" }, field("Site", site), field("Public label", label, "label.tunnels.usejetty.online"),
      btn("Start sharing", () => label.value.trim() && act(() => run(["share", "on", site.value, label.value.trim()]), "Sharing started"), { kind: "primary", icon: "share" })))),
    sectionTitle("Tunnels"),
    card(shares.length ? h("div", { class: "rows" }, shares.map((s) => h("div", { class: "item" }, icon("share", 18),
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, s.site), s.running ? pill("live", "ok", true) : pill("stopped", "bad", true)),
        s.url ? h("a", { class: "d mono link", href: s.url, target: "_blank", rel: "noreferrer" }, s.url) : h("div", { class: "d" }, s.detail ?? `Reserved: ${s.label}`)),
      h("div", { class: "acts" }, s.running ? btn("Stop", () => act(() => run(["share", "off", s.site]), "Sharing stopped"), { small: true }) : btn("Restart", () => act(() => run(["share", "restart", s.site]), "Tunnel restarted"), { small: true, icon: "refresh" }),
        s.url ? btn(null, () => copy(s.url, "URL copied"), { icon: "copy", aria: "Copy URL", kind: "ghost", small: true }) : null)))) :
      empty("share", "Nothing is shared", "Start a tunnel above to get a public URL for any local site.")));
}

/* ========================== Import ========================== */
async function importScreen(): Promise<Node> {
  const valet = await json(["valet", "list"]).catch(() => null);
  const body: Kid[] = [pageHead("Import", "Bring existing sites into dpl.")];
  if (valet?.installed) {
    const parked: string[] = valet.parked ?? [], linked: Row[] = valet.linked ?? [];
    body.push(sectionTitle("Laravel Valet"), card(
      h("div", { class: "step" }, h("div", { class: "badge-ico ok" }, icon("check", 18)), h("div", { class: "main" }, h("h3", {}, "Valet found"),
        h("p", {}, `${parked.length} parked ${parked.length === 1 ? "directory" : "directories"} and ${linked.length} linked sites on .${valet.tld ?? "test"}.`),
        h("div", { class: "toolbar", style: "margin:4px 0 0" }, btn("Import everything", async () => { if (await confirmDialog({ title: "Import from Valet?", message: "Parked directories and linked sites are added to dpl. Valet itself isn't changed.", confirm: "Import" })) act(() => run(["valet", "import"]), "Imported from Valet"); }, { kind: "primary", icon: "download" }),
          btn("Links only", () => act(() => run(["valet", "import", "--links-only"]), "Linked sites imported")), btn("Parks only", () => act(() => run(["valet", "import", "--parks-only"]), "Parked folders imported"))))),
      ...linked.slice(0, 40).map((l) => h("div", { class: "item" }, icon("link", 16), h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, l.name), l.exists ? null : pill("missing", "warn")), h("div", { class: "d mono" }, l.path))))));
  } else body.push(card(empty("download", "No Valet install found", "If you use Laravel Valet, its parked folders and links can be imported here.")));
  if (await has("import")) {
    body.push(sectionTitle("Other sources"), card(h("div", { class: "step" }, h("div", { class: "badge-ico" }, icon("download", 18)), h("div", { class: "main" }, h("h3", {}, "dpl import"), h("p", {}, "Detect and import sites from other local-dev tools."),
      h("div", { class: "toolbar", style: "margin:4px 0 0" }, btn("Run import", () => act(() => run(["import"]), "Import finished"), { kind: "primary" }))))));
  }
  return h("div", {}, ...body);
}

export const siteScreens: Screen[] = [
  { id: "sites", title: "Sites", group: "Sites", icon: "globe", keywords: "projects link park", render: sitesScreen },
  { id: "proxies", title: "Proxies", group: "Sites", icon: "route", keywords: "reverse proxy port docker vite", render: proxiesScreen },
  { id: "sharing", title: "Sharing", group: "Sites", icon: "share", keywords: "jetty tunnel public url", render: sharingScreen },
  { id: "import", title: "Import", group: "Sites", icon: "download", keywords: "valet migrate", render: importScreen },
];
