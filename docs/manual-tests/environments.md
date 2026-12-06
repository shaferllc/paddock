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

## Real staging and production sites

Use a site you own. `paddock links set demo staging https://your-staging.example.com/`.

1. Page speed, refusals: `paddock lighthouse demo --env staging` is refused and says `--i-own-this`. `paddock lighthouse demo --env production --i-own-this` says the site has no production link. `paddock lighthouse demo --url http://127.0.0.1:8000/ --env staging --i-own-this` and `--url http://10.0.0.5/` are refused (local / private address).
2. Page speed, run: `paddock lighthouse demo --env staging --i-own-this`: prints the target with `[staging]`, a score and findings; no query string anywhere. Run it 5 times in a minute: the fifth is refused (4 a minute). Open `/lighthouse`: pick Environment "Staging (site link)": the banner shows the staging badge and the origin, the Run button is off until "I own this site" is ticked, and changing the site, environment, URL or path unticks it. The run appears under `demo@staging` with a staging badge and does not diff against local runs. "Typed URL" with no link works the same way.
3. Full Lighthouse (needs `lighthouse` and Chrome): `paddock lighthouse demo --env staging --i-own-this --full`: scores for the staging site; the page shows the staging badge on the result. Third-party scripts are not loaded in this run (host pin).
4. Webhook replay, preview: capture one (`curl -XPOST 127.0.0.1:9913/h/stripe -H 'Cookie: s=1' -H 'Stripe-Signature: t=1,v1=ab' -d '{"id":"evt_1"}'`), then `paddock webhooks replay <id> --env staging --path /hooks/stripe --preview`: prints the exact request, drops the cookie and the signature (listed under "Dropped headers"), and says nothing was sent. `--keep-signatures` keeps the signature header.
5. Webhook replay, send: the same without `--preview` is refused ("confirm its host"); `--confirm-host wrong.example.com` is refused; with the right host it sends and prints the status; the daemon log has one `remote webhook-replay env=staging target=https://...` line with no header values, query or body. `--url http://127.0.0.1:9/ --env staging --confirm-host 127.0.0.1` and a URL on a private address are refused. More than 10 in a minute is refused. In the page (Webhooks > a capture > Replay), choose Staging: "Preview request" shows the request; the red "Send to <host>" button stays off until you type the host; editing anything asks for a new preview.
6. Remote logs: `paddock ingest enable --env staging`, then `curl -XPOST 127.0.0.1:9915/ingest/logs -H "Authorization: Bearer <token>" -H 'X-Paddock-Site: shop' -d '{"level":"error","message":"boom password=hunter2","logger":"billing"}'` is 200. In Live logs (`/logs`) a source `shop · staging (remote)` appears within 8 s; the line shows a staging badge, ERROR, `[billing] boom password=***`. The All / local / staging / production filter hides it when "local" is chosen. `GET 127.0.0.1:9915/logs` with the token is 404. A client kit: `PADDOCK_ENV=staging PADDOCK_INGEST_URL=http://127.0.0.1:9915/ingest PADDOCK_INGEST_TOKEN=<token> python3 -c "import logging, sys; sys.path.insert(0,'clients/python'); import paddock; l=logging.getLogger('t'); l.addHandler(paddock.Handler()); l.warning('slow %s', 12)"` shows a WARNING line. 101 lines in one post is a 400; a 200 KB body is a 413.
