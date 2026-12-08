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
| (none) | `paddock mcp install` | read-only tools |
| `--allow-manage` | `paddock mcp install --with-manage` (asks you to type `yes`) | **manages this machine's Paddock**: sites, PHP, runtimes, services, databases (including deleting them), and service start/stop |
| `--allow-actions` | `paddock mcp install --with-actions` (asks you to type `yes`) | tools that **change local state**: they send requests to your sites, write mocks/flags/snapshots and generate load |
| `--allow-tinker` | `paddock mcp install --with-tinker` (asks) | Tinker tools that **execute code** in your sites (see [tinker-protocol.md](tinker-protocol.md)); `--tinker-conn <id>` allows named remote connections |
| `--allow-boxes` | `paddock mcp install --with-boxes` (asks) | **only** `box_create`, `box_list`, `box_exec`, `box_diff`, `box_stop`, `box_discard` (and `box_keep` if you allowed it for a site): [the assistant's own isolated boxes](boxes.md#agents-making-their-own-boxes). None of the tools below; can't be combined with the other flags |

To change flags, run `paddock mcp install` again with the ones you want; it rewrites the entry.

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
| `api_status`, `api_site_get`, `api_organization`, `api_service_versions`, `api_databases_list`, `api_php_available`, `api_ext_list`, `api_runtimes_list`, `api_doctor`, `api_health`, `api_repo_actions`, `api_repo_plan`, `api_project_plan`, `api_jobs_list`, `api_job_get`, `api_box_list`, `api_box_diff` | the [management API](api.md#management-api-apiv1)'s reads |

### Only with `--allow-manage`

`start_service`, `stop_service`, `restart_service` (also granted by `--allow-actions`), and: `api_backends_reload`, `api_backends_repair` (confirm), `api_database_create`, `api_database_drop` (confirm), `api_group_delete` (confirm), `api_group_rename`, `api_mail_clear` (confirm), `api_mail_delete` (confirm), `api_parked_remove` (confirm), `api_parked_add`, `api_php_set_default`, `api_ext_disable`, `api_ext_enable`, `api_ext_install`, `api_php_uninstall` (confirm), `api_php_install`, `api_php_upgrade`, `api_project_delete` (confirm), `api_project_rename`, `api_runtime_default`, `api_runtime_install`, `api_runtime_remove` (confirm), `api_service_create`, `api_service_delete` (confirm), `api_service_backup`, `api_service_purge` (confirm), `api_service_restore` (confirm), `api_site_link`, `api_site_unlink` (confirm), `api_site_dev_stop`, `api_site_set_group`, `api_site_set_https`, `api_site_set_links`, `api_site_set_php`, `api_site_set_project`, `api_site_set_tags`, `api_repo_setup`, `api_repo_start`, `api_repo_stop`, `api_repo_update`, `api_repo_reset` (confirm), `api_repo_action`, `api_project_start`, `api_project_stop`, and for [boxes](boxes.md): `api_box_create`, `api_box_create_empty`, `api_box_exec`, `api_box_stop`, `api_box_keep`, `api_box_discard` (confirm). The `repo` and `project` runs take no `approve` argument: they run only [recipes you already approved](api.md#repo-actions-and-approval).

Tools marked (confirm) need a `confirm` argument naming the target; the daemon checks it. Jobs return an id to poll with `api_job_get`. `--allow-actions` does not grant these, and `--allow-manage` does not grant the debug actions.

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

Approved [plugins](plugins.md) add `plugin_<name>_<tool>` tools. They need `--allow-actions` or `--allow-manage`, unless the tool declares itself read-only and you accepted that when approving it.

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
- **Acting tools use the daemon token.** The server reads `~/.paddock/run/tinker-token` (mode 0600, rewritten every daemon start) per call and sends it as `x-paddock-tinker`. The token is never printed, put in tool output or error text; if the daemon echoes it, it is replaced with `[redacted]`. Without `--allow-actions` the acting tools do not exist, so the Tinker token file is never read.
- **The `api_*` tools use the API token** (`~/.paddock/api-token`), in read-only mode too, and go through the daemon's [management API](api.md#management-api-apiv1), so validation, confirm, masking and the audit log apply. They cannot ask for `reveal`.
- **`confirm` is not a human check.** An assistant with `--allow-manage` can fill it in itself; your client's tool-approval prompt is the human gate.
- **The model cannot widen access.** The flags are set when the client launches the server. Acting tools forward only their documented fields; there is no raw-request tool, the debug actions never restore or delete, load tests are clamped (30 s, 32 connections), and webhooks and loads go only to your registry sites through the daemon's own proxy.
- **Acting is still real.** `--allow-actions` lets the assistant run your site's webhook handlers, write mocks/flags/snapshots and generate load. Leave it off unless you want that; read-only is the default. `--allow-tinker` is a stronger grant (code execution) and is separate.
- stdout carries protocol messages only; diagnostics go to stderr.

Remove everything with `paddock mcp uninstall`.
