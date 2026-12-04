#!/usr/bin/env bash
# Smoke-test every debug tool page on the running daemon (default 127.0.0.1:9912).
# Checks: page loads as a browser navigation, design system expanded, JSON feeds answer,
# and the guard still refuses cross-site fetches / forged ingest. Exit 1 on any failure.
set -u
H=${PADDOCK_DUMPS:-127.0.0.1:9912}; fail=0
ok()  { printf '  ok   %s\n' "$1"; }
bad() { printf '  FAIL %s\n' "$1"; fail=1; }
nav() { curl -s -m 5 -H "Host: $H" -H 'Accept: text/html' -H 'Sec-Fetch-Mode: navigate' -H 'Sec-Fetch-Dest: document' -H 'Sec-Fetch-Site: none' "$@"; }

curl -s -m 3 -o /dev/null "http://$H/" || { echo "daemon not answering on $H"; exit 1; }
pages=$(nav "http://$H/" | grep -o "\['/[a-z-]*'" | tr -d "['" | sort -u)
[ -n "$pages" ] || { echo "hub lists no tools"; exit 1; }
echo "pages:"
for p in $pages; do
  code=$(nav -o /tmp/smoke.$$ -w '%{http_code}' "http://$H$p")
  if [ "$code" != 200 ]; then bad "$p -> $code"; continue; fi
  grep -q '<title>' /tmp/smoke.$$ || { bad "$p has no <title>"; continue; }
  grep -q '<!--paddock-ui-->' /tmp/smoke.$$ && { bad "$p: ui marker not expanded"; continue; }
  ok "$p"
done; rm -f /tmp/smoke.$$
echo "json feeds:"
for j in exceptions.json performance.json mocks.json webhooks.json requests.json; do
  code=$(curl -s -m 5 -o /dev/null -w '%{http_code}' -H 'Sec-Fetch-Site: same-origin' "http://$H/$j")
  [ "$code" = 200 ] && ok "/$j" || bad "/$j -> $code"
done
echo "guard:"
c=$(curl -s -m 5 -o /dev/null -w '%{http_code}' -H 'Sec-Fetch-Site: cross-site' "http://$H/exceptions.json"); [ "$c" = 403 ] && ok "cross-site fetch refused" || bad "cross-site fetch -> $c"
c=$(curl -s -m 5 -o /dev/null -w '%{http_code}' -H 'Origin: http://evil.test' -H 'content-type: application/json' -d '{"type":"alert"}' "http://$H/dumps"); [ "$c" != 200 ] && ok "ingest with Origin refused ($c)" || bad "ingest with Origin accepted"
c=$(curl -s -m 5 -o /dev/null -w '%{http_code}' -X POST -H 'Sec-Fetch-Site: same-origin' "http://$H/tinker/run"); [ "$c" != 200 ] && ok "tinker run without token refused ($c)" || bad "tinker ran without token"
[ $fail = 0 ] && echo "ALL OK" || { echo "FAILURES"; exit 1; }
