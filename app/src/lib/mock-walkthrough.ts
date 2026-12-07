/** Canned walkthrough answers for plain-browser dev and Playwright. Everything passes except two failures and two skips, so both are visible too. */
import type { ActionResult, CheckResult } from "./walkthrough-api";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

const MESSAGES: Record<string, string> = {
  ingest_sample: "Sent 13 queries (12 duplicates and 1 slow), 3 dumps, 1 timer and 1 request.",
  seed_timeline: "Seeded one request on timeline-demo: 13 queries (11 duplicates), a dump, a job and a timer (412 ms).",
  seed_pulse: "Sent 76 requests (one slow report route, some 404s and 500s) and 10 slow queries for demo-pulse.",
  seed_traces: "Sent a three-service trace (payments fails), a Sentry error with a stack, and a transaction.",
  seed_database: "Created database paddock_demo on postgres (postgres :5432) with users (3 rows) and orders (120 rows).",
  seed_lighthouse: "Audited demo-static: score 55, 6 findings. Run it again for a diff.",
  webhook_sample: "Captured one GitHub push and one Stripe payment_intent.succeeded.",
  webhook_trigger: "Sent a Stripe test event to demo-webhooks (it answered 200).",
  mock_sample: "Called stripe.mock.test/v1/charges/ch_1; the mock answered.",
  link_demos: "Linked 13 demo sites.",
  flags_on: "NEW_CHECKOUT is now on for demo-flags. Reload https://demo-flags.test/.",
  flags_off: "NEW_CHECKOUT is now off for demo-flags. Reload https://demo-flags.test/.",
  snapshot_create: "Created a snapshot of demo-branchdb.",
  requests_capture: "Capture is on for demo-queries and 3 requests were sent. Open Requests.",
  loadtest_run: "Load test finished. 4,332 rps",
  seed_go: "Go demo: demo-go sent: dump, timer, 2 queries, panic, protobuf trace",
  seed_rust: "Rust demo: demo-rust sent: dump, timer, 2 queries, panic, protobuf trace",
  debugger_on: "Listening for Xdebug. Now load https://demo-xdebug.test/ in a browser; the request pauses until you step.",
  seed_envs: "Sent three \"env demo\" dumps: one untagged (local), one Staging, one prod.",
  debugger_probe: "Xdebug connected from demo-xdebug; detached and turned the listener off again.",
  seed_errorpage: "demo-errorpage answers 500 with an empty body. Open http://demo-errorpage.test/ in a browser.",
  seed_sqlite: "Made demo-sqlite with database/database.sqlite (users, 2 rows).",
  seed_org: "Put demo-static and demo-flags in project paddock-demos; demo-static is in group walkthrough with a repo link.",
};

export async function mockAction(id: string, arg?: string): Promise<ActionResult> {
  await sleep(150);
  if (id === "hit_demo_site") {
    if (!arg || !/^demo-[a-z]+$/.test(arg)) return { ok: false, message: `\`${arg ?? ""}\` isn't a demo site name (demo-<letters>)` };
    return { ok: true, message: `GET https://${arg}.test/ answered 200.` };
  }
  const message = MESSAGES[id];
  return message ? { ok: true, message } : { ok: false, message: `Unknown walkthrough action \`${id}\`.` };
}

