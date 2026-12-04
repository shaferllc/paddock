#!/usr/bin/env bash
# Push sample outbound calls through the proxy so /outbound has something to show.
# Safe: loopback only. The "third party" is a local mock (outbound-stub.mock.test), because the
# proxy refuses to connect to loopback/private addresses. Needs `paddock` on PATH and a running daemon.
set -eu
P=${PADDOCK_OUTBOUND:-$(paddock outbound url 2>/dev/null || echo http://127.0.0.1:9914)}
P=${P#http://}
HOST=outbound-stub.mock.test
echo "creating the stub mock (outbound-stub)"
paddock mock add outbound-stub GET /v1/charges/:id --status 200 --body '{"id":"ch_123","paid":true,"amount":4200}' >/dev/null
paddock mock add outbound-stub POST /v1/charges --status 402 --body '{"error":{"type":"card_error","message":"Your card was declined."}}' >/dev/null
sleep 2   # the daemon reloads mocks
via() { curl -s -m 10 -o /dev/null -w "%{http_code} $1 $2\n" -x "http://seed-demo@$P" "${@:3}" -X "$1" "$2" || true; }
echo "plain http through the proxy (recorded in full)"
via GET  "http://$HOST/v1/charges/ch_1?api_key=sk_test_123"
via GET  "http://$HOST/v1/charges/ch_2" -H 'Authorization: Bearer sk_test_123'
via POST "http://$HOST/v1/charges" -H 'content-type: application/json' -d '{"amount":999,"client_secret":"cs_abc"}'
echo "https CONNECT (an opaque tunnel until you inspect the host)"
curl -sk -m 10 -o /dev/null -w "%{http_code} CONNECT $HOST:443\n" -x "http://seed-demo@$P" "https://$HOST/v1/charges/ch_3" || true
echo "a failure, and a refusal (loopback targets are never relayed)"
via GET "http://does-not-exist.invalid/"
via GET "http://127.0.0.1:22/"
echo "done: open http://127.0.0.1:9912/outbound (paddock outbound open for the token)"
