# Manual test: Boxes

## Automated, against a real engine

With Docker or OrbStack running. Uses a temporary config folder; a running Paddock is not touched.

```sh
cargo build -p paddock && scripts/test-boxes.sh
PADDOCK_BOX_LABEL=paddock-box-test cargo test -p paddock-core box_databases -- --ignored
```

Both must pass. The first checks the network, mounts, secrets, capture, credentials, diff/keep and the kill switch.

## By hand, with Paddock running

These need the daemon, so the script can't cover them. Use a scratch Laravel site with a Postgres database.

1. `paddock box create <site> try --agent claude`. `http://<site>--try.test` serves the app.
2. In the box `.env`, third-party keys are blank. `paddock box exec <site>--try -- php artisan tinker --execute='echo App\Models\User::first()?->email;'` shows an `@example.test` address.
3. With the app using the Paddock dumps package: load a page, then check Debug shows its queries under `<site>--try`. Send a mail; a `mail: …` dump appears.
4. `paddock box agent <site>--try --pass ANTHROPIC_API_KEY -- claude`, then `attach`. Claude Code starts and can reach its API. Detach with Ctrl-b d.
5. `curl` from inside the box to `http://paddock-gw:9912/api/v1/status` returns 404; to `http://host.docker.internal:9912` fails.
6. App: **Boxes** lists it; Show changes, Network activity, Keep as a branch, Stop, Start, Discard all work.
7. MCP with `--allow-manage`: `api_box_exec` on a fresh box works; on the box from step 4 it is refused. On the box the MCP call used, `paddock box attach` and `agent` are refused and name the fix.
8. `paddock box discard <site>--try`: the `.test` address is gone, `paddock ingest status` no longer lists its token.
