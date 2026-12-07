# Service engines

What `paddock service` can install, run and show, engine by engine, and how the
Database viewer (`http://127.0.0.1:9912/database`) treats each one. Source of
truth: `crates/paddock-core/src/catalog.rs` (one `ServiceDef` row per engine).

## Audit: how the catalog works

| Piece | Where | What it does |
|---|---|---|
| Row | `catalog.rs` `ServiceDef` | name, aliases, versions, default port, optional companion port (`port + offset`: console, transport, native protocol), install sources, server binary names, start args and env (`{port}`, `{aux}`, `{data}`), health probe (`Tcp` or `Http(path)`), init step, `sql` dialect, `Conn` env family |
| Install | `paddock service install <engine>[@version]` (`commands/local.rs`) | `Source::Brew` (`brew tap` when a tap is named, then `brew install <formula>`), `Source::BrewCask` (`brew install --cask <cask>`), or `Source::Download` (`curl -fL` into `~/.paddock/engines/<engine>/<version>/bin`). All through argv arrays. The version is checked (catalog version or digits and dots) before it reaches a formula name or URL. |
| Discovery | `services.rs` `engine_bin_dirs` | `~/.paddock/engines`, Homebrew kegs (`bin` and `sbin`), DBngin, and for a cask engine Homebrew's linked bin dir |
| Run | `services.rs` `spawn_server` | catalog args and env, data dir `~/.paddock/services/<name>/data`, log file, health wait (`pg_ready`, `mysql_ready`, TCP or HTTP), SIGINT for Postgres and SIGTERM for the rest |
| Ports | `catalog::next_free_port`, `conflict_message` | an instance reserves its main and companion port together |
| `.env` keys | `catalog::env_vars` (per `Conn` family), `adapter::db_env_vars` (Go and Rust DATABASE_URL) | what `paddock wire` and the Services screen copy |
| Connection | `dbtools::connection` | URL, client command, web UI link, `.env` map for `paddock service connection` |
| Browse | `dbbrowse.rs` + `database.html` | Postgres, MySQL, MariaDB (psql/mysql as the `dpl_ro` role, read-only session), plus ClickHouse and SQLite files below; Redis and Valkey have their own viewer at `/redis` |
| Backups | `services.rs` dump/load/backup | only for engines with a `sql` dialect (`pg_dump`, `mysqldump`) |
| Languages | `runtimes.rs`, `node.rs`, `php.rs`, `shims.rs`, `adapter.rs` | managed Go/Rust/Ruby/Node versions (sha256-verified, pins), PHP via Homebrew, site-type adapters. Unrelated to services; nothing here changed |

Known gaps in what already existed, not fixed by this change:

- `Source::Download` (Meilisearch, Typesense, RustFS, MinIO) has no published
  checksum check. The sha256-verified `Fetcher` in `runtimes.rs` is the model to
  move them to. **No new engine uses a direct download.**
- Several engines share a default port (MySQL/MariaDB 3306, Redis/Valkey 6379,
  RustFS/MinIO 9000). They are alternatives; the second instance of a pair gets
  the next free port.
- Mongo, search and cache engines have no dump/backup.

## What each engine supports

`browse`: **sql** = tables/rows/SQL runner, **clickhouse** = same, ClickHouse flavour, **sqlite**, **redis** = the `/redis` viewer, **none** = the viewer lists it with its URL, `.env` keys and snippets only.

