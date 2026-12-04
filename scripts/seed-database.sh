#!/usr/bin/env bash
# Create a throwaway database "paddock_demo" (2 tables, 120 + 3 rows, one secret-looking column) on a
# running SQL service so the Database browser has something to show. Uses only `paddock db`.
# Usage: scripts/seed-database.sh [service-name] [--drop]     (default: first running postgres/mysql/mariadb)
#        PADDOCK=./target/debug/paddock scripts/seed-database.sh my-pg
set -eu
P=${PADDOCK:-paddock}; DB=paddock_demo
DROP=0; [ "${1:-}" = --drop ] && { shift; DROP=1; }; [ "${2:-}" = --drop ] && DROP=1
pick='import json,sys
want=sys.argv[1]; rows=json.load(sys.stdin)
for r in rows:
    if r["engine"] in ("postgres","mysql","mariadb") and r["running"] and (not want or r["name"]==want):
        print(r["name"], r["engine"], r["port"]); break'
read -r SVC ENGINE PORT < <($P service list --json | python3 -c "$pick" "${1:-}" 2>/dev/null) || true
[ -n "${SVC:-}" ] || { echo "no running postgres/mysql/mariadb service found (paddock service list)"; exit 1; }
w() { $P db --write browse "$SVC" "$DB" query "$1" >/dev/null; }
if [ "$DROP" = 1 ]; then $P db drop "$DB" --engine "$ENGINE" --port "$PORT"; exit 0; fi
echo "seeding $DB on $SVC ($ENGINE :$PORT)"
$P db drop "$DB" --engine "$ENGINE" --port "$PORT" >/dev/null 2>&1 || true
$P db create "$DB" --engine "$ENGINE" --port "$PORT" >/dev/null
if [ "$ENGINE" = postgres ]; then ID="SERIAL PRIMARY KEY"; else ID="INT AUTO_INCREMENT PRIMARY KEY"; fi
w "CREATE TABLE users(id $ID, name VARCHAR(60), email VARCHAR(80), password VARCHAR(80), bio TEXT)"
w "INSERT INTO users(name,email,password,bio) VALUES ('Ada','ada@example.test','hunter2-not-real','$(printf 'long bio %.0s' $(seq 1 120))'),('Grace','grace@example.test','s3cret-not-real','hi'),('Linus','linus@example.test','pw-not-real',NULL)"
w "CREATE TABLE orders(id INT PRIMARY KEY, user_id INT, total INT, note VARCHAR(40))"
w "CREATE INDEX orders_user ON orders(user_id)"
vals=""; for i in $(seq 1 120); do vals="$vals($i,$(( (i % 3) + 1 )),$(( i * 7 % 500 )),'order $i'),"; done
w "INSERT INTO orders VALUES ${vals%,}"
[ "$ENGINE" = postgres ] && w "ANALYZE"
echo "done: open the Database page, pick $SVC, then $DB. Try: select user_id, sum(total) from orders group by user_id"
echo "remove it with: scripts/seed-database.sh $SVC --drop"
