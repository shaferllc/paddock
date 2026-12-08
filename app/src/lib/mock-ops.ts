/* Dev-only fixtures for the newer CLI features (Reverb, queues, scheduler, device, requests, health,
 * history, env profiles, snapshots, templates, wire, update, workflow). Loaded by mock.ts.
 * `?daemon=old` makes the daemon-backed ones answer like an older daemon (restart hint).
 * Text-only verbs (the ones that print "ok" lines even with --json) throw when called through json(),
 * exactly like the real app would, so a wrong call shows up in review. */
import { DplError, type Row } from "./api";
import { wpApply } from "./mock-wp";

const params = new URLSearchParams(location.search);
const oldDaemon = params.get("daemon") === "old";
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const now = () => Math.floor(Date.now() / 1000);
const STALE = () => new DplError("Restart Paddock to enable this. The background service is older than the app.", false, "unknown operation (client is newer than daemon?)", true);
const fail = (m: string) => new DplError(m);

/** Ops that need a daemon new enough to know them. */
const NEW_OPS = new Set(["reverb", "queue", "schedule", "device", "requests"]);
export const OPS_NEED_DAEMON = ["reverb", "queue", "schedule", "device", "requests", "workflow"];
/** Verbs whose real output is a text line even with --json. */
const TEXT_ONLY = new Set(["queue:on", "queue:off", "queue:restart", "queue:retry", "queue:flush", "queue:logs", "schedule:on", "schedule:off", "schedule:run-now", "template:delete", "template:save", "snapshot:auto", "snapshot:schedule", "snapshot:create", "snapshot:restore", "snapshot:delete", "snapshot:prune", "reverb:logs", "export:", "workflow:env"]);

type Ctx = { sites: Row[] };
let ctx: Ctx = { sites: [] };
const site = (n?: string) => ctx.sites.find((s) => s.name === n);

/* ---- per-site state ---------------------------------------------------------------- */
const REVERB_OK = new Set(["beacon", "harbor", "stoop"]);
const failedJobs: Record<string, Row[]> = {
  beacon: [
    { id: "9f1c2a40-aa11-4c1e-9d01-1b7f1c4a0001", connection: "redis", queue: "default", class: "App\\Jobs\\SendInvoiceEmail", failed_at: "2026-12-02 08:41:12" },
    { id: "9f1c2a40-aa11-4c1e-9d01-1b7f1c4a0002", connection: "redis", queue: "default", class: "App\\Jobs\\SyncStripeCustomer", failed_at: "2026-12-02 08:44:50" },
    { id: "9f1c2a40-aa11-4c1e-9d01-1b7f1c4a0003", connection: "redis", queue: "mail", class: "App\\Jobs\\ResizeAvatar", failed_at: "2026-12-01 22:03:07" },
  ],
};
const sched = (enabled: boolean, o: Row = {}): Row => ({ site: "", enabled, running: false, timeout_secs: 300, runs: enabled ? 412 : 0, skipped: enabled ? 2 : 0, last: enabled ? { at: now() - 38, exit: 0, duration_ms: 1840, status: "ok", tail: ["Running scheduled command: App\\Console\\PruneExpiredTokens", "Running scheduled command: Illuminate\\Foundation\\Console\\QueuePruneBatchesCommand"] } : null, next_run: enabled ? now() + 22 : null, detail: null, ...o });
const scheduleTasks = [
  { expression: "* * * * *", command: "php artisan queue:prune-batches", next_due: "in 22 seconds" },
  { expression: "0 * * * *", command: "php artisan tokens:prune", next_due: "in 41 minutes" },
  { expression: "0 3 * * *", command: "php artisan backup:run --only-db", next_due: "in 18 hours" },
];

/** Give every Laravel site its worker/scheduler/reverb objects, the way `paddock sites --json` reports them. */
export function seedSites(sites: Row[]) {
  ctx = { sites };
  for (const s of sites) {
    s.reverb = { enabled: false, running: false, port: null };
    s.queue = null; s.schedule = null; s.env_profile = null; s.env_profile_modified = false;
    if (/^WordPress/.test(s.framework ?? "")) { s.schedule = sched(false, { site: s.name }); continue; }
    if (!s.php || !/^Laravel \d/.test(s.framework ?? "")) continue;
    s.queue = { site: s.name, enabled: false, kind: "queue", mode: "always", running: false, pid: null, idle: false, gave_up: false, failures: 0, restarts: 0, watch: true, started: null, command: "php artisan queue:work --tries=3", detail: null, managed_by: null, log: `/Users/tom/.paddock/logs/${s.name}-queue.log` };
    s.schedule = sched(false, { site: s.name });
  }
  const set = (n: string, f: (s: Row) => void) => { const s = site(n); if (s) f(s); };
  set("beacon", (s) => {
    s.reverb = { enabled: true, running: true, port: 51234 };
    s.queue = { ...s.queue, enabled: true, kind: "horizon", running: true, pid: 48211, started: now() - 5400, command: "php artisan horizon", restarts: 1 };
    s.schedule = sched(true, { site: "beacon" });
    s.env_profile = "debug";
  });
  set("bedrock-net", (s) => { s.schedule = sched(true, { site: s.name }); });
  set("harbor", (s) => { s.queue = { ...s.queue, enabled: true, running: false, idle: true, mode: "lazy" }; s.env_profile = "fast"; s.env_profile_modified = true; });
  set("stoop", (s) => { s.queue = { ...s.queue, enabled: true, kind: "laravel dev", running: true, managed_by: "composer run dev" }; });
  set("bilge", (s) => { s.queue = { ...s.queue, enabled: true, running: false, gave_up: true, failures: 5, detail: "exited (exit status: 1) 5 times, giving up. See the log." }; });
}

/* ---- health ------------------------------------------------------------------------ */
const finding = (id: string, severity: string, message: string, fix?: Row): Row => ({ id, severity, message, ...(fix ? { fix } : {}) });
const findings: Record<string, Row[]> = {
  harbor: [
    finding("php.version", "warning", "composer.json needs PHP ^8.3 and harbor runs 8.4's older ABI build", { argv: ["paddock", "use", "8.3", "harbor"], auto: true }),
    finding("php.ext.redis", "error", "ext-redis is required by composer.json but isn't loaded in PHP 8.4", { argv: ["paddock", "php", "ext", "install", "redis", "8.4"], auto: true }),
  ],
  lookout: [finding("env.missing", "warning", ".env is missing. Copy .env.example to get started", { argv: ["cp", ".env.example", ".env"], auto: false })],
  brig: [finding("vendor.missing", "warning", "vendor/ isn't installed", { argv: ["composer", "install"], auto: false }), finding("node.version", "info", "package.json asks for Node 22; this site uses 20")],
  bilge: [finding("service.db", "warning", "DB_CONNECTION=pgsql but no PostgreSQL service is running", { argv: ["paddock", "service", "start", "postgres-17"], auto: true })],
};
const summary = (fs: Row[]) => ({ ok: !fs.some((f) => f.severity !== "info"), warnings: fs.filter((f) => f.severity === "warning").length, errors: fs.filter((f) => f.severity === "error").length });
export function decorateSites(rows: Row[]): Row[] {
  return rows.map((s) => ({ ...s, health: summary(findings[s.name] ?? []) }));
}

