import { h, btn, pill, card, heroHead, empty, toast } from "../lib/dom";
import { icon } from "../lib/icons";
import { openTool, toolCounts, friendly, getHealth, type ToolCounts } from "../lib/api";
import { registerCommands, type Cmd } from "../lib/palette";
import type { Screen } from "../lib/types";

/** The daemon's browser tools. `id` is the name `open_tool` (Rust allow-list) accepts. */
const TOOLS: { id: string; title: string; ico: string; desc: string; count?: keyof ToolCounts; unit?: string; keywords: string }[] = [
  { id: "queries", title: "Query inspector", ico: "db", desc: "Every SQL query your sites run, with timings and N+1 findings.", keywords: "sql slow n+1 database eloquent staging production environment" },
  { id: "exceptions", title: "Exceptions", ico: "alert", desc: "Errors grouped by class and location, with stack traces. Filter local, staging and production.", count: "exceptions", unit: "groups", keywords: "errors stack trace laravel log" },
  { id: "logs", title: "Live logs", ico: "terminal", desc: "Tail Laravel, php-fpm, dev-server, worker, app and daemon logs; JSON lines aware; merge sources by time. Lines from a staging or production app arrive through remote ingest, with environment badges.", keywords: "log tail laravel fpm json node python ruby daemon worker remote staging production" },
  { id: "performance", title: "Performance", ico: "gauge", desc: "Slowest routes and how each one trends.", keywords: "slow routes latency speed" },
  { id: "webhooks", title: "Webhooks", ico: "bolt", desc: "Capture Stripe, GitHub and others, then replay them to a local site, or to a staging or production URL after a preview and typing its host.", count: "webhooks", unit: "captured", keywords: "stripe github replay inbox" },
  { id: "mocks", title: "API mocks", ico: "box", desc: "Canned third-party APIs and the requests they served.", count: "mocks", unit: "mocks", keywords: "stripe fake stub openapi" },
  { id: "requests", title: "Requests", ico: "layers", desc: "Every HTTP request your sites serve: headers, timing, copy as curl, replay.", keywords: "http inspector network headers curl replay proxy" },
  { id: "timeline", title: "Request timeline", ico: "layers", desc: "One request end to end: its queries, exceptions, mail, jobs, dumps and timers on a single waterfall.", keywords: "telescope profiler trace waterfall n+1 request lifecycle" },
  { id: "debugger", title: "Debugger", ico: "bug", desc: "Step through PHP in the browser over Xdebug: breakpoints, step over/into/out, call stack, variables and watches. PHP only; off until you turn it on.", keywords: "xdebug step debugger breakpoint dbgp php stack watch variables phpstorm" },
  { id: "queues", title: "Queues", ico: "layers", desc: "Laravel, Sidekiq and BullMQ jobs per site: counts, failed detail, retry and delete.", keywords: "jobs horizon sidekiq bullmq failed retry worker" },
  { id: "dumps-view", title: "Dumps", ico: "bug", desc: "Colored, labeled dumps with search, timers, screens and a pause that holds the request. Tag and filter by environment.", keywords: "dump ray laradumps debug measure pause environment staging production" },
  { id: "mail", title: "Mail", ico: "mail", desc: "Captured outgoing email: HTML preview, headers, attachments, link and HTML checks.", keywords: "email smtp inbox mailpit message" },
  { id: "frontend", title: "Frontend", ico: "box", desc: "Vite dev server status, parsed build errors, and production bundle sizes.", keywords: "vite webpack esbuild hmr bundle size gzip npm dev" },
  { id: "loadtest", title: "Load test", ico: "gauge", desc: "Hit a local site with up to 64 connections, or a real staging site with --url and --i-own-this (rate-capped): latency graph, percentiles, errors, run-vs-run.", keywords: "benchmark staging production remote url load stress ab wrk rps latency p95" },
  { id: "traces", title: "Traces", ico: "layers", desc: "OTLP traces as a waterfall plus Sentry-SDK errors and transactions, from this machine or, once you opt in with paddock ingest, your staging and production apps.", keywords: "remote ingest staging production environment tunnel otel opentelemetry otlp sentry spans tracing errors dsn" },
  { id: "cron", title: "Cron monitor", ico: "clock", desc: "Scheduled jobs per site: last run, next run, missed runs, failures, run history, run now, and ping URLs for scripts.", keywords: "cron schedule scheduler healthchecks ping missed heartbeat artisan schedule:run" },
  { id: "pulse", title: "Pulse", ico: "gauge", desc: "Performance over time: slowest routes, request rate and p95 per site, error rates, trends.", keywords: "metrics history trend slow routes p95 error rate hourly" },
  { id: "api", title: "API client", ico: "box", desc: "Saved requests with environments and secret variables, sent to your local sites (or a real staging or production URL when you allow it), plus an OpenAPI browser that can mock the spec.", keywords: "rest http postman insomnia hoppscotch bruno openapi swagger collection curl" },
  { id: "lighthouse", title: "Page speed", ico: "gauge", desc: "A light page-speed audit of a local site, or of a staging or production URL you confirm you own, with history and run-vs-run diffs. Optional full Lighthouse.", keywords: "lighthouse audit seo ttfb score web vitals page speed" },
  { id: "processes", title: "Processes", ico: "gauge", desc: "CPU, memory and threads of every process Paddock runs, a /metrics scrape view, and profiler commands with bounded captures.", keywords: "processes cpu memory rss threads prometheus metrics scrape profiler py-spy pprof xdebug spx flame graph top" },
  { id: "flags", title: "Feature flags", ico: "layers", desc: "Per-site, per-branch toggles injected as PADDOCK_FLAG_* env vars. Never touches .env.", keywords: "feature flags toggle env branch" },
  { id: "snapshots", title: "Snapshots", ico: "db", desc: "Database and uncommitted-file snapshots per site: list, restore, delete.", keywords: "backup restore clone database dump" },
  { id: "database", title: "Database", ico: "db", desc: "Browse tables, rows and indexes of local MySQL, MariaDB and Postgres; run read-only SQL.", keywords: "sql mysql postgres mariadb tables query tableplus adminer" },
  { id: "storage", title: "Storage", ico: "db", desc: "Browse buckets and objects on local MinIO and RustFS (read-only): prefixes, sizes, dates, download.", keywords: "s3 minio rustfs bucket object files upload aws flysystem" },
  { id: "outbound", title: "Outbound", ico: "layers", desc: "Requests your apps make to Stripe, Mailgun and other third parties: by host, copy as curl, mock this.", keywords: "http proxy third party api stripe mailgun egress mitm charles proxyman" },
  { id: "redis", title: "Redis", ico: "layers", desc: "Browse keys, TTLs and memory on your local Redis and Valkey.", count: "redis", unit: "instances", keywords: "cache valkey keys" },
  { id: "tinker", title: "Web Tinker", ico: "php", desc: "A browser REPL that runs through the Tinker engine.", keywords: "repl php artisan" },
];

