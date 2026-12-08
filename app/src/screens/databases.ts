/* Databases: a DBngin-style manager. One card per engine, every installed version as a row with a big
 * on/off switch, and everything you do with a database (copy its settings, open it in a GUI, back it up,
 * move it, clone it) one click away. All of it is `paddock service ...`; nothing here talks to an engine. */
import { setDefaultApp } from "./openin";
import { h, btn, pill, toggle, select, input, field, card, empty, dialog, confirmDialog, promptDialog, toast, copy, sectionTitle, listRow, listCard, footerCard, advanced, heroHead, mono } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, toArray, lines, friendly, type Row } from "../lib/api";
import { act, app } from "../lib/ctx";
import type { Screen } from "../lib/types";

interface Group { id: string; title: string; engines: string[]; blurb: string }
const GROUPS: Group[] = [
  { id: "postgres", title: "PostgreSQL", engines: ["postgres"], blurb: "The relational workhorse." },
  { id: "mysql", title: "MySQL", engines: ["mysql"], blurb: "Classic and everywhere." },
  { id: "mariadb", title: "MariaDB", engines: ["mariadb"], blurb: "MySQL's open-source cousin." },
  { id: "redis", title: "Redis & Valkey", engines: ["valkey", "redis"], blurb: "Caches, queues and sessions." },
  { id: "mongodb", title: "MongoDB", engines: ["mongodb"], blurb: "Documents instead of tables." },
];
const LABEL: Record<string, string> = { postgres: "PostgreSQL", mysql: "MySQL", mariadb: "MariaDB", mongodb: "MongoDB", valkey: "Valkey", redis: "Redis" };
const SQL = new Set(["postgres", "mysql", "mariadb"]);
const groupOf = (engine: string) => GROUPS.find((g) => g.engines.includes(engine));
const label = (e: string) => LABEL[e] ?? e;
/** `postgres` or `mysql`: the dialect `paddock db` takes for these engines. */
const dialect = (e: string) => (e === "postgres" ? "postgres" : "mysql");

export function bytes(n: number | null | undefined): string {
  if (n == null) return "-";
  if (n < 1024) return `${n} B`;
  const u = ["KB", "MB", "GB", "TB"];
  let v = n / 1024, i = 0;
  while (v >= 1000 && i < u.length - 1) { v /= 1024; i++; }
  return `${v >= 100 || i === 0 ? v.toFixed(0) : v.toFixed(1)} ${u[i]}`;
}
const when = (unix: number) => new Date(unix * 1000).toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
/** `postgres` + `17.2` -> `postgres-17-2`: instance names can't contain dots. */
const slug = (engine: string, version: string) => `${engine}-${version}`.replace(/[^a-zA-Z0-9_-]+/g, "-").replace(/-+$/, "");
const uniqueName = (base: string, taken: Row[]) => { let n = base, i = 2; while (taken.some((s) => s.name === n)) n = `${base}-${i++}`; return n; };

/* ---- shared with the command palette ------------------------------------------------------ */
let cache: Row[] = [];
export const databasesCache = () => cache;
export const primeDatabases = () => json("services").then((l) => { cache = toArray(l).filter((s) => groupOf(s.engine)); }).catch(() => {});

async function connectionOf(name: string, db?: string): Promise<Row> {
  return json(["service", "connection", name, ...(db ? ["--db", db] : [])]);
}
/** Copy a thing about an instance, fetching the details on demand so the row stays cheap. */
export async function copyFor(name: string, what: "url" | "env") {
  try {
    const c = await connectionOf(name);
    await copy(what === "url" ? c.url : c.env_text, what === "url" ? "Connection string copied" : ".env settings copied");
  } catch (e) { toast(friendly(e).message, "bad"); }
}
export async function openWith(name: string, withApp?: string) {
  try { toast((await run(["service", "open", name, ...(withApp ? ["--with", withApp] : [])])).split("\n")[0]); }
  catch (e) { toast(friendly(e).message, "bad"); }
}
export async function backupNow(name: string) {
  try { const out = await run(["service", "backup", name]); toast(lines(out)[0] ?? "Backup saved"); }
  catch (e) { toast(friendly(e).message, "bad"); }
}
export async function setRunning(name: string, on: boolean) {
  try { await run(["service", on ? "start" : "stop", name]); toast(on ? `${name} started` : `${name} stopped`); app.reload(); }
  catch (e) { toast(friendly(e).message, "bad"); }
}

