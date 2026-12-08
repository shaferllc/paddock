# Daemon local HTTP API

## Management API (`/api/v1`)

A versioned REST API over what the CLI and app do: sites, projects and groups, services, databases, PHP, extensions, runtimes, mail, health. The dashboard at `http://127.0.0.1:9912/dashboard` and the `api_*` [MCP tools](mcp.md) are clients of it. The OpenAPI 3.1 document is [openapi.json](openapi.json), also served at `/api/v1/openapi.json`.

**Its rules differ from the debug feeds** described further down:

- **Every route needs a token, reads included:** `Authorization: Bearer <token>`. Missing or wrong: `401`. The token lives in `~/.paddock/api-token` (mode 0600), persists across restarts, is printed by `paddock api token` and replaced by `paddock api rotate` (effective immediately). It is not the Tinker token.
- `Host` must be exactly `127.0.0.1:<port>` or `localhost:<port>`; an `Origin` must match it; cross-site and same-site browser requests and `OPTIONS` get `403`. No CORS headers are ever sent. The listener binds loopback only.
- **The token is the barrier, not the network.** Local processes, and Docker or Podman containers (through `host.docker.internal` or `host.containers.internal`), can reach port 9912 and send any `Host` they like; the Host and Origin checks only stop browsers. Anything running as you can read the token file. A token holder can link folders and start their dev servers, queues and schedulers, which runs those projects' code.
- Bodies are `application/json`, at most 32 KB (`413`). Per minute: 600 requests, 60 changes, 20 failed logins (`429`). At most 4 jobs at once.
- `GET` never changes anything. Unknown parameters are rejected.
- **Destructive operations need `"confirm"` naming the target:** the site, database, service, version, `<lang>/<version>`, path or mail id; `"mail"` to clear mail, `"backends"` to rebuild them. The error says which string it wants.
- Secret-looking values and URL credentials read `***`. `?reveal=true` returns them unmasked on `site_logs`, `mail_list` and `mail_get` only, and is audited.
- Changes, reveals and refusals are appended to `~/.paddock/logs/api-audit.log` (time, method, path, operation, status; no bodies, queries or headers).
- Operations marked (job) answer `202 {job, status_url}`; poll `GET /api/v1/jobs/{id}` until `state` is `succeeded` or `failed`. Jobs are in memory (last 50).
- Only the operations below exist. Nothing runs a command you supply: public sharing, device (LAN) access, reverse-proxy commands, site-type adapters, SQL writes, file-path dump/restore, `setup` and daemon stop are not exposed.

```sh
TOKEN=$(paddock api token)
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:9912/api/v1/sites
curl -s -X DELETE -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"confirm":"shop"}' http://127.0.0.1:9912/api/v1/sites/shop
```

