# Request timeline: manual checks

**Get data in** - run `scripts/seed-timeline.sh` (needs the daemon on :9912, or set `PADDOCK_DUMPS`). Optional extras: `paddock requests on <site>` and curl the site (proxy capture); mail with `MAIL_USERNAME=<site>` through the SMTP sink; an error in the site's `storage/logs/laravel.log`.

**Expected** at `http://127.0.0.1:9912/timeline`:
- Left: two rows for site `timeline-demo`: `GET /health` 204 (no badges) and `GET /orders?page=2&token=[REDACTED]` 200 with badges `13 q`, `11 dup`, `1 job`.
- Click the orders row: header shows the badges; lane buttons `Queries 13`, `Jobs 1`, `Dumps 1`, `Timers 1`; waterfall lists the request bar (full width), the `load orders` timer (about 90% wide), 13 query rows (12 amber "dup", one 180 ms `orders` query), the `order` dump (sub text shows `"api_key":"[REDACTED]"`) and the job. Toggling a lane button hides that kind.
- `Copy for AI` puts Markdown on the clipboard: starts `# Request timeline: GET /orders...`, has `## Queries (13, 11 duplicate executions)`, contains no bindings and no `sk_live_`/`hunter2`.
- Click a query row: opens `/queries?q=select * from users...` with the search prefilled; the job/dump/timer rows open `/dumps-view?q=...`, the request bar opens `/requests?q=/orders...`.
- With capture on and a real request: the row merges with the dumps `request` event (same site, method, path, end within 2 s) instead of showing twice. A mail whose mailbox is the site, sent during the request, appears as a `Mail` row.
- "Only with findings" hides `/health`. `j`/`k` move, `c` copies, `p` pauses.

**Negative checks** - `curl -H 'Sec-Fetch-Site: cross-site' http://127.0.0.1:9912/timeline.json` is 403; `?key=nope` is 404 and the page shows "aged out"; a query posted with a `request` id that matches no request never appears under a neighbouring request, even inside its time window.
