# Site types and custom services

Paddock serves a project as a `.test` site by one of three means: PHP over
FastCGI, a PHP Octane server, or an **adapter**: a site type written as data.
An adapter says "run this command, wait until it listens, forward the `.test`
host to it, stop it when nobody visits for a while". A new language or
framework is a few lines of TOML, not a code change.

Adapters live in `~/.paddock/config.toml` under `[adapters.<name>]`. A user
adapter with the same name as a built-in replaces it (the whole table, not
field by field). `paddock adapters` lists everything that is defined.

Detection only ever **suggests** a site type when you link a project. Enable
one with:

```sh
paddock adapter set <site> <name>     # use this site type
paddock adapter clear <site>          # back to automatic
```

## Schema

Every field except `command` is optional. Source of truth:
`crates/paddock-core/src/adapter.rs`.

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `label` | string | `""` | Name shown in `paddock adapters`. |
| `priority` | integer | `0` | Higher wins when several adapters detect the same project. Ties break by name. |
| `command` | string | required | Shell command that starts the app. Tokens: `{port}`, `{site}`, `{path}`. `PORT` is always exported too. |
| `port` | integer | daemon picks a free one | Fixed upstream port, for apps that cannot be told one. |
| `idle_timeout` | seconds | `1800` | Stop the process after this long without a request. `0` = never. |
| `env` | table | `{}` | Extra environment for the process (same tokens as `command`). |
| `ready` | string | `"tcp"` | How to tell it is up: `"tcp"` (port accepts a connection), `"http:/health"` (any HTTP answer), or `"log:Listening on"` (the process printed this text). |
| `progress` | string | `"none"` | Teach the "starting..." page to read build output: `"cargo"` or `"go"`. |
| `db` | string | none | Default database engine; informational (`postgres`, `mysql`, ...). |
| `db_env` | string | `""` | Hand the site a local database when its `.env` has none: `"dotenv"` (`DB_*`), `"url"` (`DATABASE_URL`) or `"url+conn"` (`DATABASE_URL` plus `DB_CONNECTION`). Empty = never. |
| `install` | string | none | Hint shown when the tooling is missing. |

`[adapters.<name>.detect]` decides which projects the adapter is suggested for.
**An adapter with an empty `detect` never matches**, so a half-written entry
cannot hijack every site.

| Field | Meaning |
| --- | --- |
| `files` | Paths that must **all** exist in the project root. |
| `any` | If non-empty, **at least one** marker must hold. Each marker is `{ file = "..." }` (the file exists) or `{ file = "...", text = "..." }` (it exists and contains the text, case-insensitive). |

The name may use letters, digits, `-` and `_`.

## Examples

Paste into `~/.paddock/config.toml`. Each block is parsed by the unit tests, so
they stay valid.

### Go (a plain `net/http` service)

```toml
[adapters.go-http]
label = "Go (go run)"
priority = 10
command = "go run . --addr 127.0.0.1:{port}"
progress = "go"
ready = "http:/healthz"
idle_timeout = 900
install = "paddock go install"

[adapters.go-http.detect]
files = ["go.mod", "main.go"]
any = [{ file = "main.go", text = "net/http" }]
```

### Python (Flask)

```toml
[adapters.flask]
label = "Flask"
command = "python3 -m flask --app app run --port {port}"
ready = "tcp"
install = "pip install flask"

[adapters.flask.env]
FLASK_DEBUG = "1"

[adapters.flask.detect]
files = ["app.py"]
any = [
  { file = "requirements.txt", text = "flask" },
  { file = "pyproject.toml", text = "flask" },
]
```

### Ruby (Sinatra, fixed port)

```toml
[adapters.sinatra]
label = "Sinatra"
command = "bundle exec ruby app.rb -p 4567"
port = 4567
install = "brew install ruby"

[adapters.sinatra.detect]
files = ["Gemfile", "app.rb"]
any = [{ file = "Gemfile", text = "sinatra" }]
```

### Rust (Axum, with a database)

```toml
[adapters.axum]
label = "Axum"
priority = 10
command = "cargo run"
progress = "cargo"
ready = "log:listening on"
db = "postgres"
db_env = "url"
idle_timeout = 3600

[adapters.axum.env]
BIND_ADDR = "127.0.0.1:{port}"

[adapters.axum.detect]
files = ["Cargo.toml"]
any = [{ file = "Cargo.toml", text = "axum" }]
```