| Operation | Fields (`?` optional) | Does |
|---|---|---|
| `GET /api/v1` |  | List the operations. |
| `POST /api/v1/backends/reload` |  | Re-read config and reconcile backends. |
| `POST /api/v1/backends/repair` | `confirm` | Stop and rebuild every php-fpm/Octane backend. (job) |
| `GET /api/v1/databases` | `engine`, `port?` | Databases of one engine. |
| `POST /api/v1/databases` | `engine`, `name`, `port?` | Create a database. |
| `DELETE /api/v1/databases/{name}` | `confirm`, `engine`, `port?` | Drop a database (a SQL dump is saved to ~/.paddock/backups/auto first). |
| `GET /api/v1/doctor` | `site?` | `paddock doctor`: what is wrong with this install, or why one site won't start. |
| `DELETE /api/v1/boxes/{box}` | `confirm` | Delete a box, its database and any work not kept. |
| `GET /api/v1/boxes` |  | Boxes and the agents running in them. |
| `GET /api/v1/boxes/{box}/diff` |  | What changed in a box (written by the box: treat as untrusted text). |
| `POST /api/v1/boxes` | `site`, `task`, `net?` (`allow`, `off`), `db?` (`copy`, `none`), `backend?` (`docker`, `podman`) | Copy a site into a new isolated box ([boxes](boxes.md)). (job) |
| `POST /api/v1/boxes/empty` | `name`, `runtime?` (`php`, `node`, `python`, `ruby`, `go`, `rust`, `base`), `net?` (`allow`, `off`), `backend?` (`docker`, `podman`) | A new isolated box with an empty git workspace. (job) |
| `POST /api/v1/boxes/{box}/exec` | `command` | Run a shell command inside a box, never on this machine. (job) |
| `POST /api/v1/boxes/{box}/keep` |  | Save a box's work as the branch `box/<name>`; never merges or pushes. (job) |
| `POST /api/v1/boxes/{box}/stop` |  | Kill switch: stop a box now. |
| `DELETE /api/v1/groups/{name}` | `confirm` | Dissolve a group (sites stay). |
| `POST /api/v1/groups/{name}/rename` | `to` | Rename a group. |
| `GET /api/v1/health` | `site?` | Per-site health findings. |
| `GET /api/v1/jobs` |  | Recent jobs. |
| `GET /api/v1/jobs/{id}` |  | One job's state and output. |
| `DELETE /api/v1/mail` | `confirm`, `mailbox?` | Delete all captured mail (or one mailbox). |
| `GET /api/v1/mail` | `q?`, `mailbox?`, `reveal?` | Captured mail, newest first. |
| `DELETE /api/v1/mail/{id}` | `confirm` | Delete one captured message. |
| `GET /api/v1/mail/{id}` | `reveal?` | One captured message. |
| `GET /api/v1/openapi.json` |  | This API as OpenAPI 3.1. |
| `GET /api/v1/organization` |  | Projects, groups and tags with their sites. |
| `DELETE /api/v1/parked` | `confirm`, `path` | Unpark a directory. |
| `POST /api/v1/parked` | `path` | Park a directory: each subdirectory becomes a site. |
| `GET /api/v1/php` |  | Installed PHP versions. |
| `GET /api/v1/php/available` |  | PHP versions that can be installed. |
| `POST /api/v1/php/default` | `version` | Set the default PHP version. |
| `GET /api/v1/php/extensions` | `php?`, `site?` | PHP extensions: loaded, installed, installable. |
| `POST /api/v1/php/extensions/{name}/disable` | `php?`, `site?` | Stop loading an extension, globally or for one site. (job) |
| `POST /api/v1/php/extensions/{name}/enable` | `php?`, `site?` | Load an extension, globally or for one site. (job) |
| `POST /api/v1/php/extensions/{name}/install` | `php?` | Install an allow-listed extension (Homebrew). (job) |
| `DELETE /api/v1/php/{version}` | `confirm` | Uninstall a PHP version. (job) |
| `POST /api/v1/php/{version}/install` |  | Install a PHP version (Homebrew). (job) |
| `POST /api/v1/php/{version}/upgrade` |  | Upgrade a PHP version (Homebrew). (job) |
| `DELETE /api/v1/projects/{name}` | `confirm` | Dissolve a project (sites stay). |
| `POST /api/v1/projects/{name}/rename` | `to` | Rename a project. |
| `GET /api/v1/projects/{name}/plan` | `action` | Dry run of starting or stopping a project. |
| `POST /api/v1/projects/{name}/start` | `approve?` | Start every site in a project. (job) |
| `POST /api/v1/projects/{name}/stop` | `services?` | Stop every site in a project. (job) |
| `POST /api/v1/repo/clone` | `url`, `name?`, `dir?` | Clone into a parked folder; setup waits for approval. Not an MCP tool. (job) |
| `GET /api/v1/runtimes` |  | Installed language runtimes. |
| `POST /api/v1/runtimes/{lang}/default` | `version` | Set a language's default version. |
| `POST /api/v1/runtimes/{lang}/install` | `version?` | Download and install a runtime version. (job) |
| `DELETE /api/v1/runtimes/{lang}/{version}` | `confirm` | Delete an installed runtime version. (job) |
| `GET /api/v1/services` |  | Database and cache services. |
| `POST /api/v1/services` | `engine`, `name`, `port?`, `version?` | Create a service instance. (job) |
| `GET /api/v1/services/versions` | `engine?` | Engine versions a new instance can use. |
| `DELETE /api/v1/services/{name}` | `confirm` | Delete an instance (its data is kept). |
| `POST /api/v1/services/{name}/backups` | `label?` | Back an instance up. (job) |
| `DELETE /api/v1/services/{name}/data` | `confirm` | Delete an instance. Its data is moved to ~/.paddock/backups/purged. |
| `POST /api/v1/services/{name}/restart` |  | Restart a service. |
| `POST /api/v1/services/{name}/restore` | `backup?`, `confirm` | Restore an instance from a backup, overwriting it. (job) |
| `POST /api/v1/services/{name}/start` |  | Start a service. |
| `POST /api/v1/services/{name}/stop` |  | Stop a service. |
| `GET /api/v1/sites` |  | Every site with PHP, runtime, HTTPS, project, group and links. |
| `POST /api/v1/sites` | `name?`, `path` | Link a project directory as a site. |
| `DELETE /api/v1/sites/{site}` | `confirm` | Unlink a site (files stay). |
| `GET /api/v1/sites/{site}` |  | One site. |
| `POST /api/v1/sites/{site}/dev/restart` |  | Restart the site's dev server. |
| `POST /api/v1/sites/{site}/dev/start` | `script` | Supervise a package.json script as the site's dev server. |
| `POST /api/v1/sites/{site}/dev/stop` |  | Stop the site's dev server. |
| `POST /api/v1/sites/{site}/group` | `name?` | File a site under a group (omit name to remove it). |
| `POST /api/v1/sites/{site}/https` | `secure` | Turn HTTPS on or off. |
| `PUT /api/v1/sites/{site}/links` | `links` | Replace a site's links and notes. |
| `GET /api/v1/sites/{site}/logs` | `lines?`, `reveal?` | Tail of a site's log. |
| `POST /api/v1/sites/{site}/php` | `version` | Pin a site's PHP version. |
| `POST /api/v1/sites/{site}/project` | `name?` | Put a site in a project (omit name to remove it). |
| `POST /api/v1/sites/{site}/queue` | `action` | Start, stop or restart the queue worker. |
| `GET /api/v1/sites/{site}/repo/actions` |  | The `[actions]` in the site's `paddock.toml`. |
| `POST /api/v1/sites/{site}/repo/actions/{name}` | `approve?` | Run one of them. (job) |
| `GET /api/v1/sites/{site}/repo/plan` | `action`, `name?` | Dry run of `setup`, `start`, `stop`, `update`, `reset` or `action`. |
| `POST /api/v1/sites/{site}/repo/reset` | `approve?`, `confirm` | Snapshot, then wipe and reseed the database. (job) |
| `POST /api/v1/sites/{site}/repo/setup` | `approve?` | Set the checkout up. (job) |
| `POST /api/v1/sites/{site}/repo/start` | `approve?` | Start services, dev server, queue worker. (job) |
| `POST /api/v1/sites/{site}/repo/stop` | `services?` | Stop them. (job) |
| `POST /api/v1/sites/{site}/repo/update` | `approve?` | Fast-forward pull, install, migrate, restart. (job) |
| `POST /api/v1/sites/{site}/reverb` | `on` | Turn Laravel Reverb on or off. |
| `POST /api/v1/sites/{site}/runtime` | `runtime` | Serve a linked site with php-fpm or an Octane server. |
| `POST /api/v1/sites/{site}/schedule` | `action` | Turn the scheduler on or off, or run it now. |
| `POST /api/v1/sites/{site}/tags` | `tags` | Replace a site's tags. |
| `GET /api/v1/status` |  | Daemon version, uptime and site count. |

