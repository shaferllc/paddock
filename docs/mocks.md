# HTTP mocks

`paddock mock` serves canned third-party APIs locally, so an app can develop against Stripe or similar without the network. Each mock answers at `http://<name>.mock.test` (the daemon's primary TLD), routed the same way as a `paddock proxy` host.

```sh
paddock mock add stripe POST /v1/charges --status 201 --body '{"id":"ch_1","paid":true}'
paddock mock add stripe GET  /v1/charges/:id --body '{"id":"ch_1"}'
paddock mock import openapi.json --name petstore   # OpenAPI 3, JSON only
paddock mock list
paddock mock log stripe        # recent requests (also http://127.0.0.1:9912/mocks)
paddock mock rm stripe
```

Then point the app at `http://stripe.mock.test`.

## File format

`~/.paddock/mocks/<name>.toml` (the file name is the mock name: `a-z`, `0-9`, `-`):

```toml
delay_ms = 250            # optional latency, capped at 10000

[[route]]
method = "GET"            # or "*"
path   = "/v1/charges/:id"   # `:param` = one segment; a trailing `*` = the rest
status = 200              # default 200
headers = { "x-request-id" = "req_1" }
body = { id = "ch_1", paid = true }   # a table/array is served as JSON; a string is sent as-is

[[route]]
method = "GET"
path   = "/v1/customers"
[route.when.query]        # optional matchers: every listed pair must match
limit = "1"
[route.when.header]
Authorization = "Bearer sk_test"
```

The first matching route wins. A request that matches nothing gets a 404 JSON body listing the method, path and the routes the mock knows.

Limits: a body is at most 1 MB, a mock at most 500 routes, and `delay_ms` is capped at 10 s. The request log keeps the last 200 requests per mock.

## OpenAPI import

Each path and method becomes a route returning the lowest 2xx response's `example`, or a minimal value built from its JSON schema (`$ref`, `allOf`, `oneOf`/`anyOf` first branch, enums, formats). YAML files are not supported; convert to JSON first.

Editing a file by hand is fine; run `paddock mock add` (or restart the daemon) to have it re-read.
