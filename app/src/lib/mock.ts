/* Dev-only fixtures so every screen renders in plain `vite dev` (no Tauri, no daemon).
 * Shapes mirror real `dpl ... --json` output. Load with `npm run dev` (any browser);
 * `?daemon=down` starts with the daemon down, `?theme=light|dark` picks a theme. */
import { pluginJson, pluginRun } from "./mock-plugins";
import { isOpenIn, openInMock } from "./mock-openin";
import { repoStream, repoActions, siteDoctor, workerJson, workerRun } from "./mock-repo";
import { DplError, type Row } from "./api";
import { mailJson, mailRun } from "./mock-mail";
import { deployJson, deployRun } from "./mock-deploy";
import { smsJson, smsRun } from "./mock-sms";
import { boxJson, boxRun } from "./mock-boxes";
import { wpStatus, wpImportStream, ensureWp } from "./mock-wp";
import { phpExtJson, phpExtRun, phpIni } from "./mock-phpext";
import { runtimeJson, runtimeRun, RUNTIME_VERBS } from "./mock-runtimes";
import { opsJson, opsRun, seedSites, decorateSites, serviceJson, serviceRun, shareJson, shareRun, OPS_NEED_DAEMON } from "./mock-ops";

const params = new URLSearchParams(location.search);
const fresh = params.get("setup") === "fresh";   // first run: nothing set up yet
let daemonUp = params.get("daemon") !== "down" && !fresh;
let setupDone = !fresh;
let autostart = true;
const tools = { laravel: false, goAir: true, rust: false };
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const LINK_KEYS = ["production", "staging", "preview", "repo", "ci", "monitoring", "issues", "hosting", "health"];
const DOWN = () => new DplError("The dpl daemon isn't running.", true);

const NEEDS_DAEMON = new Set(["status", "ping", "sites", "services", "service", "db", "mail", "sms", "tld", "proxies", "proxy", "unproxy", "tags", "project", "group", "links", "xdebug", "profile", "preload", "node", "fpm", "octane", "dev", "share", "worktree", "logs", "link", "park", "unlink", "relink", "secure", "unsecure", "use", "runtime", "adapter", "goravel", "reload", "restart", "repair", "open", ...OPS_NEED_DAEMON]);

