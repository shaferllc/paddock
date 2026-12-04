#!/usr/bin/env bash
# Push sample request/query events so /pulse has history to show. Safe: loopback ingest only.
# Events are stamped with the hour they arrive in, so one run fills one hour bucket; run it again
# an hour later (or just keep using the daemon) to see the "vs previous hour" trends.
set -eu
H=${PADDOCK_DUMPS:-127.0.0.1:9912}
post() { curl -s -m 5 -o /dev/null -H 'content-type: application/json' -d "$1" "http://$H/"; }
req() { post "{\"type\":\"request\",\"site\":\"$1\",\"method\":\"GET\",\"url\":\"$2\",\"status\":$3,\"time_ms\":$4}"; }
echo "requests (demo-pulse: fast pages, one slow report, some 404s and 500s)"
for i in $(seq 1 40); do req demo-pulse "/" 200 "$((8 + i % 7)).5"; done
for i in $(seq 1 12); do req demo-pulse "/reports?page=$i" 200 "$((600 + i * 40))"; done
for i in $(seq 1 6);  do req demo-pulse "/missing/$i" 404 "3.2"; done
for i in $(seq 1 3);  do req demo-pulse "/checkout" 500 "$((900 + i * 100))"; done
for i in $(seq 1 15); do req demo-blog "/posts/$i" 200 "$((20 + i))"; done
echo "queries"
for i in $(seq 1 10); do post "{\"type\":\"query\",\"site\":\"demo-pulse\",\"sql\":\"select * from reports where owner_id = $i\",\"time_ms\":$((90 + i))}"; done
post '{"type":"query","site":"demo-pulse","sql":"select * from users where id = 1","time_ms":1.5}'
echo "done: open http://$H/pulse (try 1h / 24h / 7d)"