/* ---- env profiles ------------------------------------------------------------------ */
const profiles: Row[] = [
  { name: "fast", builtin: true, xdebug: "off", profile: false, preload: true },
  { name: "debug", builtin: true, xdebug: "debug", profile: false, preload: false },
  { name: "profile", builtin: true, xdebug: "off", profile: true, preload: false },
  { name: "ci-parity", builtin: false, xdebug: "off", profile: false, preload: false, php: "8.3" },
];
const envSteps = (p: Row, name: string): Row[] => {
  const out: Row[] = [];
  if (p.php) out.push({ verb: "use_php", version: p.php, argv: ["paddock", "use", p.php, name] });
  if (p.xdebug != null) out.push({ verb: "xdebug", mode: p.xdebug, argv: ["paddock", "xdebug", "mode", p.xdebug, name] });
  if (p.profile != null) out.push({ verb: "profile", on: p.profile, argv: ["paddock", "profile", p.profile ? "on" : "off", name] });
  if (p.preload != null) out.push({ verb: "preload", script: p.preload ? "paddock-preload.php" : null, argv: ["paddock", "preload", p.preload ? "on" : "off", name] });
  return out;
};

/* ---- requests, device -------------------------------------------------------------- */
const REDACTED = "[REDACTED]";
const reqs: Record<string, { on: boolean; persist: boolean; items: Row[] }> = {};
const mkReq = (id: number, method: string, target: string, status: number, ms: number, body = "", replay = false): Row => ({
  id, at_ms: Date.now() - (30 - id) * 4000, method, host: "beacon.test", target, https: true, status, duration_ms: ms, replay, redacted: true,
  request_headers: [["Host", "beacon.test"], ["Accept", "application/json"], ["Authorization", REDACTED], ["Cookie", REDACTED], ["Content-Type", body ? "application/json" : "text/html"], ["User-Agent", "Mozilla/5.0"]],
  request_body: body, body_bytes: body.length, body_complete: true,
  response_headers: [["Content-Type", "application/json"], ["Set-Cookie", REDACTED], ["X-Request-Id", `req-${id}`]],
});
const seedReqs = () => [
  mkReq(5, "POST", "/api/orders", 201, 142, '{"sku":"BX-204","qty":2,"token":"[REDACTED]"}'),
  mkReq(4, "GET", "/api/orders/18", 200, 38),
  mkReq(3, "POST", "/login?password=%5BREDACTED%5D", 302, 211, "email=ada%40example.com&password=%5BREDACTED%5D"),
  mkReq(2, "GET", "/dashboard", 500, 903),
  mkReq(1, "GET", "/", 200, 24),
];
const device: { on: boolean; site: string | null; until: number } = { on: false, site: null, until: 0 };
const WARNING = "Anyone on this Wi-Fi/LAN can fetch the Paddock CA certificate (and browse any site you opt in below) while this is on. It turns itself off after 15 minutes. Don't use it on a network you don't trust.";
const deviceDoc = (): Row => device.on
  ? { enabled: true, lan_ip: "192.168.1.42", port: 8777, url: "http://192.168.1.42:8777/", expires_in_secs: Math.max(0, device.until - now()), sites: device.site ? [{ site: device.site, url: `http://192.168.1.42:8801/__paddock/3f9a1c7e5b2d4a60c1d2e3f4a5b6c7d8` }] : [], lan_proxy_notice: "LAN access is cleartext http.", warning: WARNING, recent_access: ["09:12:44 192.168.1.77 GET /ca.pem", "09:12:51 192.168.1.77 GET /"], tlds: ["test"] }
  : { enabled: false, lan_ip: "192.168.1.42", port: 8777, sites: [], warning: WARNING, recent_access: [], hint: "run `paddock device on [site]` to start the helper", tlds: ["test"] };
const QR = ["█▀▀▀▀▀█ ▄▀▄ █▀▀▀▀▀█", "█ ███ █ ▀█▄ █ ███ █", "█ ▀▀▀ █ ▄▀█ █ ▀▀▀ █", "▀▀▀▀▀▀▀ █ █ ▀▀▀▀▀▀▀", "▀▄█▀▄▀▀▄▀▄▄▀▄▀▀█▄▀", "▀▀▀▀▀▀▀ ▀▄▀ ▄▀█▀ ▀"];

/* ---- backups ----------------------------------------------------------------------- */
const mkSnap = (site: string, ago: number, label: string | null, size: number, env = true): Row => {
  const t = now() - ago;
  const d = new Date(t * 1000);
  const id = `${d.toISOString().replace(/[-:]/g, "").slice(0, 15)}Z${label ? "-" + label : ""}`;
  return { id, site, label, created: d.toISOString().replace(/\.\d+Z/, "Z"), created_unix: t, size, compression: "gzip", notes: [], branch: "master", head: "0000000000000000000000000000000000000000",
    entries: [{ kind: "database", file: "db.sql.gz", size: size - 2048, raw_size: (size - 2048) * 6, sha256: "ab12", engine: "postgres", db: site }, ...(env ? [{ kind: "env", file: "dotenv.gz", size: 2048, raw_size: 2048, sha256: "cd34", engine: null, db: null }] : [])] };
};
let snaps: Row[] = [
  mkSnap("beacon", 3600, "before-migrate", 8_400_000), mkSnap("beacon", 86400 * 2, null, 7_900_000), mkSnap("beacon", 86400 * 9, "pre-restore", 7_100_000),
  mkSnap("harbor", 7200, null, 2_300_000), mkSnap("bilge", 86400 * 4, "pre-drop-bilge_ci_check", 1_100_000, false),
];
let templates: Row[] = [
  { name: "client-starter", source_site: "harbor", framework: "Laravel 12", files: 214, bytes: 3_400_000, created: "2026-11-20T10:00:00Z", skipped_symlinks: 0, env_excluded: true },
  { name: "oss-package", source_site: "bilge", framework: "Laravel 12 + Inertia", files: 388, bytes: 6_200_000, created: "2026-10-02T15:30:00Z", skipped_symlinks: 1, env_excluded: false },
];
let snapAuto = false, snapSchedule = "off";

/* ---- wire -------------------------------------------------------------------------- */
function wirePlan(name: string, target: string, apply: boolean): Row {
  const s = site(name);
  if (!s) throw fail(`no local site named ${name}. See \`paddock sites\`.`);
  const wp = /WordPress/.test(s.framework ?? "");
  if (apply && wp && wpApply(name, target)) s.schedule = sched(true, { site: name }); // wire --apply turns the scheduler on too
  const all: Row[] = [
    { target: "mail", key: "MAIL_MAILER", status: "unchanged", secret: false, old: "smtp", new: "smtp" },
    { target: "mail", key: "MAIL_HOST", status: "update", secret: false, old: "mailpit", new: "127.0.0.1" },
    { target: "mail", key: "MAIL_PORT", status: "update", secret: false, old: "2525", new: "1025" },
    { target: "redis", key: "REDIS_HOST", status: "add", secret: false, old: null, new: "127.0.0.1" },
    { target: "redis", key: "REDIS_PORT", status: "add", secret: false, old: null, new: "6379" },
    { target: "redis", key: "REDIS_PASSWORD", status: "update", secret: true, old: "****", new: "null" },
    { target: "database", key: "DB_CONNECTION", status: "unchanged", secret: false, old: "pgsql", new: "pgsql" },
    { target: "database", key: "DB_PORT", status: "update", secret: false, old: "5433", new: "5432" },
    { target: "database", key: "DB_PASSWORD", status: "add", secret: true, old: null, new: "****" },
    { target: "database", key: "DATABASE_URL", status: "add", secret: true, old: null, new: "postgres://postgres:****@127.0.0.1:5432/" + name },
    { target: "s3", key: "AWS_SECRET_ACCESS_KEY", status: "add", secret: true, old: null, new: "****" },
  ];
  const t = target === "all" ? ["mail", "redis", "database", "s3"] : [target];
  const changes = all.filter((c) => t.includes(c.target));
  const pending = changes.filter((c) => c.status !== "unchanged").length;
  return { site: name, framework: wp ? "wordpress" : "laravel", env_file: `${s.path}/.env`, env_exists: true, dry_run: !apply, applied: apply && pending > 0, backup: apply && pending > 0 ? `${s.path}/.env.paddock.bak` : null, changes,
    notes: target === "all" ? ["cache and queue changes are suggestions, made only when asked for (`paddock wire <site> cache`)."] : [],
    wp_constants: wp ? [{ name: "DB_HOST", value: "127.0.0.1:3306" }, { name: "DB_PASSWORD", value: "****" }] : [] };
}

