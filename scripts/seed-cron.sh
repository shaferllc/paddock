#!/usr/bin/env bash
# Report a few ping-fed jobs so /cron has something to show. Safe: loopback ping URLs only.
# Run it twice: the history ring grows (last 50 runs per job) and `backup-db` keeps its failure streak.
set -eu
H=${PADDOCK_DUMPS:-127.0.0.1:9912}
# ping <slug> <suffix: "" | /start | /fail> [body]
ping() {
  if [ $# -ge 3 ]; then
    code=$(curl -s -m 5 -o /dev/null -w '%{http_code}' --data-binary "$3" "http://$H/cron/ping/$1$2")
  else
    code=$(curl -s -m 5 -o /dev/null -w '%{http_code}' "http://$H/cron/ping/$1$2")
  fi
  echo "  $1$2 -> $code"
}
echo "nightly-backup: start, 2 s of work, success with output"
ping nightly-backup /start
sleep 2
ping nightly-backup "" "dumped 12 tables, 4.1 MB"
echo "report-email: fails with a secret-looking line (masked in the history)"
ping report-email /start
sleep 1
ping report-email /fail "smtp login failed: password=hunter2 for ops@example.test"
echo "heartbeat: three quick successes with no /start (no duration)"
for _ in 1 2 3; do ping heartbeat ""; done
echo "backup-db: succeeds, then fails twice (a failure streak)"
ping backup-db "" "ok"
ping backup-db /fail "disk full"
ping backup-db /fail "disk full"
echo "stuck-job: started and never finished (shows as running)"
ping stuck-job /start
echo "done: open http://$H/cron"
echo "to see missed-run detection: open the app's Cron monitor, give heartbeat the cadence '* * * * *', then stop pinging for 2 minutes."