const mk = (name: string, o: Row = {}): Row => ({
  name, host: `${name}.test`, url: `http://${name}.test`, path: `/Users/tom/Projects/${name}`, docroot: `/Users/tom/Projects/${name}/public`,
  source: "linked", php: "8.4", secure: true, serving: true, command: null, runtime: null, watch: true, framework: "Laravel 12", requires_php: "^8.2",
  xdebug: "off", xdebug_installed: true, profile: false, profile_installed: true, preload: null, php_ext_on: [], php_ext_off: [], node: "22.11.0", node_source: ".nvmrc", node_agent: "npm", node_agent_source: "package-lock.json",
  dev: null, dev_running: false, dev_port: null, paused: false, worktree_auto: false, kind: "php", node_framework: "Vite (^6)", stack: null, tags: [], project: null, group: null, links: {}, database: null, db_branch: null, site_type: null, site_type_label: null, suggested_type: null, suggested_label: null, ...o,
});
const sites: Row[] = [
  mk("beacon", { tags: ["client", "billing"], database: "beacon", db_branch: "main", runtime: "octane-frankenphp", php: "8.5", xdebug: "debug", framework: "Laravel 12 + Livewire" }),
  mk("harbor", { tags: ["client"], php: "8.4", profile: true, preload: "dpl-preload.php" }),
  mk("bilge", { source: "parked", secure: true, php: "8.5", framework: "Laravel 12 + Inertia", tags: ["oss"] }),
  mk("lookout", { source: "parked", php: "8.3", framework: "Laravel 11", secure: false }),
  mk("stoop", { dev: "workers", dev_running: true, dev_port: 5173, php: "8.4", secure: false, tags: ["internal"], framework: "Laravel 11 + Vite" }),
  mk("ledger", { kind: "other", framework: "Laravel Go", site_type: "laravel-go", site_type_label: "Laravel Go", php: null, node: null, secure: false, docroot: "/Users/tom/Projects/ledger", path: "/Users/tom/Projects/ledger", requires_php: null, node_framework: null, node_agent: null }),
  mk("quarry", { kind: "other", framework: "Laravel Rust", site_type: "laravel-rust", site_type_label: "Laravel Rust", php: null, node: null, secure: false, serving: false, docroot: "/Users/tom/Projects/quarry", path: "/Users/tom/Projects/quarry", requires_php: null, node_framework: null, node_agent: null }),
  mk("ballast", { kind: "other", framework: "Rust", suggested_type: "ruskit", suggested_label: "Ruskit", php: null, node: null, secure: false, docroot: "/Users/tom/Projects/ballast", serving: false, requires_php: null, node_framework: null, node_agent: null }),
  mk("fathom", { kind: "node", framework: "Next.js 15", php: null, secure: true, command: "npm run dev", dev: "dev", dev_running: true, dev_port: 3000, node: "20.18.1" }),
  mk("wpd-site", { source: "parked", kind: "php", framework: "WordPress 6.7", php: "8.2", secure: false, requires_php: "7.4", node: null, xdebug_installed: false, docroot: "/Users/tom/Sites/wpd-site", path: "/Users/tom/Sites/wpd-site" }),
  mk("bedrock-net", { source: "linked", kind: "php", framework: "WordPress 6.7", stack: "Bedrock + Multisite (subdomains)", php: "8.3", secure: true, requires_php: "7.4", node: null, xdebug_installed: false, docroot: "/Users/tom/Sites/bedrock-net/web", path: "/Users/tom/Sites/bedrock-net" }),
  mk("docs", { kind: "static", framework: "Static HTML", php: null, secure: true, node: null, requires_php: null, docroot: "/Users/tom/Projects/docs/dist" }),
  mk("foghorn", { php: "8.4", framework: "Laravel 12", tags: ["client"], serving: false }),
  mk("harbormaster", { source: "parked", php: "8.4", framework: "Symfony 7", secure: false }),
  mk("brig", { php: "8.1", framework: "Laravel 10", requires_php: "^8.1", secure: true, tags: ["legacy"] }),
  mk("mast", { kind: "node", framework: "Nuxt 3", php: null, node: "22.11.0", secure: false, dev: "dev", dev_running: false }),
  mk("sextant", { source: "parked", php: "8.5", framework: "Laravel 12", secure: true }),
];
const orgSeed: Record<string, Row> = {
  beacon: { project: "acme", group: "client-sites", links: { production: "https://beacon.acme.example", staging: "https://staging.beacon.acme.example", repo: "https://github.com/acme/beacon", ci: "https://github.com/acme/beacon/actions", health: "https://beacon.acme.example/up", owner: "Acme Ltd", notes: "Deploys on Fridays.", custom: [{ label: "Figma", url: "https://figma.com/file/beacon" }] } },
  harbor: { project: "acme", group: "client-sites", links: { production: "https://harbor.acme.example" } },
  foghorn: { project: "acme", links: { staging: "https://staging.foghorn.acme.example" } },
  fathom: { project: "northwind", links: { production: "https://fathom.northwind.example", staging: "https://staging.fathom.northwind.example" } },
  mast: { project: "northwind", group: "internal" },
  stoop: { group: "internal" },
  docs: { group: "internal", links: { production: "https://docs.example.com" } },
};
for (const s of sites) Object.assign(s, orgSeed[s.name] ?? {});
// Requests seen by the daemon (`last_used`, seconds): a few sites have some, the rest never have.
const ago = (min: number) => Math.floor(Date.now() / 1000) - min * 60;
sites.forEach((s) => { s.last_used = ({ harbor: ago(2), beacon: ago(50), fathom: ago(600) } as Row)[s.name] ?? null; });
// `?sites=126`: a big machine, for the list's performance.
for (let i = sites.length; i < Number(params.get("sites") ?? 0); i++) sites.push(mk(`project-${String(i).padStart(3, "0")}`, { source: "parked", last_used: null }));
if (fresh || params.get("sites") === "none") sites.length = 0;
seedSites(sites);
const phpVersions = [
  { version: "8.5", formula: "php@8.5", installed: true, broken: false, active: true, installed_version: "8.5.8" },
  { version: "8.4", formula: "php@8.4", installed: true, broken: false, active: false, installed_version: "8.4.23" },
  { version: "8.3", formula: "php@8.3", installed: true, broken: false, active: false, installed_version: "8.3.32" },
  { version: "8.2", formula: "php@8.2", installed: true, broken: true, active: false, installed_version: "8.2.32" },
  { version: "8.1", formula: "php@8.1", installed: true, broken: false, active: false, installed_version: "8.1.34" },
  { version: "8.0", formula: "php@8.0", installed: false, broken: false, active: false, installed_version: null },
  { version: "7.4", formula: "php@7.4", installed: false, broken: false, active: false, installed_version: null },
];
const services: Row[] = [
  { engine: "postgres", name: "postgres-17", port: 5432, installed: true, running: true, external: false, version: "17", env: { DB_CONNECTION: "pgsql", DB_HOST: "127.0.0.1", DB_PORT: "5432", DB_DATABASE: "laravel", DB_USERNAME: "postgres", DB_PASSWORD: "" } },
  { engine: "mysql", name: "mysql", port: 3306, installed: true, running: true, external: true, version: "", env: { DB_CONNECTION: "mysql", DB_HOST: "127.0.0.1", DB_PORT: "3306", DB_DATABASE: "laravel", DB_USERNAME: "root", DB_PASSWORD: "" } },
  { engine: "redis", name: "redis", port: 6379, installed: true, running: true, external: true, version: "", env: { REDIS_HOST: "127.0.0.1", REDIS_PASSWORD: "null", REDIS_PORT: "6379" } },
  { engine: "valkey", name: "valkey-8", port: 6380, installed: true, running: false, external: false, version: "8.0", env: { REDIS_HOST: "127.0.0.1", REDIS_PASSWORD: "null", REDIS_PORT: "6380" } },
  { engine: "meilisearch", name: "meili", port: 7700, installed: true, running: true, external: false, version: "1.11", env: { MEILISEARCH_HOST: "http://127.0.0.1:7700", MEILISEARCH_KEY: "" } },
  { engine: "mysql", name: "mysql-8", port: 3307, installed: true, running: true, external: false, version: "8.4", env: {} },
  { engine: "mariadb", name: "mariadb-11", port: 3308, installed: true, running: false, external: false, version: "11.4", env: {} },
  { engine: "mongodb", name: "mongodb-8", port: 27017, installed: true, running: true, external: false, version: "8.0", env: {} },
  { engine: "clickhouse", name: "clickhouse", port: 8123, installed: true, running: true, external: false, version: "latest", env: {} },
  { engine: "rabbitmq", name: "rabbitmq", port: 5672, installed: true, running: false, external: false, version: "latest", env: {} },
  { engine: "ollama", name: "ollama", port: 11434, installed: true, running: true, external: false, version: "latest", env: { OLLAMA_URL: "http://127.0.0.1:11434" } },
  { engine: "keycloak", name: "keycloak", port: 8180, installed: true, running: true, external: false, version: "26.8.2", env: { KEYCLOAK_BASE_URL: "http://127.0.0.1:8180", KEYCLOAK_REALM: "master" } },
  // Someone else's (DBngin's own, under /Users/Shared/DBngin): offered for import, never touched.
  { engine: "postgres", name: "postgres-5433", port: 5433, installed: true, running: true, external: true, version: "", env: {} },
];
services.forEach((s) => { s.autostart ??= !s.external; s.adopted ??= false; });
const versions: Row[] = [
  ...["17", "16", "15"].map((v) => ({ engine: "postgres", source: "homebrew", version: v })),
  ...["12.3", "11.7", "8.4"].map((v) => ({ engine: "mysql", source: "homebrew", version: v })),
  ...["11.4", "10.11"].map((v) => ({ engine: "mariadb", source: "homebrew", version: v })),
  { engine: "valkey", source: "homebrew", version: "8.0" }, { engine: "redis", source: "dbngin", version: "7.0.0" },
  { engine: "meilisearch", source: "homebrew", version: "1.11" }, { engine: "typesense", source: "homebrew", version: "27.1" },
  { engine: "mongodb", source: "homebrew", version: "8.0" }, { engine: "memcached", source: "homebrew", version: "1.6" },
  { engine: "opensearch", source: "homebrew", version: "2.18" }, { engine: "rustfs", source: "github", version: "1.0" },
  // Newer engines (Homebrew only: a formula, an official tap or a cask).
  { engine: "clickhouse", source: "homebrew", version: "latest" }, { engine: "cockroachdb", source: "homebrew", version: "latest" },
  { engine: "surrealdb", source: "homebrew", version: "latest" }, { engine: "elasticsearch", source: "homebrew", version: "latest" },
  { engine: "rabbitmq", source: "homebrew", version: "latest" }, { engine: "nats", source: "homebrew", version: "latest" },
  { engine: "keydb", source: "homebrew", version: "6" }, { engine: "influxdb", source: "homebrew", version: "2" },
  { engine: "qdrant", source: "paddock", version: "1.20.3" }, { engine: "ollama", source: "homebrew", version: "latest" },
  { engine: "kafka", source: "homebrew", version: "latest" }, { engine: "temporal", source: "homebrew", version: "latest" },
  { engine: "centrifugo", source: "paddock", version: "6.10.5" }, { engine: "keycloak", source: "paddock", version: "26.8.2" },
  { engine: "neo4j", source: "homebrew", version: "latest" },
];
const mailbox = (id: number, mb: string, subject: string, from: string, to: string, ago: number, text: string, links: string[] = [], att = 0): Row =>
  ({ id: `17945968${id}-${id}`, mailbox: mb, subject, from, to, cc: "", date: new Date(Date.now() - ago * 60000).toISOString().replace(/\.\d+Z/, "Z"), size: 400 + id * 37, text, html: id % 3 === 0 ? "<p>html</p>" : null, remote_resources: 0, links, attachments: att ? Array.from({ length: att }, (_, i) => ({ index: i, filename: `invoice-${1000 + id}.pdf`, size: 48211 })) : [], preview: text.slice(0, 90), has_html: id % 3 === 0, attachments_n: att, headers: [["X-Dpl-Mailbox", mb], ["Message-ID", `<${id}@dpl.test>`]] });