/* ---- history ----------------------------------------------------------------------- */
const hist = (ago: number, kind: string, msg: string, site?: string, ms?: number): Row => ({ ts: now() - ago, kind, msg, ...(site ? { site } : {}), ...(ms ? { ms } : {}) });
const events: Row[] = [
  hist(240, "service.up", "postgres-17 is back", undefined),
  hist(900, "fpm.respawned", "php-fpm 8.4 restarted after 3 slow requests", "harbor"),
  hist(3600, "reconcile.slow", "reconcile took 2.4s", undefined, 2400),
  hist(7200, "daemon.start", "paddockd 0.5.3 started"),
  hist(7260, "daemon.crash_restart", "previous run ended without a clean stop"),
  hist(20000, "backend.restart", "node dev server for fathom restarted", "fathom"),
  hist(61000, "service.down", "redis stopped answering", undefined),
  hist(80000, "daemon.start", "paddockd 0.5.3 started"),
];

/* ---- update & changelog ------------------------------------------------------------ */
let channel = "stable";
const changelog = [
  { version: "Unreleased", date: null, sections: [{ name: "Added", items: ["`paddock reverb`: Laravel Reverb per site, with .env settings and routing handled for you.", "`paddock queue` and `paddock schedule`: queue workers, Horizon and the scheduler, supervised by Paddock.", "`paddock device` and `paddock requests`: test on a phone and capture requests (secrets redacted)."] }, { name: "Fixed", items: ["The app refreshes daemon health on focus."] }] },
  { version: "0.5.3", date: "2026-11-18", sections: [{ name: "Added", items: ["Herd-style simple UI: 8-item sidebar, Runtimes hub, Get started onboarding and Shortcuts."] }, { name: "Changed", items: ["Renamed from dply local to Paddock."] }] },
  { version: "0.5.2", date: "2026-10-30", sections: [{ name: "Fixed", items: ["Windows: the php-cgi pool's semaphore is closed on kill."] }] },
];

/* ---- workflow ---------------------------------------------------------------------- */
const workflowStatus = (name: string): Row => {
  const s = site(name);
  const installed = name === "beacon";
  return { site: name, path: s?.path, url: s?.url, workflow: { installed, package: installed ? "laravel-workflow/laravel-workflow" : null, version: installed ? "1.0.28" : null, config_published: installed, waterline_installed: installed, waterline_version: "1.0.4", waterline_published: true, horizon: true, queue_connection: "sync", dw_connection: null, dw_queue: null, migrations_available: true, has_env: true },
    waterline_url: installed ? `${s?.url}/waterline` : null, waterline_install_steps: ["composer require laravel-workflow/waterline", "php artisan waterline:install"],
    worker: { running: false, pids: [], plan: { argv: ["php", "artisan", "queue:work", "redis", "--queue=default", "--timeout=300"], env: [], connection: "redis", queue: "default", timeout_secs: 300, min_retry_after: 330, notes: ["retry_after for the `redis` connection in config/queue.php must exceed 300s (the README uses 330)."], supervisor: "queue:work" } },
    report: { title: `paddock workflow status — ${name}`, ok: true, summary: { pass: 0, warn: 0, fail: 0, info: 0 }, categories: [], checks: [] },
    redis_running: true, pending_migrations: 2, env_plan: { changes: [{ key: "QUEUE_CONNECTION", old: "sync", new: "redis" }], diff: "- QUEUE_CONNECTION=sync\n+ QUEUE_CONNECTION=redis", notes: [] } };
};

/* ================================================================================= */
const key = (a: string, b?: string) => `${a}:${b ?? ""}`;
const arg = (args: string[], flag: string) => (args.includes(flag) ? args[args.indexOf(flag) + 1] : undefined);
const sitePos = (args: string[], from: number) => args.slice(from).find((x) => !x.startsWith("-"));
const lar = (n?: string) => { const s = site(n); if (!s) throw fail(`no local site named ${n}. See \`paddock sites\`.`); return s; };

export async function opsJson(args: string[]): Promise<any | undefined> {
  const [a, b] = args;
  if (oldDaemon && NEW_OPS.has(a)) throw STALE();
  if (TEXT_ONLY.has(key(a, b)) || (a === "export")) throw fail(`Couldn't parse JSON from \`paddock ${args.join(" ")} --json\`: expected value at line 1 column 1`);
  switch (a) {
    case "reverb": return { sites: ctx.sites.filter((s) => /^Laravel \d/.test(s.framework ?? "") && s.php).map(reverbInfo) };
    case "queue": {
      if (b === "failed") return failedJobs[sitePos(args, 2)!] ?? [];
      return { queues: ctx.sites.filter((s) => s.queue).map((s) => s.queue) };
    }
    case "schedule": { const s = lar(sitePos(args, 2)); if (!s.schedule) throw fail(`\`${s.name}\` has no scheduler support.`); return { schedule: s.schedule, tasks: s.schedule.enabled ? scheduleTasks : [], list_error: null }; }
    case "device": {
      const doc = deviceDoc();
      return doc;
    }
    case "requests": return requests(args);
    case "health": return health(args);
    case "env": {
      if (b === "use") {
        const p = profiles.find((x) => x.name === args[2]); const name = sitePos(args, 3)!;
        if (!p) throw fail(`no environment profile named ${args[2]}. Available: ${profiles.map((x) => x.name).join(", ")}`);
        return { site: name, profile: p.name, dry_run: true, steps: envSteps(p, name), warnings: p.preload ? ["Preload uses the project's existing preload script (paddock-preload.php)."] : [] };
      }
      const cur = ctx.sites.filter((s) => s.env_profile).map((s) => ({ site: s.name, profile: s.env_profile, matches: !s.env_profile_modified }));
      return { profiles, sites: cur };
    }
    // `created_unix` is only our sort key: the real manifest JSON has `created` (ISO 8601) and no unix time.
    case "snapshot": return { snapshots: snaps.filter((s) => !sitePos(args, 2) || s.site === sitePos(args, 2)).sort((x, y) => y.created_unix - x.created_unix).map(({ created_unix, ...m }) => m) };
    case "template": return { templates };
    case "history": {
      const since = arg(args, "--since") ?? "24h"; const secs = /(\d+)([mhd])/.exec(since); const win = secs ? Number(secs[1]) * { m: 60, h: 3600, d: 86400 }[secs[2] as "m"] : 86400;
      const st = arg(args, "--site");
      return { uptime: { window_secs: 604800, up_secs: 603000, percent: 99.7, restarts: 2, crashes: 1, summary: "up 99.7% last 7d, 2 restarts, 1 crash" }, events: events.filter((e) => e.ts >= now() - win && (!st || e.site === st)).sort((x, y) => x.ts - y.ts) };
    }
    case "update": {
      if (b === "channel") return { channel };
      await sleep(600);
      if (params.get("update") === "offline") return { status: "unavailable", error: "dns error: failed to lookup address information", current: "0.5.3", channel };
      return { status: "update_available", current: "0.5.3", channel, latest: "v0.6.0", url: "https://github.com/shaferllc/paddock/releases/tag/v0.6.0", published_at: "2026-12-01T12:00:00Z", notes: "## What's new\n\n- Reverb, queues and the scheduler\n- Request capture and replay\n- Snapshots before you break things\n", install: [{ platform: "macos", command: "brew upgrade paddock", planned: false }] };
    }
    case "changelog": return changelog;
    case "wire": return wirePlan(args[1], args[2] && !args[2].startsWith("-") ? args[2] : "all", args.includes("--apply"));
    case "workflow": return workflowStatus(sitePos(args, 2) ?? "beacon");
    case "import-setup": {
      const apply = args.includes("--apply");
      // Real `actions` are tagged objects (`do` + fields), not labelled rows; `results` (apply only) carry the text labels.
      const actions: Row[] = [{ do: "add_tld", name: "localhost" }, { do: "set_default_php", version: "8.4" }, { do: "park", path: "/Users/tom/Sites" }, { do: "link", name: "invoices", path: "/Users/tom/Code/invoices" }, { do: "set_tags", site: "invoices", tags: ["client"] }, { do: "create_service", name: "postgres-17", engine: "postgres", version: "17", port: 5432 }];
      const labels = ["add TLD .localhost", "default PHP 8.4", "park /Users/tom/Sites", "link invoices -> /Users/tom/Code/invoices", "tag invoices: client", "service postgres-17 (postgres 17, :5432)"];
      return { applied: apply, actions, results: apply ? labels.map((l, i) => ({ action: l, ok: i !== 3, detail: i !== 3 ? "ok" : "folder /Users/tom/Code/invoices doesn't exist" })) : [], missing: ["install composer (exporter had 2.8.4)"], notes: ["Settings from the export were applied to sites that already exist."] };
    }
  }
  return undefined;
}

