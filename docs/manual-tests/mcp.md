# MCP server (`paddock mcp`)

**Get data in:** have the daemon running (`paddock status`) with at least one demo site that has produced a query or an exception (`scripts/seed-timeline.sh`, or visit a linked demo). The server is just stdin/stdout JSON-RPC, so no client is needed: pipe lines into it. Automated version: `scripts/smoke-mcp.sh` (set `PADDOCK=` to pick the binary).

**Run it**
```sh
printf '%s\n' \
 '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}' \
 '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
 '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
 '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_queries","arguments":{}}}' \
 '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_exceptions","arguments":{"limit":3}}}' \
 | paddock mcp
```

**Expected**
- One reply line per request with an `id` (four here; the notification gets none). stdout holds only JSON lines; nothing else is printed (pipe the output through `python3 -c 'import sys,json;[json.loads(l) for l in sys.stdin]'`, which must not fail).
- `initialize`: `serverInfo.name` is `paddock`, `protocolVersion` `2025-06-18`.
- `tools/list`: 32 tools without flags (12 original plus 20 debug), 41 with `--allow-actions` (adds `trigger_webhook`, `replay_webhook`, `mock_add`, `flags_set`, `flags_unset`, `run_loadtest`, `run_audit`, `snapshot_create`, `resolve_exception`). Every tool has a `description` and an `inputSchema`.
- `get_queries`: `isError:false`, text is JSON with `queries_seen`, `requests[]` (each with `queries`, `total_ms`, `repeated[]`) and `slowest[]`, or "No queries captured yet..." when the ring is empty. Under 60 KB.
- `get_exceptions`: `groups[]` with `class`, `message`, `count`, `app_frames` (no vendor frames, no raw `trace`), or "No open exception groups".
- Other read tools: `get_timeline` (`{"request":"list"}`, then an id from it), `get_pulse` (`{"range":"7d"}`), `get_flags`, `list_log_sources`.

**Acting tools (negative check, then positive)**
- Without `--allow-actions`: `tools/call` of `flags_set` returns a JSON-RPC error `-32602 unknown tool`, and `tools/list` does not contain it.
- With `paddock mcp --allow-actions`: `flags_set` `{"site":"<demo>","name":"mcp_check","value":true}` returns `{"flags":{...}}` containing `mcp_check`; `paddock flags list` shows it; `flags_unset` removes it. No output line contains the token: `grep -c "$(cat ~/.paddock/run/tinker-token)"` on the captured output prints `0`.

**Negative checks**
- Daemon down (`PADDOCK_DUMPS_PORT=1 paddock mcp`, or stop the daemon): `get_queries` returns a normal reply with `isError:true` and text "paddockd isn't answering on 127.0.0.1:... is the Paddock daemon running?"; the process does not exit and a following `ping` still answers.
- `{"name":"get_timeline","arguments":{"request":"nope"}}` is `isError:true` ("no request `nope`").
- An unknown tool name is a JSON-RPC error `-32602`, not a crash. A malformed line gets a `-32700` parse error and the server keeps reading.
- `paddock mcp install --with-actions </dev/null` refuses (needs a terminal); in a terminal it asks you to type `yes`. Afterwards `paddock mcp status` shows the entry and the client config's `args` is `["mcp","--allow-actions"]`.
