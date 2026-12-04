# Outbound (`/outbound`)

**Get data in:** `scripts/seed-outbound.sh` (needs `paddock` on PATH). It creates a local mock `outbound-stub` and sends calls through the proxy as the "site" `seed-demo`. Or link `demo-outbound` (`~/Projects/Apps/paddock-demos/demo-outbound`), run `paddock outbound on demo-outbound`, and reload its page.

**Expected after one seed run** (open with `paddock outbound open` for the token):
- A host group `outbound-stub.mock.test` with 4 calls: `GET /v1/charges/ch_1?api_key=[REDACTED]` 200, `GET /v1/charges/ch_2` 200, `POST /v1/charges` 402 (red-ish), and a `tunnel` row (CONNECT, 200, "encrypted tunnel").
- A group `does-not-exist.invalid` with one `ERR`-style 502 row (DNS error text in the detail) and a group `127.0.0.1` with one 403 whose error says "refused ... loopback or private".
- Selecting a plain-http call shows masked headers (`authorization` is `[REDACTED]`), timing and sizes; "Copy as curl" copies a command with `[REDACTED]` still in it.
- Turn on "Capture text bodies", re-run the seed: the bodies tab shows the JSON; the POST body shows `client_secret` as `[REDACTED]`. "Mock this" on the `ch_1` call (name `stripe-copy`) reports "Saved to mock"; `paddock mock list` shows it.
- Tunnel row: "Inspect" on the group's header decrypts that host only. The app must trust the Paddock CA (`~/.paddock/certs/ca.pem`): `curl --cacert ~/.paddock/certs/ca.pem -x $(paddock outbound url) https://outbound-stub.mock.test/v1/charges/ch_3` then shows as an `https` row with headers. Without the CA, the call is a failed tunnel whose detail says to trust the CA.
- `paddock outbound url` prints `http://127.0.0.1:<port>`; `paddock outbound status` lists routed sites and inspected hosts.
- Env injection: `paddock outbound on <php-site>`; that site's `$_SERVER['PADDOCK_OUTBOUND_PROXY']` is `http://<site>@127.0.0.1:<port>` on its next request. A site that is not on has none.

**Negative:** `curl -x $(paddock outbound url) http://127.0.0.1:22/` and `curl -p -x $(paddock outbound url) https://localhost:5432/` return 403 and the target is never contacted. Without the token the page is read-only (switches disabled); `curl -X POST http://127.0.0.1:9912/outbound/ctl -H 'Sec-Fetch-Site: same-origin' -d '{}'` is 403.