### Repo actions and approval

These are [`paddock repo`](repo-commands.md) run as jobs, with the same trust gate:

1. `GET .../repo/plan?action=...` shows the steps and the repository's own commands. If they are not approved yet it also returns `needs_approval: true` and an `approve` token.
2. `POST` the run with `{"approve": "<token>"}`. The token covers the checked-out commit and the files that decide what runs; if either changed it is refused.
3. A run that is not approved runs no repository code: its job succeeds with `result.needs_approval: true` and a fresh token and plan to review. `update` pulls first, so new commits always come back this way.

MCP tools have no `approve` argument, so an assistant can plan and run what you already approved, never approve. For the same reason `site_set_runtime`, `site_dev_start`, `site_dev_restart`, `site_queue`, `site_schedule` and `site_reverb`, which start project code with no gate, are HTTP only. Any holder of the API token can approve over HTTP.

## Debug tool feeds

`paddockd` serves every debug tool (Queries, Exceptions, Requests, Timeline, Mail, ...) as a page plus a JSON feed on one loopback listener. The pages are thin clients of those feeds, so scripts, the CLI and the [MCP server](mcp.md) can use the same data. This document is derived from the route handlers in `crates/paddockd/src/`; when code and this file disagree, the code wins.

Everything is in memory or in `~/.paddock`, bounded, and loopback only.

