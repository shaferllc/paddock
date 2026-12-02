import { h, btn, pill, select, input, field, card, pageHead, empty, dialog, confirmDialog, promptDialog, toast, copy, sectionTitle, mono } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, toArray, lines, friendly, type Row } from "../lib/api";
import { act } from "../lib/ctx";
import type { Screen } from "../lib/types";

const LABEL: Record<string, string> = { postgres: "PostgreSQL", mysql: "MySQL", mariadb: "MariaDB", mongodb: "MongoDB", valkey: "Valkey", redis: "Redis", meilisearch: "Meilisearch", typesense: "Typesense", rustfs: "RustFS", opensearch: "OpenSearch", memcached: "Memcached" };
const KIND: Record<string, string> = { postgres: "Database", mysql: "Database", mariadb: "Database", mongodb: "Database", valkey: "Cache", redis: "Cache", memcached: "Cache", meilisearch: "Search", typesense: "Search", opensearch: "Search", rustfs: "Storage" };
const SQL = new Set(["postgres", "mysql", "mariadb"]);
const envText = (s: Row) => Object.entries(s.env ?? {}).map(([k, v]) => `${k}=${v}`).join("\n");

async function servicesScreen(): Promise<Node> {
  const [inst, versions] = await Promise.all([json("services").then(toArray), json(["service", "versions"]).then(toArray).catch(() => [] as Row[])]);
  const engines = [...new Set([...inst.map((s) => s.engine), ...versions.map((v) => v.engine)])];
  const running = inst.filter((s) => s.running).length;

  const row = (s: Row) => h("div", { class: "item" },
    h("div", { class: `site-ico ${s.running ? "on" : ""}` }, icon(KIND[s.engine] === "Cache" ? "layers" : KIND[s.engine] === "Search" ? "search" : "db", 15)),
    h("div", { class: "main" },
      h("div", { class: "t" }, h("span", {}, s.name), s.running ? pill("running", "ok", true) : pill("stopped", "dim", true), s.external ? pill("external", "info") : null),
      h("div", { class: "d mono" }, [s.version && `v${s.version}`, `127.0.0.1:${s.port}`].filter(Boolean).join("  ·  "))),
    h("div", { class: "acts" },
      Object.keys(s.env ?? {}).length ? btn(".env", () => copy(envText(s), "Laravel .env variables copied"), { small: true, icon: "copy", title: "Copy the Laravel .env variables for this service" }) : null,
      s.running && SQL.has(s.engine) ? btn("New database", async () => { const n = await promptDialog({ title: `New database on ${s.name}`, label: "Database name", mono: true, confirm: "Create" }); if (n) act(() => run(["services", "create-db", s.name, n]), `Created ${n}`, { reload: false }); }, { small: true, icon: "plus" }) : null,
      s.external ? null : (s.running
        ? [btn("Restart", () => act(() => run(["service", "restart", s.name]), `${s.name} restarted`), { small: true, icon: "refresh" }), btn("Stop", () => act(() => run(["service", "stop", s.name]), `${s.name} stopped`), { small: true, icon: "stop" })]
        : btn("Start", () => act(() => run(["service", "start", s.name]), `${s.name} started`), { small: true, kind: "primary", icon: "play" })),
      s.external ? null : btn(null, async () => { if (await confirmDialog({ title: `Delete ${s.name}?`, message: "The instance and its data directory are removed. This can't be undone.", confirm: "Delete", danger: true })) act(() => run(["service", "delete", s.name]), `${s.name} deleted`); }, { icon: "trash", aria: `Delete ${s.name}`, kind: "ghost", small: true })));

  const groups = engines.map((e) => {
    const mine = inst.filter((s) => s.engine === e), vs = versions.filter((v) => v.engine === e);
    return card(
      h("div", { class: "engine-head" }, h("h3", {}, LABEL[e] ?? e), pill(KIND[e] ?? "Service", "dim"), h("span", { class: "dim", style: "flex:1" }, mine.length ? `${mine.length} instance${mine.length > 1 ? "s" : ""}` : "not installed"),
        vs.length ? btn(mine.length ? "Add instance" : "Install", () => createDialog(e, vs), { small: true, icon: "plus", kind: mine.length ? undefined : "primary" }) : null),
      mine.length ? h("div", { class: "rows" }, mine.map(row)) : h("div", { class: "item" }, h("span", { class: "dim" }, `Available: ${vs.map((v) => v.version).slice(0, 6).join(", ")}${vs.length > 6 ? "..." : ""}`)));
  });
  return h("div", {},
    pageHead("Services", "Databases, caches and search engines. dpl runs managed instances itself and can use ones started by DBngin or Homebrew.",
      btn("Refresh", () => { import("../lib/ctx").then((m) => m.app.reload()); }, { icon: "refresh" })),
    h("div", { class: "stats" }, ...[["Instances", String(inst.length)], ["Running", String(running)], ["Engines", String(engines.length)], ["Managed", String(inst.filter((s) => !s.external).length)]].map(([k, v]) => h("div", { class: "stat" }, h("div", { class: "k" }, k), h("div", { class: "v" }, v)))),
    ...groups.flatMap((g) => [g]));
}
function createDialog(engine: string, vs: Row[]) {
  const name = input({ aria: "Instance name", value: `${engine}-${vs[0]?.version ?? ""}`.replace(/-$/, ""), mono: true });
  const ver = select({ aria: "Version", options: vs.map((v) => ({ value: v.version, label: `${v.version}  (${v.source})` })) });
  const port = input({ aria: "Port", placeholder: "automatic", mono: true });
  const d = dialog({ title: `Add ${LABEL[engine] ?? engine} instance`, sub: "Instances run side by side on their own ports.",
    body: h("div", { class: "grid" }, field("Version", ver), field("Name", name), field("Port", port, "Leave blank for the first free port above the engine default.")),
    actions: [btn("Cancel", () => d.close(), { kind: "ghost" }), btn("Create", async () => {
      if (await act(async () => { await run(["service", "install", `${engine}@${ver.value}`]).catch(() => ""); await run(["service", "create", name.value.trim(), "--engine", engine, "--version", ver.value, ...(port.value.trim() ? ["--port", port.value.trim()] : [])]); }, "Instance created")) d.close();
    }, { kind: "primary" })] });
}