/* ---- the screen ----------------------------------------------------------------------------- */
async function databasesScreen(): Promise<Node> {
  const [all, installed] = await Promise.all([json("services").then(toArray), json(["service", "versions"]).then(toArray).catch(() => [] as Row[])]);
  const inst = all.filter((s) => groupOf(s.engine));
  cache = inst;
  const mine = (g: Group) => inst.filter((s) => g.engines.includes(s.engine) && !(s.external && !s.adopted));
  const elsewhere = inst.filter((s) => s.external && !s.adopted);
  const running = inst.filter((s) => s.running).length;
  const sizeNodes: [string, HTMLElement][] = [];

  const rowFor = (s: Row) => {
    const sizeEl = h("span", {}, s.external ? "" : "  ·  size...");
    if (!s.external) sizeNodes.push([s.name, sizeEl]);
    const sw = s.external
      ? pill("Managed by another app", "info")
      : toggle(!!s.running, `${s.name} on or off`, async (on) => {
        const ok = await act(() => run(["service", on ? "start" : "stop", s.name]), on ? `${s.name} is running on port ${s.port}` : `${s.name} stopped`, { reload: false });
        if (!ok) throw new Error("failed"); // flips the switch back
        app.reload();
      });
    if (!s.external) sw.classList.add("big");
    return listRow({
      icon: h("div", { class: `row-ico ${s.running ? "on" : ""}` }, icon("db", 18)),
      title: s.name, badge: [pill(s.running ? "Running" : "Stopped", s.running ? "ok" : "dim", true), s.adopted ? pill("External", "info") : null],
      label: s.name, go: () => instanceDialog(s),
      desc: h("span", {}, `${label(s.engine)}${s.version ? ` ${s.version}` : ""}  ·  port `, mono(String(s.port)), s.adopted || s.autostart === false ? "" : "  ·  starts at login", sizeEl),
      trailing: [
        btn(null, () => copyFor(s.name, "env"), { icon: "copy", aria: `Copy .env settings for ${s.name}`, title: "Copy .env settings", kind: "ghost", small: true }),
        btn(null, () => openWith(s.name), { icon: "external", aria: `Open ${s.name} in a database app`, title: "Open in a database app", kind: "ghost", small: true, disabled: !s.running }),
        sw],
    });
  };

  const engineCard = (g: Group) => {
    const rows = mine(g);
    const on = rows.filter((s) => s.running).length;
    return h("section", { class: "card dbc" },
      h("header", { class: "dbc-head" },
        h("div", { class: `row-ico ${on ? "on" : ""}` }, icon("db", 18)),
        h("div", { class: "dbc-title" }, h("h2", {}, g.title), h("p", {}, rows.length ? `${rows.length} ${rows.length === 1 ? "version" : "versions"}  ·  ${on} running` : g.blurb)),
        btn("Add version", () => addVersion(g, installed, inst), { icon: "plus", small: true, kind: rows.length ? "soft" : "primary" })),
      rows.length ? h("div", { class: "list" }, ...rows.map(rowFor)) : h("div", { class: "dbc-empty" }, `No ${g.title} yet. Add a version and it's running in seconds.`));
  };

  const view = h("div", {},
    heroHead("db", "Databases", "Every database on your Mac in one place. Flip one on and it's ready at 127.0.0.1.",
      btn("Add a database", () => addDatabase(installed, inst), { kind: "primary", icon: "plus", big: true })),
    ...GROUPS.map(engineCard),
    elsewhere.length ? sectionTitle("Running elsewhere") : null,
    elsewhere.length ? listCard(...elsewhere.map((s) => listRow({
      icon: h("div", { class: "row-ico on" }, icon("external", 18)), title: s.name, badge: pill("Started by another app", "info"),
      desc: `${label(s.engine)}  ·  port ${s.port}  ·  DBngin, Postgres.app or Homebrew started this one`,
      trailing: [btn("Import", () => importExternal(s, inst), { small: true, kind: "soft", icon: "download" })] }))) : null,
    elsewhere.length ? h("p", { class: "sec-note" }, "Importing adds it to this list so you can copy its settings and open it. It keeps running where it is. Paddock never starts, stops or changes it.") : null,
    inst.length ? footerCard(icon("check", 16), h("span", { class: "grow" }, `${running} of ${inst.length} ${inst.length === 1 ? "database server is" : "database servers are"} running.`), h("span", { class: "dim" }, "Click a row for backups, ports and more.")) : null);

  // Sizes walk a data folder each; fill them in after the page is up so it never waits on a big one.
  sizeNodes.forEach(([name, el]) => { connectionOf(name).then((c) => { el.textContent = c.size_bytes == null ? "" : `  ·  ${bytes(c.size_bytes)}`; }).catch(() => { el.textContent = ""; }); });
  return view;
}