## Base URL and access model

- Base URL: `http://127.0.0.1:9912` (`PADDOCK_DUMPS_PORT` overrides the port). Nothing here is reachable from the network.
- **Host check.** The `Host` header must be `127.0.0.1`, `localhost` or `[::1]`, with this listener's port or no port. Anything else (a rebound DNS name, a LAN IP) gets `403 forbidden: unexpected Host`. The tool handlers are stricter: they want exactly `127.0.0.1:<port>` or `localhost:<port>`. Send `Host: 127.0.0.1:9912` and you are fine. (`host.docker.internal` and `host.containers.internal` are accepted for ingest `POST` only, so a container can send dumps.)
- **No browser cross-site.** A request with an `Origin` header is refused except from our own viewer pages, and a `Sec-Fetch-Site` other than `none` is refused (`same-origin` is allowed on viewer paths, and top-level page navigations are allowed). `OPTIONS`/CORS is never answered. A plain non-browser client (curl, a script, an MCP server) sends none of these and is allowed for `GET`.
- **Token for anything that acts.** Reads need no credentials. Anything that changes state, runs code, makes the daemon send a request, or reveals unmasked data needs the daemon's secret token in the `x-paddock-tinker` header. The daemon creates it at start (32 random bytes, hex) in `~/.paddock/run/tinker-token`, mode 0600, and compares in constant time. Missing or wrong: `403 forbidden`.

```sh
TOKEN=$(cat ~/.paddock/run/tinker-token)
curl -s -H "x-paddock-tinker: $TOKEN" -H 'content-type: application/json' \
  -d '{"site":"myapp","name":"new_checkout","value":true}' \
  http://127.0.0.1:9912/flags/set
```

Treat the token like a password: whoever can read it can run PHP in your sites (`/tinker/run`). Do not paste it into chats or logs.

Conventions: feed responses are `application/json`; acting endpoints reply `200 {"ok":true,...}` or `200 {"ok":false,"error":"..."}` (a few return `400` with `{"error":...}`); request bodies are JSON with small caps (1-16 KB unless noted). Unknown path: `404 not found`. Ids in query strings are compared raw by several handlers, so do not percent-encode `~` (timeline keys contain it).

## JSON feeds (read-only, no token)

