# Processes (`/processes`)

**Get data in:** nothing to send. Open the page from the Paddock app (the URL carries the token) or `http://127.0.0.1:9912/processes`. The daemon samples every process under it (php-fpm, dev servers, queue workers, services) every 10 s, and every 1 s while this page polls. `scripts/seed-processes.sh` reads the sampler, imports a sample collapsed-stack profile, and scrapes `demo-profile` if linked (`SITE=name` overrides). The demo app is `~/Projects/Apps/paddock-demos/demo-profile` (`paddock link` it, then `paddock adapter set demo-profile node-server`).

**Expected:**
- Processes tab: "Top consumers" (by CPU or memory), a card per site with CPU and memory sparklines, and the process tree under `paddockd` with kind, site, pid, CPU/RSS sparklines, threads, uptime and restart count. php-fpm and services show under "(shared)"; a node dev server or queue worker is attributed to the site whose folder is its working directory.
- With demo-profile running, open `http://demo-profile.test/heavy?ms=5000` a few times: its `node server.js` row spikes to about 100% CPU and the site card's graph follows. `/leak?mb=50` makes the memory graph step up; `/leak?mb=0` drops it.
- Kill a dev server (`kill <pid>` of the node row): the row greys out as "exited", and when the daemon restarts it the new pid shows a Restarts badge of 1.
- Click a row: big CPU/RSS/thread graphs and the exact profiler commands for that process. A node process shows `kill -USR1 <pid>` (inspector) and `--cpu-prof`; PHP processes show Xdebug/SPX/XHProf with "available"/"not found" from the installed `php`; every process also gets `sample` (macOS) or `perf` (Linux). "Run 10 s" appears only for tools that are installed and need no root (`sample` on macOS; `py-spy` on Linux when ptrace allows it).
- Scrape tab: choose `demo-profile`, path `/metrics`, press Scrape: a table of samples with type, labels, value, per-second rate for counters, and a history sparkline. Turn on "Auto 5 s" and hit `/heavy` meanwhile: `demo_requests_total` rate and `demo_event_loop_lag_seconds` move. The filter box narrows by name or label. A loopback port can be scraped instead of a site.
- Profiling tab: installed-profiler table with install hints, PHP extension status, a Go pprof fetch form, and saved profiles (newest 30 / 64 MB, `~/.paddock/state/profiles/`, 0600) each with Download. Files ending `.folded` get "Flame graph": an icicle (root at the top, click a frame to zoom, hover for sample counts). After the seed script, `sample-python-*.folded` shows `hash_password;sha256` as the widest frame.
- Memory is bounded: 15 minutes (900 samples) per process, 300 processes, 8 scrape targets x 500 series x 120 points, 8 MB per stored profile.

**Negative:**
- Open `/processes` without the `#token`: graphs and tables work, Scrape/Run/Fetch are disabled with a tooltip.
- `curl -s -X POST -d '{"site":"demo-profile"}' http://127.0.0.1:9912/processes/scrape` is 403; same for `/processes/profile/run`, `/pprof` and `/import`.
- With the token, scraping a site with no `/metrics` answers `{"ok":false,...}` (HTTP status or "no Prometheus samples"); `{"pid":1,"tool":"sample"}` to `/processes/profile/run` is refused ("not one Paddock supervises"); `GET /processes/profile/dl?name=..%2F..%2Ftinker-token` is 404.
- Command lines are shown with secret-looking values masked (`--password=***`, `user:***@host`).
- Anything needing sudo (py-spy or rbspy on macOS, perf) is shown as a command to copy, never run.
