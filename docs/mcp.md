# Paddock MCP server

`paddock mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server over stdio. It lets an AI coding assistant (Claude Code, Cursor, VS Code, Windsurf, Codex) see what your local environment is doing: sites, logs, dumps, mail, database, and every debug tool (queries and N+1, exceptions, requests, timeline, performance, traces, webhooks, mocks, cron, flags, snapshots, load tests, page speed). The data comes from the daemon's loopback API (see [api.md](api.md)); the server holds no state of its own.

## Setup

```sh
paddock mcp install                      # every client: claude-code, cursor, vscode, windsurf, codex
paddock mcp install --client claude-code
paddock mcp status                       # which clients have it
paddock mcp uninstall
```

Restart the client afterwards. The entry runs `<paddock> mcp` (the binary's full path, since GUI clients lack your shell PATH). `paddockd` must be running for the debug tools; if it is not, a tool returns an error that says so, and the server keeps running.

Flags (both opt-in, both can be baked into the client entry at install time):

| Flag | Install | What it adds |
|---|---|---|
| (none) | `paddock mcp install` | read-only tools, plus start/stop/restart of local services |
| `--allow-actions` | `paddock mcp install --with-actions` (asks you to type `yes`) | tools that **change local state**: they send requests to your sites, write mocks/flags/snapshots and generate load |
| `--allow-tinker` | `paddock mcp install --with-tinker` (asks) | Tinker tools that **execute code** in your sites (see [tinker-protocol.md](tinker-protocol.md)); `--tinker-conn <id>` allows named remote connections |

To change flags, run `paddock mcp install --with-actions` again; it rewrites the entry.

## Tools

All read tools return compact JSON or text, capped well under 60 KB: long strings are cut, lists are top-N, bulky fields (traces, sparklines, raw bodies) are dropped, and secret-looking header or field values read `***`.

### Always available, read-only

| Tool | Use it to |
|---|---|
| `list_sites`, `list_php`, `list_services` | see sites (URL, PHP, framework), PHP versions, database/cache services |
| `read_logs` | tail one site's log |
| `read_dumps` | see recent `dump()` output |
| `list_mail`, `read_mail` | find and read captured mail (links included) |
| `db_tables`, `db_query` | inspect a Postgres/MySQL/MariaDB database; one read-only statement |
| `get_queries` | per-request query counts and time, repeated shapes (3+ in a request flagged as likely N+1), slowest SQL with file:line. Params `site`, `limit` |
| `get_exceptions` | top exception groups: class, message, count, last seen, app frames only. Params `site`, `status` (open default), `limit` |
| `get_requests` | requests the proxy captured (per-site capture), masked headers; `id`+`site` for one in full with curl |
| `get_timeline` | one request's queries, exceptions, mail, jobs, dumps on one axis. `request`: `latest`, `list` or an id |
| `get_performance` | live slow routes/queries |
| `get_pulse` | the same over `1h`, `24h` or `7d` |
| `get_traces` | OpenTelemetry traces and Sentry events; `trace` or `event` for detail |
| `get_webhooks` | captured inbound webhooks; `id` for headers and body (cut at 20 KB) |
| `get_mocks` | mock servers, routes, chaos settings, recent misses |
| `get_outbound` | third-party HTTP calls your sites made; `id` for one |
| `get_cron` | scheduled tasks and ping jobs, failures, missed runs; `job` for run history |
| `get_processes` | CPU/memory of supervised processes |
| `get_flags`, `list_snapshots` | feature flags; saved snapshots |
| `get_loadtest`, `get_lighthouse` | load-test results; page-speed audits |
| `get_frontend` | dev-server errors; with `site`, the production bundle report |
| `list_log_sources`, `read_log_source` | tail dev-server, queue, scheduler and framework logs |
| `get_storage` | local S3 instances, buckets, objects (never object contents) |
| `start_service`, `stop_service`, `restart_service` | control a database/cache service |

### Only with `--allow-actions`

Absent from `tools/list` otherwise, and refused if called by name.

| Tool | Changes |
|---|---|
| `trigger_webhook` | sends a sample Stripe/GitHub/Shopify event (optionally signed with a secret you pass; never stored) to a local site's route |
| `replay_webhook` | re-sends a captured webhook to a local site |
| `mock_add` | records one real URL's response into a mock (the daemon makes one outbound request, writes a file) |
| `flags_set`, `flags_unset` | edit the local feature-flag store |
| `run_loadtest` | generates real traffic against a local site; capped here at 30 s and 32 connections |
| `run_audit` | requests a page and stores a page-speed run |
| `snapshot_create` | dumps the database and `.env` to disk (never restore or delete) |
| `resolve_exception` | marks an exception group resolved/ignored/open (local triage mark only) |

### Only with `--allow-tinker`

`tinker_run`, `tinker_complete`, `tinker_history`.

## Example prompts

- "Why is /orders slow?" (`get_timeline`, `get_queries`)
- "Are there N+1 queries on the shop site?" (`get_queries`)
- "What exceptions happened since I last deployed locally, and where in my code?" (`get_exceptions`)
- "Did the Stripe webhook arrive and what did it contain?" (`get_webhooks`)
- "What is the dev server complaining about?" (`get_frontend`)
- "Which scheduled task is failing?" (`get_cron`)
- With actions: "Send a payment_intent.succeeded to /stripe/webhook on shop and tell me what the handler did", "Turn on the new_checkout flag for shop, then load test /checkout for 10 seconds", "Mark the RuntimeException group resolved".

## Security model

- **Loopback only.** The server speaks to `127.0.0.1:9912` (`PADDOCK_DUMPS_PORT`) with a loopback `Host`. It never opens a listening port; its stdio is the client.
- **Reads need no credentials** and see what the debug tool pages show. Nothing a read tool returns contains the daemon token. Header and field values that look secret (authorization, cookie, token, secret, key, password) are masked, and the daemon already masks request, outbound and log secrets at capture time.
- **Acting tools use the daemon token.** The server reads `~/.paddock/run/tinker-token` (mode 0600, rewritten every daemon start) per call and sends it as `x-paddock-tinker`. The token is never printed, put in tool output or error text; if the daemon echoes it, it is replaced with `[redacted]`. Without `--allow-actions` the acting tools do not exist, so the token file is never read.
- **The model cannot widen access.** The flags are set when the client launches the server. Acting tools forward only their documented fields; there is no raw-request or restore/delete tool, load tests are clamped (30 s, 32 connections), and webhooks and loads go only to your registry sites through the daemon's own proxy.
- **Acting is still real.** `--allow-actions` lets the assistant run your site's webhook handlers, write mocks/flags/snapshots and generate load. Leave it off unless you want that; read-only is the default. `--allow-tinker` is a stronger grant (code execution) and is separate.
- stdout carries protocol messages only; diagnostics go to stderr.

Remove everything with `paddock mcp uninstall`.