| Path | Params | Response sketch | Caps |
|---|---|---|---|
| `GET /dumps/stream` | | NDJSON, backfills the ring then live-tails forever. One object per event: `{type, site, request, id, received_at, ...}`. Types include `query` (`sql`, `shape`, `time_ms`, `bindings`, `file`, `line`), `request`, `dump`, `job`, `timer`, `measure`. | ring of 1000 |
| `GET /exceptions.json` | | `[{id, site, level, class, message, location, trace, frames:[{file,line,call,vendor}], count, first, last, spark[24], status}]`, newest first. `status` is `open`, `resolved` or `ignored`. | |
| `GET /requests.json` | `site`, `after=<id>`; or `id` + `site` | list: `{sites:[{name,on,count}], bodies, ring_cap, body_cap_bytes, rows:[{id,site,at_ms,method,host,target,status,duration_ms,size,replay}]}`; detail: `{request, curl}` with headers and bodies masked. `raw=1` needs the token. | ring per site; list limited to a server max |
| `GET /timeline.json` | `key=<key>` | list: `{requests:[{key,site,method,path,status,start_ms,dur_ms,request_id,capture_id,counts:{query,dup,exception,mail,job,dump,timer}}]}` newest first; with `key`: summary plus `items:[{kind,id,off_ms,dur_ms,title,sub,q,dup,page}]`, `span_ms`, `ai` (markdown). | 150 requests, 300 items per kind |
| `GET /performance.json` | | rollup of recent requests and queries per site. | |
| `GET /pulse.json` | `range=1h\|24h\|7d` (default 24h) | hourly-bucket rollups: slowest routes, heaviest endpoints, costly queries, error rate. | 7 days |
| `GET /traces.json` | `trace=<id>`; `event=<n>` | list: `{traces, events, ring, otlp, dsn}`; `trace`: `{spans}`; `event`: one Sentry event. | 500 spans, 500 events |
| `GET /webhooks.json` | `id`; `hook`, `q`, `full=1` | list `[{id,hook,method,path,query,received_at,body_len,truncated,sig}]` newest first; `id` adds `headers`, `body`, `binary`. | ring 200, body 1 MB |
| `GET /webhooks/catalog.json` | | sample providers and events for `/webhooks/trigger`. | |
| `GET /mocks.json` | | `[{name,port,routes,route_list,count,misses,faults,last,log[newest first],delay_ms,fail_pct,...}]` | |
| `GET /mail.json` | `q`, `mailbox`; or `id` | list of captured messages, or one message's detail. | list 200 |
| `GET /outbound.json` | `after=<id>`; or `id` | list of third-party HTTP calls plus proxy status; `id`: `{rec, curl}`. Secrets masked at record time. | ring 300, body 32 KB kept |
| `GET /cron.json` | | schedulers and ping jobs: `{jobs:[{id,kind,expr,last,next,failed,...}]}` | 256 jobs |
| `GET /cron/runs.json` | `job=<id>` | `{job, runs:[...]}` newest first, output tails masked. | 50 runs, 8 KB tails |
| `GET /processes.json` | | `{now, procs:[...], ...}` CPU, RSS, threads, restarts for supervised processes. | 15 min ring |
| `GET /processes/profile.json` | `pid` | profiler tools, saved profiles, per-process hints. | |
| `GET /processes/scrape.json` | `site` or `port` | parsed Prometheus `/metrics` of the last scrape. | |
| `GET /flags.json` | | `{flags:{<site>:{<branch or "">:{NAME:value}}}}` | |
| `GET /snapshots.json` | | `{rows:[{site,id,created,size,compression,notes,entries,...}], total}` | |
| `GET /loadtest.json` | | `{running, runs:[...summary: requests, errors, rps, p50/p95/p99, status{}], sites, max_secs, max_conc, keep}` | 60 s, 64 conns, 8 runs |
| `GET /lighthouse.json` | | `{runs:{<site>:[...]}, sites, auditing, full_available, ...}` | 20 runs per site |
| `GET /frontend.json` | | per-site dev-server status and parsed output. | |
| `GET /frontend/bundle.json` | `site` | production bundle report (largest assets, gzip estimate). | |
| `GET /logs/sources.json` | | `{sources:[{id,label}], notes, max_merge}` | |
| `GET /logs/tail.json` | `source=<id>`, `after=<offset>` | `{lines:[{ts,level,text,t,json}], next, reset}`; secret-looking values masked. | |
| `GET /storage/instances.json` | | `{instances:[{name,engine,port,console_port,env,env_text}], authed}`; the secret key is masked unless the token is sent. | |
| `GET /storage/buckets.json` | `port` | `{buckets}` | |
| `GET /storage/objects.json` | `port`, `bucket`, `prefix`, `token` (continuation) | `{bucket,prefix,parent,crumbs,listing}` | |
| `GET /database/instances.json` | | Postgres/MySQL/MariaDB services. | |
| `GET /database/dbs.json`, `/database/tables.json`, `/database/table.json` | `port`, `db`, `table`, `size`, `page`, `sort`, `dir` | databases, tables (`{tables,truncated}`), a table's columns, indexes and rows; secret-looking columns masked without the token. | 200 rows per page, 500-char cells |
| `GET /redis/instances.json`, `/redis/keys.json`, `/redis/key.json` | `port`, `cursor`, `match`, `key` | Redis/Valkey instances, a key scan, one key's value. | |
| `GET /queues/sites.json`, `/queues/overview.json`, `/queues/jobs.json`, `/queues/job.json` | `site`, `queue`, `state`, `id` | queue depths and jobs; Laravel database/failed-job views run PHP and answer `needs_token: true` without the token. | |
| `GET /dumps-view/holds` | | ids of paused breakpoints `[n,...]` | |
| `GET /api.json` | `c`, `r` | saved API client collections; with both, one saved request. | |

The page for each feed is the same path without `.json` (`/exceptions`, `/queries`, ...); `/` is the tools hub.

## Acting endpoints (token required)

All are `POST`, JSON body, header `x-paddock-tinker: <token>`. Without the token: `403 forbidden`.

