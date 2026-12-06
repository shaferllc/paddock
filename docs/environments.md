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

This writes a token to `~/.paddock/state/ingest.json` (mode 0600) and prints how to configure the app. Within a couple of seconds the daemon starts a listener on **127.0.0.1:9913** (`PADDOCK_INGEST_PORT`). Nothing is exposed until you make it reachable yourself.

Configure the app (the token decides the environment, whatever the payload claims):

| Tool | Setting |
| --- | --- |
| Sentry SDK | `SENTRY_DSN=https://<token>@paddock.example.com/ingest/1` |
| OpenTelemetry | `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=https://paddock.example.com/ingest/v1/traces` and `OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer <token>"` |
| Paddock kits | `PADDOCK_ENV=production PADDOCK_INGEST_URL=https://paddock.example.com/ingest PADDOCK_INGEST_TOKEN=<token>` |
| Anything else | `POST /ingest/dumps` with `Authorization: Bearer <token>` and a JSON body |

Manage tokens:

```
paddock ingest status [--show-tokens]
paddock ingest rotate --env production     # the old token stops working at once
paddock ingest disable --env production    # or --all
```

### Tunnel recipes (you run these)

- **Cloudflare quick tunnel**: `cloudflared tunnel --url http://127.0.0.1:9913` prints a `https://….trycloudflare.com` URL. Use it as `--tunnel`. A named tunnel gives a stable hostname.
- **SSH reverse tunnel** to a server you control: `ssh -R 127.0.0.1:9913:127.0.0.1:9913 you@server`, then put TLS in front of the server's port 9913 (nginx or Caddy) so the app can reach `https://paddock.example.com`.
- **Tailscale or WireGuard**: no public tunnel needed; use the machine's tailnet address with a TLS terminator, or `tailscale serve`.

Always use HTTPS between the app and the tunnel; the token is a bearer credential.

### Security model

- The daemon stays bound to 127.0.0.1. There is no setting that makes it listen publicly.
- The remote listener serves exactly four routes: `POST /dumps`, `POST /v1/traces`, `POST /api/<n>/envelope/` (an optional `/ingest` prefix is accepted) and `GET /health`. Every other path, including every viewer, admin and Web Tinker route, is a 404 whatever token is presented. Tests prove it, and prove the reverse: the viewer listener refuses a tunnelled `Host` outright, and its access token is never accepted as an ingest token.
- Tokens are 192 bits, one per environment, compared in constant time, stored 0600, never logged and never echoed by `status` unless you ask. The Sentry key of a DSN is treated as the token, never as a site name.
- Limits: 128 KB per dump and 1 MB per trace or envelope; 600 requests a minute per environment (429 after that); failed authentications are rate limited too; 32 connections; slow clients are cut off; compressed bodies and requests with an `Origin` header (browsers) are refused.
- A remote request cannot hold a breakpoint open (`pause` is dropped) and cannot forge an alert.
- Captured production data is data. Events are kept in memory (dumps, traces, exceptions); redact what you do not want on your laptop in the app before it sends it.

## Probing real sites

- **Load test**: `paddock loadtest --url https://staging.example.com/health --i-own-this`. Without `--i-own-this` a non-local URL is refused and the warning is printed. Real sites get lower caps than local ones: 30 s, 16 connections and a request-rate ceiling (`--rps`, default 20, max 100). A `.test` URL is treated as the local site.
- **API client** (`/api`): tick "Allow a real site" to send a saved request to a staging or production URL. Variables and secrets work as before; secret values are still masked in history and curl.
- URLs must be `http://` or `https://` and may not contain `user:password@`; credentials never reach a log or the run history (a load-test run shows the path without its query string).

## Known limits

- Live logs read local files only; remote logs are not ingested.
- Webhook and request replay go to local sites only.
- The page-speed audit and `paddock health` examine local sites.
- Browser-side Sentry/OTLP (a page posting from a visitor's browser) is refused by design (no `Origin`).
- The Rust client kit sends remote ingest over plain http only (no TLS stack); use a local forwarder or another kit.