| Engine | Install (Homebrew) | Ports | `.env` keys | Web UI | Browse | Dump/backup | Tested here |
|---|---|---|---|---|---|---|---|
| ClickHouse | cask `clickhouse` | HTTP 8123, native 8123+877 (9000) | `CLICKHOUSE_URL/HOST/PORT/USER/PASSWORD/DATABASE` | `/play` | **clickhouse** (read-only) | none | start, stop, browse, refusals (e2e) |
| CockroachDB | `cockroachdb/tap/cockroach` | SQL 26257, UI 26258 | `DB_*` (pgsql, user root, `sslmode=disable`), `DATABASE_URL` | admin UI | none | none | catalog tests only |
| SurrealDB | `surrealdb/tap/surreal` | 8000 | `SURREALDB_URL/RPC/USER/PASS/NAMESPACE/DATABASE` (root/root) | none | none | none | catalog tests only |
| Elasticsearch | `elastic/tap/elasticsearch-full` | HTTP 9200, transport 9300 | `ELASTICSEARCH_URL`, `ELASTICSEARCH_HOST` | none | none | none | catalog tests only |
| RabbitMQ | `rabbitmq` | AMQP 5672, management 15672 | `AMQP_URL`, `RABBITMQ_HOST/PORT/USER/PASSWORD/VHOST` (guest/guest) | management | none | none | catalog tests only |
| NATS | `nats-server` | 4222, monitoring 8222 (JetStream on) | `NATS_URL` | monitoring | none | none | catalog tests only |
| KeyDB | `keydb` (deprecated upstream, still installs) | 6379 | `REDIS_HOST/PORT/PASSWORD` | none | **redis** | none | catalog tests only |
| InfluxDB 2 | `influxdb@2` | 8086 | `INFLUXDB_URL/TOKEN/ORG/BUCKET` (run `influx setup` once for the token) | UI on the port | none | none | catalog tests only |
| SQLite files | the system `sqlite3` | no server | n/a | n/a | **sqlite** (read-only) | n/a | e2e, unit |
| MongoDB (existing) | `mongodb/brew` tap | 27017 | `MONGODB_URI`, `MONGODB_DATABASE` | none | none | none | unchanged |

Decisions, and why:

- **Not added: DragonflyDB.** Linux-only (macOS means Docker). Kafka and
  Neo4j are now in, see below.
- **MongoDB browsing: not built.** A read-only collection browser needs a
  driver or `mongosh`; neither is available without a new dependency, and
  `mongosh` is not installed here. The Connect tab shows the URL and snippets.
- **CockroachDB browsing: not built.** The Postgres path depends on `psql`,
  `initdb` and the `dpl_ro` role; CockroachDB has none of them in its keg and
  was not installed here to test a different path. Connect tab only.
- **Untested engines.** CockroachDB, SurrealDB, Elasticsearch, RabbitMQ, NATS,
  KeyDB and InfluxDB are in the catalog with start arguments taken from each
  project's documentation, covered by table tests (ports, aliases, `.env`
  keys, loopback-only arguments, no direct download) but not started on this
  machine. RabbitMQ's management port and node name are passed through
  environment variables and the management plugin must be enabled (Homebrew's
  formula enables it). Try `paddock service install <engine>` and
  `docs/manual-tests/engines.md` before relying on one.
- **`wire`.** `paddock wire <site> rabbitmq|nats|clickhouse|surrealdb|influxdb`
  writes that engine's keys; they are never part of `all`. `search` also picks
  Elasticsearch, `redis` also picks KeyDB, `database` also picks CockroachDB.

## Data and app stack engines

Everything binds 127.0.0.1, including gRPC, controller, UI and management ports.
Credentials are generated per instance and kept in
`~/.paddock/services/<name>/secret` (mode 0600); `paddock service info <name>`
shows the password and `paddock wire <site> <engine>` writes the keys.

