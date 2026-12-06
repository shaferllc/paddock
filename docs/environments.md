# Environments: local, staging and production

Every event Paddock captures carries an **environment**: `local`, `staging`, `production`, or a name of your own. Local apps need nothing. A real staging or production app can send events to your machine too, through a tunnel you run, so every debug tool works with real sites.

## The environment tag

| Where | How it is read |
| --- | --- |
| Dumps, queries, logs, requests (JSON posted to the receiver) | top-level `"environment"`, or the `X-Paddock-Env` header when the body has none |
| Sentry events and transactions | the event's `environment` (SDK option `environment`) |
| OpenTelemetry spans | resource attribute `deployment.environment.name` (or the older `deployment.environment`), or `X-Paddock-Env` |
| Webhook captures | the capture's `X-Paddock-Env` header |
| Mail | the message's `X-Paddock-Env` header |
| Everything Paddock serves itself (the proxy, logs, local mail) | `local` |

Names are normalised: `prod` and `production` become `production`, `stage` and `staging` become `staging`, `dev`, `development`, `test` and empty become `local`. Any other name (`qa`, `preview-2`) is kept lowercase if it is up to 32 characters of `a-z 0-9 . _ -`; anything else is `local`. Events may also carry `release` and `host`.

The client kits in `clients/` (PHP, Go, Rust, Node, Python, Ruby) read `PADDOCK_ENV`, then `APP_ENV` (plus `NODE_ENV`, `RAILS_ENV`/`RACK_ENV`, `FLASK_ENV` where that is the convention), and send the tag on every event. `PADDOCK_RELEASE` sets the release.

### In the viewers

Dumps, Queries, Exceptions, Traces, Webhooks, Requests and Mail show an environment badge on each row and an **All / local / staging / production** filter with counts (custom names appear once seen). The choice is remembered per page in the browser; `?env=staging` in the URL overrides it. The same staging and production failure is a separate group in Exceptions, so resolving one never hides the other.

### Alerts

Native alerts (N+1, failed job, slow route, new exception) name a non-local environment: `New exception · shop [production]`. To alert only for some environments set `PADDOCK_ALERT_ENVS=production,staging` for the daemon (default: all). The Sentry alert budget (10 a minute) is shared across environments.

## Sending a real staging or production app to Paddock

Remote ingest is **off by default** and **opt-in per environment**.

```
paddock ingest enable --env production --tunnel https://paddock.example.com
```

This writes a token to `~/.paddock/state/ingest.json` (mode 0600) and prints how to configure the app. Within a couple of seconds the daemon starts a listener on **127.0.0.1:9915** (`PADDOCK_INGEST_PORT`). Nothing is exposed until you make it reachable yourself.

Configure the app (the token decides the environment, whatever the payload claims):

| Tool | Setting |
| --- | --- |
| Sentry SDK | `SENTRY_DSN=https://<token>@paddock.example.com/ingest/1` |
| OpenTelemetry | `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=https://paddock.example.com/ingest/v1/traces` and `OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer <token>"` |
| Paddock kits | `PADDOCK_ENV=production PADDOCK_INGEST_URL=https://paddock.example.com/ingest PADDOCK_INGEST_TOKEN=<token>` |
| Anything else | `POST /ingest/dumps` (or `/ingest/logs`) with `Authorization: Bearer <token>` and a JSON body |

Manage tokens:

```
paddock ingest status [--show-tokens]
paddock ingest rotate --env production     # the old token stops working at once
paddock ingest disable --env production    # or --all
```

### Tunnel recipes (you run these)

- **Cloudflare quick tunnel**: `cloudflared tunnel --url http://127.0.0.1:9915` prints a `https://….trycloudflare.com` URL. Use it as `--tunnel`. A named tunnel gives a stable hostname.
- **SSH reverse tunnel** to a server you control: `ssh -R 127.0.0.1:9915:127.0.0.1:9915 you@server`, then put TLS in front of the server's port 9915 (nginx or Caddy) so the app can reach `https://paddock.example.com`.
- **Tailscale or WireGuard**: no public tunnel needed; use the machine's tailnet address with a TLS terminator, or `tailscale serve`.