const mails: Row[] = [
  mailbox(11, "beacon", "Reset your password", "no-reply@beacon.test", "ada@example.com", 3, "Hi Ada,\n\nSomeone requested a password reset for your account. Use the link below within 60 minutes.\n\nhttps://beacon.test/reset-password/9f3c1a\n\nIf this wasn't you, ignore this email.", ["https://beacon.test/reset-password/9f3c1a"]),
  mailbox(10, "beacon", "Invoice #1042 is ready", "billing@beacon.test", "ada@example.com", 41, "Your invoice for November is attached.\n\nTotal: $129.00\nDue: Dec 15", ["https://beacon.test/invoices/1042"], 1),
  mailbox(9, "harbor", "Welcome to Harbor", "hello@harbor.test", "grace@example.com", 95, "Welcome aboard! Verify your address to get started.\n\nhttps://harbor.test/verify?token=abc", ["https://harbor.test/verify?token=abc"]),
  mailbox(8, "bilge", "Bilge: new issue in \"Northwind Storefront\"", "hello@example.com", "test@example.com", 180, "A new error group was seen for the first time.\n\nProject:   Northwind Storefront\nMessage:   Cannot read properties of null (reading 'price')\nException: TypeError", ["https://bilge.test/projects/01m7ay5c8"]),
  mailbox(7, "bilge", "Bilge: spike protection activated for \"lookout\"", "hello@example.com", "tom@example.com", 410, "Spike protection just activated for project \"lookout\". Inbound error volume crossed the per-minute threshold."),
  mailbox(6, "shop", "Your order has shipped", "orders@shop.test", "lin@example.com", 1500, "Order #8841 is on its way. Track it here:\nhttps://shop.test/track/8841", ["https://shop.test/track/8841"]),
];
let proxies: Row[] = [
  { name: "api", host: "api.test", target: "http://localhost:4000", secure: true, command: null },
  { name: "storybook", host: "storybook.test", target: "http://localhost:6006", secure: false, command: "npm run storybook -- --port {port}" },
];
const adapters = [
  ["laravel-go", "Laravel Go", "laravel dev"], ["laravel-rust", "Laravel Rust", "laravel dev"], ["goravel", "Goravel", "air || go run ."], ["ruskit", "Ruskit", "cargo kit dev"], ["renox", "Renox", "rnx serve"],
  ["bun", "Bun", "bun run dev"], ["django", "Django", "python3 manage.py runserver 127.0.0.1:{port}"], ["fastapi", "FastAPI", "python3 -m uvicorn main:app --reload --port {port}"],
  ["go", "Go", "go run ."], ["rack", "Rack", "bundle exec rackup -p {port}"], ["rails", "Rails", "bin/rails server -p {port}"], ["rust", "Rust (cargo run)", "cargo run"],
].map(([name, label, command]) => ({ name, label, command, custom: false, db: null, idle_timeout: 1800, ready: "tcp", install: null, detect: { files: [], any: [] } }));
const mcpClients = [
  { client: "claude-code", config: "/Users/tom/.claude.json", installed: true }, { client: "cursor", config: "/Users/tom/.cursor/mcp.json", installed: false },
  { client: "vscode", config: "/Users/tom/Library/Application Support/Code/User/mcp.json", installed: false }, { client: "windsurf", config: "/Users/tom/.codeium/windsurf/mcp_config.json", installed: false },
  { client: "codex", config: "/Users/tom/.codex/config.toml", installed: true },
];
let importedHerd = false;
let tlds = ["test", "localhost"];
let resolution = "resolver";
const doctor = (): Row => ({
  title: "dpl doctor", ok: false, summary: { pass: 18, warn: 3, fail: 1, info: 4 },
  categories: ["System", "Daemon", "Networking", "TLS", "PHP", "Sites", "Services", "Tooling"],
  checks: [
    { id: "system.platform", category: "System", title: "Platform", status: "info", detail: "macos (aarch64)" },
    { id: "system.load", category: "System", title: "System load", status: "warn", detail: "14.2 across 10 cores, saturated", hint: "The CPU is oversubscribed, so php-fpm can't spawn workers fast enough and sites may hang." },
    { id: "system.disk", category: "System", title: "Disk space", status: "pass", detail: "161.8 GB free" },
    { id: "system.logs", category: "System", title: "Log size", status: "warn", detail: "658 MB in ~/.dpl/logs", hint: "Old request logs add up.", fix: { label: "Trim logs", command: "dpl logs --trim", sudo: false, placeholder: false } },
    { id: "daemon.running", category: "Daemon", title: "Daemon", status: daemonUp ? "pass" : "fail", detail: daemonUp ? "running" : "not running", fix: daemonUp ? undefined : { label: "Start daemon", command: "dpl start", sudo: false, placeholder: false } },
    { id: "daemon.version", category: "Daemon", title: "Versions", status: "pass", detail: "dpl and dpld both 0.5.3" },
    { id: "daemon.autostart", category: "Daemon", title: "Start at login", status: autostart ? "pass" : "warn", detail: autostart ? "installed" : "not installed", fix: { label: "Install autostart", command: "dpl daemon install", sudo: false, placeholder: false } },
    { id: "net.proxy", category: "Networking", title: "Proxy", status: setupDone ? "pass" : "fail", detail: setupDone ? "listening on port 80" : "not listening" },
    { id: "net.privports", category: "Networking", title: "Ports 80/443", status: setupDone ? "pass" : "warn", detail: setupDone ? "handed over by launchd" : "not claimed" },
    { id: "net.resolver.test", category: "Networking", title: "Resolver (.test)", status: setupDone ? "pass" : "fail", detail: setupDone ? "/etc/resolver/test" : "missing" },
    { id: "net.dns", category: "Networking", title: "DNS", status: setupDone ? "pass" : "warn", detail: setupDone ? "*.test -> 127.0.0.1 (:5333)" : "not answering" },
    { id: "net.mail", category: "Networking", title: "Mail sink", status: "pass", detail: "listening on :1025" },
    { id: "tls.ca", category: "TLS", title: "Local CA", status: setupDone ? "pass" : "warn", detail: "~/.dpl/certs/ca.pem" },
    { id: "tls.trust", category: "TLS", title: "CA trust", status: setupDone ? "pass" : "warn", detail: setupDone ? "trusted in the system keychain" : "not trusted" },
    { id: "php.versions", category: "PHP", title: "Installed versions", status: "pass", detail: "8.5, 8.4, 8.3, 8.2, 8.1" },
    { id: "php.broken", category: "PHP", title: "PHP 8.2", status: "fail", detail: "2 extensions fail to load (missing .so)", fix: { label: "Repair PHP 8.2", command: "dpl php repair 8.2", sudo: false, placeholder: false } },
    { id: "sites.registry", category: "Sites", title: "Registry", status: "pass", detail: "14 sites, 12 serving, 9 on HTTPS" },
    { id: "services.postgres", category: "Services", title: "PostgreSQL", status: "pass", detail: "running on port 5432" },
    { id: "services.redis", category: "Services", title: "Redis", status: "pass", detail: "running (external) on port 6379" },
    { id: "tool.composer", category: "Tooling", title: "Composer", status: "pass", detail: "/opt/homebrew/bin/composer" },
    { id: "tool.cloudflared", category: "Tooling", title: "cloudflared", status: "warn", detail: "not installed", fix: { label: "Install it", command: "brew install cloudflared", sudo: false, placeholder: false } },
  ],
});
const dbs = ["beacon", "beacon_test", "beacon_testing", "harbor", "harbor_test", "bilge", "bilge_ci_check", "lookout", "northwind", "stoop"];
const logLine = (i: number) => { const m = ["GET", "GET", "POST", "GET", "DELETE"][i % 5]; const p = ["/", "/dashboard", "/api/orders", "/build/assets/app-3f9a1.js", "/api/orders/18"][i % 5]; const st = i % 11 === 0 ? 500 : i % 7 === 0 ? 302 : 200; return `[2026-12-02 09:${String(10 + (i % 49)).padStart(2, "0")}:${String((i * 7) % 60).padStart(2, "0")}] 127.0.0.1 "${m} ${p}" ${st} ${12 + ((i * 37) % 480)}ms`; };
const dumps: Row[] = [
  { id: 1, type: "dump", site: "beacon", file: "app/Http/Controllers/OrderController.php", line: 42, values: [{ type: "array", children: [1, 2, 3] }] },
  { id: 2, type: "query", site: "beacon", sql: "select * from \"orders\" where \"user_id\" = 7 order by \"created_at\" desc limit 20", time: 3.2 },
  { id: 3, type: "log", site: "harbor", level: "warning", message: "Stripe webhook retried (attempt 3)" },
  { id: 4, type: "mail", site: "beacon", subject: "Reset your password" },
  { id: 5, type: "dump", site: "bilge", file: "app/Jobs/Ingest.php", line: 88, values: [{ type: "string", value: "payload accepted" }] },
  { id: 6, type: "query", site: "harbor", sql: "update \"users\" set \"last_seen_at\" = now() where \"id\" = 3", time: 0.9 },
  { id: 7, type: "log", site: "beacon", level: "error", message: "SQLSTATE[23505]: duplicate key value violates unique constraint \"users_email_unique\"" },
];

