# Database sharing and testing: manual checks

Design: `docs/db-sharing-and-testing.md`. Uses throwaway `demo-` sites in `~/Projects/Apps/paddock-demos`
(link with absolute paths) and a SQL service you can lose data in. Never point these at a real site.

**Setup**
```bash
mkdir -p ~/Projects/Apps/paddock-demos/demo-shop ~/Projects/Apps/paddock-demos/demo-other
paddock db create demo_shop --engine mysql        # or --engine postgres
paddock db browse <service> demo_shop query "CREATE TABLE users(id INT AUTO_INCREMENT PRIMARY KEY, email VARCHAR(40), password VARCHAR(30))" --write
paddock db browse <service> demo_shop query "INSERT INTO users(email,password) VALUES ('a@x.test','hunter2'),('b@x.test','s3cret')" --write
printf 'DB_CONNECTION=mysql\nDB_HOST=127.0.0.1\nDB_PORT=3306\nDB_DATABASE=demo_shop\nDB_USERNAME=root\nDB_PASSWORD=\n' > ~/Projects/Apps/paddock-demos/demo-shop/.env
sed 's/demo_shop/demo_other_db/' ~/Projects/Apps/paddock-demos/demo-shop/.env > ~/Projects/Apps/paddock-demos/demo-other/.env
paddock link ~/Projects/Apps/paddock-demos/demo-shop --name demo-shop
paddock link ~/Projects/Apps/paddock-demos/demo-other --name demo-other
```
(Postgres: `DB_CONNECTION=pgsql`, port 5432.) Cleanup: `paddock db drop demo_shop`, `demo_other_db`, then `paddock unlink` both sites.

**A. Test databases**
- `paddock db test demo-shop` -> "Created `demo_shop_test` ... schema only", then env snippets (Laravel, phpunit, Go, Rust, Python, Node). `paddock db list` shows it; it has `users` with 0 rows.
- Run it again -> "already exists". `paddock db test demo-shop refresh --data` -> "Refreshed ... schema and data"; it now has 2 users. Delete its rows, refresh again: 2 users are back.
- `paddock db test demo-shop create --workers 2` -> `demo_shop_test_1`, `_2`. `TEST_TOKEN=7 paddock db test demo-shop create` -> `demo_shop_test_7`. `paddock db test demo-shop list` shows all four.
- `paddock db test demo-shop drop --workers 2`, `drop --token 7`, `drop`: all gone, `demo_shop` untouched (2 users).
- Negative: `paddock db test demo-shop create --token "1; drop database demo_shop"` fails before touching anything. Point a site at a `*_test` database and run `paddock db test` on it: "already a test database".

**B. Sharing**
- `paddock db share demo-shop --with demo-other` -> shows `DB_DATABASE=demo_shop (was demo_other_db)`; `demo-other/.env` changed and `.env.paddock.bak` exists.
- `paddock db list` ends with "shared: demo-other uses demo_shop (owner demo-shop, mysql)". `paddock db shares` the same. Database viewer, "Test and shared" tab: row under "Shared between sites".
- If `demo-shop` is branch-aware (`paddock db attach demo-shop`, Postgres) the command and `db list` print the checkout warning.
- Negative: repeat the share (refused), `--with demo-shop` on itself (refused).
- `paddock db unshare demo-other` -> `.env` back to exactly its old content; the shares list is empty.

**C. Bundles**
- `paddock db export demo-shop --redact --file /tmp/demo.paddockdb` -> "Redacted 2 column(s): users.email, users.password". `tar -tzf /tmp/demo.paddockdb` shows `manifest.json` and `dump.sql`; `tar -xzOf /tmp/demo.paddockdb dump.sql | grep -c hunter2` -> 0; emails read `user_...@example.test`. The live `demo_shop` still has `hunter2`.
- Export without `--redact`: prints the real-data warning. `--no-data`: manifest `"data": false`, no INSERTs.
- Export again to the same `--file`: refused (no overwrite).
- `paddock db import /tmp/demo.paddockdb --site demo-other` -> prints what is replaced and asks you to type `demo_other_db`; a wrong answer aborts with nothing changed. Piped without a terminal: refused unless `--yes`.
- With `--yes`: "Safety snapshot ... taken", then "Imported". `paddock snapshot list demo-other` shows a `pre-import` snapshot; `paddock snapshot restore` brings the old database back.
- Negative: edit one byte of `dump.sql` inside a bundle -> "checksum" error. A dump containing a line `\! id` (checksum fixed up) -> "client meta-command" error, nothing run. A tarball with an extra member or a `../` path -> "unexpected entry". A Postgres bundle into a MySQL site -> engine mismatch.

**D. Viewer**: open `http://127.0.0.1:9912/database`, "Test and shared" tab: test databases with their base ("ok", or "source gone" when the base was dropped) and shares; no buttons; works without the token.

Automated: `cargo test -p paddock-core dbshare` (naming, refusal guard, redaction rules/SQL, dump scanner, tar listing, share rules, snippets),
`cargo test -p paddockd links_json`, and `cargo test -p paddockd --test e2e_dbshare` (all of the above against real Postgres and MySQL in a sandbox).
