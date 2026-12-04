#!/usr/bin/env bash
# Push a small three-service trace (one failing span), a Sentry error event and a transaction into
# the running daemon's trace ingest. Safe: loopback only, public ingest endpoints only.
set -eu
T=${PADDOCK_TRACES:-127.0.0.1:${PADDOCK_TRACES_PORT:-4318}}
hex() { od -An -N"$1" -tx1 /dev/urandom | tr -d ' \n'; }
now=$(( $(date +%s) * 1000000000 )); ms=1000000
TR=$(hex 16); A=$(hex 8); B=$(hex 8); C=$(hex 8); D=$(hex 8)
span() { # service spanId parent name startOffsetMs durMs statusCode
  printf '{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"%s"}}]},"scopeSpans":[{"spans":[{"traceId":"%s","spanId":"%s","parentSpanId":"%s","name":"%s","kind":2,"startTimeUnixNano":"%s","endTimeUnixNano":"%s","attributes":[{"key":"http.method","value":{"stringValue":"POST"}},{"key":"retry","value":{"intValue":"0"}}],"status":{"code":%s,"message":"%s"}}]}]}' \
    "$1" "$TR" "$2" "$3" "$4" "$((now + $5 * ms))" "$((now + ($5 + $6) * ms))" "$7" "$([ "$7" = 2 ] && echo 'card declined' || true)"
}
echo "OTLP trace $TR (web -> api -> payments, payments fails)"
body="{\"resourceSpans\":[$(span web "$A" "" 'POST /checkout' 0 320 1),$(span api "$B" "$A" 'orders.create' 20 270 1),$(span payments "$C" "$B" 'stripe.charge' 90 150 2),$(span api "$D" "$B" 'db insert order' 250 30 1)]}"
curl -s -m 5 -H 'content-type: application/json' -d "$body" "http://$T/v1/traces"; echo
EV=$(hex 16); TX=$(hex 16); TT=$(hex 16); ts=$(date +%s)
echo "Sentry error event + transaction (DSN http://paddock@$T/1)"
err='{"event_id":"'$EV'","level":"error","platform":"php","environment":"local","release":"shop@1.4.0","server_name":"mbp","transaction":"POST /checkout","timestamp":'$ts'.5,"tags":{"user_plan":"pro","php":"8.3"},"exception":{"values":[{"type":"Stripe\\Exception\\CardException","value":"Your card was declined.","stacktrace":{"frames":[{"filename":"vendor/stripe/stripe-php/lib/ApiRequestor.php","lineno":202,"function":"_interpretResponse","in_app":false},{"filename":"app/Services/Billing.php","lineno":58,"function":"App\\Services\\Billing::charge","in_app":true},{"filename":"app/Http/Controllers/CheckoutController.php","lineno":31,"function":"store","in_app":true}]}}]},"breadcrumbs":{"values":[{"timestamp":'$ts'.1,"category":"http","message":"GET /cart","level":"info"},{"timestamp":'$ts'.3,"category":"query","message":"select * from carts where id = ?","level":"info"}]}}'
tx='{"type":"transaction","event_id":"'$TX'","transaction":"POST /checkout","server_name":"mbp","start_timestamp":'$ts'.0,"timestamp":'$ts'.32,"contexts":{"trace":{"trace_id":"'$TT'","span_id":"'$(hex 8)'","op":"http.server","status":"internal_error"}},"spans":[{"span_id":"'$(hex 8)'","op":"db.query","description":"select * from carts","start_timestamp":'$ts'.01,"timestamp":'$ts'.05,"status":"ok"}]}'
{ printf '{"event_id":"%s","sent_at":"2026-01-01T00:00:00Z"}\n' "$EV"
  printf '{"type":"event","length":%s}\n%s\n' "${#err}" "$err"
  printf '{"type":"transaction","length":%s}\n%s\n' "${#tx}" "$tx"; } |
  curl -s -m 5 --data-binary @- "http://$T/api/1/envelope/"; echo
echo "done: open http://${PADDOCK_DUMPS:-127.0.0.1:9912}/traces"