function reverbInfo(s: Row): Row {
  const ok = REVERB_OK.has(s.name);
  return { site: s.name, enabled: s.reverb.enabled, running: s.reverb.running, port: s.reverb.port, supported: ok,
    detail: ok ? (s.reverb.enabled && !s.reverb.running ? "starts on the first connection" : null) : "laravel/reverb isn't installed in this project. Run `php artisan install:broadcasting`.",
    config_published: ok, credentials: s.name !== "stoop" || !s.reverb.enabled, url: `ws${s.secure ? "s" : ""}://${s.host}/app`, log: `/Users/tom/.paddock/logs/${s.name}-reverb.log` };
}

function requests(args: string[]): Row {
  const [, b] = args; const name = sitePos(args, 2);
  const st = (n: string) => (reqs[n] ??= { on: false, persist: false, items: [] });
  if (b === "status") return { body_cap_bytes: 65536, ring_cap: 100, sites:Object.entries(reqs).filter(([, v]) => v.on).map(([n, v]) => ({ site: n, captured: v.items.length, persist: v.persist })) };
  const s = lar(name); const r = st(s.name);
  if (b === "list") return { site: s.name, capture: r.on, requests: r.items.slice(0, Number(arg(args, "-n") ?? 20)) }; // the real list carries the full records (headers and bodies too)
  if (b === "show") { const it = r.items.find((x) => x.id === Number(args[3])) ?? r.items[0]; if (!it) throw fail(`no captured request #${args[3]} for \`${s.name}\` (it may have been evicted)`); return { site: s.name, request: it }; }
  if (b === "replay") {
    const it = r.items.find((x) => x.id === Number(args[3])); if (!it) throw fail(`no captured request #${args[3]} for \`${s.name}\``);
    const next = Math.max(...r.items.map((x) => x.id)) + 1; const status = it.status === 500 ? 200 : it.status; const ms = Math.round(it.duration_ms * 0.6);
    r.items.unshift({ ...mkReq(next, it.method, it.target, status, ms, it.request_body, true) });
    return { site: s.name, original: it, diff:{ original_status: it.status, replay_status: status, status_changed: status !== it.status, original_ms: it.duration_ms, replay_ms: ms, delta_ms: ms - it.duration_ms }, replay: { status, duration_ms: ms, headers: [["Content-Type", "application/json"], ["X-Paddock-Replay", "1"]], body_bytes: 64, body_truncated: false, body_preview: '{"ok":true,"order":{"id":18,"status":"paid"}}' } };
  }
  throw fail(`unknown requests action \`${b}\``);
}

function health(args: string[]): Row {
  const only = args[1] && !args[1].startsWith("-") ? args[1] : undefined;
  const fix = args.includes("--fix");
  const applied: Row[] = [];
  const names = ctx.sites.map((s) => s.name).filter((n) => !only || n === only);
  if (only && !site(only)) throw fail(`no local site named ${only}. See \`paddock sites\`.`);
  if (fix) for (const n of names) {
    for (const f of findings[n] ?? []) if (f.fix?.auto) applied.push({ site: n, id: f.id, argv: f.fix.argv, ok: true, output: "" });
    findings[n] = (findings[n] ?? []).filter((f) => !f.fix?.auto);
  }
  const sites = names.map((n) => ({ name: n, path: site(n)!.path, summary: summary(findings[n] ?? []), findings: findings[n] ?? [] }));
  return { sites, ...(fix ? { applied } : {}) };
}

