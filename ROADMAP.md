# Roadmap

Candidate work beyond 0.2.x, grouped by theme. Each item notes *why* — most trace
to a real gap or a bottleneck measured while building the current release.

## Distribution & trust

### 1. Signed & notarized releases
Ship the DMG with a Developer ID signature and Apple notarization. Today the app
is ad-hoc signed, so Gatekeeper blocks it on first open and setup has to use a
per-run authorization sheet. With a real identity, setup can move to
`SMAppService` — a resident privileged helper approved once in System Settings —
instead of prompting on every `paddock setup`. (No longer blocks #2 — Sparkle shipped on EdDSA.)

### 2. ✅ Self-updating app (Sparkle) — shipped
Sparkle 2 checks `releases/latest/download/appcast.xml` daily and updates in
place; CI signs every DMG with the project's EdDSA key and publishes the
appcast as a release asset. Shipped *without* #1: EdDSA authenticates updates
for the ad-hoc-signed app, so #1's remaining value is the first-install
Gatekeeper experience (and SMAppService setup), not updates.

### 3. Bundled, pinned PHP runtimes
Ship dply-built PHP binaries per version instead of resolving the user's Homebrew
`php-fpm`. This kills an entire bug class: the 0.2.0 pgsql segfault came from the
user's `swoole` extension calling Homebrew's GSSAPI `libpq` in a forked worker —
things dply never chose and can't test against. Own the runtime → reproducible
across machines, and `PGGSSENCMODE` becomes belt-and-braces instead of load-bearing.

## Observability

### 4. Notifications engine
Native push for worker failures, N+1 query bursts, slow routes, and long-running
service ops finishing. Detection is built: failed jobs, per-route baselines and a
pure query-shape detector (`paddock-core::querydetect`, thresholds in the
`[detector]` config table, `paddock queries findings`) feed `type:"alert"` events
that the app posts as macOS notifications. Left: slow-query and long-running
service-op alerts, per-site thresholds, and live config reload.

### 5. Web Tinker & query inspector
A browser REPL into a site (`artisan tinker`) plus a live query inspector, served
same-origin — so debugging never leaves the browser. Builds on the `paddock tinker`
CLI already shipped; the query inspector rides the same dumps/debug bridge.

### 6. ✅ Richer debug capture — shipped
The full picture now flows: queries, jobs, views, mail, cache, events, outbound
HTTP, and request summaries — all auto-captured by `shaferllc/dumps`, each a
filterable category in the Dumps panel. Every payload carries a per-request id
(fresh per queue job / Octane request too), so "Only this request" isolates one
request's complete activity. The transport (`:9912`) was already there; this
added views/cache/request capture and the request keying + filtering.

## Workflow

### 7. ✅ Committable team config (`paddock.toml`) — shipped
`paddock up` applies a repo's committed `paddock.toml` declaratively (PHP pin, HTTPS,
runtime, Xdebug, profiler, preload, branch database, required services — checked,
not auto-created); `paddock up --save` captures the current site into the file. Node
is deliberately omitted: `.nvmrc` already travels with the repo. Extensions and
service auto-provisioning remain as follow-ups.

### 8. ✅ Per-branch databases — shipped in 0.4.0, beyond the original spec
Landed as *branch-aware databases* (`paddock db attach`): instead of dump/restore on
demand, the base database follows `git checkout` automatically — a daemon watcher
swaps branch data via catalog renames (~90ms), cloning only on a branch's first
visit. Postgres-only for now; MySQL (dump/restore path) and parked-DB GC for
deleted branches remain as follow-ups.

## Performance

### 9. ✅ Cold-start elimination — shipped in 0.3.0
`paddock preload` (per-site `opcache.preload` on a dedicated master) plus the warm-up
FastCGI hit on reconcile.

### 10. ✅ Push-based tailing + incremental reconcile — shipped (one item open)
Event-driven log tailing shipped in 0.3.0; incremental reconcile shipped after
0.4.1 — single-site mutations (`paddock secure`, pins, modes, link/unlink, `paddock up`)
reconcile just that site, measured 1.75s → 0.01s at 150 sites.

Pooled FastCGI connections: **measured and dropped.** Benchmark:
`PADDOCK_FCGI_BENCH=1 cargo test -p paddockd --release --no-default-features --bin paddockd fcgi_bench -- --ignored --nocapture`
(scratch php-fpm 8.4, static 40 children, hello.php, loopback; median of 3x3s runs).
A bounded idle pool (min(2, max_children/2) idle, 5s TTL, FCGI_KEEP_CONN, GET/HEAD-only
stale retry) was built on branch `fcgi-pool-experiment`. Across 2 baseline and 4 pooled runs:

| clients | metric | one socket/request | pooled |
|---|---|---|---|
| 1 | p50 | 436-530 us | 280-373 us |
| 8 | rps | 5286-6394 | 2922-8374 (noise is +-30%) |
| 8 | p50 / p95 | 726-770 / 2.5-3.7 ms | 368-512 us / 2.6-11.9 ms |
| 32 | rps | 5339-6826 | 7509-9957 |

The 8-client throughput gain is within run-to-run noise and p95 got worse; only p50
(~0.3 ms, the loopback connect) and 32-client throughput improve. Real PHP requests
cost milliseconds, so ~0.3 ms is under 5%, and keep-conn pins one php-fpm child per
idle connection. Not worth the starvation risk; revisit only if a profile shows connect
cost mattering.

---

*Sizing, sequencing, and cuts TBD. #1 unblocks #2; #3 and #9 are the biggest
reliability/perf levers; #4 is the largest single feature.*
