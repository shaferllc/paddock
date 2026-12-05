# Performance notes

Measured on an M-series Mac, release build, load average 30 to 300 from other work, so read the
numbers as ordering, not absolutes. Reproduce with `scripts/bench-feeds.sh` (feeds) and
`PADDOCK_FCGI_BENCH=1 cargo test -p paddockd --release --bin paddockd fcgi_bench -- --ignored --nocapture`
(FastCGI client against a scratch php-fpm). `SANDBOX=120 scripts/bench-feeds.sh` starts a throwaway
paddockd with 120 linked sites in its own HOME and ports; it never touches the installed daemon.

## What was measured and what changed

| Area | Before | After | Change |
|---|---|---|---|
| FastCGI client, 1 client (rps / p95) | 1824 / 827us | 2058 / 635us | one buffered write instead of ~8, TCP_NODELAY |
| FastCGI client, 8 clients | 5192 rps, p95 4.1ms | 8880 rps, p95 1.7ms | same |
| FastCGI client, 32 clients | 6976 rps, p95 13.6ms | 8991 rps, p95 9.6ms | same |
| Idle daemon CPU, 120 sites (30 s) | 0.30 s CPU | 0.17 s CPU (0 sites: 0.03 s) | exceptions watcher rebuilds its log plan every 12 s, not every 4 s |
| `external DB port probe` (database/redis/storage instances feeds) | up to 60 sequential 250 ms probes when loopback is filtered | probes run concurrently, bounded by one 250 ms | `Services::list` |

## Measured and left alone (numbers did not justify work)

| Item | Result |
|---|---|
| Viewer feeds, 120 sites, sandbox daemon | all 0.6 to 1.8 ms p50 (`/logs/sources.json` 61 ms on the first call, then cached 1.3 ms) |
| Viewer feeds, installed daemon | all under 55 ms; `/exceptions.json` is 4 MB and takes 50 ms (whole store is cloned and serialised) |
| `/database/instances.json` 2 to 3 s | not reproducible here (11 ms): the cost is the port probes above, which only stall when something filters loopback ports (VPN, firewall). Fixed defensively |
| Daemon startup | 0.7 to 1.8 s to answer on the control socket with 120 sites, 15 MB RSS |
| CLI, release, warm | `--version` 14 ms, `status` 19 ms, `sites` 68 ms (daemon side). The CLI is synchronous, starts no runtime, and `--version` does not contact the daemon |
| Debug-capture hooks when off | `requests::enabled` is one relaxed atomic load; outbound params the same; flags is a single `stat`. Nothing to save |
| Per-request logging | one channel send and a formatted line; no I/O on the request path |
| TLS | leaf certs are cached per SNI; rustls' in-memory session cache gives resumption. HTTP/2 is not offered (ALPN is HTTP/1.1 only): a behaviour change, so not done here |
| Proxy path, wrk 16 connections, trivial PHP page | 3.5k rps, p50 3.7 ms, p99 42 ms (php-fpm bound, very noisy machine) |
| App launch | not measured |

## Regression guard

`crates/paddockd/tests/e2e_perf.rs` links 120 sites into a sandbox daemon and requires every GET feed
to answer inside 1.5 s and startup inside 20 s. It guards against per-site subprocesses and unbounded
scans, not against small slowdowns.