// `paddock runtime list|which|use|...` reads and writes files only; `runtime <site> <runtime>` talks to the daemon.
function needDaemon(args: string[]) { if (!daemonUp && NEEDS_DAEMON.has(args[0]) && !(args[0] === "runtime" && RUNTIME_VERBS.includes(args[1]))) throw DOWN(); }
const site = (n: string) => sites.find((s) => s.name === n);

export const mockHas = (name: string) => name !== "import";
export { mockWpRead, mockWpAct, mockWpAdmin, mockPickDump } from "./mock-wp";
export async function mockPick() { await sleep(350); return "/Users/tom/Projects"; }

/* ---- `paddock new` ------------------------------------------------------------ *
 * `?tools=missing` pretends composer and node aren't installed. A name containing "fail" stops
 * the stream at the database step; "taken" is a folder that already has files. */
const toolsMissing = params.get("tools") === "missing";
const flag = (a: string[], f: string) => (a.includes(f) ? a[a.indexOf(f) + 1] : undefined);
const STACK_LABEL: Record<string, string> = { laravel: "Laravel", "laravel-go": "Laravel Go", "laravel-rust": "Laravel Rust", wordpress: "WordPress", php: "PHP", static: "Static site", node: "Node / Vite", symfony: "Symfony", bedrock: "Bedrock", nextjs: "Next.js", nuxt: "Nuxt", sveltekit: "SvelteKit", astro: "Astro", "vite-react": "Vite + React", nestjs: "NestJS", django: "Django", fastapi: "FastAPI", flask: "Flask", rails: "Ruby on Rails", phoenix: "Phoenix", go: "Go API", axum: "Rust (Axum)", dotnet: ".NET" };
/** Templates served by their own process, and the scaffolder each one runs. */
const SCAFFOLD: Record<string, string> = { nextjs: "npm create next-app@latest", nuxt: "npm create nuxt@latest", sveltekit: "npx --yes sv@latest create", astro: "npm create astro@latest", "vite-react": "npm create vite@latest", nestjs: "npx --yes @nestjs/cli@latest new", django: "django-admin startproject config .", fastapi: "uvx fastapi-new", flask: "pip install flask", rails: "rails new", phoenix: "mix phx.new", go: "go mod init", axum: "cargo new", dotnet: "dotnet new web --output" };
const machine = () => ({ composer: !toolsMissing, laravel_installer: !toolsMissing, laravel_cli: "/Users/tom/.laravel/bin/laravel", wp_cli: false, rails: true, php: true, node: !toolsMissing, npm: !toolsMissing, git: true, go: true, cargo: true, python: true, uvx: true, mix: !toolsMissing, phx_new: !toolsMissing, dotnet: true });
function newPlan(args: string[]): Row {
  const name = args[1];
  const stack = flag(args, "--stack") ?? "laravel";
  const starter = flag(args, "--starter") ?? "none";
  const secure = !args.includes("--no-secure");
  if (!/^[a-z0-9]([a-z0-9-]*[a-z0-9])?$/.test(name) || name.length > 63) throw new DplError(`\`${name}\` can only use lowercase letters, numbers and hyphens (it becomes ${name}.test)`);
  const parent = flag(args, "--dir") ?? "/Users/tom/Sites";
  if (name === "taken") throw new DplError(`${parent}/taken already has files in it. Pick a different name or folder; paddock won't write over an existing project`);
  const sql = services.filter((s) => s.running && ["postgres", "mysql", "mariadb"].includes(s.engine));
  let db: string = flag(args, "--db") ?? "";
  if (!db) db = ["wordpress", "bedrock"].includes(stack) ? (sql.find((s) => s.engine !== "postgres")?.engine ?? "") : sql.length === 1 ? sql[0].engine : "sqlite";
  if (["wordpress", "bedrock"].includes(stack) && !db) throw new DplError("WordPress needs a running MySQL or MariaDB service (or pass --db). Create one: `paddock service create mysql1 --engine mysql`");
  if (stack === "wordpress" && ["postgres", "sqlite"].includes(db)) throw new DplError(`WordPress needs MySQL or MariaDB, not ${db === "postgres" ? "PostgreSQL" : "SQLite"}`);
  if (["django", "phoenix"].includes(stack)) db = "sqlite";
  else if (["static", "node", "symfony"].includes(stack) || (stack in SCAFFOLD && stack !== "rails") || (["laravel-go", "laravel-rust"].includes(stack) && db === "sqlite")) db = "none";
  const svc = sql.find((s) => s.engine === db);
  const dbn = svc ? name.replace(/-/g, "_") : null;
  const label = STACK_LABEL[stack] ?? stack;
  const steps: { id: string; label: string }[] = [{ id: "create", label: stack === "wordpress" ? "Download WordPress" : ["php", "static", "node"].includes(stack) && starter === "none" ? "Create the starter files" : `Create the ${label} project` }];
  if (svc) { steps.push({ id: "database", label: `Create the ${dbn} database` }); if (stack !== "wordpress") steps.push({ id: "env", label: "Point .env at the database" }); }
  steps.push({ id: "link", label: `Add ${name}.test to Paddock` });
  if (stack.startsWith("laravel-") || stack in SCAFFOLD) steps.push({ id: "adapter", label: `Run it as a ${label} app` });
  if (flag(args, "--php") && ["laravel", "wordpress", "php"].includes(stack)) steps.push({ id: "php", label: `Use PHP ${flag(args, "--php")}` });
  if (stack in SCAFFOLD) steps.push({ id: "start", label: "Start it and wait for an answer" });
  if (secure) { steps.push({ id: "secure", label: "Turn on HTTPS" }); if (stack === "laravel") steps.push({ id: "appurl", label: "Set APP_URL" }); }
  if ((stack === "laravel" && db !== "none") || (stack.startsWith("laravel-") && db !== "none")) steps.push({ id: "migrate", label: "Set up the database tables" });
  if (stack.startsWith("laravel-")) steps.push({ id: "build", label: "Build the app for the first time" });
  if (stack === "node") steps.push({ id: "build", label: "Install packages" });
  const cmds: Record<string, string> = { create: `${SCAFFOLD[stack] ?? (stack === "wordpress" ? "wp core download" : "composer create-project")} ${name}`, link: `paddock link ${parent}/${name} --name ${name}`, adapter: `paddock adapter set ${name} ${stack}`, start: `GET http://${name}.test/`, secure: `paddock secure ${name}` };
  for (const s of steps as Row[]) s.cmd = cmds[s.id];
  const missing: Row[] = [];
  if (toolsMissing && stack === "phoenix") missing.push({ tool: "phx_new", why: "is the official Phoenix generator", install: "mix local.hex --force && mix archive.install hex phx_new --force" });
  if (toolsMissing && ["laravel", "wordpress"].includes(stack)) missing.push({ tool: "composer", why: "creates the Laravel project", install: "brew install composer   (or see https://getcomposer.org/download/)" });
  if (toolsMissing && stack === "node") missing.push({ tool: "npm", why: "installs your packages", install: "brew install node   (or `paddock node install`)" });
  return { event: "plan", name, stack, stack_label: label, dir: `${parent}/${name}`, docroot: `${parent}/${name}`, url: `${secure ? "https" : "http"}://${name}.test`, db, db_name: dbn, missing, notes: db === "none" && stack.startsWith("laravel-") ? ["Laravel Go/Rust apps use a database server, so no database was set up. Pick PostgreSQL or MySQL to wire one in."] : [], steps,
    defaults: { dir: "/Users/tom/Sites", parked: "/Users/tom/Sites", db, tld: "test" }, machine: machine(), services: sql.map((s) => ({ name: s.name, engine: s.engine, port: s.port })), daemon_up: daemonUp };
}
const browserLogs = new Set<string>();
let failedOnce = new Set<string>();
/** A timed fake of `paddock new --json`. */
export async function mockStream(args: string[], on: (e: Row) => void, opts: { stdin?: string; signal?: AbortSignal } = {}): Promise<number> {
  if (args[0] === "tinker") return (await import("./mock-tinker")).tinkerStream(args, on, opts);
  if (args[0] === "wp" && args[1] === "import") return wpImportStream(args, on);
  if (args[0] === "repo") return repoStream(args, on, opts);
  if (args[0] === "worker") return repoStream(["repo", ...args], on, opts).then((code) => { if (code === 0) workerRun(args); return code; });
  if (args[0] !== "new") { await sleep(300); return 0; }
  const plan = newPlan(args);
  const from = flag(args, "--from");
  on(plan);
  let completed: string[] = [];
  const ids: string[] = plan.steps.map((x: Row) => x.id);
  const failAt = plan.name.includes("fail") && !failedOnce.has(plan.name) ? (ids.includes("database") ? "database" : ids[1] ?? "create") : null;
  let skipping = !!from && from !== "create";
  for (const [i, st] of (plan.steps as Row[]).entries()) {
    if (skipping && st.id === from) skipping = false;
    if (skipping) { completed.push(st.id); on({ event: "done", id: st.id, skipped: true }); continue; }
    on({ event: "start", id: st.id, label: st.label, index: i + 1, total: plan.steps.length });
    const out: Record<string, string[]> = {
      create: ["Creating a \"" + plan.name + "\" project at " + plan.dir, "Installing dependencies from lock file", "  - Installing laravel/framework (v12.4.0): Extracting archive", "Application key set successfully."],
      database: [`CREATE DATABASE ${plan.db_name}`], env: ["set DB_CONNECTION in .env", "set DB_DATABASE in .env"], link: [`Linked ${plan.dir} -> ${plan.name}.test`],
      migrate: ["Running migrations.", "0001_01_01_000000_create_users_table ........ 12ms DONE", "0001_01_01_000001_create_cache_table ......... 4ms DONE"], build: ["added 142 packages in 6s"],
    };
    for (const line of out[st.id] ?? []) { await sleep(260); on({ event: "output", id: st.id, line }); }
    await sleep(st.id === "create" ? 1100 : 450);
    if (failAt === st.id) {
      failedOnce.add(plan.name);
      on({ event: "fail", id: st.id, label: st.label, message: "`paddock` failed (exit code 1):\nerror: no service named `postgres-17` is running (see `paddock services`)", hint: "Check that the database service is running: paddock services", completed, remaining: ids.slice(i + 1), dir: plan.dir, removed_empty_dir: false });
      return 1;
    }
    completed.push(st.id);
    on({ event: "done", id: st.id });
    if (st.id === "link" && plan.stack === "wordpress") ensureWp(plan.name);
    if (st.id === "link") sites.push(mk(plan.name, { path: plan.dir, docroot: plan.dir, source: "linked", secure: plan.url.startsWith("https"), framework: plan.stack_label, php: ["laravel", "wordpress", "php"].includes(plan.stack) ? flag(args, "--php") ?? "8.4" : null }));
  }
  on({ event: "finished", name: plan.name, url: plan.url, dir: plan.dir, docroot: plan.docroot });
  return 0;
}