export async function opsRun(args: string[]): Promise<string | undefined> {
  const [a, b] = args;
  if (oldDaemon && NEW_OPS.has(a)) throw STALE();
  const name = () => sitePos(args, 2);
  switch (a) {
    case "reverb": {
      if (b === "logs") return "[2026-12-02 09:10:11] Starting server on 0.0.0.0:51234\n[2026-12-02 09:10:42] Connection established: 5bd2.1\n[2026-12-02 09:11:03] Message received on private-orders.18";
      const s = lar(name());
      if (!REVERB_OK.has(s.name)) throw fail(`\`${s.name}\` has no Reverb support or isn't linked (laravel/reverb isn't installed there).`);
      await sleep(400);
      if (b === "on") { s.reverb = { enabled: true, running: false, port: 51300 + Math.floor(Math.random() * 90) }; return `Reverb is on for ${s.name} (starts on the first connection).`; }
      if (b === "off") { s.reverb = { enabled: false, running: false, port: null }; return `Reverb is off for ${s.name}.`; }
      if (b === "restart") { s.reverb.running = true; return `Reverb restarted for ${s.name}.`; }
      return "";
    }
    case "queue": {
      const s = lar(name()); const q = s.queue;
      if (!q) throw fail(`\`${s.name}\` has no queue worker support (no artisan, or not a site).`);
      await sleep(350);
      if (b === "on") { q.enabled = true; q.running = true; q.gave_up = false; q.detail = null; q.pid = 50000 + Math.floor(Math.random() * 999); q.started = now(); return `Queue worker on for ${s.name}.`; }
      if (b === "off") { q.enabled = false; q.running = false; return `Queue worker off for ${s.name}.`; }
      if (b === "restart") { q.enabled = true; q.running = true; q.gave_up = false; q.failures = 0; q.detail = null; q.started = now(); return `Queue worker restarted for ${s.name}.`; }
      if (b === "retry") { const n = (failedJobs[s.name] ?? []).length; failedJobs[s.name] = args.includes("--id") ? (failedJobs[s.name] ?? []).filter((j) => j.id !== arg(args, "--id")) : []; return `Pushed ${args.includes("--id") ? 1 : n} failed job(s) back onto the queue.`; }
      if (b === "flush") { failedJobs[s.name] = []; return "All failed jobs deleted successfully."; }
      if (b === "logs") return "[2026-12-02 09:01:12] Processing: App\\Jobs\\SendInvoiceEmail\n[2026-12-02 09:01:13] Processed: App\\Jobs\\SendInvoiceEmail\n[2026-12-02 09:03:40] Failed: App\\Jobs\\SyncStripeCustomer";
      return "";
    }
    case "schedule": {
      const s = lar(name()); const sc = s.schedule;
      if (!sc) throw fail(`\`${s.name}\` has no scheduler support.`);
      if (b === "on") { Object.assign(s, { schedule: sched(true, { site: s.name }) }); return `Scheduler on for ${s.name}.`; }
      if (b === "off") { sc.enabled = false; return `Scheduler off for ${s.name}.`; }
      if (b === "run-now") { await sleep(1800); sc.last = { at: now(), exit: 0, duration_ms: 1210, status: "ok", tail: ["Running scheduled command: php artisan tokens:prune", "Pruned 4 expired tokens."] }; sc.runs += 1; return `${s.name}: ok`; }
      return "";
    }
    case "device": {
      if (b === "off") { device.on = false; device.site = null; return "Device helper is off."; }
      if (b === "on") {
        const s = args[2] && !args[2].startsWith("-") ? lar(args[2]) : null;
        if (s?.secure && !args.includes("--allow-insecure")) throw fail(`\`${s.name}\` is HTTPS-only, but the LAN URL is plain http on your network. Re-run with --allow-insecure to expose it anyway.`);
        device.on = true; device.site = s?.name ?? null; device.until = now() + 900;
        return `Device helper: ON  (900 s until auto-off)\nLAN address:   192.168.1.42\nOpen on phone: http://192.168.1.42:8777/\n\n${QR.join("\n")}\n\nWARNING: ${WARNING}`;
      }
      return deviceDoc().enabled ? `Device helper: ON\n\n${QR.join("\n")}\n` : "Device helper: OFF (default)";
    }
    case "requests": {
      const s = lar(name()); const r = (reqs[s.name] ??= { on: false, persist: false, items: [] });
      if (b === "on") { r.on = true; r.persist = args.includes("--persist"); if (!r.items.length && s.name === "beacon") r.items = seedReqs(); return `Capturing requests for ${s.name}.`; }
      if (b === "off") { r.on = false; r.items = []; return `Capture off for ${s.name}; buffer discarded.`; }
      if (b === "clear") { r.items = []; return "Cleared."; }
      return "";
    }
    case "health": { health(args); return "ok"; }
    case "env": {
      if (b === "use") {
        const s = lar(sitePos(args, 3)); const p = profiles.find((x) => x.name === args[2]);
        if (!p) throw fail(`no environment profile named ${args[2]}.`);
        await sleep(500); s.env_profile = p.name; s.env_profile_modified = false;
        if (p.xdebug != null) s.xdebug = p.xdebug; if (p.profile != null) s.profile = p.profile; if (p.php) s.php = p.php;
        return `$ ${envSteps(p, s.name).map((x) => x.argv.join(" ")).join("\n$ ")}`;
      }
      return "";
    }
    case "snapshot": {
      await sleep(500);
      if (b === "create") { const s = lar(name()); const label = arg(args, "--label") ?? null; const m = mkSnap(s.name, 0, label, 4_200_000); snaps.push(m); return `Snapshot ${m.id} of \`${s.name}\` (4.0 MB, ${m.entries.length} item(s)).`; }
      if (b === "restore") {
        const id = args[3] ?? "latest"; const m = id === "latest" ? snaps.filter((x) => x.site === args[2]).sort((x, y) => y.created_unix - x.created_unix)[0] : snaps.find((x) => x.id === id);
        if (!m) throw fail(`no snapshot ${id} for ${args[2]}`);
        const pre = mkSnap(args[2], 0, "pre-restore", m.size); snaps.push(pre);
        return `Restored snapshot ${m.id} of \`${args[2]}\`.\n  previous state saved as ${pre.id}`;
      }
      if (b === "delete") { snaps = snaps.filter((x) => !(x.site === args[2] && x.id === args[3])); return `Deleted ${args[3]}.`; }
      if (b === "prune") { const keep = Number(arg(args, "--keep") ?? 5); const by: Record<string, Row[]> = {}; snaps.forEach((x) => (by[x.site] ??= []).push(x)); const gone: string[] = []; for (const l of Object.values(by)) l.sort((x, y) => y.created_unix - x.created_unix).slice(keep).forEach((x) => gone.push(x.id)); snaps = snaps.filter((x) => !gone.includes(x.id)); return `Pruned ${gone.length} snapshot(s).`; }
      if (b === "auto") { snapAuto = args[2] === "on"; return `Auto-snapshot ${args[2]} ${args[3] ? `for \`${args[3]}\`` : "for all sites"}. Hook points: \`paddock worktree remove --drop-db\` snapshots the worktree database before dropping it.`; }
      if (b === "schedule") { snapSchedule = args[2]; return `Scheduled snapshots: ${args[2]} (keep 5, cap 500 MB per site, skip dumps over 200 MB). The daemon runs the job.`; }
      return "";
    }
    case "template": {
      await sleep(400);
      if (b === "save") { const s = lar(args[2]); templates.push({ name: args[3], source_site: s.name, framework: s.framework, files: 240, bytes: 3_900_000, created: new Date().toISOString(), skipped_symlinks: 0, env_excluded: true }); return `Saved template \`${args[3]}\` from \`${s.name}\`: 240 files, 3.7 MB.\n  .env was left out; keep a .env.example in the project for new copies.`; }
      if (b === "delete") { templates = templates.filter((t) => t.name !== args[2]); return `Deleted template \`${args[2]}\`.`; }
      return "";
    }
    case "export": { await sleep(400); return `Wrote ${arg(args, "--out") ?? "paddock-setup.toml"} (no secrets, no .env contents).`; }
    case "update": { if (b === "channel" && args[2]) { channel = args[2]; return `Update channel set to ${channel}.`; } return ""; }
    case "workflow": {
      if (b === "open") return "Opening http://beacon.test/waterline";
      if (b === "env") return "Applied 1 change(s) to .env.";
      return "";
    }
    case "wire": return "";
  }
  void snapAuto; void snapSchedule;
  return undefined;
}

/** What the snapshot settings screen shows. The CLI has no way to read these back, so they're only echoed. */
export const snapState = () => ({ auto: snapAuto, schedule: snapSchedule });


/* ---- Databases screen: `paddock service ...` per-instance verbs ------------------------------
 * mock.ts owns the `services` / `versions` arrays and hands them in, so the older Services screen
 * and the new Databases screen see the same instances. Old-daemon mode answers the new verbs
 * with the restart hint, like the real app does. */