| Path | Body | Effect / response | Caps |
|---|---|---|---|
| `/exceptions/state` | `{id, state:"open\|resolved\|ignored"}` | triage mark. `{ok:true}` or `400 {error}`. | 4 KB |
| `/requests/ctl` | `{action:"on\|off\|clear\|bodies", site, on}` | capture on/off (and clear) per site, or `bodies` globally. | 4 KB |
| `/requests/replay` | `{site, id}` | replay a captured request to the local site. | 4 KB |
| `/webhooks/trigger` | `{site, provider, event, path?, secret?}` | send a signed sample (see `/webhooks/catalog.json`) to the site's route (default `/webhook`). `{ok, status, signed, ...}`. The secret is never stored. | |
| `/webhooks/replay` | `{id, site, path?, method?, headers?, body?, resign_secret?}` | re-send a capture, optionally edited and re-signed. | body 4 MB |
| `/webhooks/verify` | `{id, secret, scheme?}` | check a capture's signature (Stripe, GitHub). | |
| `/mocks/record` | `{name, url, method?, path?, headers?}` | the daemon fetches one URL and saves the answer as a mock route. Redirects are not followed. | 16 KB |
| `/flags/set` | `{site, name, value:bool\|string, branch?}` | set a flag. Returns `{flags}`. | |
| `/flags/unset` | `{site, name, branch?}` | remove a flag. | |
| `/loadtest/start` | `{site, path?, duration, concurrency}` | start a run. `{ok, id}`; poll `/loadtest.json`. | 1-60 s, 1-64 conns |
| `/lighthouse/run` | `{site, path?}` | one page-speed audit. `{ok, run}`. | |
| `/lighthouse/full` | `{site}` | full Lighthouse run in the background (if installed). | 90 s |
| `/snapshots/act` | `{action:"create\|restore\|delete", site, id?, files?, confirm?}` | `restore` and `delete` need `confirm:true`. | 4 KB |
| `/cron/run` | `{site, what?:"tasks"}` | run the scheduler now. | |
| `/cron/expect` | `{job, expr}` | set a ping job's cadence. | |
| `/cron/forget` | `{job}` | remove a ping job. | |
| `/outbound/ctl` | `{action:"site\|inspect\|...", site\|host, on}` | toggle capture for a site, or body decryption for a host. | 4 KB |
| `/outbound/mock` | `{id, name}` | turn a captured call into a mock route. | |
| `/frontend/restart` | `{site}` | restart a site's dev server. | |
| `/frontend/baseline` | `{site}` | save the bundle report as baseline. | |
| `/traces/clear` | | empty traces and events. | |
| `/debugger/listen`, `/debugger/action`, `/debugger/breakpoint`, `/debugger/prop` | `{on, port?}` / `{cmd:continue\|over\|into\|out\|stop\|detach}` / `{op:add\|remove, file, line, cond?, id?}` / `{name, ctx, depth, page}` | PHP step debugger (Xdebug DBGp). `prop` is `property_get` on a validated variable path, never eval. `GET /debugger/source?file=` also needs the token and stays inside linked sites. `GET /debugger.json` is read-only. | 16 KB |
| `/dumps-view/continue?id=<n>` | | release a paused breakpoint. | |
| `/mail/delete`, `/mail/clear`, `/mail/links` | `{id}` / `{mailbox}` | delete one, clear a mailbox, check a message's links. `GET /mail/attachment` also needs the token. | 4 KB |
| `/redis/del` | `{port, key}` | delete a key. `{deleted}`. | |
| `/queues/retry`, `/queues/delete`, `/queues/flush` | `{site, queue?, id?, confirm?}` | `flush` needs `confirm:true`. | |
| `/processes/scrape`, `/processes/profile/run`, `/processes/profile/pprof`, `/processes/profile/import` | `{site\|port\|pid, ...}` | scrape metrics, capture or import a profile (30 s). | 8 MB import |
| `/database/sql` | `{port, db, sql}` (token) | one read-only statement (SELECT/SHOW/DESCRIBE/EXPLAIN/WITH). | 10 s, 500 rows |
| `/storage/object` (`GET`) | `port`, `bucket`, `key` | download an object. Token required. | |
| `/api/send`, `/api/save`, `/api/env`, `/api/delete`, `/api/example`, `/api/discover`, `/api/mock` | per call | API client actions (send only to your registry sites). | |
| `/tinker/run` (and `GET /tinker/sites`) | `{site, code}` | **executes PHP** in the site. Every `/tinker/*` route needs the token. | 30 s, 256 KB output |
| `POST /dumps/clear` | | empty the dump ring. No token, but not reachable from a browser (no Origin). | |

