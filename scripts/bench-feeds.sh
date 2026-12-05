#!/usr/bin/env bash
# Time every viewer GET feed and the proxy request path.
#
#   scripts/bench-feeds.sh                 # the running daemon (127.0.0.1:9912), feeds only
#   SANDBOX=120 scripts/bench-feeds.sh     # a throwaway paddockd (release build) with 120 linked
#                                          # sites, its own HOME and ports; never touches yours
#
# Env: REPS (feed repetitions, default 5), BUDGET_MS (flag feeds slower than this, default 250),
#      BIN_DIR (where paddock/paddockd live, default target/release), WRK=1 to also run wrk
#      against a PHP site (sandbox mode only). Exit 1 if any feed is over budget.
set -u
REPS=${REPS:-5}; BUDGET_MS=${BUDGET_MS:-250}
ROOT=$(cd "$(dirname "$0")/.." && pwd); BIN_DIR=${BIN_DIR:-$ROOT/target/release}
H=${PADDOCK_DUMPS:-127.0.0.1:9912}; CLEAN=""

if [ -n "${SANDBOX:-}" ]; then
  [ -x "$BIN_DIR/paddockd" ] || { echo "build first: cargo build --release -p paddockd -p paddock"; exit 2; }
  S=$(mktemp -d /tmp/pdb.XXXXXX); mkdir -p "$S"/{h/.paddock,r,t,cfg,data,cache}
  free() { python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])'; }
  HTTP=$(free); DUMPS=$(free); HTTPS=$(free); DNS=$(free); SMTP=$(free); SMS=$(free); DEV=$(free)
  senv() { env -i PATH="$PATH" HOME="$S/h" USER=bench XDG_RUNTIME_DIR="$S/r" XDG_CONFIG_HOME="$S/cfg" XDG_DATA_HOME="$S/data" \
    XDG_CACHE_HOME="$S/cache" TMPDIR="$S/t" PADDOCKD_ISOLATED=1 PADDOCK_NO_UPDATE_CHECK=1 PADDOCK_HTTP_PORT=$HTTP \
    PADDOCK_HTTPS_PORT=$HTTPS PADDOCK_DNS_PORT=$DNS PADDOCK_SMTP_PORT=$SMTP PADDOCK_SMS_PORT=$SMS \
    PADDOCK_DUMPS_PORT=$DUMPS PADDOCK_DEVICE_PORT=$DEV PADDOCKD_LOG=warn "$@"; }
  CLEAN="$S"; trap 'kill $DPID 2>/dev/null; pkill -f "$S" 2>/dev/null; sleep 1; rm -rf "$S"' EXIT
  mkdir -p "$S/sites"
  for i in $(seq 1 "$SANDBOX"); do
    d=$S/sites/demo-$i; mkdir -p "$d/public" "$d/storage/logs"
    echo '<?php echo "ok";' > "$d/public/index.php"
    printf '[2026-12-04 08:12:01] local.ERROR: boom %s {"exception":"[object] (Error(code: 0): x at /app/a.php:1)\n[stacktrace]\n#0 {main}\n"}\n' "$i" > "$d/storage/logs/laravel.log"
  done
  senv "$BIN_DIR/paddockd" >"$S/daemon.log" 2>&1 &
  DPID=$!
  t0=$(python3 -c 'import time;print(time.time())')
  until senv "$BIN_DIR/paddock" ping >/dev/null 2>&1; do sleep 0.05; done
  echo "daemon ready in $(python3 -c "import time;print(round(time.time()-$t0,2))")s"
  for i in $(seq 1 "$SANDBOX"); do senv "$BIN_DIR/paddock" link "$S/sites/demo-$i" --name "demo-$i" >/dev/null 2>&1; done
  H=127.0.0.1:$DUMPS
  DPID=$(lsof -ti "tcp:$DUMPS" -sTCP:LISTEN | head -1)
  echo "linked $SANDBOX sites"
  sleep 3
  echo "daemon rss $(ps -o rss= -p $DPID | tr -d ' ') KB"
  c0=$(ps -o cputime= -p $DPID); sleep 20; c1=$(ps -o cputime= -p $DPID)
  echo "idle cpu over 20s: $c0 -> $c1"
fi

curl -s -m 3 -o /dev/null "http://$H/" || { echo "daemon not answering on $H"; exit 1; }
fail=0
printf '%-26s %8s %8s %9s\n' feed p50_ms max_ms bytes
for f in exceptions requests timeline pulse database/instances redis/instances storage/instances logs/sources \
         processes frontend api outbound performance mocks webhooks flags cron; do
  ts=(); sz=0
  for _ in $(seq 1 "$REPS"); do
    o=$(curl -s -m 20 -o /tmp/bf.$$ -w '%{http_code} %{time_total}' -H 'Sec-Fetch-Site: same-origin' "http://$H/$f.json")
    code=${o% *}; ts+=("$(python3 -c "print(round(${o#* }*1000,1))")"); sz=$(wc -c </tmp/bf.$$)
  done
  read -r p50 mx < <(printf '%s\n' "${ts[@]}" | sort -n | awk '{a[NR]=$1} END{print a[int((NR+1)/2)], a[NR]}')
  flag=""; python3 -c "import sys;sys.exit(0 if $p50>$BUDGET_MS else 1)" && { flag=" OVER BUDGET"; fail=1; }
  [ "$code" = 200 ] || flag="$flag (HTTP $code)"
  printf '%-26s %8s %8s %9s%s\n' "/$f.json" "$p50" "$mx" "$sz" "$flag"
done; rm -f /tmp/bf.$$

if [ -n "${SANDBOX:-}" ] && [ -n "${WRK:-}" ] && command -v wrk >/dev/null; then
  echo "proxy path (demo-1.test via :$HTTP):"
  wrk -t2 -c16 -d5s --latency -H 'Host: demo-1.test' "http://127.0.0.1:$HTTP/" | grep -E "50%|99%|Requests/sec"
fi
exit $fail