/* ---- add a version: pick, install, create and start in one go ------------------------------------ */
export async function addDatabase(installed?: Row[], inst?: Row[]) {
  const [v, i] = installed && inst ? [installed, inst] : await Promise.all([json(["service", "versions"]).then(toArray).catch(() => [] as Row[]), json("services").then(toArray)]);
  const d = dialog({ title: "Add a database", sub: "Pick what you'd like to run.", body: listCard(...GROUPS.map((g) => listRow({
    icon: "db", title: g.title, desc: g.blurb, go: () => { d.close(); addVersion(g, v, i); } }))) });
}

type StepState = "pending" | "active" | "done" | "fail";
function steps(labels: string[]) {
  const rows = labels.map((l) => h("div", { class: "stp-row pending" }, h("i", { class: "stp-mark", "aria-hidden": "true" }), h("span", {}, l)));
  return { el: h("div", { class: "stp", role: "status", "aria-live": "polite" }, ...rows), set: (i: number, s: StepState) => { rows[i].className = `stp-row ${s}`; } };
}

async function addVersion(g: Group, installed: Row[], inst: Row[]) {
  let catalog: Row[] = [];
  try { catalog = (await Promise.all(g.engines.map((e) => json(["service", "catalog", e]).then(toArray)))).flat(); } catch { /* the installed list below still works */ }
  const have = (engine: string, version: string) => installed.some((x) => x.engine === engine && x.version === version);
  // Installed versions first, then everything else the catalog can download.
  const opts = [
    ...installed.filter((x) => g.engines.includes(x.engine)).map((x) => ({ engine: x.engine, version: x.version, ready: true })),
    ...catalog.filter((x) => !have(x.engine, x.version)).map((x) => ({ engine: x.engine, version: x.version, ready: false })),
  ];
  if (!opts.length) { toast(`No ${g.title} versions are available right now.`, "bad"); return; }
  const key = (o: { engine: string; version: string }) => `${o.engine}@${o.version}`;
  const ver = select({ aria: "Version", options: opts.map((o) => ({ value: key(o), label: `${g.engines.length > 1 ? `${label(o.engine)} ` : ""}${o.version}  ·  ${o.ready ? "ready" : "downloads first"}` })),
    onchange: () => { if (!touched) name.value = uniqueName(slug(...pick()), inst); } });
  const pick = () => { const [e, v] = ver.value.split("@"); return [e, v] as [string, string]; };
  let touched = false;
  const name = input({ aria: "Name", mono: true, value: uniqueName(slug(...(ver.value.split("@") as [string, string])), inst), oninput: () => { touched = true; } });
  const port = input({ aria: "Port", placeholder: "automatic", mono: true });
  const body = h("div", { class: "grid" }, field("Version", ver, "The newest one is first. Versions you don't have yet download from Homebrew."),
    advanced("Name and port", h("div", { class: "grid" }, field("Name", name), field("Port", port, "Leave blank for the first free port above the engine's default."))));
  const go = btn("Add and start", async () => {
    const [engine, version] = pick();
    const nm = name.value.trim() || uniqueName(slug(engine, version), inst);
    const need = !have(engine, version);
    const st = steps([...(need ? [`Download ${label(engine)} ${version}`] : []), `Set up ${nm}, start it and check it answers`]);
    body.replaceChildren(st.el);
    go.remove(); cancel.disabled = true;
    let i = 0;
    try {
      if (need) { st.set(i, "active"); await run(["service", "install", `${engine}@${version}`]); st.set(i++, "done"); }
      // `create` initialises the data folder, starts the server and waits until it answers.
      st.set(i, "active");
      await run(["service", "create", nm, "--engine", engine, "--version", version, ...(port.value.trim() ? ["--port", port.value.trim()] : [])]);
      st.set(i, "done");
      toast(`${nm} is running`);
      dlg.close(); app.reload();
    } catch (e) {
      st.set(Math.min(i, st.el.children.length - 1), "fail");
      body.append(h("p", { class: "stp-err", role: "alert" }, friendly(e).message));
      cancel.disabled = false;
    }
  }, { kind: "primary", icon: "play" });
  const cancel = btn("Cancel", () => dlg.close(), { kind: "ghost" });
  const dlg = dialog({ title: `Add ${g.title}`, sub: "It installs, starts and gets its own port. Other versions keep running.", body, actions: [cancel, go] });
}