Always use HTTPS between the app and the tunnel; the token is a bearer credential.

### Security model

- The daemon stays bound to 127.0.0.1. There is no setting that makes it listen publicly.
- The remote listener serves exactly five routes: `POST /dumps`, `POST /logs`, `POST /v1/traces`, `POST /api/<n>/envelope/` (an optional `/ingest` prefix is accepted) and `GET /health`. Every other path, including every viewer, admin and Web Tinker route (`GET /logs` and the `/logs/*.json` feeds are the viewer's, not the ingest route), is a 404 whatever token is presented. Tests prove it, and prove the reverse: the viewer listener refuses a tunnelled `Host` outright, and its access token is never accepted as an ingest token.
- Tokens are 192 bits, one per environment, compared in constant time, stored 0600, never logged and never echoed by `status` unless you ask. The Sentry key of a DSN is treated as the token, never as a site name.
- Limits: 128 KB per dump or log post and 1 MB per trace or envelope; 600 requests a minute per environment (429 after that); failed authentications are rate limited too; 32 connections; slow clients are cut off; compressed bodies and requests with an `Origin` header (browsers) are refused.
- A remote request cannot hold a breakpoint open (`pause` is dropped) and cannot forge an alert.
- Captured production data is data. Events are kept in memory (dumps, traces, exceptions); redact what you do not want on your laptop in the app before it sends it.

### Live logs from a real app

A staging or production app can ship log lines to the **Live logs** page (`/logs`) with the same token. `POST /ingest/logs` takes one line or a batch:

```
{"level":"error","message":"charge failed","logger":"billing","time":1760000000000}
{"lines":[{"level":"warning","message":"slow"},{"level":"info","message":"ok"}]}
```

The token decides the environment and the site label (`X-Paddock-Site` or the token's own); whatever the body claims is ignored. Lines show up as a source `<site> · <environment> (remote)` with the usual environment badge and the All / local / staging / production filter. The client kits send them for you when `PADDOCK_INGEST_URL` and `PADDOCK_INGEST_TOKEN` are set: Python `logging.Handler`, Go `slog` handler, Rust `tracing` layer, Node `log()`, PHP `paddock_log()` and a Monolog handler, Ruby `Paddock::Logger` / `LogDevice` (`clients/README.md`). With no ingest URL the same calls keep going to the local dumps receiver as before. There is no ssh tailing.

- Limits: 128 KB a post, 100 lines a post, 4000 characters a line, 3000 lines a minute per environment (the rest are dropped and counted; a request with only dropped lines gets a 429), 5000 lines in memory across every environment (oldest first out), 32 sources (a new site past that is filed under `other`). Lines live in memory only; restarting the daemon clears them.
- Redaction: every line is masked on arrival, before it is stored, with the same maskers the exceptions code uses: `password=`, `token=`, `secret`, `api_key`, `Authorization: Bearer ...`, `user:pass@host`, well-known token shapes (`sk_live_`, `ghp_`, `AKIA...`, JWTs) and long opaque runs. Still, redact what you do not want on your laptop in the app.
- Rate: every post counts against the 600 requests a minute per environment, so send warnings and errors (or batch), not every debug line.

## Probing real sites

Three tools can aim at a staging or production site. All of them default to local; all of them take the URL from the site's own link (`paddock links set <site> staging https://...`, only `staging` and `production` are stored per site) or a URL you type, and refuse anything but a real http(s) host with no `user:password@`.

Common rules: the name is resolved once, only public addresses are used, and the connection goes to exactly that address (a name that resolves to loopback, private, link-local or similar space is refused, so a DNS rebind cannot reach your network); credentials in URLs never reach a log, history or the page; query strings are shown in the exact-request preview but are never logged or stored in results.

### Page-speed audit

`paddock lighthouse <site> --env staging|production --i-own-this` audits the site's link; `--url https://... --env staging` a typed one; `--full` runs the real Lighthouse. The page has an Environment menu (Local, Staging, Production, typed URL), shows the target with its environment badge before anything runs, and keeps the Run buttons off until you tick "I own this site or have permission to test it". The daemon enforces the same confirmation, so the CLI and MCP cannot skip it.

- The light audit makes about 40 GET requests (page, three timing fetches, same-host assets), follows no redirects (a 301 is the finding, with where it points), sends no cookies or credentials, and runs at most 4 times a minute with one at a time.
- The full Lighthouse run starts headless Chrome with `--host-resolver-rules` pinning the audited host to the address that was just checked and failing every other name, so a page cannot steer Chrome at your network. The price: third-party assets (CDNs, analytics) are not loaded during a remote full run, so its scores are lower-bound for pages that depend on them. Verified: with the pin pointing at the wrong address the run never produces a result.
- Results are labelled with the environment and the target origin, and filed under `<site>@<environment>` so production never diffs against local; each run stores the path without its query string.

### Webhook replay

`paddock webhooks replay <id> --site <site>` replays a capture to the local site, as before. `--env staging|production` (the site's link) or `--url https://... --env staging` sends it to a real server.

1. **Preview first.** `--preview` (the page: "Preview request") prints the exact method, URL, headers and body that would go out, plus the headers that were dropped. Nothing is sent.
2. **Type the host.** Sending needs `--confirm-host shop.example.com`: the host of the target, typed by you (the page: type it into the box that appears after a preview). Any change to the target, path or edits asks again.
3. **Path.** A real site is never sent the capture's own `/h/<name>` path: give `--path`, or the link's own path is used.
4. **Headers.** Hop-by-hop headers, cookies, `Authorization`, `X-Forwarded-*`, `Forwarded`, `X-Real-IP`, `CF-*`, API-key and CSRF headers and Paddock's own headers are always dropped. Signature headers (`Stripe-Signature`, `X-Hub-Signature-256`, `X-Shopify-Hmac-*`, ...) are dropped unless you opt in with `--keep-signatures` (or re-sign with a secret you type); previews mask values.
5. **Limits.** 10 replays a minute; private and loopback targets are refused (use the local replay); method GET, POST, PUT, PATCH or DELETE; the response shown is the first 4 KB, secret-masked.
6. **Audit.** One line per send goes to the daemon log (`paddock::audit`): environment, origin, capture id, method, path without query, status, header counts. Never header values, the query or the body.

Test events (`paddock webhooks trigger`) stay local-only.

### Load test and API client

- **Load test**: `paddock loadtest --url https://staging.example.com/health --i-own-this`. Without `--i-own-this` a non-local URL is refused and the warning is printed. Real sites get lower caps than local ones: 30 s, 16 connections and a request-rate ceiling (`--rps`, default 20, max 100). A `.test` URL is treated as the local site.
- **API client** (`/api`): tick "Allow a real site" to send a saved request to a staging or production URL. Variables and secrets work as before; secret values are still masked in history and curl.

## Known limits

- Remote logs are in memory (5000 lines), masked by pattern, and need the tunnel; there is no tailing of remote files over ssh.
- Remote real-site targets (audit, replay) reach only public addresses: a staging server on a VPN or private network cannot be probed from here by design; use a tunnel's public hostname.
- Remote full Lighthouse blocks third-party hosts (see above); the light audit counts external assets but never fetches them.
- Real-site audit and replay have only been exercised against stand-in servers in tests and in the daemon's refusals; the public-internet path (resolve, TLS with the web PKI, send) is the one the load test and API client already use.
- `paddock health` examines local sites.
- Browser-side Sentry/OTLP (a page posting from a visitor's browser) is refused by design (no `Origin`).
- The Rust client kit sends remote ingest over plain http only (no TLS stack); use a local forwarder or another kit.
