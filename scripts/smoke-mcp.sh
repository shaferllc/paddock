#!/usr/bin/env bash
# Smoke-test `paddock mcp` against the running daemon: initialize, tools/list count,
# get_queries, get_exceptions, the acting-tool gate and the daemon-down error.
# Exit 1 on any failure. PADDOCK=path/to/paddock picks the binary; PADDOCK_DUMPS_PORT as for the daemon.
set -u
P=${PADDOCK:-paddock}; fail=0
ok()  { printf '  ok   %s\n' "$1"; }
bad() { printf '  FAIL %s\n' "$1"; fail=1; }
command -v python3 >/dev/null || { echo "python3 is needed"; exit 1; }
command -v "$P" >/dev/null || { echo "no paddock binary (set PADDOCK=)"; exit 1; }
PORT=${PADDOCK_DUMPS_PORT:-9912}
curl -s -m 3 -o /dev/null "http://127.0.0.1:$PORT/" || { echo "daemon not answering on :$PORT"; exit 1; }

# check NAME PYEXPR: PYEXPR sees `r`, the list of reply objects in $OUT.
check() {
  if python3 -c "
import sys, json
r = [json.loads(l) for l in sys.stdin]
sys.exit(0 if ($2) else 1)" <<<"$OUT" 2>/dev/null; then ok "$1"; else bad "$1"; fi
}

OUT=$(printf '%s\n' \
 '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}' \
 '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
 '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
 '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_queries","arguments":{}}}' \
 '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_exceptions","arguments":{"limit":3}}}' \
 '{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"flags_set","arguments":{"site":"x","name":"x","value":true}}}' \
 | "$P" mcp 2>/dev/null)
echo "default server:"
check "stdout is JSON lines only (5 replies)" "len(r) == 5"
check "initialize names paddock" "r[0]['result']['serverInfo']['name'] == 'paddock'"
check "tools/list has the debug tools and no acting tools" "(lambda n: 'get_queries' in n and 'get_exceptions' in n and 'flags_set' not in n and len(n) >= 30)([t['name'] for t in r[1]['result']['tools']])"
check "get_queries answers, under 60 KB" "r[2]['result']['isError'] is False and len(r[2]['result']['content'][0]['text']) < 60000"
check "get_exceptions answers" "r[3]['result']['isError'] is False"
check "acting tool refused without --allow-actions" "r[4].get('error', {}).get('code') == -32602"

OUT=$(printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' | "$P" mcp --allow-actions 2>/dev/null)
echo "--allow-actions:"
check "tools/list adds the acting tools" "len(r[0]['result']['tools']) >= 39 and 'run_loadtest' in [t['name'] for t in r[0]['result']['tools']]"

OUT=$(printf '%s\n' \
 '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_queries","arguments":{}}}' \
 '{"jsonrpc":"2.0","id":2,"method":"ping"}' | PADDOCK_DUMPS_PORT=1 "$P" mcp 2>/dev/null)
echo "daemon down:"
check "tool error, server survives" "r[0]['result']['isError'] is True and 'daemon' in r[0]['result']['content'][0]['text'] and r[1]['result'] == {}"

[ $fail = 0 ] && echo "ALL OK" || { echo "FAILURES"; exit 1; }
