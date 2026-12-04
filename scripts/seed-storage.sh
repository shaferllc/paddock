#!/usr/bin/env bash
# Put sample objects (a folder tree, space/ampersand/accent names, a 1.5 MB file, an empty file, 250 numbered
# files for "Load more") into the bucket "paddock-demo" on a running MinIO service so the Storage page has
# something to show. Skips cleanly (exit 0) when MinIO is not installed or not running.
# Uses `paddock minio bucket` and curl's built-in SigV4; nothing leaves loopback.
# Usage: scripts/seed-storage.sh [service-name]      PADDOCK=./target/debug/paddock scripts/seed-storage.sh
set -eu
P=${PADDOCK:-paddock}; B=paddock-demo
pick='import json,sys
want=sys.argv[1]; rows=json.load(sys.stdin)
for r in rows:
    if r["engine"]=="minio" and r["running"] and (not want or r["name"]==want):
        e=r.get("env",{}); print(r["name"], r["port"], e.get("AWS_ACCESS_KEY_ID","minioadmin"), e.get("AWS_SECRET_ACCESS_KEY","minioadmin")); break'
read -r SVC PORT AK SK < <($P services --json 2>/dev/null | python3 -c "$pick" "${1:-}" 2>/dev/null) || true
if [ -z "${SVC:-}" ]; then
  echo "skip: no running MinIO service (paddock service install minio; paddock service create files --engine minio)"; exit 0
fi
echo "seeding bucket $B on $SVC (127.0.0.1:$PORT)"
$P minio bucket create "$B" --service "$SVC" >/dev/null
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
put() { # url-encoded key, file
  curl -fsS -o /dev/null -T "$2" --aws-sigv4 "aws:amz:us-east-1:s3" --user "$AK:$SK" "http://127.0.0.1:$PORT/$B/$1"
}
printf 'hello from paddock\n' > "$tmp/small"; head -c 1500000 /dev/zero | tr '\0' 'x' > "$tmp/big"; : > "$tmp/empty"
put README.txt "$tmp/small"
put "reports/2026/q1.csv" "$tmp/small"
put "reports/2026/q2.csv" "$tmp/small"
put "reports/summary%20%26%20notes.txt" "$tmp/small"
put "uploads/big.bin" "$tmp/big"
put "uploads/empty.txt" "$tmp/empty"
put "uploads/caf%C3%A9.txt" "$tmp/small"
for i in $(seq -w 1 250); do put "many/file-$i.txt" "$tmp/small"; done
echo "done: open the Storage page, pick $SVC, bucket $B. 'many/' has 250 files (200 per page, then Load more)."
echo "remove it: delete the bucket in the MinIO console (http://127.0.0.1:$((PORT+1)), minioadmin / minioadmin)."