const ok = (expected: string, observed: string): CheckResult => ({ pass: true, expected, observed });
const skip = (observed: string): CheckResult => ({ pass: false, skipped: true, expected: "an optional dependency", observed });
const CHECKS: Record<string, CheckResult> = {
  queries: ok("a request that ran the same query 10 or more times", "the most repeats in one request: 12 (from 13 query events)"),
  dumps: ok("a green dump labelled \"order\"", "3 dumps, labels: order, before save, cart"),
  exceptions: ok("an exception group for demo-exceptions", "3 groups, sites: demo-exceptions"),
  requests: { pass: false, expected: "at least one captured request (turn capture on for a site first)", observed: "0 captured requests" },
  timeline: ok("a request with 10 or more duplicate queries", "2 requests; the most duplicates in one: 11"),
  performance: ok("ranked queries", "2 ranked queries"),
  pulse: ok("ranked routes", "4 ranked routes"),
  traces: ok("at least one trace and one Sentry error", "1 traces, 1 errors"),
  webhooks: ok("at least one captured webhook", "2 captures"),
  mocks: ok("the stripe mock has served 1 or more requests", "stripe served 2"),
  mail: ok("a message whose subject starts \"Demo welcome\"", "4 messages, newest: Demo welcome 18:46:41"),
  database: ok("a running SQL service", "1 SQL services"),
  redis: ok("a running Redis or Valkey", "1 instances"),
  snapshots: ok("a snapshot of demo-branchdb", "1 snapshots"),
  flags: ok("the demo-flags page shows NEW_CHECKOUT = 'true'", "HTTP 200: NEW_CHECKOUT = 'true'"),
  lighthouse: ok("an audit run for demo-static", "1 runs for demo-static"),
  loadtest: { pass: false, expected: "at least one finished run", observed: "0 runs" },
  frontend: ok("the feed lists your sites", "5 sites"),
  tinker: ok("Web Tinker lists your sites", "5 sites"),
  golang: ok("a panic event and a protobuf trace from the demo", "1 go errors, 1 traces from demo-go"),
  rustlang: ok("a panic event and a protobuf trace from the demo", "1 rust errors, 1 traces from demo-rust"),
  environments: ok("\"env demo\" dumps filed under local, staging and production", "environments seen: local, staging, production"),
  wordpress: ok("demo-wordpress detected as WordPress, with its cron job in the Cron monitor", "layout classic; cron job present"),
  debugger: ok("an Xdebug session has connected to the debugger", "listening: false, sessions seen: 1"),
  errorpage: ok("a browser gets Paddock's error page, a JSON client the plain 500", "HTTP 500; error page for a browser: true; JSON client left alone: true"),
  replay: ok("a replay snippet for a demo-exceptions error", "1 snippets"),
  ingest_off: ok("remote ingest is off until you enable it", "enabled: false"),
  remote_logs: skip("manual: needs remote ingest and an app posting logs (docs/manual-tests/environments.md)."),
  queues: ok("Queues lists your sites", "5 sites"),
  storage: skip("no MinIO or other S3 service is running."),
  projects: ok("demo-static in project paddock-demos and group walkthrough, with a repo link", "project paddock-demos, group walkthrough, repo link set"),
  export: ok("an export naming demo-static's project, and an import dry run that applies nothing", "project in export: true; dry run: true, 0 actions it would take"),
  repo: ok("a dry-run plan for demo-flags, and a hostile URL refused", "dry run: true, 3 steps, hostile URL refused: true"),
  sqlite: ok("the Database viewer lists demo-sqlite's SQLite file", "2 databases; demo-sqlite listed: true"),
  wpscreen: ok("the plugin list the WordPress screen reads", "2 plugins"),
  lighthouse_remote: ok("a local address is refused as a real site", "127.0.0.1 is a local address"),
  tinker_languages: ok("PHP and Bash both run in demo-tinker", "php ran; bash ran"),
  runtimes: ok("all ten managed runtimes are listed", "10 listed"),
  phpext: ok("PHP extensions listed", "40 extensions for PHP 8.4"),
  frameworks: ok("the built-in framework site types are listed", "30 listed"),
  logs: ok("log sources for your sites", "12 sources"),
  cron: ok("at least one scheduled job", "3 jobs"),
  processes: ok("a process list", "40 processes"),
  outbound: ok("the outbound feed lists your sites", "5 sites"),
  api: ok("the API client lists your sites", "5 sites"),
  audit: ok("`paddock audit demo-audit` prints findings", "5 lines of output; first: .env is not git-ignored"),
};

export async function mockCheck(id: string): Promise<CheckResult> {
  await sleep(120);
  return CHECKS[id] ?? { pass: false, expected: "a known check", observed: `Unknown walkthrough check \`${id}\`.` };
}
