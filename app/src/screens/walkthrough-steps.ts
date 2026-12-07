/**
 * The guided walkthrough, as data. To add a tool, append one object to STEPS (and, if it needs a new
 * demo action or automatic check, add the id in app/src-tauri/src/walkthrough.rs). Nothing else changes.
 *
 * - `actions[].id` is one of the Rust allow-list in `walkthrough.rs` (`ACTIONS`); `arg` is only used by `hit_demo_site`.
 * - `checks[]` are ids understood by `walkthrough_check` (`CHECKS` in Rust, `mockCheck` in mock-walkthrough.ts).
 * - `openTool` is an id `open_tool` accepts (the `TOOLS` list in main.rs).
 */
export type SectionId = "A" | "B" | "C" | "D" | "E";

export const SECTIONS: { id: SectionId; title: string }[] = [
  { id: "A", title: "See what your app is doing" },
  { id: "B", title: "Fake and inspect the outside world" },
  { id: "C", title: "Data, workers, files" },
  { id: "D", title: "Speed and load" },
  { id: "E", title: "Run code" },
];

export interface StepAction {
  /** Allow-listed action id (see `ACTIONS` in walkthrough.rs). */
  id: string;
  label: string;
  /** Only for `hit_demo_site`: the demo site name, e.g. "demo-queries". */
  arg?: string;
  /** A button only: "Set up + run all" leaves it out. */
  manual?: true;
}

export interface Step {
  id: string;
  section: SectionId;
  /** Short tool name shown in the rail and the report. */
  tool: string;
  title: string;
  /** One sentence: why a developer would want this tool. */
  why: string;
  /** What the person does, in order. */
  do: string[];
  /** What they should see if it works. */
  expect: string[];
  actions: StepAction[];
  checks: string[];
  /** Tool id for `open_tool`. Omit for steps with no window of their own. */
  openTool?: string;
}

const hit = (name: string, label = `Visit ${name}`): StepAction => ({ id: "hit_demo_site", label, arg: name });

