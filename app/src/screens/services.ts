import { h, btn, pill, toggle, select, input, field, card, empty, dialog, confirmDialog, promptDialog, toast, copy, sectionTitle, mono, heroHead, listRow, listCard, footerCard, advanced } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, toArray, lines, friendly, type Row } from "../lib/api";
import { act, app } from "../lib/ctx";
import type { Screen } from "../lib/types";

const LABEL: Record<string, string> = { postgres: "PostgreSQL", mysql: "MySQL", mariadb: "MariaDB", mongodb: "MongoDB", valkey: "Valkey", redis: "Redis", meilisearch: "Meilisearch", typesense: "Typesense", rustfs: "RustFS", opensearch: "OpenSearch", memcached: "Memcached", clickhouse: "ClickHouse", cockroachdb: "CockroachDB", surrealdb: "SurrealDB", elasticsearch: "Elasticsearch", rabbitmq: "RabbitMQ", nats: "NATS", keydb: "KeyDB", influxdb: "InfluxDB", qdrant: "Qdrant", ollama: "Ollama", kafka: "Kafka", temporal: "Temporal", centrifugo: "Centrifugo", keycloak: "Keycloak", neo4j: "Neo4j" };
const KIND: Record<string, string> = { postgres: "Database", mysql: "Database", mariadb: "Database", mongodb: "Database", valkey: "Cache", redis: "Cache", memcached: "Cache", meilisearch: "Search", typesense: "Search", opensearch: "Search", rustfs: "Storage", clickhouse: "Database", cockroachdb: "Database", surrealdb: "Database", influxdb: "Database", keydb: "Cache", elasticsearch: "Search", rabbitmq: "Messaging", nats: "Messaging", kafka: "Messaging", centrifugo: "Messaging", qdrant: "Search", neo4j: "Database", ollama: "AI", temporal: "Workflows", keycloak: "Identity" };
/** Engines the Database viewer cannot open: connection details and snippets only (the Database viewer says so too). */
const CONNECT_ONLY = new Set(["cockroachdb", "surrealdb", "influxdb", "elasticsearch", "rabbitmq", "nats", "opensearch", "mongodb", "qdrant", "ollama", "kafka", "temporal", "centrifugo", "keycloak", "neo4j"]);
const SQL = new Set(["postgres", "mysql", "mariadb"]);
const envText = (s: Row) => Object.entries(s.env ?? {}).map(([k, v]) => `${k}=${v}`).join("\n");
const kindIcon = (e: string) => (KIND[e] === "Cache" ? "layers" : KIND[e] === "Search" ? "search" : KIND[e] === "Messaging" ? "route" : "db");

