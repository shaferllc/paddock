# More engines: manual checks

Design and support matrix: `docs/engines.md`. Use a throwaway HOME or the e2e
harness for anything that starts a server; never point these at services you
use (`paddock service create` picks the next free port, but name your instances
`try-*`).

Automated: `cargo test -p paddock-core catalog`, `cargo test -p paddock-core sqlitefiles`,
`cargo test -p paddockd --bin paddockd dbbrowse`, `cargo test -p paddockd --test e2e_engines`
(ClickHouse and SQLite; skips when the engine is not installed), and in `app/`
`npx playwright test services contracts`.

## Install and start (needs Homebrew)

- `paddock service versions clickhouse` lists `latest` once the cask is installed (`paddock service install clickhouse` runs `brew install --cask clickhouse`).
- `paddock service install nats` then `paddock service create try-nats --engine nats` starts it; `paddock service info try-nats` shows `nats://127.0.0.1:4222` and the monitoring URL (`http://127.0.0.1:8222`).
- Repeat for `rabbitmq` (AMQP 5672, management 15672, user guest/guest), `keydb`, `cockroachdb`, `surrealdb`, `elasticsearch`, `influxdb`. Each start must say healthy; if it does not, the log is `service-<name>.log` in the Paddock logs folder (`paddock logs` shows where). RabbitMQ and Elasticsearch take a while.
- Second instance of one engine: `paddock service create try-nats2 --engine nats` takes the next free pair of ports; `--port` on a busy port is refused with the next free one named.
- Negative: `paddock service install clickhouse@--cask` and `paddock service install postgres@17;rm` are refused ("unknown version").

## Wire

- With `try-nats` running: `paddock wire <site> nats` prints `NATS_URL=nats://127.0.0.1:4222`; `paddock wire <site> all` does not mention it.
- With a RabbitMQ: `paddock wire <site> rabbitmq` gives `AMQP_URL`, `RABBITMQ_*`. With it stopped: a note saying it is not running.
- KeyDB running and no Redis: `paddock wire <site> redis` writes `REDIS_PORT` of KeyDB; `paddock wire <site> search` with Elasticsearch gives `ELASTICSEARCH_URL`.

## Database viewer (`/database`, opened from Debug tools in the app)

- Every running service is in the Service picker. Pick RabbitMQ, NATS, Elasticsearch...: badge says "(connect only)", only the Connect tab shows, with the URL, a web UI link, a `.env` block and six language tabs.
- ClickHouse (`brew install --cask clickhouse`, `paddock service create try-ch --engine clickhouse`): databases (no `system`), tables with row estimates, columns, sortable rows. Seed with `clickhouse client --port 9000 -q "create database shop"` and a MergeTree table. Without the token a `password` column reads `••••••`.
- ClickHouse runner (token): `select count() from shop.users` works. Refused: `insert ...`, `create ...`, `drop ...`, `set readonly = 0`, `select ... settings readonly = 0`, `select * from url('http://127.0.0.1:1/x', CSV, 'a String')`, `select * from file('/etc/passwd', CSV, 'a String')`, `select * from remote(...)`, `select 1; drop table t`.
- `lsof -nP -iTCP -sTCP:LISTEN | grep clickhou` for the instance: only the HTTP and native ports, both on 127.0.0.1.
- SQLite: link a site containing `database/database.sqlite` (for Laravel, `touch` then `php artisan migrate` with `DB_CONNECTION=sqlite`). The picker shows `<site>: database/database.sqlite`; tables, rows, structure and the runner work. The file's mtime does not change after browsing.
- SQLite negative: runner refuses `select writefile('/tmp/x','y')`, `select readfile('/etc/passwd')`, `attach database '/tmp/x.db' as x`, `pragma writable_schema=1`, `insert ...`. A symlink to a database outside the site, a file named `x.db` that is plain text, and `.sqlite` files under `node_modules` or `vendor` are not listed. `curl 'http://127.0.0.1:9912/database/tables.json?port=sqlite%3Ashop%3A..%2F..%2Fetc%2Fpasswd&db=main'` is 400.

## Services screen (app)

- Add a service: the picker lists ClickHouse, CockroachDB, SurrealDB, Elasticsearch, RabbitMQ, NATS, KeyDB, InfluxDB; brokers sit under "Message brokers".
- A running RabbitMQ, NATS, ClickHouse or CockroachDB has "Open the web console" in its dialog; the connect-only engines say the Database viewer cannot browse their data.