/* ---- `paddock import <tool>` (dry run) ------------------------------------------- */
const importPlan = (tool: string): Row => {
  const found = tool === "herd" && (fresh || params.get("herd") === "1");
  return found
    ? { tool, installed: true, root: "/Users/tom/Library/Application Support/Herd", tld: "test", parked: ["/Users/tom/Herd"], links: [{ name: "invoices", path: "/Users/tom/Code/invoices", exists: true }, { name: "portfolio", path: "/Users/tom/Code/portfolio", exists: true }, { name: "old-blog", path: "/Users/tom/Code/old-blog", exists: false }], settings: [{ name: "invoices", php: "8.3", secure: true }, { name: "portfolio", php: "8.4", secure: false }], notes: [] }
    : { tool, installed: false, root: null, tld: null, parked: [], links: [], settings: [], notes: [] };
};
export async function mockOpenTool(tool = ""): Promise<void> { (window as any).__toolOpened = tool; throw new DplError("The debug tools open in the Paddock desktop app, not in a browser tab.", false); }
export async function mockToolCounts() { return daemonUp ? { exceptions: 3, webhooks: 0, mocks: 2, redis: 1 } : { exceptions: null, webhooks: null, mocks: null, redis: null }; }
export async function mockDumps() { if (!daemonUp) throw DOWN(); return dumps; }

