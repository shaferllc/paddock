#!/usr/bin/env bash
# Link every demo app under ~/Projects/Apps/paddock-demos and push sample data into the tools.
# Idempotent. Needs the Paddock daemon running. Usage: scripts/demo-setup.sh [paddock-binary]
set -u
P=${1:-paddock}; D=${PADDOCK_DEMOS:-$HOME/Projects/Apps/paddock-demos}; here=$(cd "$(dirname "$0")" && pwd)
for d in "$D"/demo-*/; do n=$(basename "$d"); printf '%-18s ' "$n"; $P link "${d%/}" 2>&1 | tail -1; done
echo "-- seeding"
for s in demo timeline traces pulse; do [ -x "$here/seed-$s.sh" ] && { printf '%-10s ' "$s"; "$here/seed-$s.sh" >/dev/null 2>&1 && echo ok || echo "failed (see scripts/seed-$s.sh)"; }; done
echo "-- demo traffic"
for s in dumps mail flags queries performance exceptions; do curl -sk -m 8 -o /dev/null --resolve "demo-$s.test:443:127.0.0.1" "https://demo-$s.test/" && echo "hit demo-$s.test" || echo "demo-$s.test not reachable"; done
echo "Open http://127.0.0.1:9912/ (or the app's Debug tools tab) and follow docs/walkthrough.md"
