# Manual test: speed

1. `cargo build --release -p paddockd -p paddock`.
2. `SANDBOX=120 WRK=1 scripts/bench-feeds.sh`. Expect: daemon ready in a couple of seconds, a table of
   feeds each under the 250 ms budget (exit 0), idle CPU line well under 1 s over 20 s, wrk p50 in single
   digit milliseconds. Your own daemon and sites are not touched (check `paddock list` before and after).
3. `scripts/bench-feeds.sh` with no env: same table against the running daemon on 127.0.0.1:9912.
4. Negative check: `BUDGET_MS=0 SANDBOX=5 scripts/bench-feeds.sh; echo $?` prints OVER BUDGET rows and exits 1.
5. Exceptions still arrive: link a demo site under `~/Projects/Apps/paddock-demos`, append a Laravel-style
   ERROR line to its `storage/logs/laravel.log`, and within about 20 s it shows on `/exceptions`.
