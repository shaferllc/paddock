#!/usr/bin/env bash
# Push one realistic request into the running daemon so /timeline has something to stitch:
# 13 queries (an N+1 pattern), a dump, a timer, a queued job, all sharing a request id,
# plus a second, clean request. Safe: only loopback, only the public dumps ingest endpoint.
# Mail and exceptions need real sources (SMTP sink, Laravel log); see docs/manual-tests/timeline.md.
set -eu
H=${PADDOCK_DUMPS:-127.0.0.1:9912}
post() { curl -s -m 10 -o /dev/null -H 'content-type: application/json' -d "$1" "http://$H/"; }
now_ms() { python3 -c 'import time;print(int(time.time()*1000))'; }
R="tl-$(date +%s)"; S=timeline-demo
t0=$(now_ms)
post "{\"type\":\"measure\",\"site\":\"$S\",\"request\":\"$R\",\"name\":\"load orders\",\"action\":\"start\"}"
for i in 1 2 3 4 5 6 7 8 9 10 11 12; do
  post "{\"type\":\"query\",\"site\":\"$S\",\"request\":\"$R\",\"sql\":\"select * from users where id = ?\",\"bindings\":[$i],\"time_ms\":4}"
  sleep 0.03
done
post "{\"type\":\"dump\",\"site\":\"$S\",\"request\":\"$R\",\"label\":\"order\",\"color\":\"green\",\"value\":{\"id\":42,\"api_key\":\"sk_live_should_be_masked\"}}"
post "{\"type\":\"query\",\"site\":\"$S\",\"request\":\"$R\",\"sql\":\"select * from orders where note like ?\",\"bindings\":[\"%rush%\"],\"time_ms\":180}"
sleep 0.2
post "{\"type\":\"job\",\"site\":\"$S\",\"request\":\"$R\",\"name\":\"App\\\\Jobs\\\\SendReceipt\",\"status\":\"queued\"}"
post "{\"type\":\"measure\",\"site\":\"$S\",\"request\":\"$R\",\"name\":\"load orders\",\"action\":\"stop\"}"
took=$(( $(now_ms) - t0 + 20 ))
post "{\"type\":\"request\",\"site\":\"$S\",\"request\":\"$R\",\"method\":\"GET\",\"url\":\"https://$S.test/orders?page=2&token=hunter2\",\"status\":200,\"time_ms\":$took}"
# A second request that did nothing interesting (no badges).
post "{\"type\":\"request\",\"site\":\"$S\",\"request\":\"$R-b\",\"method\":\"GET\",\"url\":\"/health\",\"status\":204,\"time_ms\":6}"
echo "seeded request $R ($took ms) on site $S"
echo "open http://$H/timeline  (expect 1 request with 13 queries, 11 dup, 1 job, 1 dump, 1 timer; token in the URL is masked)"