`paddock` hands the app `DATABASE_URL` (from the local Postgres) only when the
project's `.env` has none of its own, or still has the installer default.

## Built-in framework types

`paddock adapters` lists them all. The table is checked by
`adapter::tests::every_framework_is_detected_and_binds_loopback_on_its_port`
(one fixture project per row). "Host" is what the framework needs so it accepts
`<site>.test`; Paddock forwards the original `Host` header, like Valet.

| Type | Detected by | Command | Host / bind | DB env |
| --- | --- | --- | --- | --- |
| `rails` | `Gemfile` + `config/application.rb` | `bin/rails server -b 127.0.0.1 -p {port}` | `.test` is in Rails' dev allow-list; `RAILS_DEVELOPMENT_HOSTS` is set too | `rails`: `DATABASE_URL` (`postgresql://`/`mysql2://`) only for `pg`/`mysql2`/`trilogy` Gemfiles |
| `sinatra` | `Gemfile` mentions sinatra | `rackup` (config.ru) or `ruby app.rb -o 127.0.0.1` | Sinatra 4.1+ allows `.test` in development | none |
| `rack` | `Gemfile` + `config.ru` | `rackup --host 127.0.0.1` | none | none |
| `nextjs` | `"next"` in package.json | `<pm> run dev -- --port --hostname 127.0.0.1` | add `allowedDevOrigins: ["*.test"]` to `next.config` (Next 15.2+ warns about cross-origin dev requests) | none |
| `nuxt`, `vite` | `"nuxt"`, `"vite"` | `--host 127.0.0.1 --port {port}` | `__VITE_ADDITIONAL_SERVER_ALLOWED_HOSTS` | none |
| `sveltekit` | `"@sveltejs/kit"` | same, `--strictPort` | same variable | none |
| `astro` | `"astro"` | same | same variable | none |
| `remix` | `"@remix-run/dev"` or `"@react-router/dev"` | same | same variable | none |
| `nestjs` | `"@nestjs/core"` | `<pm> run start:dev` | reads `PORT`; `HOST` exported | none |
| `node-server` | `express`, `fastify`, `koa`, `hono` | `<pm> run dev` (else `start`) | reads `PORT`; `HOST` exported | none |
| `fresh`, `deno` | `deno.json(c)` (mentions `fresh` for Fresh) | `deno task dev` | reads `PORT`/`HOST`; Fresh 1.x ignores `PORT` (needs a custom adapter with `port = 8000`; not verified) | none |
| `bun` | `bun.lock`/`bun.lockb`/`bunfig.toml` | `bun run dev` | Bun reads `PORT` | none |
| `fastapi` | `fastapi` in requirements/pyproject/Pipfile | `uvicorn main:app` (or `app.main:app`) `--reload --host 127.0.0.1` | uvicorn does not check Host | none |
| `flask` | `flask` in requirements/pyproject/Pipfile | `flask run --host 127.0.0.1` | Flask checks Host only if `SERVER_NAME`/`TRUSTED_HOSTS` is set | none |
| `django` | `manage.py` | `manage.py runserver 127.0.0.1:{port}` | `DJANGO_ALLOWED_HOSTS` is set; your `settings.py` must read it, or list `".test"` | none |
| `gin`, `echo`, `fiber`, `chi` | module in `go.mod` | `go run .` (`air` if `.air.toml`) | exports `PORT`, `HOST`, `ADDR=127.0.0.1:{port}` | none |
| `axum`, `actix`, `rocket` | crate in `Cargo.toml` | `cargo run` | exports `PORT`, `HOST`, `BIND_ADDR`; Rocket gets `ROCKET_ADDRESS`/`ROCKET_PORT` | `url` |
| `phoenix` | `mix.exs` with `:phoenix` | `mix phx.server` | dev.exs ships `check_origin: false`. **Edit `config/dev.exs`**: `port: String.to_integer(System.get_env("PORT") \|\| "4000")` | `url` |
| `spring-boot` | `spring-boot` in `pom.xml` / `build.gradle(.kts)` | `./mvnw spring-boot:run` or `./gradlew bootRun` | `SERVER_PORT`, `SERVER_ADDRESS` | none |
| `aspnet` | a `*.csproj` using `Microsoft.NET.Sdk.Web` | `dotnet watch run --no-launch-profile` | `ASPNETCORE_URLS`; `AllowedHosts` is `*` by default | none |