export async function mockJson(args: string[]): Promise<any> {
  if (isOpenIn(args)) return openInMock(args);
  await sleep(120 + Math.random() * 160);
  needDaemon(args);
  const [a, b] = args;
  switch (a) {
    case "sites": return decorateSites(params.get("nowp") === "1" ? sites.filter((s) => !/^WordPress/.test(s.framework ?? "")) : sites);
    case "php": if (b === "ini") return phpIni(args); if (b === "ext") return phpExtJson(args, sites); if (b === "ext-available") return ["redis", "imagick", "swoole", "xdebug", "mongodb", "memcached"].map((name) => ({ name })); return b === "available" ? phpVersions : phpVersions.filter((p) => p.installed).map((p) => ({ binary: `/opt/homebrew/opt/php@${p.version}/bin/php`, default: p.active, source: "homebrew", version: p.version }));
    case "new": return newPlan(args);
    case "import": return b === "sail" ? { site: "shop", approve: "tok", databases: [{ database: "shop", engine: "postgres", source: "shop_sail-pgsql", image: "postgres:17" }] } : importPlan(b);
    case "adapters": return adapters;
    case "services": return services;
    case "service": return b === "versions" ? versions : (await serviceJson(args, services, versions)) ?? services;
    case "mail":
      { const r = await mailJson(args, mails); if (r !== undefined) return r; }
      if (b === "mailboxes") { const m = new Map<string, number>(); mails.forEach((x) => m.set(x.mailbox, (m.get(x.mailbox) ?? 0) + 1)); return [...m].map(([name, count]) => ({ name, count })); }
      // Real `mail show` has the full message (no preview/has_html); real `mail list` has a summary row with an attachment count.
      if (b === "show") { const { preview, has_html, attachments_n, ...full } = mails.find((m) => m.id === args[2]) ?? mails[0]; return full; }
      return mails.map(({ id, mailbox, subject, from, to, date, size, preview, has_html, attachments }) => ({ id, mailbox, subject, from, to, date, size, preview, has_html, attachments: attachments.length }));
    case "sms": return smsJson(args);
    case "box": return boxJson(args);
    case "plugin": return pluginJson(args);
    case "runtime": return runtimeJson(args, site);
    case "wp": { const s = site(args[2]); if (b !== "status" || !s) throw new DplError(`no site named \`${args[2]}\` (see \`paddock sites\`)`); return wpStatus(s); }
    case "doctor": return b ? siteDoctor(b) : doctor();
    case "browser-logs": return [...browserLogs];
    case "repo": return { actions: repoActions(args[2]) };
    case "worker": return workerJson(args[2]);
    case "mcp": return mcpClients;
    case "tld": return tlds;
    case "proxies": return proxies.map(({ name, ...p }) => p); // real rows have `host`, not `name`
    case "project": case "group": { const k = a as "project" | "group"; const by = new Map<string, Row[]>(); for (const x of sites) if (x[k]) by.set(x[k], [...(by.get(x[k]) ?? []), x]); return { [`${k}s`]: [...by].map(([name, ss]) => ({ name, count: ss.length, sites: ss.map((x) => x.name), [k === "project" ? "group" : "project"]: [...new Set(ss.map((x) => x[k === "project" ? "group" : "project"]).filter(Boolean))].sort(), production: ss.filter((x) => x.links.production).length })), unassigned: sites.filter((x) => !x[k]).map((x) => x.name) }; }
    case "links": return { sites: sites.filter((x) => Object.keys(x.links).length).map((x) => ({ site: x.name, project: x.project, group: x.group, links: x.links })) };
    case "tags": return { tags: [...new Set(sites.flatMap((s) => s.tags))].map((t) => ({ tag: t, sites: sites.filter((s) => s.tags.includes(t)).map((s) => s.name) })) };
    case "xdebug": return { client_port: 9003, ide_key: "PHPSTORM", sites: sites.filter((s) => s.php).map((s) => ({ name: s.name, php: s.php, mode: s.xdebug, installed: s.xdebug_installed })) };
    case "profile": return { sites: sites.filter((s) => s.php).map((s) => ({ name: s.name, php: s.php, installed: s.profile_installed, profiling: s.profile, url: `${s.url}/?SPX_UI_URI=/&SPX_KEY=dpl-local` })) };
    case "preload": return { sites: sites.filter((s) => s.php).map((s) => ({ name: s.name, php: s.php, preload: s.preload })) };
    case "node": return { manager: "fnm", sites: sites.filter((s) => s.node_agent).map((s) => ({ name: s.name, path: s.path, source: s.node_source, version: s.node })) };
    case "fpm": return { pools: ["8.5", "8.4", "8.3"].map((php, i) => ({ php, running: true, pid: 94700 + i, port: 61460 + i, mode: i === 0 ? "debug" : "off", sites: [6, 5, 2][i], preload: null, exts: [], profile: false, log: "", slowlog: "", detail: null, stats: { accepted_conn: 215966 / (i + 1) | 0, active: [4, 1, 0][i], idle: [1, 2, 3][i], total: [5, 3, 3][i], listen_queue: i === 0 ? 2 : 0, max_listen_queue: 4, max_children_reached: i === 0 ? 3 : 0, slow_requests: [114, 7, 0][i], uptime: 2009135 } })) };
    case "octane": return { servers: [{ site: "beacon", server: "frankenphp", port: 8123, watching: true, running: true, reloads: 38, detail: null }] };
    case "dev": return { servers: sites.filter((s) => s.dev).map((s) => ({ site: s.name, script: s.dev, agent: s.node_agent, running: s.dev_running, port: s.dev_port, pgid: s.dev_running ? 5000 : null, detail: null, log: "" })) };
    case "share": return shareJson(args);
    case "deploy": return deployJson(args);
    case "worktree": return [{ branch: "main", locked: false, main: true, path: "/Users/tom/Projects/beacon", site: "beacon", url: "http://beacon.test" }, { branch: "feature/invoices", locked: false, main: false, path: "/Users/tom/Projects/beacon-invoices", site: "beacon-invoices", url: "http://feature-invoices.beacon.test" }, { branch: "fix/ci", locked: true, main: false, path: "/Users/tom/orca/beacon-ci", site: null, url: null }];
    case "valet": return { installed: true, tld: "test", parked: ["/Users/tom/Sites"], linked: [{ name: "legacy-crm", path: "/Users/tom/Projects/legacy-crm", exists: true }, { name: "gone", path: "/Users/tom/Projects/gone", exists: false }] };
    default: { const r = await opsJson(args); if (r !== undefined) return r; throw new DplError(`Not available in preview: paddock ${args.join(" ")}`); }
  }
}