async function open(id: string) {
  try { await openTool(id); } catch (e) { toast(friendly(e).message, "bad"); }
}

async function devtoolsScreen(): Promise<Node> {
  const head = heroHead("bug", "Debug tools", "The daemon's inspectors, each in its own window.");
  if (getHealth().state === "down") return h("div", {}, head, card(empty("alert", "Paddock isn't running", "These tools are served by the background service. Start it from the sidebar, then come back.")));
  const counts = await toolCounts().catch(() => null);
  return h("div", {}, head, h("div", { class: "grid cols-3" }, ...TOOLS.map((t) => {
    const n = t.count ? counts?.[t.count] : null;
    return h("section", { class: "card pad", "data-testid": `tool-${t.id}`, style: "display:grid;gap:10px;align-content:space-between" },
      h("div", { style: "display:grid;gap:6px" },
        h("div", { style: "display:flex;gap:8px;align-items:center" }, icon(t.ico, 18), h("b", { class: "grow" }, t.title), typeof n === "number" ? pill(`${n} ${t.unit}`, n > 0 && t.id === "exceptions" ? "bad" : "dim") : null),
        h("p", { class: "dim", style: "margin:0" }, t.desc)),
      h("div", {}, btn("Open", () => open(t.id), { icon: "external", small: true })));
  })));
}

registerCommands((): Cmd[] => TOOLS.map((t) => ({ id: `tool-${t.id}`, label: `Open ${t.title}`, group: "Debug tools", icon: t.ico, keywords: `${t.keywords} debug tool window`, run: () => open(t.id) })));

export const devtoolsScreens: Screen[] = [
  { id: "devtools", title: "Debug tools", home: "debug", tab: "Tools", icon: "bug", keywords: "queries exceptions logs performance webhooks mocks requests http queues jobs mail email dumps frontend vite loadtest flags snapshots backup timeline traces sentry database pulse lighthouse storage s3 minio redis tinker inspector", render: devtoolsScreen },
];
