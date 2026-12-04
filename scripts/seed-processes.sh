#!/usr/bin/env bash
# Seed the Processes page: read what the sampler sees, import sample collapsed stacks (for the
# flame graph), and, if a site named demo-profile (or $SITE) serves /metrics, scrape it twice.
# Needs the daemon's access token (~/.paddock/run/tinker-token). Only loopback endpoints.
set -eu
H=${PADDOCK_DUMPS:-127.0.0.1:9912}; SITE=${SITE:-demo-profile}
TOKEN=$(cat "${PADDOCK_RUN:-$HOME/.paddock/run}/tinker-token")
auth=(-H "x-paddock-tinker: $TOKEN")

# 1. The sampler: the first poll switches it to a 1 s tick, so poll twice.
curl -s "http://$H/processes.json" >/dev/null; sleep 3
curl -s "http://$H/processes.json" | python3 -c '
import json,sys
v=json.load(sys.stdin); p=[x for x in v["procs"] if x["alive"]]
print(len(p),"processes sampled;",len(v["sites"]),"site groups")
for x in sorted(p,key=lambda x:-(x["cpu"] or 0))[:5]: print("  %-28s pid %-6d cpu %5.1f%%  rss %6d KB  threads %s"%(x["name"][:28],x["pid"],x["cpu"] or 0,x["rss_kb"] or 0,x["threads"]))'

# 2. A collapsed-stack profile (py-spy --format raw / flamegraph.pl input) for the flame graph.
out=$(printf '%s\n' \
  'main;handle_request;render_template;escape_html 40' \
  'main;handle_request;render_template;load_partial 15' \
  'main;handle_request;query;execute;wait_for_db 120' \
  'main;handle_request;query;build_sql 10' \
  'main;handle_request;hash_password;sha256 210' \
  'main;handle_request;serialize;json_dumps 35' \
  'main;gc 12' \
  | curl -s "${auth[@]}" --data-binary @- "http://$H/processes/profile/import?name=sample-python")
echo "import: $out"

# 3. Scrape a /metrics endpoint twice so the graphs have two points.
for i in 1 2; do
  out=$(curl -s -m 15 "${auth[@]}" -H 'content-type: application/json' -d "{\"site\":\"$SITE\",\"path\":\"/metrics\"}" "http://$H/processes/scrape")
  echo "$out" | python3 -c '
import json,sys
j=json.load(sys.stdin)
print("scrape:", "%d samples"%len(j["scrape"]["metrics"]) if j.get("ok") else "skipped ("+j.get("error","?")+")")'
  sleep 2
done
echo "done: open http://$H/processes"