| Engine | Installed from | Ports (default) | Auth | `.env` keys | Web UI |
|---|---|---|---|---|---|
| Qdrant 1.20.3 (Apache-2.0) | GitHub release, pinned sha256 | 6333, gRPC 6334 | API key; CORS off | `QDRANT_URL`, `QDRANT_API_KEY` | none (the release has no dashboard files) |
| Ollama (MIT) | `brew install ollama` | 11434 | none exists; default origin check, cloud off | `OLLAMA_URL`, `OLLAMA_HOST` | none |
| Kafka (Apache-2.0) | `brew install kafka` | 9092, controller 9093 | SASL/PLAIN user `paddock`; JMX off | `KAFKA_BROKERS`, `KAFKA_SECURITY_PROTOCOL`, `KAFKA_SASL_*` | none |
| Temporal dev server (MIT) | `brew install temporal` | 7233, UI 8233 (plus random loopback ports) | none exists | `TEMPORAL_ADDRESS`, `TEMPORAL_NAMESPACE` | port + 1000 |
| Centrifugo 6.10.5 (Apache-2.0) | GitHub release, pinned sha256 | 8800 | API key, token secret, admin password; browser origins `*.test` | `CENTRIFUGO_URL`, `CENTRIFUGO_API_URL`, `CENTRIFUGO_API_KEY`, `CENTRIFUGO_TOKEN_HMAC_SECRET_KEY` | admin UI on the port |
| Keycloak 26.8.2 (Apache-2.0), `start-dev` | GitHub release, pinned sha256; needs `openjdk@21` | 8180 (management reserved at 9180) | user `admin`, generated password | `KEYCLOAK_BASE_URL`, `KEYCLOAK_REALM` | on the port |
| Neo4j Community (GPL-3.0) | `brew install neo4j` | 7474, Bolt 7687 | user `neo4j`, generated password | `NEO4J_URI`, `NEO4J_USERNAME`, `NEO4J_PASSWORD` | browser on the port |

**pgvector** is a PostgreSQL extension, enabled per database:
`paddock db vector <database> [--port N]` (`vector-status` only reports), or
**Enable pgvector** on the Schemas screen. The server needs the extension files
(`brew install pgvector`, which builds for some PostgreSQL versions only).

**Ollama models** are shared in `~/.ollama/models`. `paddock service models
<name>` lists them; `paddock service pull <name> <model>` asks first (`--yes` to
skip).

Not supported (macOS would need Docker, which Paddock does not supervise):

- **Gotenberg**: ships only as a container image.
- **Redpanda**: the broker has no macOS build. Use Kafka.
- **LocalStack**: since 2026.03 it needs Docker and an account auth token; the
  Homebrew formula is deprecated.
- **Soketi**: no release since March 2024, no standalone binary. Use Reverb or
  Centrifugo.

## ClickHouse in the viewer

The browser runs `clickhouse client` as an argv array against the native port
(the HTTP port plus 877) with `--readonly=1`, `--max_execution_time`,
`--max_result_bytes` and `--result_overflow_mode=break`. `readonly=1` is the
fence: the server refuses writes, DDL, `SET`, `SETTINGS` overrides and table
functions (`url`, `file`, `remote`, `s3`, `mysql`...). The runner also needs the
access token and passes the same tokenizer as Postgres/MySQL with these extra
denials: `settings`, `format`, the table functions above, `outfile`, `infile`.
The server starts loopback-only with the MySQL (9004) and Postgres (9005)
compatibility listeners turned off, so it binds exactly the two reserved ports.

## SQLite files in the viewer

Every `.sqlite`, `.sqlite3`, `.db`, `.db3` file whose first 16 bytes are the
SQLite header, up to four folders deep inside a linked or parked site (skipping
`node_modules`, `vendor`, `.git`, `target`, `.venv`, `dist`, `build`; symlinks
are never followed; at most 100 files), appears as an instance named
`<site>: <relative path>`. A request names a file only by its id
(`sqlite:<site>:<relative path>`). `sqlitefiles::resolve` accepts the id only if
the site exists, the path has no `..`, root or `.` component, the extension is
on the list, the canonical path is inside the canonical site root, and the
header matches. Queries run `sqlite3 -safe -readonly -batch -csv -header -init
/dev/null <file> <sql>`: `-safe` removes `readfile()`, `writefile()`, `edit()`,
`load_extension()` and every dot-command, `-readonly` opens without write
access, and the runner's classifier refuses `ATTACH`, `PRAGMA`, `VACUUM` and
those function names before the shell sees them.

## Connect from code

Every running service appears in the viewer (connect-only ones too). The
Connect tab shows the URL, the web UI link, the `.env` keys and a snippet each
for Go, Rust, PHP, Node, Python and Ruby. The URL and `.env` keys come from
`dbtools::connection` (unit-tested); the per-language snippets are templates in
`database.html` (checked by a test that every family has all six languages).
