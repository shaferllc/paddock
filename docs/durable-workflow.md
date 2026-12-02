# Durable Workflow with Paddock

[Durable Workflow](https://github.com/durable-workflow/workflow) (`durable-workflow/workflow`, formerly
`laravel-workflow/laravel-workflow`) runs durable, replayable workflows on Laravel's queues.
Paddock detects it in a linked site and checks the pieces that commonly go wrong locally.

## Setup flow (from the package README)

Requirements: PHP 8.2+, Laravel 12.72+ (or 13.41+ on PHP 8.3).

```bash
composer require durable-workflow/workflow:^2.0
# new v2-only app only, before the first migration (omits legacy v1 tables):
#   DW_V1_ENABLED=false
php artisan migrate
php artisan queue:work          # or Horizon
```

Paddock side:

```bash
paddock workflow status myapp     # what is installed, what is missing
paddock workflow env myapp        # diff of the suggested .env change
paddock workflow env myapp --write
paddock workflow up myapp         # prints the worker command; --run starts it
paddock workflow open myapp       # Waterline at <site-url>/waterline
```

Every command takes `--json` (global flag) for the GUI.

## What Paddock detects

- Package in `composer.json` / `composer.lock`: `durable-workflow/workflow`, or the legacy
  `laravel-workflow/laravel-workflow`. Locked version is reported.
- Published config: `config/workflows.php` (note the plural; the package does not need it published).
- Queue routing from `.env`: `QUEUE_CONNECTION`, and the optional `DW_V2_CONNECTION` / `DW_V2_QUEUE`
  (legacy `WORKFLOW_V2_*` spellings are honoured). With neither `DW_V2_*` set, workflows use the app's
  default connection and its `queue` (normally `default`).
- Waterline: `durable-workflow/waterline` in composer; "published" means `config/waterline.php` or
  `app/Providers/WaterlineServiceProvider.php` exists.
- Horizon (`laravel/horizon`) as an alternative worker supervisor.
- A running worker: a `php artisan queue:work|queue:listen|horizon` process whose working directory is the
  project (read-only `ps` + `lsof`).
- Unrun migrations: `php artisan migrate:status --json` (read-only; needs `vendor/`, `.env` and a reachable
  database; skipped by `paddock doctor` and by `status --no-probe`, since it boots the app).

## Worker command

Paddock plans the README's invocation:

```
php artisan queue:work <connection> --queue=<queue> --timeout=300
```

`retry_after` for that connection in `config/queue.php` must be above the timeout (the README uses 330).
A dedicated queue is **not** required; the README only suggests giving activities their own queue and
workers when you want a bounded activity timeout (`public ?string $queue = 'activities'` on the activity,
then `queue:work redis --queue=activities --timeout=60`). Paddock does not parse activity classes, so
for that layout run the second worker yourself. With Horizon installed the plan is `php artisan horizon`.

`paddock queue on|off|restart|status` is being built on another branch; until it lands,
`paddock workflow up --run` runs the worker in the foreground. When it lands, `up` should hand the plan's
argv/cwd/env to it (the plan is the `plan` object in `paddock workflow up --json`).

## .env plan

`paddock workflow env` only ever touches `QUEUE_CONNECTION`, and only when it is unset or `sync`
(jobs run inline, so nothing is durable):

- local Redis running: `QUEUE_CONNECTION=redis` (needs phpredis or `predis/predis`);
- otherwise `QUEUE_CONNECTION=database` (needs the jobs table).

Other keys, comments and ordering are preserved. A project already on `database`, `redis`, etc. is left
alone. No `WORKFLOW_*`/`DW_*` keys are written: none is required. Nothing is written without `--write`
(or `up --apply-env`). A `paddock wire` command does not exist yet; this planner is the piece to fold into it.

## Waterline

```bash
composer require durable-workflow/waterline
php artisan waterline:install
```

Served at `/waterline`; by default only in the `local` environment, otherwise the `viewWaterline` gate
decides. `paddock workflow open` opens it when the package is in composer, else prints these steps.
Detection is by composer files only (no `route:list`, which boots the app).

## Doctor

`paddock doctor` gains a **Workflows** category for each site that requires the package: sync queue (warn),
no worker (warn), Redis configured but down (warn), pending workflow migrations (warn, `status` only),
Waterline not installed (info).

## Standalone server

The language-neutral server (`durable-workflow/server`) is **Docker-only**: Compose files, a Helm chart and
the `durableworkflow/server` image. The 3.x server is a Rust program built via `Dockerfile.native`; its
GitHub releases carry only SBOMs, no downloadable binary, and the PHP server is retired. So Paddock does
not add it to the service catalog. Instead:

```bash
paddock workflow server-url              # start steps + proxy command
paddock proxy workflow-server 8080       # http://workflow-server.test
```

Start steps (from its README): download `docker-compose.published.yml`, `export DW_AUTH_TOKEN=...`,
`docker compose -f docker-compose.published.yml up -d --wait`, then `curl localhost:8080/api/health`.
The server is not needed for the embedded (Laravel) mode described above.
