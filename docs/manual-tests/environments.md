# Environments and remote ingest

Needs a running daemon. Use a throwaway token; never paste real production credentials.

## Tagging

1. Debug > Walkthrough > "Tag events as local, staging or production": press "Send one dump per environment", then Run check. Expect pass: `local, staging, production` seen (the untagged dump is local, `Staging` and `prod` were normalised).
2. Open Dumps (`http://127.0.0.1:9912/dumps-view`). The toolbar shows All 3, local 1, staging 1, production 1. Click staging: only that dump remains, with a staging badge. Reload: staging is still selected. Open `?env=production`: production wins over the remembered choice.
3. `curl -s -XPOST 127.0.0.1:9912/ -d '{"type":"dump","label":"hdr"}' -H 'X-Paddock-Env: prod'`: the dump is badged production. A body `"environment":"qa"` shows a custom badge and a `qa` filter button.
4. Exceptions, Queries, Traces, Webhooks, Requests and Mail each have the same filter and row badges. Post a Sentry envelope with `"environment":"production"` and the same error with `"staging"`: two groups.
5. `PADDOCK_ALERT_ENVS=production` in the daemon's environment, restart, repeat the staging error: no alert; production alerts read `New exception · site [production]`.

## Remote ingest

1. `paddock ingest status` says it is off; `nc -z 127.0.0.1 9915` fails.
2. `paddock ingest enable --env staging --tunnel https://example.test`. Within a few seconds `curl -i 127.0.0.1:9915/health -H "Authorization: Bearer <token>"` returns 200 `{"ok":true,"environment":"staging"}`. `~/.paddock/state/ingest.json` is mode 600.
3. `curl -i -XPOST 127.0.0.1:9915/ingest/dumps -H "Authorization: Bearer <token>" -d '{"type":"dump","label":"remote","environment":"local","site":"x"}'` is 200; the dump appears under staging, site `remote` (the body's claims are ignored).
4. Refusals: no token 401; wrong token 401; `GET /traces.json`, `/tinker`, `/exceptions.json` with a valid token 404; `Origin: https://evil.test` 403; a 200 KB body 413.
5. `paddock ingest rotate --env staging`: the old token gets 401 on the next request, the new one 200. `paddock ingest disable --all`: 401 for all.
6. Point a Sentry SDK at `https://<token>@host/ingest/1` (or `curl` an envelope with `X-Sentry-Auth: Sentry sentry_key=<token>`): the event appears in Traces/Exceptions with the staging badge, site `remote`.
7. Clients: `PADDOCK_ENV=staging PADDOCK_INGEST_URL=http://127.0.0.1:9915/ingest PADDOCK_INGEST_TOKEN=<token> php clients/php/exercise.php` (or any kit) lands under staging.

## Probing

1. `paddock loadtest --url https://example.com/` is refused and prints the warning. Add `--i-own-this --duration 5 --concurrency 2 --rps 5` against a site you own: runs, `rps` stays at or under 5. `--duration 31` or `--concurrency 17` is refused. `--url https://u:p@example.com/` is refused.
2. `paddock loadtest --url http://demo.test/` runs against the local site without `--i-own-this`.
3. API client: a request to `https://staging.example.com/x` says to turn on "Allow a real site"; with it on, the response shows and the history URL has no credentials.
