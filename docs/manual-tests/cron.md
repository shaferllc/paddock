# Cron monitor (`/cron`) and general log sources (`/logs`): manual checks

**Get data in:** `scripts/seed-cron.sh` (daemon on :9912, or set `PADDOCK_DUMPS`) for ping jobs. For the scheduler, link `~/Projects/Apps/paddock-demos/demo-cron` (`paddock link ... --name demo-cron`) and run `paddock schedule on demo-cron`. For logs, the demo app writes JSON lines and plain lines under `log/`.

**Expected at `http://127.0.0.1:9912/cron` after one seed run:**
- Jobs list, failing first: `backup-db` (badge "2 failing"), `report-email` ("failed"), then `heartbeat`, `nightly-backup`, `stuck-job` (blue dot, detail says "running" and the Started line says how long ago).
- `nightly-backup` detail: Last run ok with a duration of about 2 s, "Ping URLs" shows three copyable curl commands, history has one row; click the row to see `dumped 12 tables, 4.1 MB`.
- `report-email` history row output reads `smtp login failed: password=*** for ops@example.test` (masked; the real value is never stored: check `~/.paddock/state/cron.json`).
- `heartbeat` shows three runs with no duration. Run the seed again: totals grow; after 50+ pings of one job the history stops at 50 rows.
- `demo-cron` (scheduler on): job "demo-cron . schedule:run", next run within a minute, a Scheduled tasks table listing its tasks (cron expression, command, next due), and a new history row every minute. The demo's `reports:send` task fails about one run in four: the list shows a red "failed" badge and the row's output tail shows the error; the next ok run clears the streak.
- "Run now" (needs the app's token, so open the page from the Paddock app) adds a row with source `manual` within a few seconds. In a plain browser tab the button is disabled with a tooltip.
- Missed runs: give `heartbeat` the cadence `* * * * *` in "Expected cadence" (token), stop pinging, wait two minutes: the row gets an orange "missed" badge and the alert names the expected time. One ping clears it. Sleep the Mac for a few minutes with the demo's scheduler on: "missed x N" appears until the next tick runs.
- "Problems only" hides healthy jobs. `j`/`k` move, `/` filters, `r` refreshes.

**Expected at `/logs`:** the source select lists, per site, the Laravel log, `app` files (`demo-cron . log/app.log`, newest three at most), `dev server` / `queue worker` / `scheduler` / `Reverb` for processes Paddock supervises, and "Paddock daemon". Tail `log/app.log` of demo-cron: JSON lines show a level badge (ERROR red, WARNING amber, DEBUG dim), the message plus `key=value` extras and a `{}` marker; plain lines get their level and time from the text. Use "Merge..." to pick `demo-cron . log/app.log` and `demo-cron . scheduler` together: a source column appears and lines interleave by time. A `password=` or `Authorization: Bearer` value in any log line shows as `***`.

**Negative checks:**
- `curl -i -X POST -H 'Origin: http://evil.test' http://127.0.0.1:9912/cron/ping/x` and `curl -i -H 'Sec-Fetch-Site: cross-site' http://127.0.0.1:9912/cron/ping/x` are 403 (browsers cannot ping). `curl -i http://127.0.0.1:9912/cron/ping/Bad%20Slug` is 400, `.../x/nonsense` is 400, a body over 8 KB is 413.
- `curl -i -X POST -d '{"site":"demo-cron"}' http://127.0.0.1:9912/cron/run` (no `x-paddock-tinker`) is 403; the same for `/cron/expect` and `/cron/forget`.
- `curl 'http://127.0.0.1:9912/logs/tail.json?source=/etc/passwd'` (or `../../etc/hosts`, or an `app:` id naming a symlink that points outside the site) is 404: ids are matched against the discovered list, never turned into paths. A `log -> /var/log` symlink inside a site adds no sources.
- After 256 distinct ping slugs a new one gets 429; existing jobs still accept pings.
