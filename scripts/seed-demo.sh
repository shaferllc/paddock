#!/usr/bin/env bash
# Push sample data into the running daemon so every debug tool has something to show.
# Safe: only loopback, only the public ingest endpoints. Re-run any time.
set -eu
H=${PADDOCK_DUMPS:-127.0.0.1:9912}; W=${PADDOCK_WEBHOOKS:-127.0.0.1:9913}
post() { curl -s -m 70 -o /dev/null -H 'content-type: application/json' -d "$1" "http://$H/"; }
R="demo-$(date +%s)"
echo "queries (one N+1 pattern + one slow query)"
for i in 1 2 3 4 5 6 7 8 9 10 11 12; do
  post "{\"type\":\"query\",\"site\":\"demo-queries\",\"request\":\"$R\",\"sql\":\"select * from users where id = ?\",\"bindings\":[$i],\"time_ms\":2.$i}"
done
post "{\"type\":\"query\",\"site\":\"demo-queries\",\"request\":\"$R\",\"sql\":\"select * from orders where note like ?\",\"bindings\":[\"it's 50% off\\\\\"],\"time_ms\":740}"
post "{\"type\":\"request\",\"site\":\"demo-queries\",\"request\":\"$R\",\"method\":\"GET\",\"url\":\"/orders\",\"status\":200,\"time_ms\":812}"
echo "dumps (colors, label, screen, measure)"
post '{"type":"dump","site":"demo-tinker","label":"order","color":"green","value":{"id":42,"items":[{"sku":"a1","qty":2}],"paid":true}}'
post '{"type":"dump","site":"demo-tinker","label":"before save","color":"red","value":["x","y"]}'
post '{"type":"dump","site":"demo-tinker","screen":"checkout","label":"cart","color":"blue","value":{"total":19.5}}'
post '{"type":"measure","site":"demo-tinker","request":"r1","name":"import","action":"start","time_ms":1000,"memory":1000000}'
post '{"type":"measure","site":"demo-tinker","request":"r1","name":"import","action":"stop","time_ms":1250,"memory":3000000}'
echo "webhooks (capture listener $W)"
curl -s -m 5 -o /dev/null -H 'content-type: application/json' -H 'X-GitHub-Event: push' -d '{"ref":"refs/heads/main","repository":{"name":"demo"}}' "http://$W/h/github"
curl -s -m 5 -o /dev/null -H 'content-type: application/json' -d '{"type":"payment_intent.succeeded","data":{"object":{"amount":4200}}}' "http://$W/h/stripe"
echo "mock (stripe.mock.test)"
curl -s -m 5 -o /dev/null --resolve stripe.mock.test:80:127.0.0.1 http://stripe.mock.test/v1/charges/ch_1 || true
echo "done: open http://$H/ and check queries, dumps-view, webhooks, mocks, performance"