## Ingest endpoints

| Where | What |
|---|---|
| `POST http://127.0.0.1:9912/` and `/dumps` | The PHP debug bridge posts one JSON object per event (`{type, site, request, ...}`). `type:"alert"` is reserved for the daemon (400). Requests with an `Origin` are refused. Paused breakpoints keep the request open until continued (or 60 s). |
| `ANY http://127.0.0.1:9913/h/<name>[/anything]` (`PADDOCK_HOOKS_PORT`) | Webhook capture: stored, answered `200 {"ok":true}`. Everything else is 404. This is the only port meant to be tunnelled; it serves nothing readable. 1 MB body, ring of 200. |
| `POST http://127.0.0.1:4318/v1/traces` (`PADDOCK_TRACES_PORT`) | OTLP/HTTP JSON (no protobuf, 415). |
| `POST http://127.0.0.1:4318/api/<id>/envelope/` | Sentry envelope; DSN `http://paddock@127.0.0.1:4318/1`. Errors and transactions kept; no gzip. 1 MB cap. |
| `GET\|POST http://127.0.0.1:9912/cron/ping/<slug>[/start\|/fail]` | Cron ping: slug 1-64 of `a-z 0-9 - _`, body up to 8 KB (output tail). No token; loopback only; at most 256 jobs. |
| HTTP proxy `127.0.0.1:9914` (`PADDOCK_OUTBOUND_PORT`) | Outbound capture proxy; opted-in sites reach it through `HTTP_PROXY`/`HTTPS_PROXY`. Refuses loopback and private targets; only hosts you inspect are decrypted. |
| SMTP `PADDOCK_SMTP_PORT`, SMS catcher `PADDOCK_SMS_PORT` (default 1026) | Mail and SMS sinks. |

## CLI equivalents

| Data | CLI |
|---|---|
| Queries / N+1 | `paddock queries ...` |
| Captured requests | `paddock requests ...` |
| Webhooks | `paddock webhooks list\|show\|latest\|trigger ...` |
| Mocks | `paddock mock ...` |
| Outbound | `paddock outbound on\|off\|status ...` |
| Feature flags | `paddock flags list\|set\|unset` |
| Snapshots | `paddock snapshot create\|list\|restore ...` |
| Load test | `paddock loadtest <site> [path] --duration --concurrency` |
| Traces | `paddock traces url\|open` |
| Debugger (PHP, Xdebug) | `paddock debug on\|off\|status\|open` |
| Mail | `paddock mail list\|show\|latest\|wait\|clear ...` |
| Redis | `paddock redis ...` |
| Site logs | `paddock logs <site> -n 100` |
| Scheduler | `paddock schedule ...` |
| Everything above, for assistants | `paddock mcp` (below) |

`paddock <command> --help` has the exact flags.

## MCP tools

`paddock mcp` wraps the feeds above for AI assistants. Setup, prompts and the security model are in [mcp.md](mcp.md).

Read-only (always on): `list_sites`, `read_logs`, `read_dumps`, `list_mail`, `read_mail`, `list_php`, `list_services`, `db_tables`, `db_query`, `get_queries`, `get_exceptions`, `get_requests`, `get_timeline`, `get_performance`, `get_pulse`, `get_traces`, `get_webhooks`, `get_mocks`, `get_outbound`, `get_cron`, `get_processes`, `get_flags`, `list_snapshots`, `get_loadtest`, `get_lighthouse`, `get_frontend`, `list_log_sources`, `read_log_source`, `get_storage`.

Also read-only and always on: the `api_*` read tools of the management API.

With `--allow-actions` or `--allow-manage`: `start_service`, `stop_service`, `restart_service`.

With `--allow-manage`: the `api_*` write tools.

With `--allow-actions`: `trigger_webhook`, `replay_webhook`, `mock_add`, `flags_set`, `flags_unset`, `run_loadtest`, `run_audit`, `snapshot_create`, `resolve_exception`.

With `--allow-tinker`: `tinker_run`, `tinker_complete`, `tinker_history`.