export async function mockRun(args: string[]): Promise<string> {
  if (isOpenIn(args)) return openInMock(args);
  if (args[0] === "tinker") return (await import("./mock-tinker")).tinkerRun(args);
  await sleep(160 + Math.random() * 200);
  needDaemon(args);
  const [a, b, c] = args;
  const s = (n?: string) => (n ? site(n) : undefined);
  switch (a) {
    case "plugin": return pluginRun(args);
    case "ping": return "pong";
    case "status": return "dpld 0.5.3\nuptime 3786300s\nproxy running\nsites 14";
    case "version": return "dpl 0.5.3\ndpld 0.5.3";
    case "start": case "restart": case "reload": case "repair": await sleep(700); daemonUp = true; return "ok";
    case "stop": daemonUp = false; return "stopped";
    case "daemon": if (b === "install") autostart = true; if (b === "uninstall") autostart = false; return b === "status" ? (autostart ? "dpld LaunchDaemon: installed (owns :80/:443)" : "dpld LaunchDaemon: not installed") : "ok";
    case "paths": return "config  ~/.dpl/config.toml\nsocket  ~/.dpl/run/dpld.sock\ncerts   ~/.dpl/certs\nlogs    ~/.dpl/logs";
    case "resolution": if (b) resolution = b; return `Resolution mode: ${resolution}`;
    case "tld": if (b === "add" && c) tlds.push(c); if (b === "remove") tlds = tlds.filter((t) => t !== c); if (b === "primary" && c) tlds = [c, ...tlds.filter((t) => t !== c)]; return "ok";
    case "secure": case "unsecure": { const x = s(b); if (x) { x.secure = a === "secure"; x.url = `${x.secure ? "https" : "http"}://${x.host}`; } return "ok"; }
    case "use": { const x = s(c); if (x) x.php = b; else phpVersions.forEach((p) => (p.active = p.version === b)); return "ok"; }
    case "unlink": { const i = sites.findIndex((x) => x.name === b); if (i >= 0) sites.splice(i, 1); return "ok"; }
    case "link": { const n = args.includes("--name") ? args[args.indexOf("--name") + 1] : (b ?? "").split("/").pop()!; const wp = /wp|wordpress/i.test(b ?? ""); sites.push(mk(n, { path: b, source: "linked", ...(wp ? { framework: "WordPress 6.7", php: "8.3", secure: false } : {}) })); if (wp) ensureWp(n); return `Linked ${n}.test`; }
    case "runtime": if (RUNTIME_VERBS.includes(b)) return runtimeRun(args); { const x = s(b); if (x) x.runtime = c === "fpm" ? null : c; return "ok"; }
    case "adapter": {
      const x = s(c);
      if (x) {
        const a = adapters.find((q) => q.name === args[3]);
        x.kind = b === "clear" ? "php" : "other"; x.framework = b === "clear" ? "PHP" : a?.label ?? args[3];
        x.site_type = b === "clear" ? null : args[3]; x.site_type_label = b === "clear" ? null : a?.label ?? args[3]; x.suggested_type = null; x.suggested_label = null;
      }
      return "ok";
    }
    case "laravel": case "goravel": case "go": case "rust": {
      if (b === "status") {
        // Real `dpl go|rust|laravel status` prints plain text, not JSON.
        const lar = tools.laravel ? "laravel  /Users/tom/.laravel/bin/laravel" : "laravel  missing: run `dpl laravel install`";
        if (a === "laravel") return lar;
        if (a === "go") return `go       go version go1.26.4 darwin/arm64   (too old: Laravel needs 1.27+)\nair      ${tools.goAir ? "found" : "missing: run `dpl go install`"}\n${lar}`;
        return `rustup   rustup 1.29.0 (28d1352db 2026-03-05)\nrustc    rustc ${tools.rust ? "1.99.0 (abcdef123 2026-06-01)" : "1.94.1 (e408947bf 2026-03-25)   (too old: Laravel needs 1.99+)"}\ncargo    cargo 1.94.1 (29ea6fb6a 2026-03-24)\ncargo-kit missing (community framework CLI)\nrnx       missing (community framework CLI)\n${lar}`;
      }
      await sleep(900);
      if (a === "laravel" && b === "install") tools.laravel = true;
      if (a === "go" && b === "install") tools.goAir = true;
      if (a === "rust" && b === "install") tools.rust = true;
      if (b === "console" || b === "artisan" || b === "kit" || b === "rnx") { const cmd = args.slice(args.indexOf("--site") + 2).join(" "); return cmd.startsWith("route:list") ? "GET  /        home\nGET  /up      health\nPOST /login   auth.login" : cmd.startsWith("migrate") ? "Nothing to migrate." : "Available commands:\n  list\n  migrate\n  route:list\n  queue:work"; }
      return "ok";
    }
    case "project": case "group": {
      const k = a as "project" | "group", norm = (n: string) => n.trim().toLowerCase().replace(/[\s_]+/g, "-");
      if (b === "add") for (const n of args.slice(3)) { const x = s(n); if (!x) throw new DplError(`no local site named \`${n}\`. See \`paddock sites\`.`); x[k] = norm(c); }
      if (b === "remove") for (const n of args.slice(2)) { const x = s(n); if (x) x[k] = null; }
      if (b === "rename") for (const x of sites) if (x[k] === norm(c)) x[k] = norm(args[3]);
      if (b === "delete") for (const x of sites) if (x[k] === norm(c)) x[k] = null;
      return "ok";
    }
    case "links": {
      const x = s(c), key = ({ prod: "production", live: "production", stage: "staging", dev: "preview" } as Row)[args[3]] ?? args[3];
      const bad = (u: string) => !/^https?:\/\/[^\s@/]+(\/\S*)?$/i.test(u) || u.length > 2048;
      if (b === "open") return "ok";
      if (!x) throw new DplError(`no local site named \`${c}\`. See \`paddock sites\`.`);
      if (b === "set") { if (key !== "owner" && key !== "notes" && !LINK_KEYS.includes(key)) throw new DplError(`unknown link \`${key}\``); if (key !== "owner" && key !== "notes" && bad(args[4])) throw new DplError(`${key}: URL must start with http:// or https://`); x.links[key] = args[4]; }
      if (b === "add") { if (bad(args[4])) throw new DplError(`${args[3]}: URL must start with http:// or https://`); x.links.custom = [...(x.links.custom ?? []).filter((l: Row) => l.label !== args[3]), { label: args[3], url: args[4] }]; }
      if (b === "unset") { delete x.links[key]; x.links.custom = (x.links.custom ?? []).filter((l: Row) => l.label !== args[3]); if (!x.links.custom.length) delete x.links.custom; }
      return "ok";
    }
    case "tags": { const x = s(c); if (x && b === "add") x.tags = [...new Set([...x.tags, ...args.slice(3)])]; if (x && b === "rm") x.tags = x.tags.filter((t: string) => !args.slice(3).includes(t)); return "ok"; }
    case "proxy": proxies.push({ name: b, host: `${b}.test`, target: c, secure: args.includes("--secure"), command: null }); return "ok";
    case "unproxy": proxies = proxies.filter((p) => p.name !== b); return "ok";
    case "doctor": return "fixed   paddock service start postgres\n\nLeft for you to run:\n  sudo paddock setup";
    case "bug-report": return "Wrote ~/.paddock/reports/bug-report-1.txt\nRead it before you share it.";
    case "cleanup": return args.includes("--apply") ? "Freed 12.0 MB." : "delete    12288 KB  ~/.paddock/backups/auto/postgres-5432-shop-1.sql\nDry run: 12.0 MB can be freed. Run `paddock cleanup --apply` to do it.";
    case "xdebug": { const x = s(b === "mode" ? args[3] : c); if (x && (b === "on" || b === "off")) x.xdebug = b === "on" ? "debug" : "off"; if (x && b === "mode") x.xdebug = c; return "ok"; }
    case "profile": { const x = s(c); if (x && (b === "on" || b === "off")) x.profile = b === "on"; return "ok"; }
    case "preload": { const x = s(c); if (x && (b === "on" || b === "off")) x.preload = b === "on" ? "dpl-preload.php" : null; return "ok"; }
    case "dev": { const x = s(c); if (x) { x.dev_running = b !== "off"; x.dev_port = b === "off" ? null : 5173; } return "ok"; }
    case "worker": return workerRun(args);
    case "import": if (b === "sail") return args.includes("--apply") ? "Imported `shop` into postgres (port 5432)." : "Compose project `shop`\n  link as shop.test\n  postgres database `shop` from shop_sail-pgsql (read-only)"; return "ok";
    case "browser-logs": { if (b === "on") browserLogs.add(c!); else browserLogs.delete(c!); return "ok"; }
    case "worktree": { const x = s(args[3]); if (x && b === "auto") x.worktree_auto = c === "on"; return "ok"; }
    case "pause": case "unpause": { const x = s(b); if (x) x.paused = a === "pause"; return "ok"; }
    case "share": return shareRun(args);
    case "deploy": return deployRun(args);
    case "logs": return Array.from({ length: Number(args[args.indexOf("-n") + 1]) || 50 }, (_, i) => logLine(i)).join("\n");
    case "mcp": { const cl = mcpClients.find((x) => x.client === args[args.indexOf("--client") + 1]); if (cl) cl.installed = b === "install"; else mcpClients.forEach((x) => (x.installed = b === "install")); return "ok"; }
    case "sms": return smsRun(args) ?? "ok";
    case "box": return boxRun(args);
    case "mail": { const r = await mailRun(args, mails); if (r !== undefined) return r; } if (b === "clear") mails.length = 0; return "ok";
    case "db": {
      if (b === "list") return dbs.join("\n");
      if (b === "vector") return `Enabled pgvector in \`${c}\`.`;
      if (b === "create") dbs.push(c); if (b === "drop") dbs.splice(dbs.indexOf(c), 1);
      return b === "backup" ? "Wrote ~/.dpl/backups/" + c + ".sql" : "ok";
    }
    case "services": return `Created ${args[3]}`;
    case "service": return serviceRun(args, services, versions);
    case "php": { if (b === "ini") return phpIni(args); if (b === "ext") { await sleep(args[2] === "install" && !args.includes("--dry-run") ? 700 : 150); return phpExtRun(args, sites); } if (b === "install") { const x = phpVersions.find((p) => p.version === c); if (x) x.installed = true; } if (b === "uninstall") { const x = phpVersions.find((p) => p.version === c); if (x) x.installed = false; } if (b === "repair" || b === "fix") phpVersions.forEach((p) => (p.broken = false)); return "ok"; }
    case "node": return "ok";
    case "import": await sleep(700); if (args.includes("--apply")) { importedHerd = true; ["invoices", "portfolio"].forEach((n) => { if (!site(n)) sites.push(mk(n, { path: `/Users/tom/Code/${n}`, framework: "Laravel 12" })); }); } return "Imported 2 sites, 1 parked folder";
    case "valet": return "Imported 2 sites";
    case "setup": case "trust": setupDone = true; daemonUp = true; return "ok";
    default: return (await opsRun(args)) ?? "ok";
  }
}
