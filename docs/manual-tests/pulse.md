# Pulse (`/pulse`)

**Get data in:** `scripts/seed-pulse.sh` (or just browse sites with capture on). Events are bucketed by the hour they arrive.

**Expected after one seed run, range 24h:**
- Sites: `demo-pulse` (61 requests, 3 of them 5xx -> "4.9% 5xx" warn badge, status bar with 2xx/4xx/5xx) and `demo-blog` (15 requests, "0.0% 5xx" green).
- Slowest routes (p95): `GET /checkout` first (p95 about 1.2 s), then `GET /reports`.
- Heaviest endpoints (total time): `GET /reports` (12 requests of 640-1080 ms, about 10 s) above `GET /checkout`.
- Costliest queries: the `select * from reports where owner_id = ?` shape, count 10, above the cheap users query.
- Range buttons 1h / 24h / 7d (or keys 1 2 3) show the same rows (all data is in the current hour); the sparkline has 24 points for 1h and 24h, 168 for 7d, and only the last bar is filled. "vs prev hour" shows a dash (no previous hour yet).
- The site picker filters tables and cards together.

**Persistence:** within a minute `~/.paddock/state/pulse.json` exists with mode `-rw-------`. Restart the daemon, reload the page: the same counts are still there, and new requests add to them.

**Trend:** an hour later, run the seed again: `demo-pulse` shows up/down chips on Requests and p95 (this hour vs previous).

**Negative:** `curl -H 'Sec-Fetch-Site: cross-site' http://127.0.0.1:9912/pulse.json` is 403. Delete or corrupt `pulse.json` and restart: the page shows "No history yet" instead of failing. Garbage events (`{"type":"request","time_ms":-1}`) are not counted.
