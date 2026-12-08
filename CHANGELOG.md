# Changelog

All notable changes to Paddock are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

`paddock changelog` prints this file offline (it is embedded at build time).

## [Unreleased]

### Added

- A Dashboard, now the app's first screen (⌘0): what is running, what needs attention with the safe fixes, pinned and recently used sites, services with their switches, exceptions, mail and requests, running boxes and the last update check.
- Sites can be sorted by **Recently used** (the default: when each last served a request, from its access log, or was opened in the app) or **Name**, and pinned to the top. `paddock sites --json` gains `last_used`, and `--no-health` returns the list without checking health.
- The Sites screen shows the last known list at once and refreshes it in place; health, PHP versions and the setup check follow. Its three stacked cards are now one header with a "need a look" filter; the "You're all set" card is gone.
- `paddock sites --json` and `paddock health` no longer re-ask every installed PHP for its extensions every ten minutes: the answer is kept until the PHP binary or its ini files change.
- Podman next to Docker and OrbStack: `docker` and `sail` Tinker connections take `--engine podman`; `paddock podman status|start|ps|images|volumes` and a Podman tab under Services show the machine and what is on it; `paddock doctor` reports it. Containers can send dumps through `host.containers.internal`.
- Boxes run on Podman: `--backend podman` (app, API and MCP too), or `[boxes] backend = "podman"`; it is picked by itself only when it is the only engine. Needs a rootful Podman 6 machine on macOS. See `docs/boxes.md`.
- Guided tour (Debug > Walkthrough > Guided tour): Paddock opens every screen, tab, site panel, important dialog and daemon web page in turn, with a docked panel for marks (Good, Don't like, Missing, Broken) and comments. It resumes where you left off, only reads while it drives, and writes `~/.paddock/walkthrough-feedback.md`. Comment on any page with ⌘⇧M / Ctrl+Shift+M. See `docs/walkthrough.md`.
- Podman next to Docker and OrbStack: `docker` and `sail` Tinker connections take `--engine podman`; `paddock podman status|start|ps|images|volumes` and a Podman tab under Services show the machine and what is on it; `paddock doctor` reports it. Containers can send dumps through `host.containers.internal`. Boxes still need Docker.
- Empty boxes: `paddock box create --empty <name> [--runtime php|node|python|ruby|go|rust|base]` (also in the app, API and MCP) makes a fresh git workspace with no site; `keep --to <new folder>` saves it.
- Agent self-service: `paddock mcp --allow-boxes` (`mcp install --with-boxes`) offers only box tools. The agent's boxes are off or allow-list, hold nothing of yours, are limited and expire; sites need `paddock box allow <site>`. `box list` and the app show who made each box; `box audit` shows what agents did.
- Plugins (`paddock plugin`, Settings > Plugins, `docs/plugins.md`): a folder with `paddock-plugin.toml` can add commands (`paddock <plugin>:<command>`), hooks, scheduled jobs, MCP tools, static dashboard pages and site tabs, custom services (listed and wireable, not yet supervised) and project templates. Plugins run as you and are not sandboxed: nothing runs until you approve what it declares, any file change turns it off, git installs are pinned, and the API and MCP cannot install or approve. Three examples in `plugins/`.
- Sharing through ngrok, Expose or Pinggy (`paddock share on <site> --provider ...`, and the Sharing screen), next to Jetty and Cloudflare.
- `paddock import sail` (and **Import from Sail** in the app) links a Laravel Sail / docker compose project and copies its MySQL, MariaDB or PostgreSQL data into a Paddock service, reading the source only. The compose file is untrusted: you approve the plan first (`--approve` in scripts), only official database images run, and the `.env` gets a new `pdk_…` database user with a generated password, never `postgres`/`root`. Pinggy sharing runs `ssh` with no keys, agent or ssh config.
- Browser logs (`paddock browser-logs on <site>`, opt-in): console messages and JavaScript errors reach the debug stream, from local requests only.
- Worktree auto-start (`paddock worktree auto on <site>`, opt-in): a `git worktree add` is served as `<branch>.<site>.test` and gets the site's workers; repository-defined workers still wait for approval.
- Pause a site (`paddock pause` / `unpause`, or the switch in its panel): it answers 503 and everything Paddock runs for it stops, with settings kept.
- Workers: `paddock worker` and the site's Server tab keep any long-running command up per site, from `[workers]` in `paddock.toml` (same approval as repo actions) or typed by you, with a Stripe webhook listener preset (`paddock worker stripe`). See `docs/repo-commands.md`.
- Boxes: `paddock box` and a Boxes screen make a disposable, isolated copy of a site (code, runtime, redacted database copy, `<site>--<task>.test`) for a coding agent, with an enforced network mode (off, allow-list by default, open), capture through remote ingest, a kill switch, and a diff you can keep as a branch or discard. Also in the API and MCP. Needs Docker Engine 28+. See `docs/boxes.md`.
- New project templates: `paddock new --stack` and the New site gallery (grouped, searchable) add Symfony, Bedrock, Next.js, Nuxt, SvelteKit, Astro, Vite + React, NestJS, Django, FastAPI, Flask, Phoenix, a Go API, Rust (Axum) and .NET. Each uses the official scaffolder where there is one and Paddock's managed runtimes, then links and starts the site. Plans and `--dry-run` now show every command. See `docs/new-project.md`.
- `paddock new`: Laravel starter kits work without the global Laravel installer; a project folder Paddock created is removed when creating the project fails; the official `~/.laravel/bin/laravel` on your `PATH` is no longer mistaken for the Composer installer.
- Open in…: open a site or database in installed editors, terminals, database and git apps, browsers or Finder, from the site list and drawer, the database dialog, the command palette, or `paddock open <site> --in <app>`, with a saved default per category (`docs/open-in.md`).
- Management API: `/api/v1` on the daemon's loopback port, over sites, projects and groups, services, databases, PHP, extensions, runtimes, mail and health, with long operations as jobs and an OpenAPI document (`docs/openapi.json`). Needs a bearer token (`paddock api token`, `paddock api rotate`); destructive calls need a `confirm` naming the target.
- Dashboard at `http://127.0.0.1:9912/dashboard` that manages all of it through that API.
- Repo actions and project start/stop in the management API and dashboard, as jobs behind the same approval token as the CLI. MCP can run only what you already approved.
- MCP: `api_*` tools over the same API. Reads are always on; writes need `paddock mcp --allow-manage` (`mcp install --with-manage`).
- One-click project commands (`paddock repo`, `docs/repo-commands.md`): clone a git URL and run it, set up an existing checkout, start/stop a site or a whole project (services, dev server, queue worker), update (fast-forward only), reset the local database behind a snapshot, and per-site custom actions from `[actions]` in `paddock.toml` (`[run]` overrides setup/update/reset). Repository commands are shown and approved before they first run, and again when they change. `paddock doctor <site>` says why a site will not start. In the app: Clone repo, a start button on site rows, project commands in the site panel, Start all / Stop all in a project overview, live steps with a log and cancel.
- Services: Qdrant, Ollama (list and pull models, with confirmation), Kafka, Temporal (dev server and UI), Centrifugo, Keycloak and Neo4j, all loopback-only with generated per-instance credentials. Direct downloads are version-pinned and sha256-checked. pgvector can be enabled per database (`paddock db vector`). Gotenberg, Redpanda, LocalStack and Soketi are not supported; see docs/engines.md. These names are now built in, so a custom service with the same name needs renaming.
- Walkthrough: steps with automatic checks for the error page, exception replay, remote ingest and logs, projects and links, export and import, SQLite, the WordPress screen, remote page speed, Tinker languages, runtimes, PHP extensions, framework site types, queues and storage. A missing optional dependency now shows as skipped, and "Set up + run all" links the demo sites first and probes the step debugger.
- Tinker: Python, JavaScript/TypeScript, Ruby, Lua, Perl, Bash and SQL now run over SSH, Docker, Sail and Kubernetes connections, with SQL read-only by default. Compiled languages stay local.
- Automatic backups before data is destroyed: `service purge` moves the data folder to `~/.paddock/backups/purged` instead of erasing it; `db drop`, `db restore`, `service load`, `db drop-branch`/`prune` and `wp import` dump the database first. A failed backup stops the command, and the output says how to restore. See `docs/backups.md`.
- Your own php.ini settings for web requests, for every site or one: `paddock php ini list|set|unset [--site]`, and in the app under Runtimes -> PHP and each site's Server tab. See `docs/php-ini.md`.
- `paddock db shell [database] --engine --port` opens psql or mysql on a running server, and `paddock completions bash|zsh|fish` prints shell completions.
- `paddock service upgrade <name> <version>` (and Databases -> Upgrade version) moves a Postgres, MySQL or MariaDB instance to a newer installed version by dump and restore, checks every row count before switching, and keeps the old data for `paddock service rollback <name>`.
- `paddock doctor --fix` applies only the safe fixes; `paddock bug-report` writes a redacted report (no .env values, tokens or site names); `paddock cleanup` lists old automatic backups and oversized logs and removes them with `--apply`. All three are on the app's Health check screen. See `docs/support.md`.

### Changed

- **Security change for MCP:** `start_service`, `stop_service` and `restart_service` are no longer available by default; they need `--allow-manage` or `--allow-actions`. The `api_site_set_runtime`, `api_site_dev_start`, `api_site_dev_restart`, `api_site_queue`, `api_site_schedule` and `api_site_reverb` tools are gone: they start project code without approval (use `api_repo_start`).
- Tinker: running the same Go, Rust, Java or Swift code again reuses the build (from about 0.6-1 s to 0.04 s; Java about 0.12 s). Project-linked builds are always rebuilt.
- Tinker: autocomplete for Python, JavaScript/TypeScript and Ruby, from runtime introspection that never evaluates your code; project imports and framework boot only once the project is trusted. `paddock tinker complete --lang`.
- Tinker: magic comments (`?`, `time`, `!`) for Python, JavaScript/TypeScript and Ruby, Elixir highlighting in the editor, and snippets that remember their language (`paddock tinker snippet save --lang`).
- Tinker runs C# (.NET), and references the project's built assemblies once the project is trusted.
- Tinker shows queries for Node (`pg`, `mysql2`, `better-sqlite3`, so Knex, Drizzle, TypeORM and Sequelize on Postgres/MySQL), Rust (Diesel 2.2+, sqlx) and Elixir (Ecto), and log lines for Ruby (`Logger`, `Rails.logger`) and Node (winston). What is not covered is listed in `docs/tinker-protocol.md` section 12.
- Rust values are expandable when the project has `serde` and `serde_json`.

### Changed

- Tinker's build caches are capped (30 days unused, 5 GiB in total).

### Fixed

- `paddock stop`, `start`, `daemon …`, `setup`, `unsetup`, `takeover` and `untakeover` ignored `--config-dir` and could stop or replace the system service of your real home. With another home, `stop` and `status` now act only on that home's daemon and the rest refuse. A home override also no longer shares `XDG_RUNTIME_DIR`'s socket.
- Elixir in Tinker is now tested: `throw` and `exit` report an error, and a Mix run builds outside the project (rebar3 dependencies may still cache under `deps/`).
- Managed Ruby builds on Apple silicon with a leftover Intel Homebrew in `/usr/local` (the build now names its own OpenSSL), and no longer inherits rvm's gem variables.
- `paddock new --stack rails` installs and uses rails in the managed Ruby's own gems instead of whatever `rails` is on `PATH`.
- `paddock repo` runs installs with the project's pinned managed runtimes.
- A database left running by the previous daemon is restarted under the new one, instead of showing as stopped with its port in use.
- A timed-out or cancelled Tinker run over SSH, Docker or Sail no longer leaves its process running on the other side.
- The step debugger no longer receives Paddock's own php-fpm warm-up request.

## [0.6.0] - 2026-12-07

### Added

- Tinker speaks more than PHP: Python (Django, Flask, FastAPI), JavaScript and TypeScript (node, bun, deno), Ruby (Rails, Sinatra), Go, Rust, Java, Swift, Lua, Perl, Bash, SQL and (untested) Elixir, with the same structured results. `paddock tinker run --lang`, `paddock tinker languages`, a language picker in the app and on the web page. SQL is read-only unless writes are allowed (`--write`). Non-PHP code only touches a project after `paddock tinker trust <site>`. `docs/tinker-protocol.md` section 12, `docs/manual-tests/tinker-languages.md`.
- `paddock export` / `import-setup` carry each site's project, group and links. Import re-validates everything (http/https only, length caps, normalised names), skips and reports bad entries instead of failing, and never overwrites a project, group or link you already have. Old setup files still import.
- Real staging and production sites for three more tools (`docs/environments.md`, `docs/manual-tests/environments.md`): the page-speed audit (`paddock lighthouse <site> --env staging|production --i-own-this`, or `--url`; the page has an Environment menu and shows the target and its badge; `--full` runs the real Lighthouse with Chrome pinned to the checked address), webhook replay (`paddock webhooks replay <id> --env ... --preview`, then `--confirm-host <host>`; exact-request preview, the host typed back, cookies/authorization/forwarding headers always dropped, signatures only with `--keep-signatures`, 10 a minute, one audit line in the daemon log) and Live logs from a real app (`POST /ingest/logs` on the token-authenticated remote listener, masked and capped, shown with the environment badge and filter). The site's staging/production link or a typed URL is used; the name is resolved once, only public addresses are used and the connection goes to that address, so loopback, private and link-local targets are refused. Local stays the default for all three. Audit results are filed as `site@environment` and never keep a query string.
- Client kits ship logs to a remote ingest: Python `logging.Handler`, Go `slog` handler, Rust `tracing` layer, Node `log()`, PHP `paddock_log()` plus a Monolog handler, Ruby `Paddock::Logger` / `LogDevice`, using `PADDOCK_ENV`, `PADDOCK_INGEST_URL` and `PADDOCK_INGEST_TOKEN` (local behaviour unchanged). `bash clients/test.sh` checks the remote log post per language.

- Projects, groups and per-site links. `paddock project` and `paddock group` (list, add/assign, remove, rename, delete, show, all with `--json`) file sites under a client or product and an optional folder; `paddock links <site> set|add|unset|list|open|check` keeps production, staging, preview, repo, CI, monitoring, issue tracker, hosting, health-check URL, owner, notes and custom labelled links. URLs are http/https only (no `javascript:`, `data:`, credentials or spaces, 2048 characters), checked in the CLI, the daemon, when read back and in the app. Removing a site cleans up after it. The Sites screen groups by project or group with collapsible sections, project filter chips, `prod`/`staging` badges and a project overview; the site drawer gets a Links and environments editor. `docs/projects-and-links.md`, `docs/manual-tests/projects-and-links.md`.
- Environments and remote ingest (`docs/environments.md`): every captured event (dumps, queries, spans, Sentry events and exceptions, webhooks, mail, requests) carries a normalised `environment` (`local`, `staging`, `production` or a custom name), read from the payload, `X-Paddock-Env`, a Sentry event, or the OTLP `deployment.environment(.name)` resource attribute; the client kits send it from `PADDOCK_ENV`/`APP_ENV`. The viewers show an environment badge per row and an All/local/staging/production filter with counts, remembered per page; alerts name the environment and `PADDOCK_ALERT_ENVS` limits which ones alert. `paddock ingest enable|status|rotate|disable` is an opt-in, token-authenticated remote ingest for real staging and production apps: a per-environment 0600 token, a loopback-only listener (:9915) that serves only dumps, OTLP traces, Sentry envelopes and a health check (every viewer, admin and tinker route is a 404), constant-time token checks, size and rate limits, no browsers, and the token (not the payload) decides the environment; you bring your own tunnel (cloudflared, ssh -R). `paddock loadtest --url` takes a real http(s) site and refuses it without `--i-own-this` (30 s, 16 connections, a requests-per-second cap, a printed warning); the API client can call a real URL when "Allow a real site" is on. URLs with credentials are refused. A walkthrough step exercises the tagging. `docs/manual-tests/environments.md`.
- Framework site types: built-in presets with detection, loopback binding and host allow-lists for Rails (verified end to end on Rails 8.1 / Ruby 4.0), Sinatra, SvelteKit, Astro, Remix / React Router, NestJS, Deno and Fresh, Flask, Gin, Echo, Fiber, Chi, Axum, Actix, Rocket, Phoenix, Spring Boot and ASP.NET Core, next to the existing Next.js, Nuxt, Vite, Express-style, FastAPI, Django and Bun types. Detection markers may use one `*` in a filename (`*.csproj`). Django, FastAPI and Flask use a project `.venv`; Django gets `DJANGO_ALLOWED_HOSTS` and Rails `RAILS_DEVELOPMENT_HOSTS`. `paddock new <name> --stack rails` wraps `rails new` (database from a running service, `db:prepare` with its `DATABASE_URL`). A table in `docs/site-types.md`, per-framework clicks in `docs/manual-tests/frameworks.md`, and `clients/ruby/rails_initializer.rb` (requests, ActiveRecord queries and reported errors to the debug tools).
- Site processes now get `DUMPS_HOST`, `DUMPS_PORT`, `PADDOCK_TRACES_PORT` and `PADDOCK_SITE`, so the `clients/` kits work with no setup.

- Fix: a site's managed runtime (`paddock runtime`: `.ruby-version`, `.nvmrc`, `go.mod`, the default) is now first on `PATH` for its adapter process; before, the pin never reached the process and a login shell's `path_helper` put `/usr/bin` ahead of everything.
- Fix: the Ruby and Python clients' Sentry envelopes name their site, so errors no longer land under `sentry`; the Ruby client's stack parser reads Ruby 3.4 backtraces.
- More service engines (`docs/engines.md`, `docs/manual-tests/engines.md`): ClickHouse (Homebrew cask; HTTP 8123, native 9000), CockroachDB, SurrealDB, Elasticsearch, RabbitMQ (AMQP plus management port), NATS with JetStream, KeyDB (Redis-compatible, so the Redis viewer and `.env` keys apply) and InfluxDB 2. Install, ports, start arguments (loopback only), health probes, `.env` keys (`CLICKHOUSE_URL`, `DATABASE_URL` for CockroachDB, `SURREALDB_*`, `ELASTICSEARCH_URL`, `AMQP_URL`, `NATS_URL`, `INFLUXDB_*`), connection URLs and web UI links are table-driven in `catalog.rs`, all through Homebrew (no direct download). `paddock wire <site> rabbitmq|nats|clickhouse|surrealdb|influxdb` writes an engine's keys (never part of `all`); `search`, `redis` and `database` also pick Elasticsearch, KeyDB and CockroachDB. Only ClickHouse is started in the end-to-end tests; the others are covered by catalog table tests and are documented as untested here. Redpanda, Kafka, DragonflyDB and Neo4j are not offered (Linux-only or config-file-only; reasons in `docs/engines.md`).
- The Database viewer browses ClickHouse read-only (`clickhouse client` with `readonly=1`, time and byte caps, table functions and `SETTINGS` refused by the server and by the classifier) and SQLite files inside linked sites (`sqlite3 -safe -readonly`; a request names a file only by an id the daemon listed, confined to the site root, extension and header checked, symlinks never followed). Every other running engine is listed as connect-only, and the Connect tab now has Go, Rust, PHP, Node, Python and Ruby snippets, a web UI link and the `.env` block for each engine family. `paddock service connection --json` gains `browse` and `ui`.
- The Services screen lists the new engines (brokers under "Message brokers"), offers each running engine's web console, and says which engines the viewer cannot browse. Mock data and a Playwright spec cover it.
- `paddock service install <engine>@<version>` only accepts a version the catalog lists or digits and dots, before it is substituted into a Homebrew formula name or a download URL.

- PHP extensions per PHP version and per site (`docs/php-extensions.md`): `paddock php ext list|install|enable|disable|reset|doctor`. Installs go through Homebrew's `shivammathur/extensions` tap for an allow-list of extensions (redis, imagick, xdebug, swoole, mongodb, apcu, memcached, igbinary, msgpack, pcov, grpc, protobuf, yaml, ssh2, sqlsrv, pdo_sqlsrv, spx) as argv arrays, print what will run, and ask first (`--yes`, `--dry-run`). Enabling or disabling, for a whole PHP version or `--site <site>`, never edits Homebrew's ini files: a pool that differs from the system gets a private ini mirror with the extension masked or added, every change is checked with `php -m` and `php-fpm -t` before it is kept, and a site with an override gets its own php-fpm pool. `paddock php use` warns about site extensions the new version lacks; `ext doctor` names missing system libraries with the `brew install` fix. App: an Extensions panel on the site's Server tab and on Runtimes > PHP, with confirms. `docs/manual-tests/php-extensions.md`.
- Language runtimes and per-site versions (`docs/runtimes.md`): Python (python-build-standalone), Bun, Deno and Java (Temurin through the Adoptium API) join Go, Rust, Ruby and Node as managed runtimes under `~/.paddock/runtimes`, each with a vendor-published sha256 checked before anything is unpacked and downloads restricted to the vendor's own HTTPS host and repository. New `paddock runtime list|install|use|default|remove|which` (the old `paddock runtime <site> <runtime>` still works). Pins are read from `.python-version`, `runtime.txt`, `pyproject.toml` (`requires-python` ranges), `.bun-version`, `package.json` `packageManager`, `.dvmrc`, `.java-version`, `.sdkmanrc`, Gradle toolchains and Maven compiler settings, as well as the existing Go/Rust/Ruby/Node files; a project's `.venv` wins for `python`/`pip`. The daemon now gives every supervised site process (command adapters, Node dev servers) its own site's toolchains, with `GOROOT`/`GOTOOLCHAIN`, a per-Ruby `GEM_HOME`, `JAVA_HOME`, `VIRTUAL_ENV`, a stale `RUSTUP_TOOLCHAIN`/`GEM_PATH` dropped, so two sites can run different versions of the same language at once; the terminal shims gain `python pip bun bunx deno java javac jar jshell corepack` and the same variable handling. In the app, each language has a screen (default, remove, install with a confirm naming the source) and a site's Server tab has a Runtimes section showing each language the project uses, the resolved version and why, with a picker that pins (or installs, then pins). .NET and Elixir are documented as skipped. `docs/manual-tests/runtimes.md`.

- .NET and Elixir (with Erlang/OTP) join the managed runtimes (`docs/runtimes.md`, `docs/manual-tests/runtimes.md`). .NET installs the SDK tarball found through Microsoft's release-metadata JSON and checks the **sha512** it publishes before unpacking (a sha512 verifier next to the sha256 one); the `dotnet-install` script is never run. Elixir installs the precompiled zip (checksummed by the release's `.sha256sum`, else the GitHub asset digest) together with an Erlang/OTP macOS build from erlef/otp_builds (GitHub's sha256 asset digest), both verified before either is unpacked, as one install; Elixir with Erlang is macOS only. Downloads are held to Microsoft's CDN, `elixir-lang/elixir` and `erlef/otp_builds` with the same refusals as the other languages (escaped dots and slashes, userinfo, ports, other hosts). Pins: `global.json` `sdk.version` (with `rollForward`) and `mix.exs` `elixir: "~> 1.17"`, or `paddock.toml`. A site process gets `DOTNET_ROOT`, or `MIX_HOME`/`HEX_HOME` inside the Elixir install with Erlang's `bin` on `PATH`; telemetry opt-out is left to you. `paddock runtime ... dotnet|elixir`, shims for `dotnet elixir iex mix elixirc`, the Runtimes screens and each site's Runtimes block cover both. Replaces the two entries under "Not included" in the previous runtimes note.

- `paddock studio <site>`: detects the site's ORM or data tool (Prisma, Drizzle, Django, Rails, Laravel, Diesel, SeaORM, sqlx, golang-migrate, sqlc, ent, GORM, Phoenix/Ecto) from its files and prints the exact command plus the environment that points it at the site's Paddock database. `--run` starts only Prisma Studio, Drizzle Studio, Django `dbshell`, Rails `dbconsole` and `artisan db`, as an argv array in the site directory; migrations and generators are print-only. `docs/manual-tests/studio.md`.

- A WordPress panel in the app's site drawer (Server tab): layout, multisite kind, PHP limits, what `wire` has set up, Wire database/mail/everything, the cron switch, a confirmed database import with progress, wp-admin, debug.log in Live logs and a read-only wp-cli box (allow-listed in the app). `paddock wp status <site>` prints the same facts as JSON.
- WordPress, end to end (`docs/wordpress.md`): classic, Bedrock and core-in-`wordpress/` layouts are detected (label `WordPress`; stack `Bedrock`, `Multisite`) with the right document root, and WordPress requests get WP-sized PHP limits (256M uploads and posts, 512M memory, 120 s). `paddock wire <site> wordpress|database|mail --apply` now writes a marked, reversible block of `define()`s into `wp-config.php` (DB from the MySQL/MariaDB service, `WP_HOME`/`WP_SITEURL` https, `WP_DEBUG` + `WP_DEBUG_LOG`, `DISABLE_WP_CRON`; Bedrock gets `.env` keys), installs a `mu-plugin` that sends `wp_mail()` to the mail catcher and trusts `X-Forwarded-Proto`, keeps backups out of the served folder, and `--remove` undoes it. WordPress cron runs on the Paddock scheduler (`wp cron event run --due-now`) and shows in the Cron monitor with the site's events. `wp-content/debug.log` is a Live logs source and feeds Exceptions (fatals, warnings, database errors with stack frames). New `paddock wp <site> -- <wp-cli args>` (the site's PHP, the right directory, `--path`/`--url`) and `paddock wp import <site> <dump.sql|.sql.gz|url>` (imports, reads the dump's own URL, `search-replace`s it including serialized data). Subdomain networks get wildcard domains; subdirectory networks resolve `/sub/wp-admin/...`. `scripts/seed-wordpress.sh`, `docs/manual-tests/wordpress.md`, and a WordPress step in the Debug walkthrough.
- Static files are streamed with `Range` support (206/416, `Accept-Ranges`) and more MIME types (video, audio, avif, fonts, office files), for every site; `*.log`/`*.bak`/`*.sql` under a WordPress `wp-content` answer 404.

- MCP: `paddock mcp` now exposes the debug tools to AI assistants: 20 read-only tools (`get_queries` with N+1 and slowest SQL, `get_exceptions`, `get_requests`, `get_timeline`, `get_performance`, `get_pulse`, `get_traces`, `get_webhooks`, `get_mocks`, `get_outbound`, `get_cron`, `get_processes`, `get_flags`, `list_snapshots`, `get_loadtest`, `get_lighthouse`, `get_frontend`, `list_log_sources`/`read_log_source`, `get_storage`) returning compact, size-capped, secret-masked output, and, only with the new `--allow-actions` flag (`paddock mcp install --with-actions`, asks to confirm), tools that change local state: `trigger_webhook`, `replay_webhook`, `mock_add`, `flags_set`/`flags_unset`, `run_loadtest` (30 s, 32 connections), `run_audit`, `snapshot_create`, `resolve_exception`. Acting calls use the daemon token from `~/.paddock/run/tinker-token` and never print it; with the daemon down a tool returns a clear error. New docs: `docs/api.md` (the daemon's local HTTP API), `docs/mcp.md`, `docs/manual-tests/mcp.md` and `scripts/smoke-mcp.sh`.
- MinIO as a local S3 service (`paddock service create files --engine minio`): API plus console port, a direct macOS download (Homebrew as fallback), Laravel/Flysystem `AWS_*` variables including `AWS_ENDPOINT_URL` in `paddock service connection`, `paddock minio bucket create|list`, and a Storage page at `http://127.0.0.1:9912/storage` that browses buckets and objects of MinIO and RustFS read-only (SigV4 in Rust, prefix navigation, size and date, token-gated download). LocalStack is not offered: it needs Docker.
- API client and OpenAPI browser at `http://127.0.0.1:9912/api`: saved requests and collections as plain 0600 JSON under `~/.paddock/api/<collection>/`, per-collection variables with an environment switcher (`{{base}}`, `{{token}}`; secret ones are masked and never kept in history or copied curl), JSON/form/raw bodies, a response viewer (pretty JSON/HTML, headers, time, size, copy as curl, save as example), and sending only to your registry sites through the proxy (token required). For a site that serves `openapi.json`/`swagger.json` it lists operations by tag with schemas and a Try it that pre-fills the client, and can write a `paddock mock` from the spec (token required). JSON specs only.
- Cron monitor at `http://127.0.0.1:9912/cron` (Healthchecks-style): each site's scheduler (`paddock schedule`) with its `schedule:list` tasks, plus ping-fed jobs: a script `curl`s `/cron/ping/<slug>[/start|/fail]` (loopback only, no token, at most 256 jobs, 8 KB bodies) to report start, success or failure with a duration. Every job keeps its last 50 runs (output tail capped at 8 KB, secret-looking values masked, `~/.paddock/state/cron.json`, 0600), last/next run, a failure streak, and missed-run detection from the scheduler's every-minute cadence or a cron expression you set on a ping job; "Run now", cadence and forget need the token. Live logs now also tail supervised dev-server, queue-worker, scheduler and Reverb logs, the daemon's own log, and the newest three `*.log`/`*.jsonl` files in a project's `log/`, `logs/`, `storage/logs/` and `tmp/` (never outside the site root), detect JSON lines (level, message and time from pino, winston, structlog and friends), mask secret-looking values, and can merge up to 8 sources by time.
- Processes at `http://127.0.0.1:9912/processes`: a sampler in the daemon records CPU%, RSS and thread count of every process it supervises (php-fpm, dev servers, queue workers, services; `ps` plus libproc or `/proc`, no new dependency; 1 s tick while the page is open, 10 s otherwise, 15 minutes in a bounded ring) with top consumers, per-site and per-process sparklines, a process tree, uptime and restart counts, and masked command lines. A Prometheus scrape view parses a site's or loopback port's `/metrics` (bounded) into a table with counter rates and history graphs. Profiling helpers detect py-spy, rbspy, node, Go pprof, Xdebug/SPX/XHProf and `sample`/`perf`, show the exact command for each process, and (token required, 30 s cap, nothing needing sudo) run `sample`, py-spy or a pprof fetch into `~/.paddock/state/profiles/` (0600, newest 30 / 64 MB) with a download link and an inline-SVG flame graph for collapsed stacks.
- Debug > Walkthrough: a guided, resumable test of every debug tool from inside the app. Each step has Do and Expect text, one-click demo-data actions (allow-listed, run natively), an automatic check that reads the daemon's feeds and says "expected X, saw Y", Pass/Fail/Skip, looks/works/useful ratings and notes. Run all checks gives a smoke-test table; results save to `~/.paddock/state/walkthrough.json`; Copy report produces a markdown table for feedback.
- Feature flags and Snapshots pages move to the shared viewer design: flags grouped by site with inline add rows and on/off switches, snapshots with badges and inline restore/delete confirmation instead of browser dialogs.
- Request timeline at `http://127.0.0.1:9912/timeline`: pick a request and see its queries (with duplicates flagged), exceptions, mail, queued jobs, dumps and timers on one waterfall, stitched from data Paddock already holds (by request id, else by time window), with deep links into each tool and a Copy for AI export that leaves out bindings and secrets.
- Traces and Sentry at `http://127.0.0.1:9912/traces`: a loopback receiver on port 4318 (`PADDOCK_TRACES_PORT`) takes OTLP/HTTP JSON at `/v1/traces` (no protobuf) and Sentry envelopes at `/api/<id>/envelope/`, so an app can set its DSN to `http://paddock@127.0.0.1:4318/1` with no code change. Waterfall with service lanes and red error spans, an attributes panel, and Sentry errors (stack traces, breadcrumbs, tags) and transactions; 1 MB per request, 500 spans and 500 events kept in memory. `paddock traces url` and `paddock traces open`; Clear needs the access token.
- Database browser: `http://127.0.0.1:9912/database` (and a Debug tools card) browses the local Postgres/MySQL/MariaDB services: databases, tables with row estimates, columns, indexes, paginated and sortable rows (200 per page max, long cells cut, secret-looking columns masked without the token) and a read-only SQL runner (access token, one SELECT/SHOW/DESCRIBE/EXPLAIN/WITH statement checked by a tokenizer, read-only role and session, 10 s limit, 500 rows, copy as CSV/JSON). No ORM-studio launchers.
- Pulse at `http://127.0.0.1:9912/pulse` keeps the Performance rollups over time (hourly buckets, 7 days, `~/.paddock/state/pulse.json`, 0600): slowest routes, heaviest endpoints and costliest queries over the last 1 h / 24 h / 7 d, request-rate and p95 sparklines and error rate by status class per site, and this-hour-vs-previous trends. Page speed at `/lighthouse` audits a local site through the proxy without Lighthouse (TTFB, HTML and asset sizes, compression, cache and security headers, viewport/title/description, render-blocking scripts, image alt and size, http to https) into a 0-100 score with itemised findings, the last 20 runs per site and a diff against the previous run; if `lighthouse` is installed, a token-gated button runs the full one headless (90 s cap).
- Debug tool pages Webhooks, Frontend and Load test move to the shared viewer design, and the tools hub becomes a searchable launchpad with status hints.
- Mail inbox at `http://127.0.0.1:9912/mail`: search and mailbox filter, sandboxed HTML preview (no scripts, remote images blocked unless toggled), text, headers, source, attachment download and delete/clear (token), a local-only link check and basic HTML checks (missing alt, no plain-text part).
- Frontend page at `http://127.0.0.1:9912/frontend`: per-site dev-server status (port, uptime, restarts), recent output with HMR/compile lines highlighted and Vite/esbuild/webpack/tsc errors parsed to file:line, token-gated restart, and a read-only production bundle report (largest assets first, estimated gzip, diff against a baseline saved in `~/.paddock/state`).
- Webhook test events: `paddock webhooks trigger <site> <provider> <event> [--secret ...] [--path /webhook]` and a "Test events" panel on the Webhooks page send realistic sample payloads (Stripe payment_intent.succeeded, charge.refunded, checkout.session.completed, invoice.paid, customer.subscription.updated; GitHub push, pull_request, issues; Shopify orders/create, products/update), correctly signed with a secret you supply (never stored), to a local site through the proxy.
- Requests, Live logs and Performance pages redesigned on the shared design system: site picker with active-site chips instead of a checkbox wall, list/detail with headers/body tabs, segmented filters, sortable timings, real empty states, keyboard shortcuts and a live/paused indicator.
- Redesigned Redis (key tree, per-type value viewer), Mocks (mock list with routes table, chaos settings, filtered request log, record panel) and Web Tinker (line-numbered editor, timed output, run history) pages on the shared viewer design system.
- Mail, Queues and Dumps pages redesigned on the shared design system: list/detail split, segmented filters, site picker, real empty states, keyboard shortcuts and a live indicator; dump cards stay color-coded.
- Query inspector and Exceptions pages redesigned on the shared viewer design system (list/detail split, site picker, segmented filters, live status bar, empty states). Query inspector: filter by text, site, route or slow-only; per-request waterfall; duplicate-query grouping (daemon-stamped `shape`); copy as SQL with bindings inlined, copy for AI, JSON export, pause/clear and keyboard shortcuts. No EXPLAIN (the daemon holds no site DB credentials).
- Richer Exceptions page (stack frames with vendor frames collapsed, open-in-editor links limited to the site's own files, resolve/ignore saved in `~/.paddock/state`, 24h sparkline, site/level/search filters, "Copy for AI") and a read-only Live logs page at `http://127.0.0.1:9912/logs` tailing Laravel and php-fpm logs.
- Webhooks and Mocks, much richer: the inbox verifies Stripe and GitHub signatures against a secret you paste (kept in the page only), pretty-prints JSON/form/XML with search, diffs two deliveries, edits and re-signs before replay, pins, and exports as curl or JSON. Mocks gain latency ranges, failure injection (error %, reset, timeout), `{{path.id}}`/`{{query.x}}`/`{{header.x}}`/`{{now}}`/`{{uuid}}` response templates, per-mock request counts and last request, and a record mode that saves one real response as a route (`paddock mock add --delay-max-ms/--fail-pct/--fail-mode/--template`, `paddock mock open`).
- Debug tools in the desktop app: Debug > Tools, the tray's "Debug tools" menu and the command palette open the daemon's Query inspector, Exceptions, Performance, Webhooks, API mocks, Redis and Web Tinker pages in their own native windows (the access token is read in Rust and passed in the URL fragment), with live counts on the cards.
- Webhook inbox: `paddock webhooks url|list|open|share` captures Stripe/GitHub/... webhooks on `127.0.0.1:9913/h/<name>`, shows them at `http://127.0.0.1:9912/webhooks` and replays them to a local site; `share` tunnels only the capture port. See `docs/webhooks.md`.
- Dumps page: `http://127.0.0.1:9912/dumps-view` (Debug tools card) shows dumps with colors, labels, collapsible trees, search, grouping, `measure` timers, screens, copy as JSON, and a real pause (`pause: true` holds the posting request until Continue, token required, 60 s max). Ingest is unchanged; client snippets in `docs/dumps-view.md`.
- Site snapshots can now hold your uncommitted files (`paddock snapshot create --files`), record the branch and commit, and be cloned into a new linked site (`paddock snapshot clone <site> --as <name>`); `restore` asks for confirmation (`--yes` to skip) and always takes a `pre-restore` snapshot first. Database dumps and restores now stream to and from disk instead of loading into memory, and dumps/uncommitted files over the size cap are refused. A read-only list with token-gated create/restore/delete lives at `http://127.0.0.1:9912/snapshots`.
- Requests inspector: `http://127.0.0.1:9912/requests` (and a Debug tools card/tray entry) shows requests the proxy serves to sites with capture on: filters, search, copy as curl, secrets masked unless revealed with the access token, and token-gated replay to the local site. Ring is now 500 per site; request bodies are kept only for small text bodies and only while body capture is on (`paddock requests on` turns it on).
- Queues dashboard: `http://127.0.0.1:9912/queues` (and a Debug tools card) shows per-site pending/processing/delayed/failed counts, redacted job previews and failed-job detail for Laravel (redis or database), Sidekiq and BullMQ sites, detected from the project files. Read-only unless opened with the access token, which enables retry, delete and confirmed flush of failed jobs.
- Outbound proxy: `paddock outbound url|on|off <site>|status|open` and a page at `http://127.0.0.1:9912/outbound` show what your local apps send to third parties through a loopback-only proxy (`PADDOCK_OUTBOUND_PORT`, default 9914). Opted-in sites get `PADDOCK_OUTBOUND_PROXY`/`HTTP(S)_PROXY` in their PHP params; plain http is recorded (secrets masked), https tunnels show host/bytes/timing, and a per-host token-gated "Inspect" decrypts with the local CA. Copy as curl, and "mock this" turns a response into a `paddock mock` route. Never connects to loopback/private targets; capped. See `docs/outbound.md`.
- Load test: `paddock loadtest <site> [path] --duration 10 --concurrency 8` and a page at `http://127.0.0.1:9912/loadtest` drive a local site through the proxy (real Host and TLS; capped at 60 s and 64 connections; registry sites only). Live latency graph, rps, p50/p95/p99, error counts, status histogram, and the last 8 runs to compare. Starting from the page needs the access token.
- Feature flags: `paddock flags list|set|unset|on|off [site] [--branch B]` and a `/flags` page (Debug tools) set per-site, per-branch toggles stored in `~/.paddock/flags.json` and injected into the site's PHP requests as `PADDOCK_FLAG_<NAME>` on the next request, never written to the project's `.env`. See `docs/flags.md`.
- Cache browser for the local Redis/Valkey instances: `paddock redis instances|keys|get|stats|del|open` and a page at `http://127.0.0.1:9912/redis` (keys by SCAN, types, TTLs, hit rate, memory). Only the daemon's own running instances are reachable; values are capped at 64 KB and collections at 200 elements; deleting needs `--yes` / the access token.
- `paddock domains`: give a site extra names (`shop`, `api.blog.test`, `*.cdn`) and turn on `*.<site>.<suffix>` subdomains. Names that would shadow another site are refused, and hosts-file mode lists them in `/etc/hosts`. See `docs/domains.md`.
- N+1 and slow-query detector: one pure detector (`paddock-core::querydetect`) groups queries by site and request, flags a shape run 10+ times in a request, and any query over 100 ms. The daemon's N+1 alerts now come from it (package `n1` events are de-duplicated against it), and `paddock queries findings [--site X] [--json]` lists what it finds in the recent query events. Thresholds live in an optional `[detector]` table in `~/.paddock/config.toml` (`n1_min_repeats`, `slow_query_ms`, `slow_route_floor_ms`, `slow_route_factor`; clamped; read at daemon start).
- `paddock mock list|add|import|rm|log`: serve canned third-party APIs (Stripe, etc.) at `<name>.mock.test` from `~/.paddock/mocks/<name>.toml`, with `:param`/`*` paths, header/query matchers, a latency knob, OpenAPI 3 (JSON) import and a request log at `http://127.0.0.1:9912/mocks`. See `docs/mocks.md`.
- Branch-aware databases now work on MySQL/MariaDB as well as Postgres (the engine is detected from the port; switches move tables with `RENAME TABLE`, base tables only), and `paddock db prune <site>` drops parked databases whose git branch is gone.
- Web Tinker: `paddock tinker --web` opens a browser REPL (runs through the Tinker engine, so drivers and the project trust gate apply). Guarded by a per-daemon secret token, a Host/Origin check and a CSP.
- Exceptions inbox at `http://127.0.0.1:9912/exceptions`: errors from each site's `storage/logs/laravel*.log` grouped by fingerprint (count, first/last seen, latest stack trace). A new exception raises an alert; no app package needed.
- Performance dashboard at `http://127.0.0.1:9912/performance`: per-route latency (avg, p50, p95, max) and the costliest query shapes, rolled up from request and query events since the daemon started. Memory is bounded.
- `paddock audit [site]`: a security check of one project (committed or world-readable `.env`, debug on in production, blank `APP_KEY`, secrets served from the web root), same report format and `--json` as `doctor`.
- Query inspector at `http://127.0.0.1:9912/queries`: live query timings, slow and N+1 flags, a repeated-query rollup and a per-request filter.
- Notifications: the daemon flags failed jobs, N+1 queries and routes much slower than their own baseline; the app posts them as macOS notifications.
- The dumps receiver refuses ingest requests that carry an `Origin` header, so a web page can't plant payloads.
- `paddock wire <site> [mail|s3|redis|cache|search|database|all]`: preview (default) or apply (`--apply`) the `.env` keys that point a site at the running local services and the mail catcher, with secrets masked and a `.env.paddock.bak` backup.
- `paddock changelog [--json] [--since VERSION]` and `paddock update [check|channel stable|beta]`. Update checks only read the GitHub Releases API; nothing is downloaded or run.
- `[[services.custom]]` in `~/.paddock/config.toml`: declare your own service (name, versions, port, start command, health check, env keys). Validated and listed by `paddock services custom`; supervision by the daemon is not wired up yet.
- Docs: `docs/site-types.md` (adapter TOML schema with Go, Python, Ruby and Rust examples) and `docs/cli.md` (generated by `docs/gen-cli.sh`).
- Herd-style simple UI: 8-item sidebar, Runtimes hub, "Get started" onboarding and Shortcuts.
- Paddock icon (fenced square with an open gate and a dot) and a menu-bar template icon.
- Official Laravel Go and Laravel Rust, Goravel, Ruskit and Renox as site types, with daemon and CLI support.
- Site types as data: adapters (`[adapters.<name>]`) with built-in presets for Rust, Go, Python, Ruby and Bun, on-demand process sites and generic proxy options.
- Catalog-driven service engines (Postgres, MySQL, MariaDB, Redis, Valkey, Mongo, Meilisearch, Typesense, RustFS/MinIO, OpenSearch, Memcached), `create-db`, and Laravel-shaped `.env` variables per service.
- `paddock import <tool>` and a read-only database browser backend.
- `paddock mcp` server and client installer; per-worktree `.test` subdomains.
- Tauri 2 cross-platform desktop app that drives the CLI.
- Windows support groundwork: a `PlatformOps` trait, named-pipe control channel and a php-cgi worker pool; Linux systemd socket activation for :80/:443.
- Optional `dply` cargo feature: build with `--no-default-features` for a purely local tool.

### Changed

- Renamed from "dply local" / `dpl` to Paddock (`paddock`, `pdk`, `paddockd`, data dir `~/.paddock`). Existing `dpl` installs migrate automatically; the `dpl` shim and `DPL_*` environment variables keep working with a deprecation note.
- Relicensed under MIT OR Apache-2.0 with community files (code of conduct, contributing, security policy) and CI.
- Linking a project now suggests an adapter instead of enabling one automatically.
- The app finds the CLI in app-owned, absolute locations and bundles `paddock`, `paddockd` and `paddock-helper` next to the app executable.

### Fixed

- Sites that configure only `DATABASE_URL` (mysql://, postgres://, postgresql://, percent-encoded passwords, query params) are now seen by branch-aware databases, `db share`/`unshare` (only that key is rewritten) and `db test` (prints the site's own URL pointed at the test database).
- Postgres `db export --redact` and its row counts now cover every user schema (schema-qualified, both parts quoted), plus citext/varchar/text/char columns; the refuse-if-a-secret-column-is-unscrubbed guard also looks across schemas.
- The app refreshes daemon health on focus and while hidden, closes the site drawer on navigation, and ignores empty placeholder binaries when locating the CLI.
- Windows: the php-cgi pool's semaphore is closed on kill and the real DNS port is shown in the resolver hint.
- Typesense no longer enables CORS.

### Security

- Read-only database queries are enforced in the daemon (not just the CLI) and run as a least-privilege role.
- `.env`, MCP config temp files and database dumps are created exclusively with private modes.
- Root-run launchd no longer opens the daemon's logs.

## [0.5.3] - 2026-08-08

### Added

- `share` runs the Jetty CLI through `cpx` when none is installed.

## [0.5.2] - 2026-08-08

### Fixed

- Repaired the GUI Share button and made `doctor` findings actionable.

## [0.5.1] - 2026-08-08

### Added

- `share`: give a site a permanent public URL through a Jetty tunnel.
- php-fpm pools are observable, controllable and self-healing.

## [0.5.0] - 2026-08-07

### Added

- Octane servers are supervised and reloaded on change.
- Package-manager fan-out across sites (filterable by tag and project type), supervised dev servers (with followable logs in the terminal and the app), and tags with rename and delete across the fleet.
- Richer detection: the Laravel stack (Filament, Inertia, Livewire, Nova), not just the framework.
- Sparkle self-updates in the macOS app (EdDSA signed).
- Keel Cloud integration in the CLI and app.
- Related sites and related packages on each site in the app.
- The dev-server script can be carried in the committed team config.

### Changed

- The daemon reconciles incrementally, so single-site changes no longer cost a whole-fleet pass.
- Relicensed to proprietary terms, distributed through Chandlery (2026-07-23); superseded by the dual MIT/Apache-2.0 license listed under Unreleased.
- The app ships the CLI, daemon and helper inside the bundle and is signed accordingly; release verification checks the bundle that ships.

### Fixed

- php-fpm workers no longer leak when a master is retired.

## [0.4.1] - 2026-07-15

### Added

- Committable team config (`dpl.toml`, now `paddock.toml`) and `up`.

### Fixed

- App search-index expression split to avoid a type-checker timeout in CI.

## [0.4.0] - 2026-07-15

### Added

- Branch-aware databases: `db attach`, `switch`, `branches`, auto-switch on `git checkout`, and a Database section in the app.
- Per-site project notes and a richer dumps panel (copy, search, dedup).

### Changed

- Faster app refreshes and per-site repository metadata caching in the daemon.

## [0.3.0] - 2026-07-10

### Added

- `preload`: opcache preload per site.
- App icon matches the site logo.

### Changed

- Event-driven log tailing instead of polling; warmer php-fpm workers.

## [0.2.1] - 2026-07-10

### Added

- macOS DMG built on tag and published to Releases.

## [0.2.0] - 2026-07-10

### Added

- `tinker`: a Laravel REPL on a site's pinned PHP.
- Per-project Node versions via fnm/nvm.
- Built-in SPX flame-graph profiler, one click per site.
- `.localhost` as a native TLD (no resolver, no sudo).
- Live request traffic log and a System panel in the app.
- Per-site Xdebug modes, per-site mailboxes for the mail catcher (MIME parsing, HTML preview with remote content blocked, attachments), proxy runtimes, a PHP and extension manager, `doctor`, `parity` and Valet import.

### Fixed

- `http` redirects to `https` for secure sites.
- libpq GSSAPI disabled to stop pgsql worker segfaults.
- Homebrew tools are resolved when PATH is launchd's minimal one.