const DB_NEW_VERBS = new Set(["autostart", "port", "clone", "import", "purge", "dump", "load", "backup", "restore", "upgrade", "rollback"]);
const CATALOG: Record<string, { v: string[]; source: string; port: number }> = {
  postgres: { v: ["18", "17", "16", "15", "14"], source: "homebrew", port: 5432 },
  mysql: { v: ["9.4", "8.4", "8.0"], source: "homebrew", port: 3306 },
  mariadb: { v: ["11.8", "11.4", "10.11", "10.6"], source: "homebrew", port: 3306 },
  mongodb: { v: ["8.0", "7.0", "6.0"], source: "homebrew", port: 27017 },
  valkey: { v: ["9", "8", "7"], source: "homebrew", port: 6379 },
  redis: { v: ["8", "7"], source: "homebrew", port: 6379 },
  clickhouse: { v: ["latest"], source: "homebrew", port: 8123 },
  cockroachdb: { v: ["latest"], source: "homebrew", port: 26257 },
  surrealdb: { v: ["latest"], source: "homebrew", port: 8000 },
  elasticsearch: { v: ["latest"], source: "homebrew", port: 9200 },
  rabbitmq: { v: ["latest"], source: "homebrew", port: 5672 },
  nats: { v: ["latest"], source: "homebrew", port: 4222 },
  keydb: { v: ["6"], source: "homebrew", port: 6379 },
  influxdb: { v: ["2"], source: "homebrew", port: 8086 },
  qdrant: { v: ["1.20.3"], source: "download", port: 6333 },
  ollama: { v: ["latest"], source: "homebrew", port: 11434 },
  kafka: { v: ["latest"], source: "homebrew", port: 9092 },
  temporal: { v: ["latest"], source: "homebrew", port: 7233 },
  centrifugo: { v: ["6.10.5"], source: "download", port: 8800 },
  keycloak: { v: ["26.8.2"], source: "download", port: 8180 },
  neo4j: { v: ["latest"], source: "homebrew", port: 7474 },
};
/** The engine's own web UI, as `paddock service connection` reports it. */
const UI: Record<string, (port: number) => string> = {
  clickhouse: (p) => `http://127.0.0.1:${p}/play`, cockroachdb: (p) => `http://127.0.0.1:${p + 1}`,
  rabbitmq: (p) => `http://127.0.0.1:${p + 10000}`, nats: (p) => `http://127.0.0.1:${p + 4000}`, influxdb: (p) => `http://127.0.0.1:${p}`,
  temporal: (p) => `http://127.0.0.1:${p + 1000}`, centrifugo: (p) => `http://127.0.0.1:${p}`, keycloak: (p) => `http://127.0.0.1:${p}`, neo4j: (p) => `http://127.0.0.1:${p}`,
};
/** What the Database viewer can do: "sql" and "clickhouse" browse read-only, "redis" has its own viewer, the rest is connect-only. */
const BROWSE: Record<string, string> = { postgres: "sql", mysql: "sql", mariadb: "sql", clickhouse: "clickhouse", valkey: "redis", redis: "redis", keydb: "redis" };
const CONN: Record<string, { kind: "pgsql" | "mysql" | "redis" | "mongo"; user: string }> = {
  postgres: { kind: "pgsql", user: "postgres" }, mysql: { kind: "mysql", user: "root" }, mariadb: { kind: "mysql", user: "root" },
  valkey: { kind: "redis", user: "" }, redis: { kind: "redis", user: "" }, mongodb: { kind: "mongo", user: "" },
};
/** Which database apps are "installed" on the pretend Mac: so the picker shows both states. */
const APPS = [
  { id: "tableplus", label: "TablePlus", installed: true, kinds: ["pgsql", "mysql", "redis", "mongo"] },
  { id: "sequel-ace", label: "Sequel Ace", installed: false, kinds: ["mysql"] },
  { id: "dbeaver", label: "DBeaver", installed: false, kinds: ["pgsql", "mysql"] },
  { id: "postico", label: "Postico", installed: true, kinds: ["pgsql"] },
];
const SIZES: Record<string, number> = { "postgres-17": 412_000_000, "mysql-8": 96_000_000, valkey: 1_200_000, "mongodb-8": 38_000_000 };
const mockModels = ["llama3.2:1b"];
const backupsOf: Record<string, Row[]> = {
  "postgres-17": [
    { id: "20261202-081500", label: null, created: "2026-12-02T08:15:00Z", created_unix: 1796199300, size: 38_400_000, databases: ["beacon", "harbor"] },
    { id: "20261130-224100-pre-restore", label: "pre-restore", created: "2026-11-30T22:41:00Z", created_unix: 1795992060, size: 37_100_000, databases: ["beacon", "harbor"] },
  ],
};

function connection(s: Row, db?: string): Row {
  const c = CONN[s.engine] ?? { kind: "redis", user: "" };
  const host = "127.0.0.1";
  const database = db ?? (c.kind === "pgsql" ? "postgres" : c.kind === "mongo" ? "" : "");
  const url = c.kind === "pgsql" ? `postgresql://postgres@${host}:${s.port}/${database}` : c.kind === "mysql" ? `mysql://root@${host}:${s.port}/${database}`
    : c.kind === "mongo" ? `mongodb://${host}:${s.port}` : `redis://${host}:${s.port}`;
  const cli = c.kind === "pgsql" ? `psql -h ${host} -p ${s.port} -U postgres` : c.kind === "mysql" ? `mysql -h ${host} -P ${s.port} -u root` : c.kind === "mongo" ? `mongosh --port ${s.port}` : `redis-cli -p ${s.port}`;
  const env: Record<string, string> = c.kind === "pgsql" || c.kind === "mysql"
    ? { DB_CONNECTION: c.kind === "pgsql" ? "pgsql" : s.engine, DB_HOST: host, DB_PORT: String(s.port), DB_DATABASE: db ?? "laravel", DB_USERNAME: c.user, DB_PASSWORD: "" }
    : c.kind === "mongo" ? { MONGODB_URI: `mongodb://${host}:${s.port}`, MONGODB_DATABASE: db ?? "laravel" }
    : { REDIS_HOST: host, REDIS_PORT: String(s.port), REDIS_PASSWORD: "null" };
  const sql = c.kind === "pgsql" || c.kind === "mysql";
  return {
    name: s.name, engine: s.engine, version: s.version, running: s.running, external: s.external, adopted: !!s.adopted, autostart: s.autostart !== false,
    host, port: s.port, username: s.engine === "keycloak" ? "admin" : c.user, password: s.engine === "keycloak" ? "mock-generated-password" : "", database, url, cli, env, env_text: Object.entries(env).map(([k, v]) => `${k}=${v}`).join("\n"),
    can_dump: sql, data_dir: s.external ? null : `/Users/tom/.paddock/services/${s.name}/data`, size_bytes: s.external ? null : SIZES[s.name] ?? 24_000_000,
    clients: APPS.filter((a) => a.kinds.includes(c.kind)).map(({ id, label, installed }) => ({ id, label, installed })),
    browse: BROWSE[s.engine] ?? "none", ui: UI[s.engine]?.(s.port) ?? null,
  };
}

/** Read verbs. `undefined` means "not mine", so mock.ts falls through to its own answer. */
export async function serviceJson(args: string[], services: Row[], versions: Row[]): Promise<any | undefined> {
  const [, b, c] = args;
  if (b === "catalog") {
    return Object.entries(CATALOG).filter(([e]) => !c || e === c).flatMap(([engine, d]) => d.v.map((version) => ({ engine, version, source: d.source })));
  }
  if (b === "connection") {
    const s = services.find((x) => x.name === c);
    if (!s) throw fail(`no service named \`${c}\` (see \`paddock services\`)`);
    const i = args.indexOf("--db");
    return connection(s, i > 0 ? args[i + 1] : undefined);
  }
  if (b === "models") return [...mockModels];
  if (b === "backups") { if (oldDaemon) throw STALE(); return [...(backupsOf[c] ?? [])]; }
  void versions;
  return undefined;
}

const nextPort = (services: Row[], engine: string, from?: number) => {
  let p = from ?? CATALOG[engine]?.port ?? 5500;
  while (services.some((s) => s.port === p)) p++;
  return p;
};
const flag = (args: string[], k: string) => { const i = args.indexOf(k); return i > 0 ? args[i + 1] : undefined; };

