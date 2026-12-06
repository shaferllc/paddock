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

## Services: can the catalog be extended?

The built-in catalog (`crates/paddock-core/src/catalog.rs`) is a static table
compiled into the binary (Postgres, MySQL, MariaDB, Redis, Valkey, MongoDB,
Meilisearch, Typesense, RustFS, MinIO, OpenSearch, Memcached, Stripe Mock), so it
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