/* ========================== Databases ========================== */
async function databasesScreen(): Promise<Node> {
  const inst = toArray(await json("services")).filter((s) => SQL.has(s.engine) && s.running);
  if (!inst.length) return h("div", {}, pageHead("Databases", "Create, back up and restore databases on a running instance."), card(empty("db", "No running SQL service", "Start PostgreSQL, MySQL or MariaDB on the Services screen to manage databases here.")));
  const pick = select({ aria: "Instance", options: inst.map((s) => ({ value: s.name, label: `${s.name}  (${LABEL[s.engine] ?? s.engine} :${s.port})` })), onchange: () => load() });
  const cur = () => inst.find((s) => s.name === pick.value)!;
  const args = () => ["--engine", cur().engine === "postgres" ? "postgres" : "mysql", "--port", String(cur().port)];
  const body = h("div", {});
  const filter = input({ aria: "Filter databases", placeholder: "Filter", oninput: () => paint() });
  let dbs: string[] = [];
  const list = h("div", { class: "rows" });
  const paint = () => {
    const f = filter.value.trim().toLowerCase();
    const rows = dbs.filter((d) => d.toLowerCase().includes(f));
    list.replaceChildren(...(rows.length ? rows.map((d) => h("div", { class: "item", style: "min-height:40px" }, icon("db", 15), h("div", { class: "main" }, mono(d)),
      h("div", { class: "acts" },
        btn("Backup", () => act(async () => { const o = await run(["db", "backup", d, ...args()]); toast(lines(o).pop() ?? "Backup written"); }, undefined, { reload: false }), { small: true, icon: "download" }),
        btn("Restore", async () => { const f2 = await promptDialog({ title: `Restore into ${d}`, label: "Dump file", placeholder: "/path/to/dump.sql", mono: true, confirm: "Restore" }); if (f2) act(() => run(["db", "restore", d, "--file", f2, ...args()]), `Restored ${d}`, { reload: false }); }, { small: true, icon: "upload" }),
        btn(null, async () => { if (await confirmDialog({ title: `Drop ${d}?`, message: "The database and all its data are deleted.", confirm: "Drop database", danger: true })) { if (await act(() => run(["db", "drop", d, ...args()]), `Dropped ${d}`, { reload: false })) load(); } }, { icon: "trash", aria: `Drop ${d}`, kind: "ghost", small: true })))) : [empty("db", dbs.length ? "No match" : "No databases yet", dbs.length ? undefined : "Create one with the form above.")]));
  };
  const load = async () => {
    list.replaceChildren(h("div", { class: "skel skel-row", style: "margin:8px" }));
    try { dbs = lines(await run(["db", "list", ...args()])); paint(); } catch (e) { list.replaceChildren(empty("alert", "Couldn't list databases", friendly(e).message, btn("Retry", load))); }
  };
  const name = input({ aria: "New database name", placeholder: "my_app", mono: true, onenter: () => create() });
  const create = () => name.value.trim() && act(async () => { await run(["db", "create", name.value.trim(), ...args()]); name.value = ""; await load(); }, "Database created", { reload: false });
  body.append(
    h("div", { class: "toolbar" }, field("Instance", pick)),
    card(h("div", { class: "card pad", style: "border:0;box-shadow:none" }, h("div", { class: "form-row" }, field("New database", name), btn("Create", create, { kind: "primary", icon: "plus" })))),
    sectionTitle("Databases"), h("div", { class: "toolbar" }, h("div", { class: "search-wrap grow" }, icon("search", 14), filter)), card(list));
  load();
  return h("div", {}, pageHead("Databases", "Create, back up and restore databases on a running instance. Backups land in ~/.dpl/backups."), body);
}
export const serviceScreens: Screen[] = [
  { id: "services", title: "Services", group: "Services", icon: "layers", keywords: "postgres mysql redis valkey meilisearch install", render: servicesScreen },
  { id: "databases", title: "Databases", group: "Services", icon: "db", keywords: "backup restore create sql", render: databasesScreen },
];
