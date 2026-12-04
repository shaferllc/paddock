# Database browser: manual checks (`/database`)

**Data in:** start a SQL service (`paddock service create main --engine postgres`, or MySQL/MariaDB), then
`scripts/seed-database.sh [service]`. It makes the throwaway database `paddock_demo` (`users` 3 rows, `orders` 120 rows);
remove it with `scripts/seed-database.sh <service> --drop`. Open the page from Debug tools in the app (that passes the token).

**Browse**
- Service picker lists every listening Postgres/MySQL/MariaDB; database picker lists `paddock_demo` (system schemas hidden on MySQL).
- Table list: `orders ~120`, `users ~3` (counts are catalog estimates, marked `~`).
- `users` > Data: 3 rows; the long `bio` cell ends in `...` after 500 characters. Click the `email` header: sorted asc, again: desc.
- `orders` > Data with `25 / page`: "1-25 of 120", Next shows "26-50 of 120"; Prev is disabled on page one.
- Structure tab: `users` columns id/name/email/password/bio with types; `orders` shows index `orders_user`.
- Without the token (open `http://127.0.0.1:9912/database` with no `#...`): the `password` column reads `••••••` with a "secret columns masked" badge, and Run is disabled.

**SQL runner (token)**
- `select user_id, sum(total) from orders group by user_id order by 1` returns 3 rows; Copy CSV / Copy JSON put them on the clipboard.
- `select * from generate_series(1,2000)` (Postgres) shows 500 rows and "cut at 500 rows".
- `select pg_sleep(30)` (Postgres) fails after about 10 s with a statement-timeout error.

**Negative checks**
- `select 1; drop table users` -> "only one statement is allowed"; `delete from users`, `select * from users /* x */`, `select * into t2 from users`, `with d as (delete from users returning *) select * from d` are all refused, and `users` still has 3 rows.
- `curl -s -X POST -H 'Content-Type: application/json' -d '{"port":5432,"db":"x","sql":"select 1"}' http://127.0.0.1:9912/database/sql` -> 403 (no token).
- `curl -s 'http://127.0.0.1:9912/database/dbs.json?port=1'` -> 400 "unknown or stopped SQL service".

Automated: `cargo test -p paddockd dbbrowse` (classifier corpus, quoting, pagination, parsers) and
`cargo test -p paddockd --test e2e_database` (real Postgres and MySQL in a sandbox).