/* ---- import an instance another app started ------------------------------------------------------- */
async function importExternal(s: Row, inst: Row[]) {
  const n = await promptDialog({ title: `Import ${s.name}`, label: "Name in this list", value: uniqueName(s.name, inst.filter((x) => x !== s)), mono: true, confirm: "Import",
    hint: "It keeps running where it is. Paddock only remembers its port, and never starts, stops or changes it." });
  if (n) act(() => run(["service", "import", s.name, n]), `${n} imported`);
}

/* ---- one instance ---------------------------------------------------------------------------------- */
async function dbNames(s: Row): Promise<string[]> {
  return lines(await run(["db", "list", "--engine", dialect(s.engine), "--port", String(s.port)])).filter((x) => !/^\(none\)$/.test(x));
}

function instanceDialog(s: Row) {
  const body = h("div", { class: "grid" }, h("div", { class: "skel skel-row" }), h("div", { class: "skel skel-row" }));
  const d = dialog({ title: s.name, sub: `${label(s.engine)}${s.version ? ` ${s.version}` : ""}  ·  127.0.0.1:${s.port}`, body, wide: true });
  const reopen = () => { d.close(); app.reload(); };
  connectionOf(s.name).then((c) => paintInstance(body, s, c, d.close, reopen)).catch((e) => body.replaceChildren(empty("alert", "Couldn't load this one", friendly(e).message)));
}