export const STEPS: Step[] = [
  /* ---- A. See what your app is doing ---- */
  {
    id: "queries", section: "A", tool: "Query inspector", title: "Find the N+1 in a request", openTool: "queries",
    why: "Every SQL query your sites run, with timings, so duplicated and slow queries stand out.",
    do: ["Press \"Send sample queries\" (or visit demo-queries a few times).", "Open the Query inspector and pick the newest request.", "Look at the Duplicates tab, then press y on a query."],
    expect: ["A request row with its query count.", "The same \"select * from users where id = ?\" flagged as an N+1 with a repeat count of 12.", "A slow query (about 740 ms) near the top.", "y copies the SQL with its bindings filled in."],
    actions: [{ id: "ingest_sample", label: "Send sample queries" }, hit("demo-queries")], checks: ["queries"],
  },
  {
    id: "dumps", section: "A", tool: "Dumps", title: "Colored dumps, timers and pause", openTool: "dumps-view",
    why: "Ray-style debugging: label, color and pause a running request without touching a log file.",
    do: ["Press \"Send sample dumps\".", "Open Dumps and search for \"order\".", "Visit demo-dumps with ?pause=1 in a browser and press Continue in the Dumps window."],
    expect: ["A green dump labelled \"order\", a red \"before save\" and a blue one on the \"checkout\" screen.", "A timer named \"import\" of about 250 ms.", "The paused request hangs until you press Continue, then finishes."],
    actions: [{ id: "ingest_sample", label: "Send sample dumps" }, hit("demo-dumps")], checks: ["dumps"],
  },
  {
    id: "exceptions", section: "A", tool: "Exceptions", title: "Grouped exceptions with stack traces", openTool: "exceptions",
    why: "Errors from your logs grouped by class and place, so one bug is one row.",
    do: ["Press \"Visit demo-exceptions\" (that page throws on purpose).", "Open Exceptions and open the newest group.", "Try Resolve, then Copy for AI."],
    expect: ["A group with a count and a stack trace; vendor frames collapsed.", "Open in editor jumps to the app frame.", "Resolved groups move out of the open list."],
    actions: [hit("demo-exceptions")], checks: ["exceptions"],
  },
  {
    id: "logs", section: "A", tool: "Live logs", title: "Tail Laravel and php-fpm logs", openTool: "logs",
    why: "Watch log lines arrive live, filter by level, and search, without a terminal.",
    do: ["Open Live logs and choose demo-exceptions.", "Press \"Visit demo-exceptions\" again.", "Filter to Error, type a word into search, then scroll up."],
    expect: ["A new log line appears within a second or two.", "The level filter and search narrow the list.", "Follow pauses when you scroll up and resumes at the bottom."],
    actions: [hit("demo-exceptions")], checks: ["logs"],
  },
  {
    id: "requests", section: "A", tool: "Requests", title: "Inspect and replay HTTP requests", openTool: "requests",
    why: "See what your site actually served: headers, timing, a copy-as-curl, and a replay.",
    do: ["Open Requests, pick demo-queries and press Capture site.", "Press \"Visit demo-queries\" a couple of times.", "Open a row, press Reveal on a masked header, then Copy as curl and Replay."],
    expect: ["Rows with method, status and time.", "Authorization and cookies are masked until Reveal.", "Replay shows a fresh response."],
    actions: [{ id: "requests_capture", label: "Capture demo-queries and visit it" }, hit("demo-queries")], checks: ["requests"],
  },
  {
    id: "timeline", section: "A", tool: "Request timeline", title: "One request, end to end", openTool: "timeline",
    why: "Queries, dumps, jobs, mail and timers of one request on a single waterfall.",
    do: ["Press \"Seed a timeline request\".", "Open the Timeline and choose the timeline-demo request.", "Press Copy for AI and read what it contains."],
    expect: ["13 queries (11 duplicates), 1 dump, 1 job and 1 timer on one waterfall.", "The token in the URL is masked.", "Copy for AI contains no query bindings."],
    actions: [{ id: "seed_timeline", label: "Seed a timeline request" }], checks: ["timeline"],
  },
  {
    id: "debugger", section: "A", tool: "Debugger", title: "Step through PHP in the browser", openTool: "debugger",
    why: "Break on a line, step over, into and out, and read variables without an IDE. PHP only (Xdebug).",
    do: ["Press \"Turn on step debugging\" (demo-xdebug, listener on 127.0.0.1).", "Open the Debugger, then load https://demo-xdebug.test/ in a browser.", "Click a line number for a breakpoint, press Step over a few times, then expand $cart and add $customer->name as a watch."],
    expect: ["The request pauses and the page shows the source with the current line marked.", "Call stack, variables and watches fill in; Continue lets the page finish.", "`paddock debug off` gives the port back to your IDE."],
    actions: [{ id: "debugger_on", label: "Turn on step debugging", manual: true }, { id: "debugger_probe", label: "Probe: one request, then detach" }], checks: ["debugger"],
  },
  {
    id: "performance", section: "A", tool: "Performance", title: "Slowest routes and queries", openTool: "performance",
    why: "A ranked list of what is slow right now, with percentiles.",
    do: ["Press \"Send sample queries\" and \"Visit demo-performance\".", "Open Performance.", "Sort by p95."],
    expect: ["Slowest queries ranked with count, average and p95.", "The 740 ms orders query is near the top."],
    actions: [{ id: "ingest_sample", label: "Send sample queries" }, hit("demo-performance")], checks: ["performance"],
  },
  {
    id: "pulse", section: "A", tool: "Pulse", title: "Performance over time", openTool: "pulse",
    why: "Routes ranked over hours and days, with error rates and trends.",
    do: ["Press \"Seed Pulse history\".", "Open Pulse and switch between 1h, 24h and 7d."],
    expect: ["GET /reports is the heaviest route.", "An error rate near 4% from the 404s and 500s.", "A sparkline per site."],
    actions: [{ id: "seed_pulse", label: "Seed Pulse history" }], checks: ["pulse"],
  },
  {
    id: "traces", section: "A", tool: "Traces", title: "OpenTelemetry traces and Sentry errors", openTool: "traces",
    why: "Point an OTLP or Sentry SDK at a local port and see traces and errors without a cloud account.",
    do: ["Press \"Send a sample trace\".", "Open Traces and open the POST /checkout trace.", "Open the Sentry error."],
    expect: ["A web, api, payments waterfall with the payments span in red.", "The Sentry error shows its stack with app frames marked, tags and breadcrumbs.", "The DSN shown is on 127.0.0.1."],
    actions: [{ id: "seed_traces", label: "Send a sample trace" }], checks: ["traces"],
  },

  {
    id: "golang", section: "A", tool: "Go", title: "A Go app, no PHP involved", openTool: "traces",
    why: "Go apps send dumps, timers, queries, panics and OpenTelemetry traces (protobuf, the exporter default) straight to Paddock.",
    do: ["Press \"Run the Go demo\" (the first run compiles and downloads modules).", "Open Traces: find GET /go-demo. Open Exceptions or Traces events: find the Go panic.", "Open Dumps for \"go order\" and Queries for the two Go queries."],
    expect: ["A trace with a db.query child, from service demo-go.", "The panic carries a Go badge and a stack.", "The dump, the timer and both queries appear."],
    actions: [{ id: "seed_go", label: "Run the Go demo" }], checks: ["golang"],
  },
  {
    id: "rustlang", section: "A", tool: "Rust", title: "A Rust app, no PHP involved", openTool: "traces",
    why: "Rust apps use the dependency-free paddock-client crate plus any OTLP exporter.",
    do: ["Press \"Run the Rust demo\" (the first run compiles for a few minutes).", "Open Traces: find GET /rust-demo.", "Find the panic and the \"rust order\" dump."],
    expect: ["A protobuf trace from the Rust OTLP exporter.", "The panic shows a Rust badge.", "The dump, timer and queries appear."],
    actions: [{ id: "seed_rust", label: "Run the Rust demo" }], checks: ["rustlang"],
  },
  {
    id: "environments", section: "A", tool: "Environments", title: "Tag events as local, staging or production", openTool: "dumps-view",
    why: "Real staging and production apps can send events here too. Every event carries an environment, and every viewer can filter on it.",
    do: ["Press \"Send one dump per environment\".", "Open Dumps: the toolbar shows All, local, staging and production with counts.", "Click staging: only the Staging dump is left, with a staging badge. Reload the page: the choice is remembered."],
    expect: ["Three \"env demo\" dumps, badged local, staging and production (\"Staging\" and \"prod\" were normalised).", "The staging filter shows exactly one.", "`paddock ingest status` says remote ingest is off until you enable it."],
    actions: [{ id: "seed_envs", label: "Send one dump per environment" }], checks: ["environments"],
  },

  /* ---- B. Fake and inspect the outside world ---- */
  {
    id: "webhooks", section: "B", tool: "Webhooks", title: "Capture, verify and replay webhooks", openTool: "webhooks",
    why: "Receive Stripe, GitHub and other callbacks locally, then replay them to your site.",
    do: ["Press \"Capture sample webhooks\".", "Press \"Send a Stripe test event\" (signed delivery to demo-webhooks).", "Open Webhooks, open a capture and paste a signing secret to verify; pick two and Compare; press Replay."],
    expect: ["Captures listed newest first; JSON pretty-printed.", "A signature badge after you paste the secret.", "Compare highlights the differing fields; Replay shows your site's response."],
    actions: [{ id: "webhook_sample", label: "Capture sample webhooks" }, { id: "webhook_trigger", label: "Send a Stripe test event" }], checks: ["webhooks"],
  },
  {
    id: "mocks", section: "B", tool: "API mocks", title: "Canned third-party APIs", openTool: "mocks",
    why: "A fake Stripe (or anything with an OpenAPI file) that answers instantly and records what called it.",
    do: ["Press \"Call the Stripe mock\".", "Open API mocks and select stripe.", "Add a latency or failure rate with the command the page shows, and call again."],
    expect: ["A canned charge response.", "The request counter goes up and the last request is shown.", "Injected faults are counted separately."],
    actions: [{ id: "mock_sample", label: "Call the Stripe mock" }], checks: ["mocks"],
  },
  {
    id: "mail", section: "B", tool: "Mail", title: "Catch outgoing email", openTool: "mail",
    why: "Anything your sites send lands here instead of the internet, with checks for broken links and missing text parts.",
    do: ["Press \"Visit demo-mail\" (it sends a message).", "Open Mail and open \"Demo welcome\".", "Look at the Links and Checks tabs."],
    expect: ["The message arrives with an HTML preview and remote images blocked.", "Links flags the broken link.", "Checks flags the missing text part."],
    actions: [hit("demo-mail")], checks: ["mail"],
  },

  /* ---- C. Data, workers, files ---- */
  {
    id: "database", section: "C", tool: "Database", title: "Browse tables and run read-only SQL", openTool: "database",
    why: "Look at local MySQL, MariaDB and Postgres without a separate client.",
    do: ["Press \"Create demo database\" (needs a running SQL service).", "Open Database, pick the service, then paddock_demo.", "Run `select user_id, sum(total) from orders group by user_id` in the SQL tab, then try `drop table users`."],
    expect: ["Tables with row counts; sortable, paged rows.", "Password cells are masked.", "The SELECT runs; the DROP is refused."],
    actions: [{ id: "seed_database", label: "Create demo database" }], checks: ["database"],
  },
  {
    id: "redis", section: "C", tool: "Redis", title: "Browse keys and TTLs", openTool: "redis",
    why: "See what is in your local Redis or Valkey: keys, types, TTLs and memory.",
    do: ["Press \"Visit demo-redis\" (it writes some keys).", "Open Redis and expand the key tree.", "Open a key; try deleting one."],
    expect: ["A key tree; values rendered by type; TTL badges.", "Delete asks for confirmation and works only from this app."],
    actions: [hit("demo-redis")], checks: ["redis"],
  },
  {
    id: "queues", section: "C", tool: "Queues", title: "Jobs, failures and retries", openTool: "queues",
    why: "Laravel, Sidekiq and BullMQ jobs per site, with failed-job detail and retry.",
    do: ["Open Queues and pick a site that has a queue.", "Open a failed job; try Retry on one."],
    expect: ["Counts per queue.", "Failed job detail with its exception.", "\"No backend detected\" is correct for sites with no queue."],
    actions: [], checks: ["queues"],
  },
  {
    id: "snapshots", section: "C", tool: "Snapshots", title: "Snapshot and restore", openTool: "snapshots",
    why: "Save a site's database and uncommitted files before something risky, then put them back.",
    do: ["Press \"Snapshot demo-branchdb\".", "Open Snapshots and find it.", "Press Restore and read the confirmation."],
    expect: ["The snapshot is listed with size and branch.", "Restore asks for an inline confirm and says it takes a safety snapshot first."],
    actions: [{ id: "snapshot_create", label: "Snapshot demo-branchdb" }], checks: ["snapshots"],
  },
  {
    id: "flags", section: "C", tool: "Feature flags", title: "Flip a flag with no restart", openTool: "flags",
    why: "Per-site, per-branch toggles that reach PHP as PADDOCK_FLAG_* env vars, never touching .env.",
    do: ["Press \"Turn NEW_CHECKOUT on\", then reload https://demo-flags.test/.", "Press \"Turn NEW_CHECKOUT off\" and reload again.", "Open Feature flags and toggle it there."],
    expect: ["The page prints NEW_CHECKOUT = 'true' on the very next request after turning it on.", "It reads false after turning it off."],
    actions: [{ id: "flags_on", label: "Turn NEW_CHECKOUT on" }, { id: "flags_off", label: "Turn NEW_CHECKOUT off", manual: true }], checks: ["flags"],
  },

  /* ---- D. Speed and load ---- */
  {
    id: "lighthouse", section: "D", tool: "Page speed", title: "Audit a page", openTool: "lighthouse",
    why: "A light page-speed audit with findings, history and run-vs-run diffs.",
    do: ["Press \"Audit demo-static\" twice.", "Open Page speed and read the findings.", "Compare the two runs."],
    expect: ["A score with findings (no title or description, blocking script, image without alt, missing security headers).", "The second run shows a diff."],
    actions: [{ id: "seed_lighthouse", label: "Audit demo-static" }], checks: ["lighthouse"],
  },
  {
    id: "loadtest", section: "D", tool: "Load test", title: "Hit a site hard, briefly", openTool: "loadtest",
    why: "Up to 64 connections against a local site, with latency percentiles and run-vs-run comparison.",
    do: ["Open Load test, choose demo-performance, 10 s and 8 connections, and start.", "Run it again and use \"vs\" to compare."],
    expect: ["A live latency graph, p50, p95 and p99, and a status histogram.", "The comparison shows the change between runs."],
    actions: [{ id: "loadtest_run", label: "Run a 5 s load test" }], checks: ["loadtest"],
  },
  {
    id: "frontend", section: "D", tool: "Frontend", title: "Dev server and bundle size", openTool: "frontend",
    why: "See each site's Vite dev server state, parsed build errors, and which assets are biggest.",
    do: ["Open Frontend.", "On a built site press Scan bundle."],
    expect: ["Per-site dev-server state.", "The biggest assets listed, with a baseline diff on a second scan."],
    actions: [], checks: ["frontend"],
  },

  /* ---- E. Run code ---- */
  {
    id: "tinker", section: "E", tool: "Web Tinker", title: "A PHP REPL in the browser", openTool: "tinker",
    why: "Run code in the context of a site without opening a terminal.",
    do: ["Open Web Tinker and choose demo-tinker.", "Run `echo 6*7;` with Cmd+Enter."],
    expect: ["42 appears.", "The run shows up in history."],
    actions: [], checks: ["tinker"],
  },
  {
    id: "audit", section: "E", tool: "Audit (CLI)", title: "Security and config audit", 
    why: "Finds env files that aren't git-ignored, loose permissions, debug on in production and exposed files.",
    do: ["In a terminal run `paddock audit demo-audit`."],
    expect: ["Findings for .env not git-ignored, loose .env permissions, a missing APP_KEY, debug in production and exposed files."],
    actions: [], checks: ["audit"],
  },
  /* ---- Added with the second tool group ---- */
  {
    id: "api", section: "B", tool: "API client", title: "Send a saved request and browse an OpenAPI spec", openTool: "api",
    why: "Hoppscotch/Bruno-style requests against your local sites, with variables, plus a Swagger-style browser for a site's openapi.json.",
    do: ["Link demo-api (paddock link ~/Projects/Apps/paddock-demos/demo-api) and open the API client from the app.", "Run the sample collection's request against demo-api.", "Switch the environment variable and send again; then use Discover on demo-api and press Try it on an operation.", "Press Create mock on the spec."],
    expect: ["A response with status, time, size and pretty JSON.", "Secret variables show as {{name}} and are never in history or copied curl.", "Discover lists the 6 operations by tag.", "A foreign host in the URL is refused."],
    actions: [], checks: ["api"],
  },
  {
    id: "outbound", section: "B", tool: "Outbound", title: "See what your app sends to third parties", openTool: "outbound",
    why: "Proxyman-style view of the HTTP calls your local apps make to Stripe, Mailgun and friends.",
    do: ["Run scripts/seed-outbound.sh or link demo-outbound and turn it on: paddock outbound on demo-outbound.", "Open Outbound and visit demo-outbound.test.", "Pick a host and try Copy as curl and Mock this."],
    expect: ["Calls grouped by host with status and timing; headers masked.", "HTTPS shows as a tunnel (host, bytes, duration) unless you toggle Inspect for that host.", "A request to a private address is refused."],
    actions: [], checks: ["outbound"],
  },
  {
    id: "cron", section: "C", tool: "Cron monitor", title: "Did my scheduled job run?", openTool: "cron",
    why: "Healthchecks-style history of scheduled jobs: last run, duration, failures, and missed runs.",
    do: ["Link demo-cron and turn its scheduler on (see its README), or run scripts/seed-cron.sh.", "Open Cron monitor; watch a few minutes of runs.", "Press Run now on a job; then curl http://127.0.0.1:9912/cron/ping/demo-ping/fail."],
    expect: ["Each job with last/next run, duration and a failure streak.", "Run history with a masked output tail.", "The ping job turns red after /fail.", "Run now is refused without the token (use the app window)."],
    actions: [], checks: ["cron"],
  },
  {
    id: "storage", section: "C", tool: "Storage (MinIO)", title: "Browse a local S3 bucket", openTool: "storage",
    why: "A local S3-compatible service with a read-only object browser, wired to the AWS_* env vars Laravel expects.",
    do: ["paddock service create minio && paddock service start minio.", "paddock minio bucket create demo, then scripts/seed-storage.sh.", "Open Storage, open the bucket, navigate a folder with more than 200 objects."],
    expect: ["Buckets and objects with size and last-modified.", "A Load more button after 200 items.", "The secret key is masked in the .env snippet without the token; Download works only with it."],
    actions: [], checks: ["storage"],
  },
  {
    id: "wordpress", section: "C", tool: "WordPress", title: "Host a WordPress site for local development",
    why: "A real WordPress site served with WP-sized upload limits, its debug log in Exceptions and Live logs, mail caught, cron on the scheduler, and wp-cli with the right PHP.",
    do: ["Run scripts/seed-wordpress.sh (downloads WordPress, makes the demo_wordpress database, links demo-wordpress, wires it). Needs wp-cli and a running MySQL service.", "Open https://demo-wordpress.test/ and /wp-admin/ (admin / password); upload a photo in Media.", "paddock wp demo-wordpress -- option get home; then paddock wp import demo-wordpress some-dump.sql.", "Open Exceptions, Live logs, Mail and Cron monitor."],
    expect: ["The site and wp-admin load over https with no mixed-content warnings; pretty permalinks work.", "Uploads larger than 2 MB succeed; a video in wp-content/uploads can be scrubbed (HTTP 206).", "Exceptions lists the seeded PHP fatal and warning from wp-content/debug.log; Mail has the seeded WordPress email; Cron monitor shows demo-wordpress with its WordPress events.", "wp-cli prints the https://demo-wordpress.test URL; an import rewrites the dump's URLs. wp-content/debug.log and *.sql files in uploads answer 404."],
    actions: [], checks: ["wordpress"],
  },
  {
    id: "processes", section: "D", tool: "Processes", title: "CPU, memory and profiling", openTool: "processes",
    why: "What every supervised process costs, a /metrics scraper, and ready-to-run profiler commands.",
    do: ["Link demo-profile (README has the adapter step) and hit its /heavy and /leak endpoints.", "Open Processes: look at top consumers and the sparklines.", "Scrape demo-profile's /metrics; capture a profile with sample (macOS) and open the flame graph."],
    expect: ["CPU% and RSS per process with 15 minutes of history.", "Counter rates from /metrics.", "A stored profile with a download link; sudo-only tools show instructions, not buttons."],
    actions: [], checks: ["processes"],
  },
  /* ---- Added with the 0.6 features ---- */
  {
    id: "errorpage", section: "A", tool: "Error page", title: "A useful page instead of a blank 500",
    why: "When a site fails with nothing to show, the proxy explains what broke, with the exception and the failing line.",
    do: ["Press \"Set up demo-errorpage\".", "Open http://demo-errorpage.test/ in a browser."],
    expect: ["A big 500, the request line, redacted headers and a Copy for AI button.", "`curl -H 'Accept: application/json'` still gets the plain empty 500."],
    actions: [{ id: "seed_errorpage", label: "Set up demo-errorpage" }], checks: ["errorpage"],
  },
  {
    id: "replay", section: "A", tool: "Exception replay", title: "From an exception to Tinker", openTool: "exceptions",
    why: "A PHP exception group becomes a scratch snippet in Web Tinker. Nothing runs until you press Run.",
    do: ["Press \"Visit demo-exceptions\".", "Open Exceptions, pick the group, press Debug in Tinker."],
    expect: ["Tinker opens on the site with comment lines for the exception and starter lines.", "The output pane is empty until you run it."],
    actions: [hit("demo-exceptions")], checks: ["replay"],
  },
  {
    id: "remoteingest", section: "A", tool: "Remote ingest", title: "Off until you turn it on",
    why: "A staging or production app can send events here through your own tunnel. The walkthrough never enables it.",
    do: ["Run `paddock ingest status`.", "To try it for real, follow docs/manual-tests/environments.md with a throwaway token."],
    expect: ["\"remote ingest is off\" unless you enabled it."],
    actions: [], checks: ["ingest_off"],
  },
  {
    id: "remotelogs", section: "A", tool: "Remote logs", title: "A real app's log lines in Live logs", openTool: "logs",
    why: "Log lines from staging or production, masked, next to your local ones.",
    do: ["Only with remote ingest on: post a line as in docs/manual-tests/environments.md.", "Open Live logs."],
    expect: ["A \"(remote)\" source with an environment badge; password values show as ***."],
    actions: [], checks: ["remote_logs"],
  },
  {
    id: "projects", section: "C", tool: "Projects and links", title: "Group sites and keep their links",
    why: "A project per client or product, groups inside it, and where each site lives beyond this Mac.",
    do: ["Press \"File the demo sites\".", "Open Sites in the app; filter by project; open demo-static's drawer."],
    expect: ["A paddock-demos section with demo-static and demo-flags.", "A repo link on demo-static."],
    actions: [{ id: "seed_org", label: "File the demo sites" }], checks: ["projects"],
  },
  {
    id: "export", section: "C", tool: "Export and import", title: "Move your setup to another Mac",
    why: "A secret-free file of your sites and services, and a dry-run import that shows what it would do.",
    do: ["Run `paddock export --out setup.toml`.", "Run `paddock import-setup setup.toml` (no --apply)."],
    expect: ["Projects, groups and links are in the file; no secrets.", "The dry run changes nothing."],
    actions: [{ id: "seed_org", label: "File the demo sites" }], checks: ["export"],
  },
  {
    id: "engines", section: "C", tool: "SQLite and engines", title: "Browse a site's SQLite file", openTool: "database",
    why: "SQLite files and the newer engines show up in the Database viewer without extra setup.",
    do: ["Press \"Make a demo SQLite site\".", "Open Database and pick demo-sqlite.", "For ClickHouse, NATS and the rest see docs/manual-tests/engines.md (they need installing)."],
    expect: ["A users table with 2 rows.", "Writes are refused."],
    actions: [{ id: "seed_sqlite", label: "Make a demo SQLite site" }], checks: ["sqlite"],
  },
  {
    id: "repo", section: "C", tool: "Project commands", title: "Set up, start and doctor a project",
    why: "Clone a repository and run it, or start, update and reset a site, seeing every command before it runs.",
    do: ["Open Sites, open demo-flags and find Project.", "Press \"Why won't it start?\".", "In a terminal run `paddock repo setup demo-flags --dry-run` (changes nothing). See docs/repo-commands.md."],
    expect: ["Start, Stop, Update, Set up and Reset database buttons.", "The dry run lists each command and runs none.", "Clone repo on the Sites screen refuses an `ext::` URL."],
    actions: [], checks: ["repo"],
  },
  {
    id: "wpscreen", section: "C", tool: "WordPress screen", title: "Plugins, themes and users in the app",
    why: "The sidebar's WordPress screen manages local WordPress sites.",
    do: ["After scripts/seed-wordpress.sh, open WordPress in the sidebar.", "Open demo-wordpress and look at Plugins, Themes and Users."],
    expect: ["Only WordPress sites listed, with version and PHP.", "Update all plugins asks first."],
    actions: [], checks: ["wpscreen"],
  },
  {
    id: "lighthouseremote", section: "D", tool: "Remote page speed", title: "Real sites, with guard rails", openTool: "lighthouse",
    why: "Audit your own staging or production site; local and private addresses are refused. The walkthrough contacts nothing.",
    do: ["For a site you own: `paddock lighthouse <site> --env staging --i-own-this`."],
    expect: ["Without --i-own-this it refuses.", "A local address passed as staging is refused."],
    actions: [], checks: ["lighthouse_remote"],
  },
  {
    id: "tinkerlanguages", section: "E", tool: "Tinker languages", title: "Run more than PHP", openTool: "tinker",
    why: "Python, JavaScript, Ruby, Go, SQL and others run from the same editor.",
    do: ["Open Web Tinker, choose demo-tinker, switch the language and run the starter."],
    expect: ["The result of each language you have installed.", "An untrusted project runs non-PHP code outside the project."],
    actions: [], checks: ["tinker_languages"],
  },
  {
    id: "runtimes", section: "E", tool: "Runtimes", title: "Per-project language versions",
    why: "Go, Rust, Ruby, Node, Python, Bun, Deno, Java, .NET and Elixir, picked by each project's own pin file.",
    do: ["Open Runtimes in the app, or run `paddock runtime list`.", "Installing is up to you; the walkthrough installs nothing."],
    expect: ["All ten languages listed, installed or not."],
    actions: [], checks: ["runtimes"],
  },
  {
    id: "phpext", section: "E", tool: "PHP extensions", title: "See and toggle extensions",
    why: "Which extensions each PHP loads, per-site overrides, and Homebrew installs behind a confirm.",
    do: ["Open Runtimes > PHP > Extensions, or run `paddock php ext list`.", "Try `paddock php ext install redis --dry-run`."],
    expect: ["A list of extensions with their status.", "The dry run prints commands and runs nothing."],
    actions: [], checks: ["phpext"],
  },
  {
    id: "frameworks", section: "E", tool: "Framework site types", title: "Run Rails, Next.js, Django and friends",
    why: "A site type runs the project's own dev server behind its .test host.",
    do: ["Run `paddock adapters`.", "To boot one, follow docs/manual-tests/frameworks.md."],
    expect: ["The built-in types are listed; linking only suggests one."],
    actions: [], checks: ["frameworks"],
  },
];