async function servicesScreen(): Promise<Node> {
  const [inst, versions] = await Promise.all([json("services").then(toArray), json(["service", "versions"]).then(toArray).catch(() => [] as Row[])]);
  const engines = [...new Set(versions.map((v) => v.engine))];
  const running = inst.filter((s) => s.running).length;
  const addable = () => pickEngine(engines, versions);
  const row = (s: Row) => listRow({ icon: h("div", { class: `row-ico ${s.running ? "on" : ""}` }, icon(kindIcon(s.engine), 18)),
    title: s.name, badge: s.external ? pill("started elsewhere", "info") : null, label: s.name, go: () => serviceDialog(s),
    desc: `${LABEL[s.engine] ?? s.engine}${s.version ? ` ${s.version}` : ""}  ·  port ${s.port}  ·  ${s.running ? "running" : "stopped"}`,
    trailing: s.external ? [] : [toggle(!!s.running, `${s.name} on or off`, (on) => act(() => run(["service", on ? "start" : "stop", s.name]), on ? `${s.name} started` : `${s.name} stopped`, { reload: false }).then((ok) => { if (!ok) throw new Error("x"); }))] });
  const kinds = ["Database", "Cache", "Search", "Messaging", "Storage", "AI", "Workflows", "Identity"];
  return h("div", {},
    heroHead("layers", "Services", "Databases, caches, message brokers and search for your apps. Turn one on and it's ready at 127.0.0.1.", btn("Add a service", addable, { kind: "primary", icon: "plus", big: true, disabled: !engines.length })),
    inst.length ? kinds.flatMap((k) => { const mine = inst.filter((s) => (KIND[s.engine] ?? "Service") === k); return mine.length ? [sectionTitle(k === "Search" ? "Search" : k === "Cache" ? "Caches" : k === "Storage" ? "Storage" : k === "Messaging" ? "Message brokers" : k === "AI" ? "AI models" : k === "Workflows" ? "Workflows" : k === "Identity" ? "Identity" : "Databases"), listCard(...mine.map(row))] : []; })
      : card(empty("db", "No services yet", "Add PostgreSQL, MySQL, Redis and friends. Anything already running on your Mac shows up here too.", btn("Add a service", addable, { kind: "primary", icon: "plus" }))),
    inst.length ? footerCard(icon("check", 16), h("span", { class: "grow" }, `${running} of ${inst.length} services are running.`), h("span", { class: "dim" }, "Click one for its settings.")) : null);
}
function pickEngine(engines: string[], versions: Row[]) {
  const d = dialog({ title: "Add a service", sub: "Pick what you'd like to run.", body: listCard(...engines.map((e) => listRow({ icon: kindIcon(e), title: LABEL[e] ?? e, desc: `${KIND[e] ?? "Service"}  ·  versions ${versions.filter((v) => v.engine === e).map((v) => v.version).slice(0, 3).join(", ")}`, go: () => { d.close(); createDialog(e, versions.filter((v) => v.engine === e)); } }))) });
}
function serviceDialog(s: Row) {
  const webUi = h("div", {});
  // The engine's own console (RabbitMQ management, NATS monitoring, ClickHouse play...), when it has one.
  if (s.running) void json(["service", "connection", s.name]).then((c: Row) => { if (c?.ui) webUi.append(listCard(listRow({ icon: "external", title: "Open the web console", desc: String(c.ui), go: () => window.open(String(c.ui), "_blank", "noopener") }))); if (c?.password && c.password !== "guest" && c.password !== "root") webUi.append(listCard(listRow({ icon: "copy", title: "Copy the password", desc: `Generated for this instance. User: ${c.username || "(none)"}`, go: () => copy(String(c.password), "Password copied") }))); }).catch(() => {});
  if (s.running && s.engine === "ollama") webUi.append(listCard(listRow({ icon: "db", title: "Models", desc: "See what's downloaded, or pull another.", go: () => modelsDialog(s) })));
  const d = dialog({ title: s.name, sub: `${LABEL[s.engine] ?? s.engine}  ·  127.0.0.1:${s.port}`, body: h("div", { class: "grid" }, webUi,
    CONNECT_ONLY.has(s.engine) ? h("p", { class: "dim" }, "The Database viewer shows how to connect to this one (URL, .env keys, snippets for Go, Rust, PHP, Node, Python and Ruby); it can't browse its data.") : null,
    listCard(
      Object.keys(s.env ?? {}).length ? listRow({ icon: "copy", title: "Copy Laravel .env settings", desc: "Paste them into your project's .env file.", go: () => copy(envText(s), "Settings copied") }) : null,
      s.running && SQL.has(s.engine) ? listRow({ icon: "plus", title: "Create a database", desc: "Adds an empty database on this server.", go: async () => { const n = await promptDialog({ title: `New database on ${s.name}`, label: "Database name", mono: true, confirm: "Create" }); if (n) act(() => run(["services", "create-db", s.name, n]), `Created ${n}`, { reload: false }); } }) : null,
      s.running && !s.external ? listRow({ icon: "refresh", title: "Restart", desc: "Stops and starts it again.", go: async () => { if (await act(() => run(["service", "restart", s.name]), `${s.name} restarted`)) d.close(); } }) : null),
    s.external ? h("p", { class: "dim" }, "This one was started by another app, like DBngin or Homebrew, so it's managed there.") :
      advanced("Advanced", listCard(listRow({ icon: "trash", tone: "bad", title: "Delete this service", desc: "Removes the service. Its data folder is kept.", go: async () => { if (await confirmDialog({ title: `Delete ${s.name}?`, message: "The service is removed. Its data folder is kept under ~/.paddock/services.", confirm: "Delete", danger: true })) { d.close(); act(() => run(["service", "delete", s.name]), `${s.name} deleted`); } } })))) });
}
async function modelsDialog(s: Row) {
  const list = h("div", {});
  const load = async () => {
    try {
      const names = (await json(["service", "models", s.name])) as unknown as string[];
      list.replaceChildren(names.length ? listCard(...names.map((n) => listRow({ icon: "db", title: n }))) : empty("db", "No models yet"));
    } catch (e) { list.replaceChildren(empty("alert", "Couldn't list models", friendly(e).message)); }
  };
  const name = input({ aria: "Model name", placeholder: "llama3.2:1b", mono: true });
  const pull = async () => {
    const m = name.value.trim();
    if (!m || !(await confirmDialog({ title: `Download ${m}?`, message: "Models are often several gigabytes. The download runs until it finishes.", confirm: "Download" }))) return;
    if (await act(() => run(["service", "pull", s.name, m, "--yes"]), `Downloaded ${m}`, { reload: false })) { name.value = ""; await load(); }
  };
  dialog({ title: `Models on ${s.name}`, body: h("div", { class: "grid" }, list, h("div", { class: "form-row" }, field("Pull a model", name), btn("Pull", pull, { icon: "download" }))) });
  await load();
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
  if (!inst.length) return h("div", {}, heroHead("db", "Schemas", "Create, back up and restore the databases inside your servers."), card(empty("db", "No database is running", "Turn on PostgreSQL, MySQL or MariaDB under Databases and what's inside shows up here.", btn("Go to Databases", () => app.go("databases"), { icon: "db" }))));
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
        cur().engine === "postgres" ? btn("Enable pgvector", async () => { if (await confirmDialog({ title: `Enable pgvector in ${d}?`, message: "Runs CREATE EXTENSION vector in this database.", confirm: "Enable" })) act(async () => { toast(lines(await run(["db", "vector", d, ...args()])).pop() ?? "Enabled"); }, undefined, { reload: false }); }, { small: true }) : null,
        btn("Backup", () => act(async () => { const o = await run(["db", "backup", d, ...args()]); toast(lines(o).pop() ?? "Backup written"); }, undefined, { reload: false }), { small: true, icon: "download" }),
        btn("Restore", async () => { const f2 = await promptDialog({ title: `Restore into ${d}`, label: "Dump file", placeholder: "/path/to/dump.sql", mono: true, confirm: "Restore" }); if (f2) act(() => run(["db", "restore", d, "--file", f2, ...args()]), `Restored ${d}`, { reload: false }); }, { small: true, icon: "upload" }),
        btn(null, async () => { if (await confirmDialog({ title: `Drop ${d}?`, message: "The database is deleted. A SQL dump is saved to ~/.paddock/backups/auto first; if the dump fails, nothing is dropped.", confirm: "Drop database", danger: true })) { if (await act(() => run(["db", "drop", d, ...args()]), `Dropped ${d}. Backup in ~/.paddock/backups/auto`, { reload: false })) load(); } }, { icon: "trash", aria: `Drop ${d}`, kind: "ghost", small: true })))) : [empty("db", dbs.length ? "No match" : "No databases yet", dbs.length ? undefined : "Create one with the form above.")]));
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
  return h("div", {}, heroHead("db", "Schemas", "Create, back up and restore the databases inside your servers."), body);
}
/* ========================== Podman ========================== */
const mb = (n: number) => (n >= 1e9 ? `${(n / 1e9).toFixed(1)} GB` : `${Math.round(n / 1e6)} MB`);
async function podmanScreen(): Promise<Node> {
  const s = (await json(["podman", "status"])) as Row;
  const head = (...actions: Node[]) => heroHead("box", "Podman", "The containers, images and volumes on your Podman machine.", ...actions);
  if (!s.installed) return h("div", {}, head(), card(empty("box", "Podman isn't installed", "It's optional. Install it and it shows up here.")));
  if (!s.reachable) {
    const stopped = toArray(s.machines).length && !toArray(s.machines).some((m) => m.running || m.starting);
    return h("div", {}, head(), card(empty(s.error ? "alert" : "box", s.error ? "Podman can't be reached" : "Podman isn't running",
      s.error ?? (stopped ? "Its machine is stopped." : toArray(s.machines).length ? "Its machine is starting." : "Create a machine in a terminal: podman machine init"),
      stopped ? btn("Start the machine", () => act(() => run(["podman", "start"]), "Podman started"), { kind: "primary", icon: "play" }) : btn("Check again", () => app.reload(), { icon: "refresh" }))));
  }
  const [containers, images, volumes] = await Promise.all(["ps", "images", "volumes"].map((c) => json(["podman", c]).then(toArray)));
  const section = (title: string, rows: Node[]) => [sectionTitle(title), rows.length ? listCard(...rows) : card(empty("box", `No ${title.toLowerCase()}`))];
  return h("div", {}, head(btn("Refresh", () => app.reload(), { icon: "refresh" })),
    ...section("Containers", containers.map((c) => listRow({ icon: "box", tone: c.State === "running" ? "on" : undefined, title: String(c.Names?.[0] ?? c.Id), desc: `${c.Image}  ·  ${c.State}` }))),
    ...section("Images", images.map((i) => listRow({ icon: "layers", title: String(i.Names?.[0] ?? String(i.Id).slice(0, 12)), desc: mb(Number(i.Size)) }))),
    ...section("Volumes", volumes.map((v) => listRow({ icon: "db", title: String(v.Name), desc: String(v.Driver) }))));
}

export const serviceScreens: Screen[] = [
  { id: "services", title: "Services", home: "services", tab: "Services", icon: "layers", keywords: "postgres mysql redis valkey meilisearch install database cache", render: servicesScreen },
  { id: "podman", title: "Podman", home: "services", tab: "Podman", icon: "box", keywords: "containers images volumes machine docker", render: podmanScreen },
  { id: "db-schemas", title: "Schemas", home: "databases", tab: "Schemas", icon: "db", keywords: "databases backup restore create sql schema", render: databasesScreen },
];