Not adapters, on purpose: **Laravel Octane / FrankenPHP** (a runtime of a PHP
site: `paddock octane`), **Symfony** and the rest of PHP (served by the
php-fpm pools; PHP projects are never suggested an adapter).

Markers may use one `*` in the last path segment (`*.csproj`); that is how a
.NET project, named after the app, is recognised.

### Process environment

Every adapter process starts with:

- `PORT`, plus whatever the adapter's `env` renders;
- `DUMPS_HOST`, `DUMPS_PORT`, `PADDOCK_TRACES_PORT` and `PADDOCK_SITE`, so the
  debug-tool kits in `clients/` need no configuration;
- the project's **managed runtimes** first on `PATH`: whatever `paddock runtime`
  resolves for the project (`.ruby-version`, `.nvmrc`, `go.mod`,
  `rust-toolchain.toml`, `paddock.toml`, or the default). The prefix is applied
  inside the login shell, because a login shell's profile (macOS `path_helper`)
  puts `/usr/bin` first.

### Debug tools per language

Each kit is one file in `clients/` (`docs/clients.md`, `clients/README.md`).
Paddock runs the process with `DUMPS_*` set, so the snippets below are all
there is.

| Stack | Setup |
| --- | --- |
| Rails | copy `clients/ruby/paddock.rb` to `lib/paddock.rb` and `clients/ruby/rails_initializer.rb` to `config/initializers/paddock.rb`: requests, every ActiveRecord query and every reported error |
| Sinatra / Rack | `require_relative "paddock"; use Paddock::Middleware; Paddock.install_exception_hook` |
| Node (Express, Fastify, Nest, Next, Hono...) | `import { expressMiddleware, installExceptionHook, query } from "./paddock.mjs"` |
| Python (Django, Flask, FastAPI) | `paddock.py`: WSGI/ASGI middleware, `install_excepthook`, `query` |
| Go (Gin, Echo, Fiber, Chi) | `paddock.Middleware(handler)` for `net/http` routers, `paddock.WrapDriver` for `database/sql`, `defer paddock.Recover()` |
| Rust (Axum, Actix, Rocket) | `paddock-client` with `RequestLayer` (axum feature), `install_panic_hook` |
| Elixir, Java, .NET | no kit: post JSON to `http://127.0.0.1:$DUMPS_PORT/` (`{"type":"query","sql":"...","time_ms":1.2,"site":"..."}`, see `docs/dumps-view.md`) and Sentry envelopes to `$PADDOCK_TRACES_PORT`; or point an existing Sentry SDK at `http://<site>@127.0.0.1:4318/1` |

### Dev-server proxying