function paintInstance(body: HTMLElement, s: Row, c: Row, close: () => void, refresh: () => void) {
  const sql = SQL.has(s.engine);
  const adopted = !!s.adopted;
  const clients: Row[] = (c.clients ?? []).filter((x: Row) => x.installed);
  const kv = h("dl", { class: "kv" },
    h("dt", {}, "Host"), h("dd", {}, c.host), h("dt", {}, "Port"), h("dd", {}, String(c.port)),
    h("dt", {}, "Username"), h("dd", {}, c.username || "none"), h("dt", {}, "Password"), h("dd", {}, "none (local only)"),
    h("dt", {}, "Data"), h("dd", {}, adopted ? "Kept by the app that started it" : `${bytes(c.size_bytes)}  ·  ${c.data_dir ?? ""}`));

  const use = listCard(
    listRow({ icon: "link", title: "Copy connection string", desc: c.url, go: () => copy(c.url, "Connection string copied") }),
    listRow({ icon: "copy", title: "Copy .env settings", desc: "DB_HOST, DB_PORT, DB_USERNAME, DB_PASSWORD and friends, ready to paste.", go: () => copy(c.env_text, ".env settings copied") }),
    s.running && clients.length ? clients.map((x) => listRow({ icon: "external", title: `Open in ${x.label}`, desc: x.connects === false ? "Opens the app only; copy the connection string." : "Connects straight to this one.", go: () => openWith(s.name, x.id),
      trailing: clients.length > 1 ? [btn("Make default", () => setDefaultApp(x.id, x.label), { small: true, kind: "ghost", aria: `Make ${x.label} the default` })] : [] }))
      : listRow({ icon: "external", title: "Open in a database app", desc: s.running ? "Install a database app (TablePlus, Sequel Ace, DBeaver, Postico...) and it shows up here." : "Start it first.", tone: "warn" }));

  const care = listCard(
    !adopted ? listRow({ icon: "power", title: "Start at login", desc: "Have it running whenever you sign in to your Mac.", trailing: [toggle(c.autostart !== false, "Start at login", async (on) => {
      if (!(await act(() => run(["service", "autostart", s.name, on ? "on" : "off"]), on ? "Starts at login" : "Won't start at login", { reload: false }))) throw new Error("failed");
    })] }) : null,
    !adopted ? listRow({ icon: "pen", title: "Change port", desc: `Now ${c.port}. ${s.running ? "It restarts on the new one." : ""}`.trim(), go: async () => {
      const p = await promptDialog({ title: `New port for ${s.name}`, label: "Port", value: String(c.port), mono: true, confirm: "Change port", hint: "Update DB_PORT in any .env that points here." });
      if (p && await act(() => run(["service", "port", s.name, p]), `${s.name} is on port ${p}`, { reload: false })) refresh();
    } }) : null,
    sql && s.running ? listRow({ icon: "download", title: "Back up now", desc: "Saves every database on this server. Safe to do any time.", go: async () => { await backupNow(s.name); } }) : null,
    sql && s.running ? listRow({ icon: "refresh", title: "Restore a backup", desc: "Roll every database back to a saved point.", go: () => restoreDialog(s) }) : null,
    sql && s.running ? listRow({ icon: "upload", title: "Import a .sql or .dump file", desc: "Load a dump into a database here.", go: () => importDump(s) }) : null,
    sql && s.running ? listRow({ icon: "file", title: "Export a dump", desc: "Writes a .sql file made by this version's own pg_dump or mysqldump.", go: () => exportDump(s) }) : null,
    sql && s.running && !adopted ? listRow({ icon: "upload", title: "Upgrade version", desc: "Copies every database to a newer version and checks it. The old data is kept.", go: () => upgradeDialog(s, refresh) }) : null,
    sql && !adopted ? listRow({ icon: "refresh", title: "Roll back an upgrade", desc: "Return to the version and data from before the last upgrade.", go: async () => {
      if (await confirmDialog({ title: `Roll back ${s.name}?`, message: "It restarts on the previous version with the data it had then. Anything written since is kept in ~/.paddock/backups/purged, not in the server.", confirm: "Roll back", danger: true })) { if (await act(() => run(["service", "rollback", s.name]), `${s.name} rolled back`, { reload: false })) refresh(); }
    } }) : null,
    !adopted ? listRow({ icon: "layers", title: "Clone", desc: "A full copy on its own port. This one pauses for a moment while it's copied.", go: async () => {
      const n = await promptDialog({ title: `Clone ${s.name}`, label: "Name for the copy", value: uniqueName(`${s.name}-copy`, cache), mono: true, confirm: "Clone" });
      if (!n) return; toast(`Cloning ${s.name}...`, "info");
      if (await act(() => run(["service", "clone", s.name, n]), `${n} is running`, { reload: false })) refresh();
    } }) : null);

  const del = adopted
    ? listRow({ icon: "unlink", tone: "bad", title: "Stop tracking it here", desc: "Removes it from this list. The server itself keeps running, untouched.", go: async () => {
      if (await confirmDialog({ title: `Stop tracking ${s.name}?`, message: "It keeps running where it is. It just won't be listed here.", confirm: "Stop tracking" })) { if (await act(() => run(["service", "delete", s.name]), `${s.name} removed from the list`, { reload: false })) refresh(); }
    } })
    : listRow({ icon: "trash", tone: "bad", title: "Delete", desc: "Stops it and removes it. A copy of its data folder is kept.", go: async () => {
      if (await confirmDialog({ title: `Delete ${s.name}?`, message: `${s.name} stops and every database on it, ${bytes(c.size_bytes)} of data, is removed. The data folder is moved to ~/.paddock/backups/purged first, so you can get it back.`, confirm: "Delete (keep backup)", danger: true })) { if (await act(() => run(["service", "purge", s.name]), `${s.name} deleted. Data kept in ~/.paddock/backups/purged`, { reload: false })) refresh(); }
    } });

  body.replaceChildren(
    card(kv), sectionTitle("Use it"), use, sectionTitle("Look after it"), care,
    ...(adopted ? [h("p", { class: "sec-note" }, "Another app runs this one, so it's started, stopped and moved there. You can still copy its settings, open it and back it up from here.")] : []),
    advanced("Danger zone", listCard(del)));
  void close;
}

