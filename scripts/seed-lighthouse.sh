#!/usr/bin/env bash
# Run a page-speed audit of demo-static through the /lighthouse page's own POST.
# Needs the daemon's access token (~/.paddock/run/tinker-token) and a site named demo-static
# (override with SITE=...). Run it twice to see the diff against the previous run.
set -eu
H=${PADDOCK_DUMPS:-127.0.0.1:9912}; SITE=${SITE:-demo-static}
TOKEN=$(cat "${PADDOCK_RUN:-$HOME/.paddock/run}/tinker-token")
out=$(curl -s -m 70 -H "x-paddock-tinker: $TOKEN" -H 'content-type: application/json' \
  -d "{\"site\":\"$SITE\",\"path\":\"/\"}" "http://$H/lighthouse/run")
echo "$out" | python3 -c '
import json,sys
j=json.load(sys.stdin)
if not j.get("ok"): sys.exit("audit failed: "+j.get("error","?"))
r=j["run"]; print("score",r["score"],"ttfb %.0f ms"%r["ttfb_ms"],"requests",r["requests"])
for f in r["findings"]: print("  -%d %s"%(f["points"],f["title"]))'
echo "done: open http://$H/lighthouse"