/** Write verbs for `service`. Slow ones sleep long enough for the progress states to be visible. */
export async function serviceRun(args: string[], services: Row[], versions: Row[]): Promise<string> {
  const [, b, c, d] = args;
  if (DB_NEW_VERBS.has(b) && oldDaemon) throw STALE();
  const x = services.find((q) => q.name === c);
  const managed = () => {
    if (!x) throw fail(`no managed instance \`${c}\``);
    if (x.external) throw fail(`\`${c}\` is managed by another app (e.g. DBngin); paddock only points at it`);
    return x;
  };
  switch (b) {
    case "start": { if (x?.external) throw fail(`\`${c}\` is managed by another app (e.g. DBngin) - start it there.`); await sleep(700); if (x) x.running = true; return `Started \`${c}\` on port ${x?.port} (healthy).`; }
    case "stop": { if (x?.external) throw fail(`\`${c}\` is managed by another app (e.g. DBngin) - stop it there.`); await sleep(350); if (x) x.running = false; return `Stopped \`${c}\`.`; }
    case "pull": { if (!args.includes("--yes")) throw fail("not downloaded"); await sleep(900); mockModels.push(d!); return `Downloaded ${d}.`; }
    case "restart": { await sleep(900); if (x) x.running = true; return `Started \`${c}\`.`; }
    case "install": {
      const [engine, ver] = (c ?? "").split("@");
      await sleep(2200);
      if (!versions.some((v) => v.engine === engine && v.version === ver)) versions.push({ engine, version: ver ?? CATALOG[engine]?.v[0], source: "homebrew" });
      return `Installed ${engine}@${ver}.`;
    }
    case "create": {
      const engine = flag(args, "--engine")!;
      if (services.some((s) => s.name === c)) throw fail(`an instance named \`${c}\` already exists`);
      const want = flag(args, "--port");
      if (want && services.some((s) => s.port === Number(want))) throw fail(`port ${want} is already in use; the next free port is ${nextPort(services, engine, Number(want))} (try --port ${nextPort(services, engine, Number(want))})`);
      await sleep(1100);
      const port = want ? Number(want) : nextPort(services, engine);
      services.push({ engine, name: c, port, installed: true, running: true, external: false, adopted: false, autostart: true, version: flag(args, "--version") ?? "", env: {} });
      return `Created ${engine} instance \`${c}\` on port ${port} (healthy).`;
    }
    case "delete": { if (x) services.splice(services.indexOf(x), 1); return x?.adopted ? `Stopped tracking \`${c}\`. It is still running, untouched.` : `Deleted instance \`${c}\`.`; }
    case "purge": { const m = managed(); await sleep(400); services.splice(services.indexOf(m), 1); return `Deleted \`${c}\`.\nIts data was moved to ~/.paddock/backups/purged/${c}.`; }
    case "autostart": { const m = managed(); m.autostart = d === "on"; return `\`${c}\` will ${m.autostart ? "start" : "no longer start"} when you log in.`; }
    case "port": {
      const m = managed(); const p = Number(d);
      if (!Number.isInteger(p) || p < 1 || p > 65535) throw fail("that isn't a valid port");
      if (services.some((s) => s !== m && s.port === p)) throw fail(`port ${p} is already in use; the next free port is ${nextPort(services, m.engine, p)} (try --port ${nextPort(services, m.engine, p)})`);
      await sleep(m.running ? 1400 : 300); const old = m.port; m.port = p;
      return `\`${c}\` now uses port ${p}. Update the DB_PORT in any .env that pointed at ${old}.`;
    }
    case "upgrade": { const m = managed(); await sleep(400); (m as any).previous = m.version; m.version = d!; return `Upgraded \`${c}\` to ${d}.`; }
    case "rollback": { const m = managed(); const was = (m as any).previous; if (!was) throw fail(`\`${c}\` has no upgrade to roll back`); m.version = was; return `\`${c}\` is back on ${was}.`; }
    case "clone": {
      const m = managed(); const name = d ?? `${c}-copy`;
      if (services.some((s) => s.name === name)) throw fail(`an instance named \`${name}\` already exists`);
      await sleep(1800);
      const port = nextPort(services, m.engine);
      services.push({ ...m, name, port, running: true });
      SIZES[name] = SIZES[m.name] ?? 24_000_000;
      return `Cloned \`${c}\` to \`${name}\` on port ${port}.`;
    }
    case "import": {
      const e = services.find((q) => q.name === c && q.external && !q.adopted);
      if (!e) throw fail(`no external service named \`${c}\` is running`);
      const name = d ?? c;
      if (name !== c && services.some((s) => s.name === name)) throw fail(`an instance named \`${name}\` already exists`);
      await sleep(400); e.name = name; e.adopted = true; e.autostart = false;
      return `Added \`${name}\` (${e.engine} on port ${e.port}). It stays managed by the app that started it.`;
    }
    case "dump": {
      if (!x?.running) throw fail(`\`${c}\` is not running - start it first`);
      await sleep(1300);
      return `Backed up \`${flag(args, "--db")}\` to ${flag(args, "--file")} (2048 KB).`;
    }
    case "load": {
      if (!x?.running) throw fail(`\`${c}\` is not running - start it first`);
      const f = flag(args, "--file") ?? "";
      if (!/\.(sql|sql\.gz|dump|gz)$/i.test(f)) throw fail(`no such file: ${f}`);
      await sleep(1600);
      return `Loaded ${f} into \`${flag(args, "--db")}\`.`;
    }
    case "backup": {
      if (!x?.running) throw fail(`\`${c}\` is not running - start it first`);
      await sleep(1400);
      const id = new Date().toISOString().replace(/[-:T]/g, "").slice(0, 14).replace(/^(\d{8})(\d{6})$/, "$1-$2");
      (backupsOf[c] ??= []).unshift({ id, label: d ?? null, created: new Date().toISOString(), created_unix: now(), size: 38_400_000, databases: ["beacon", "harbor"] });
      return `Backed up 2 database(s) of \`${c}\` (beacon, harbor). Backup id: ${id}`;
    }
    case "restore": {
      if (!x?.running) throw fail(`\`${c}\` is not running - start it first`);
      const list = backupsOf[c] ?? [];
      const m = d && d !== "latest" ? list.find((q) => q.id.startsWith(d)) : list[0];
      if (!m) throw fail(`\`${c}\` has no snapshots`);
      await sleep(1800);
      list.unshift({ id: `${m.id}-r`, label: "pre-restore", created: new Date().toISOString(), created_unix: now(), size: m.size, databases: m.databases });
      return `Restored ${m.databases.join(", ")} from backup ${m.id}. The state before is saved as \`pre-restore\`.`;
    }
    case "open": {
      const app = APPS.find((a) => a.id === flag(args, "--with") || (!flag(args, "--with") && a.installed && a.kinds.includes(CONN[x?.engine ?? ""]?.kind)));
      if (!app) throw fail("no database app that opens this is installed (TablePlus, Sequel Ace, DBeaver or Postico)");
      if (!app.installed) throw fail(`${app.label} isn't installed`);
      await sleep(250);
      return `Opened ${c} in ${app.label}.`;
    }
  }
  return "ok";
}

/* ---- sharing: Jetty + Cloudflare tunnels ---------------------------------------------------
 * `?cloudflared=missing` pretends cloudflared isn't installed, `?token=missing` that no
 * connector token is stored. The seeded rows cover every state the Sharing screen draws. */