async function upgradeDialog(s: Row, done: () => void) {
  const num = (v: string) => v.split(".").map(Number);
  const newer = (a: string, b: string) => { const x = num(a), y = num(b); for (let i = 0; i < Math.max(x.length, y.length); i++) if ((x[i] ?? 0) !== (y[i] ?? 0)) return (x[i] ?? 0) > (y[i] ?? 0); return false; };
  let all: Row[] = [];
  try { all = toArray(await json(["service", "versions", s.engine])); } catch (e) { toast(friendly(e).message, "bad"); return; }
  const opts = all.filter((v) => v.engine === s.engine && newer(String(v.version), String(s.version)));
  if (!opts.length) { toast(`No newer ${label(s.engine)} version is installed.`, "bad"); return; }
  const ver = select({ aria: "New version", options: opts.map((o) => ({ value: o.version, label: o.version })) });
  const go = btn("Upgrade", async () => {
    go.disabled = true;
    toast(`Upgrading ${s.name}...`, "info");
    if (await act(() => run(["service", "upgrade", s.name, ver.value]), `${s.name} is on ${ver.value}`, { reload: false })) { d.close(); done(); } else go.disabled = false;
  }, { kind: "primary" });
  const d = dialog({ title: `Upgrade ${s.name}`, sub: "Stop your apps from writing while it runs.", body: field("New version", ver, "Only installed versions are listed."), actions: [go] });
}

/* ---- backups, dumps ----------------------------------------------------------------------------------- */
async function restoreDialog(s: Row) {
  let list: Row[] = [];
  try { list = toArray(await json(["service", "backups", s.name])); } catch (e) { toast(friendly(e).message, "bad"); return; }
  const d = dialog({ title: `Restore ${s.name}`, sub: "Pick a point to go back to.", wide: true,
    body: list.length ? listCard(...list.map((b) => listRow({
      icon: "download", title: when(b.created_unix), badge: b.label ? pill(b.label, "dim") : null,
      desc: `${(b.databases ?? []).join(", ") || "no databases"}  ·  ${bytes(b.size)}`,
      trailing: [btn("Restore", async () => {
        if (!(await confirmDialog({ title: "Restore this backup?", message: `${(b.databases ?? []).join(", ")} on ${s.name} go back to ${when(b.created_unix)}. A backup of how things are right now is saved first, so you can undo this.`, confirm: "Restore", danger: true }))) return;
        if (await act(() => run(["service", "restore", s.name, b.id]), "Restored", { reload: false })) d.close();
      }, { small: true, kind: "soft" })] })))
      : empty("download", "No backups yet", "Use Back up now and it shows up here.") });
}

function importDump(s: Row) {
  const db = input({ aria: "Database", placeholder: "my_app", mono: true });
  const file = input({ aria: "Dump file", placeholder: "~/Downloads/dump.sql", mono: true });
  const d = dialog({ title: `Import into ${s.name}`, sub: "Takes .sql, .sql.gz, or a Postgres .dump.", body: h("div", { class: "grid" },
    field("Database", db, "Made for you if it doesn't exist yet."), field("File", file, "Full path to the dump.")),
    actions: [btn("Cancel", () => d.close(), { kind: "ghost" }), btn("Import", async () => {
      if (!db.value.trim() || !file.value.trim()) { toast("Enter a database and a file.", "bad"); return; }
      if (await act(() => run(["service", "load", s.name, "--db", db.value.trim(), "--file", file.value.trim()]), `Imported into ${db.value.trim()}`, { reload: false })) d.close();
    }, { kind: "primary", icon: "upload" })] });
  db.focus();
}

async function exportDump(s: Row) {
  let names: string[] = [];
  try { names = (await dbNames(s)).filter((n) => !["postgres", "template0", "template1", "mysql", "information_schema", "performance_schema", "sys"].includes(n)); } catch (e) { toast(friendly(e).message, "bad"); return; }
  if (!names.length) { toast("There are no databases to export yet.", "bad"); return; }
  const db = select({ aria: "Database", options: names });
  const file = input({ aria: "Save to", mono: true, value: `~/Downloads/${s.name}-${names[0]}.sql` });
  db.addEventListener("change", () => { file.value = `~/Downloads/${s.name}-${db.value}.sql`; });
  const d = dialog({ title: `Export from ${s.name}`, sub: "A plain .sql file you can load anywhere.", body: h("div", { class: "grid" }, field("Database", db), field("Save to", file)),
    actions: [btn("Cancel", () => d.close(), { kind: "ghost" }), btn("Export", async () => {
      if (await act(() => run(["service", "dump", s.name, "--db", db.value, "--file", file.value.trim()]), `Exported ${db.value}`, { reload: false })) d.close();
    }, { kind: "primary", icon: "download" })] });
}

export const databaseScreens: Screen[] = [
  { id: "databases", title: "Databases", home: "databases", tab: "Instances", icon: "db", keywords: "postgres mysql mariadb redis valkey mongodb dbngin port backup clone start stop import tableplus sequel", render: databasesScreen },
];
