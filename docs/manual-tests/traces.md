# Traces + Sentry: manual checks

Ingest listens on `127.0.0.1:4318` (`PADDOCK_TRACES_PORT`); the page is `http://127.0.0.1:9912/traces`. If 4318 is taken the daemon logs "trace ingest not started" and skips it.

**Get data in** - `scripts/seed-traces.sh`, or `paddock traces url` for the endpoint and DSN:
- OTLP/HTTP, **JSON only** (no protobuf decoder is bundled): `OTEL_EXPORTER_OTLP_PROTOCOL=http/json OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=http://127.0.0.1:4318/v1/traces`.
- Sentry: set the DSN to `http://paddock@127.0.0.1:4318/1`; no code change. Turn SDK compression off (gzip bodies get a 415).

**Expected after the seed script**
- Traces tab: one trace "POST /checkout", `3 svc`, `1 err`, ~320 ms, plus the transaction's trace (2 spans).
- Selecting the first one draws a waterfall: web / api / payments / api lanes, indented by parent; the `stripe.charge` bar is red. Click it: attributes show `status card declined`, `http.method POST`, `retry 0`.
- Events tab: an `error` row "Stripe\Exception\CardException: Your card was declined." Detail shows frames newest first (`CheckoutController.php:31` first, vendor frame dimmed), breadcrumbs newest first (`query`, then `http`), tags `user_plan=pro`, `php=8.3`, release `shop@1.4.0`. A `tx` row "POST /checkout" (250-320 ms) with an "Open trace" button.
- `paddock traces url` prints the OTLP URL and `http://paddock@127.0.0.1:4318/1`; `paddock traces open` opens the page with the token.

**Negative checks**
- `curl -s -o /dev/null -w '%{http_code}' -H 'Host: evil.example' -d '{}' http://127.0.0.1:4318/v1/traces` is 403.
- `curl -s -w ' %{http_code}\n' -H 'content-type: application/x-protobuf' -d x http://127.0.0.1:4318/v1/traces` is 415 with the `http/json` hint; a body over 1 MB is 413; `{oops` is 400.
- Clear is disabled when the page is opened without the token; `curl -X POST http://127.0.0.1:9912/traces/clear` is 403.
- Rings: sending more than 500 spans (or events) keeps only the newest 500.
