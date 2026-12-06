# Testing the debug tools

## Automated

| What | Command | Covers |
|---|---|---|
| Unit + e2e | `cargo test --workspace` | parsers, guards, tokens, every daemon route |
| Page scripts | `cargo test -p paddockd ui_pages` | every viewer page parses with `ui.js`; no `innerHTML` |
| Viewer guard | `cargo test -p paddockd viewer` | browser navigations and same-origin fetches pass; cross-site and forged ingest don't |
| App | `cd app && npx tsc --noEmit && npm run build` and `(cd src-tauri && cargo test)` | Debug tools tab, tool allow-list, token fragment |
| Live smoke | `scripts/smoke-tools.sh` | against the running daemon: every page 200, design system expanded, feeds answer, guard holds |

Step debugger: `cargo test -p paddockd dbgp` and `cargo test -p paddockd --test e2e_debugger` (a fake Xdebug over TCP); checklist in `docs/manual-tests/debugger.md`.

Debug bar and Sentry-to-Exceptions: `cargo test -p paddockd --test e2e_debugbar` and `cargo test -p paddockd debugbar`; checklist in `docs/manual-tests/debugbar.md`.

Error page (proxy-rendered for empty 5xx navigations; not a viewer page): `cargo test -p paddockd errorpage` and `cargo test -p paddockd --test e2e_errorpage`; checklist in `docs/manual-tests/errorpage.md`.

CI-style full pass: `cargo test --workspace && scripts/smoke-tools.sh`. Run the workspace tests when the machine is quiet; the e2e daemon-startup tests time out under heavy load.

## Manual

1. `scripts/seed-demo.sh` pushes sample queries (including an N+1 and a slow query), colored dumps, a timer, two webhooks and a mock hit.
2. Open `http://127.0.0.1:9912/` and walk the tools using the per-tool checklists in `docs/manual-tests/`.
3. Pages that act (resolve, replay, restore, record, load test, flags) need the token: open them from the Paddock app's Debug tools tab, or `paddock tinker --web` / `paddock webhooks open` / `paddock mock open`.
4. After a daemon restart, in-memory data (queries, performance, requests, webhooks) is gone by design; reseed.

Each tool's checklist lists: how to get data in, what you should see, and one negative check (what must be refused).