const cfMissing = params.get("cloudflared") === "missing";
const cfNoToken = params.get("token") === "missing";
const QUICK_WORDS = ["quiet-river", "amber-lantern", "tidy-harbor", "brisk-meadow", "calm-signal"];
let quickN = 0;
const quickUrl = () => `https://${QUICK_WORDS[quickN++ % QUICK_WORDS.length]}-${1200 + quickN * 37}.trycloudflare.com`;
const JETTY_UNRESERVED = "This hostname label is not reserved for your crew. Reserve `harbor-demo` first (Domains in the Jetty dashboard, or `jetty domains`), or pick a label your crew holds and run `paddock share on <site> --label <label>`.";
let shareRows: Row[] = [
  { site: "beacon", provider: "jetty", mode: "reserved", label: "beacon-tom", state: "live", running: true, url: "https://beacon-tom.tunnels.usejetty.online", detail: null, problem: null, hostname: null, auth: true, auth_user: "demo", expires_at: now() + 7200, url_changes: false, pgid: 4411, log: "" },
  { site: "harbor", provider: "jetty", mode: "reserved", label: "harbor-demo", state: "failed", running: false, url: null, detail: JETTY_UNRESERVED, problem: "label_not_reserved", hostname: null, auth: false, auth_user: null, expires_at: null, url_changes: false, pgid: null, log: "" },
  { site: "stoop", provider: "cloudflare", mode: "quick", label: "quick", state: "live", running: true, url: "https://quiet-river-1234.trycloudflare.com", detail: null, problem: null, hostname: null, auth: false, auth_user: null, expires_at: null, url_changes: true, pgid: 4520, log: "" },
  { site: "fathom", provider: "cloudflare", mode: "named", label: "demo.example.com", state: "connecting", running: true, url: null, detail: null, problem: null, hostname: "demo.example.com", auth: false, auth_user: null, expires_at: null, url_changes: false, pgid: 4533, log: "" },
  { site: "docs", provider: "cloudflare", mode: "quick", label: "quick", state: "reconnecting", running: false, url: null, detail: "exited (exit status: 1) — reconnecting: ERR failed to connect to the edge", problem: null, hostname: null, auth: false, auth_user: null, expires_at: null, url_changes: true, pgid: null, log: "" },
  { site: "mast", provider: "cloudflare", mode: "named", label: "mast.example.com", state: "failed", running: false, url: null, detail: "no Cloudflare tunnel token is stored. Run `paddock share token set cloudflare` (reads stdin), then `paddock share restart`.", problem: "token_missing", hostname: "mast.example.com", auth: false, auth_user: null, expires_at: null, url_changes: false, pgid: null, log: "" },
];
const sharePassword = () => Array.from({ length: 20 }, () => "abcdefghijkmnpqrstuvwxyz23456789"[Math.floor(Math.random() * 32)]).join("");
const parseDur = (d: string): number => {
  const m = /^(\d+)\s*(s|m|h|d)?$/i.exec(d.trim());
  if (!m) throw fail(`\`${d}\` isn't a duration — try \`30m\`, \`2h\` or \`1d\``);
  return Number(m[1]) * ({ s: 1, m: 60, h: 3600, d: 86400 }[(m[2] ?? "m").toLowerCase() as "s"] ?? 60);
};
const shareProviders = () => [
  { id: "jetty", name: "Jetty", installed: true, version: "jetty 0.1.61", path: "/Users/tom/.local/bin/jetty", configured: true, token: false, hint: null },
  { id: "ngrok", name: "ngrok", installed: true, version: null, path: "/opt/homebrew/bin/ngrok", configured: true, token: false, hint: null },
  { id: "expose", name: "Expose", installed: false, version: null, path: null, configured: false, token: false, hint: "Install Expose (`composer global require beyondcode/expose`) and sign in with `expose token`." },
  { id: "pinggy", name: "Pinggy", installed: true, version: null, path: "/usr/bin/ssh", configured: true, token: false, hint: null },
  { id: "cloudflare", name: "Cloudflare", installed: !cfMissing, version: cfMissing ? null : "cloudflared version 2025.2.1", path: cfMissing ? null : "/opt/homebrew/bin/cloudflared", configured: !cfMissing, token: !cfNoToken,
    hint: cfMissing ? "Install cloudflared with `brew install cloudflared`." : cfNoToken ? "Quick tunnels are ready. For a named tunnel, store a connector token: `paddock share token set cloudflare`." : null },
];
const sharedSite = (n?: string) => { const r = shareRows.find((x) => x.site === n); if (!r) throw fail(`\`${n}\` isn't shared — \`paddock share on ${n}\` first`); return r; };

export async function shareJson(args: string[]): Promise<any> {
  const [, b, c] = args;
  if (!b || b === "status") return { shares: shareRows };
  if (b === "providers") return { providers: shareProviders() };
  if (b === "on" || b === "auth") {
    const site = c;
    let password: string | null = null;
    if (b === "auth") {
      const r = sharedSite(site);
      r.auth = !args.includes("--off"); r.auth_user = r.auth ? (arg(args, "--user") ?? "paddock") : null;
      if (r.auth) password = sharePassword();
      return { message: r.auth ? `\`${site}\` now asks for a password (user \`${r.auth_user}\`).` : `\`${site}\` no longer asks for a password.`, url: null, password };
    }
    const provider = arg(args, "--provider") ?? (arg(args, "--hostname") ? "cloudflare" : "jetty");
    const hostname = arg(args, "--hostname"), label = arg(args, "--label") ?? args.slice(3).find((x, i, all) => !x.startsWith("-") && !(all[i - 1] ?? "").startsWith("--"));
    if (provider === "cloudflare" && cfMissing) throw fail("cloudflared isn't installed. Install it with `brew install cloudflared`, then retry (paddock never installs it for you).");
    if (hostname && cfNoToken && !args.includes("--token-stdin")) throw fail("a named tunnel needs its connector token: `paddock share token set cloudflare` (reads stdin), then retry.");
    if (provider === "jetty" && !label) throw fail(`a subdomain label is required — \`paddock share on ${site} --label <label>\` (your reserved labels: \`jetty domains\`)`);
    shareRows = shareRows.filter((x) => x.site !== site);
    const auth = arg(args, "--auth"), exp = arg(args, "--expires");
    if (auth) password = sharePassword();
    const row: Row = { site, provider, mode: provider === "jetty" ? "reserved" : hostname ? "named" : "quick", label: provider === "jetty" ? label : hostname ?? "quick", state: "live", running: true, url: null, detail: null, problem: null, hostname: hostname ?? null,
      auth: !!auth, auth_user: auth ?? null, expires_at: exp ? now() + parseDur(exp) : null, url_changes: provider === "cloudflare" && !hostname, pgid: 4600 + shareRows.length, log: "" };
    row.url = provider === "jetty" ? `https://${label}.tunnels.usejetty.online` : hostname ? `https://${hostname}` : quickUrl();
    shareRows.push(row);
    const message = provider === "jetty" ? `\`${site}\` is shared at ${row.url}` : hostname ? `\`${site}\` is shared through your Cloudflare named tunnel at https://${hostname}` : `\`${site}\` is being shared through a Cloudflare quick tunnel. It changes every time the tunnel restarts.`;
    return { message, url: row.url, password };
  }
  throw fail(`Not available in preview: paddock ${args.join(" ")}`);
}

export async function shareRun(args: string[]): Promise<string> {
  const [, b, c] = args;
  switch (b) {
    case "off": shareRows = shareRows.filter((x) => x.site !== c); return `Sharing off for \`${c}\`.`;
    case "restart": { const r = sharedSite(c); Object.assign(r, { state: "live", running: true, detail: null, problem: null, pgid: 4700 }); if (r.mode === "quick") r.url = quickUrl(); else if (r.mode === "named") r.url = `https://${r.hostname}`; else r.url = `https://${r.label}.tunnels.usejetty.online`; return `Reconnecting \`${c}\`.${r.mode === "quick" ? " A quick tunnel's URL changes on restart." : ""}`; }
    case "expires": { const r = sharedSite(c); r.expires_at = args[3] === "off" ? null : now() + parseDur(args[3]); return "ok"; }
    case "qr": { const r = sharedSite(c); return `${QR.join("\n")}\n${r.url ?? ""}`; }
    case "logs": { sharedSite(c); return ["2025-02-01T10:00:00Z INF Starting tunnel", "2025-02-01T10:00:01Z INF Registered tunnel connection connIndex=0 location=ams01", "2025-02-01T10:00:09Z INF Connection healthy"].join("\n"); }
    case "token": return args[2] === "clear" ? "Cloudflare tunnel token removed." : "Cloudflare tunnel token stored.";
    case "on": case "auth": return (await shareJson(args)).message;
  }
  return "ok";
}