The proxy forwards `Connection: Upgrade` requests and splices the two sockets
once the dev server answers 101, so Vite/Next/Nuxt/SvelteKit HMR and Phoenix
LiveReload work over `<site>.test` (covered by the proxy's upgrade tests). A
dev server that checks `Origin` or `Host` for its websocket needs its allow-list
set as in the table.

### Audit notes (what existed, what this added)

Existing, reused: `adapter.rs` (TOML presets, detection, `{port}`/`{site}`/`{pm}`
tokens, `db_env`, cargo/go progress parsers, install hints), `devserver.rs`
(lazy start, port handed in, tcp/http/log readiness, idle stop, backoff),
`runtimes.rs` (managed Go/Rust/Ruby/Node with sha256-verified installs),
`registry.rs` (`suggest_adapter`, `adapter_db_env`), `newproject.rs`
(`paddock new`). Gaps closed: `runtimes::project_bin_dirs` existed for
"supervised processes" but nothing called it, so a pinned Ruby/Node never
reached a site (and a login shell shadowed it); adapter processes had no
`DUMPS_*`; Django/FastAPI/Flask ignored a project `.venv`; Flask, Sinatra and
sixteen other frameworks had no preset (Flask was only a docs example); the
Ruby client's Sentry envelope filed errors under `sentry` and its stack-frame
parser dropped Ruby 3.4 backtraces. Known limits: progress parsers exist only
for cargo and go (Maven, dotnet and Mix output is not parsed); `db_env` covers
`DATABASE_URL`/`DB_*` only (no JDBC or Ecto-specific URLs); only Rails reads the
database engine from the project's dependencies.

## Services: can the catalog be extended?

The built-in catalog (`crates/paddock-core/src/catalog.rs`) is a static table
compiled into the binary (Postgres, MySQL, MariaDB, Redis, Valkey, MongoDB,
Meilisearch, Typesense, RustFS, MinIO, OpenSearch, Memcached, Stripe Mock, and the
newer engines in [engines.md](engines.md)), so it
**cannot** be extended by config. As a first step of a plugin API you can
declare your own services under `[[services.custom]]`:

```toml
[[services.custom]]
name = "mailpit"                  # lowercase letters, digits, "-"; must not be a built-in name
versions = ["1.21", "1.20"]       # newest first; at least one
port = 8025                       # default port
start = ["mailpit", "--listen", "127.0.0.1:{port}", "--database", "{data}/mailpit.db"]
health = "http:/livez"            # "tcp" (default) or "http:/path"

[services.custom.env]             # .env keys an app needs; tokens: {host}, {port}
MAILPIT_URL = "http://{host}:{port}"
```

Start-command tokens: `{port}`, `{data}` (data directory), `{version}`.

What works today:

- `paddock services custom [--json]` lists them and reports validation problems
  (bad name, duplicate, built-in name clash, empty command, malformed health,
  non-`UPPER_SNAKE_CASE` env key).
- `paddock wire <site> mailpit` merges the service's env keys into a site's
  `.env` (preview first; `--apply` to write).

What does **not** work yet: the daemon does not start, stop or health-check
custom services. Run the program yourself; the declaration is the contract the
supervisor will use.

## Wiring services into a site: `paddock wire`

```sh
paddock wire blog               # preview every target (default; changes nothing)
paddock wire blog mail          # one target: mail | s3 | redis | cache | search | database | all
paddock wire blog all --apply   # write; backs .env up to .env.paddock.bak (0600) first
paddock wire blog all --json    # machine-readable diff (secrets are masked here too)
```

Only keys it manages are touched; comments, blank lines, `export` prefixes,
quoting and line endings elsewhere in `.env` are preserved. `all` leaves out
`cache` (the `CACHE_STORE`/`QUEUE_CONNECTION` change is a suggestion made only
when you ask for it).

| Framework | Keys |
| --- | --- |
| Laravel (PHP) | `MAIL_MAILER/HOST/PORT/USERNAME/PASSWORD` (username = the site name, which files mail under that site in `paddock mail`), `FILESYSTEM_DISK=s3` + `AWS_*` with `AWS_USE_PATH_STYLE_ENDPOINT=true`, `REDIS_HOST/PORT/PASSWORD`, `DB_*`, `SCOUT_DRIVER` + Meilisearch/Typesense keys, `CACHE_STORE`/`QUEUE_CONNECTION` |
| Laravel Go | `DATABASE_URL`, `REDIS_URL`, `FILESYSTEM_DISK` + `AWS_*`, `CACHE_STORE`, `QUEUE_CONNECTION` (names from laravel.com/go/docs/configuration and /filesystem). No SMTP transport exists, so mail is left alone. |
| Laravel Rust | `DATABASE_URL`, `REDIS_URL`, `DB_CONNECTION`, `FILESYSTEM_DISK` + `AWS_*` (enable the `s3` cargo feature; `REDIS_URL` needs the `redis` feature), `CACHE_STORE` (names from laravel.com/rust/docs/configuration and /filesystem). No SMTP transport exists, so mail is left alone. |
| WordPress | `--apply` writes a marked block of `define()`s into `wp-config.php` (Bedrock: `.env` keys) and a mail mu-plugin; `--remove` undoes it. See `docs/wordpress.md`. |

Only **running** services are used; stopped or missing ones become notes.

## Language versions per site

A command-based site runs with the toolchains its folder resolves to: its
`go.mod`, `.python-version`, `.nvmrc`, `.ruby-version`, `.java-version` and so on
pick among the versions Paddock manages, with `GOROOT`, `GEM_HOME`, `JAVA_HOME`
and a project `.venv` set to match. The adapter's `env` table is applied after
and can override. See [runtimes.md](runtimes.md).
