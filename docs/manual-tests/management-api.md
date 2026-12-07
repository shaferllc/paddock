# Manual test: management API, dashboard and MCP

Needs a running daemon of this build. Use a throwaway site and database.

1. `paddock api token` prints 64 hex characters; `ls -l ~/.paddock/api-token` shows `-rw-------`.
2. `curl -i http://127.0.0.1:9912/api/v1/sites` is `401`. With `-H "Authorization: Bearer $(paddock api token)"` it lists your sites. Adding `-H 'Host: evil.test'` or `-H 'Origin: http://evil.test'` is `403`.
3. Open `http://127.0.0.1:9912/dashboard`. Paste a wrong token (refused), then the right one.
4. Sites: link a throwaway folder, toggle HTTPS, change PHP, set a project, open Details and see its log. Unlink: Confirm stays disabled until the name matches.
5. Services: create a Redis instance, stop and start it, delete it, then purge it. Create and drop a Postgres database.
6. PHP and Runtimes: install a version you can spare, make it default, remove it. This checks that the daemon (started by launchd) finds Homebrew: watch the job in Health.
7. Mail: send a test message; Read shows secrets as `***`, Unmasked shows them; delete it.
8. `paddock api rotate`: the dashboard asks for the token again.
9. `paddock mcp install --client claude-code`: the assistant can read sites but has no `api_site_unlink` or `start_service`. Reinstall with `--with-manage` and have it unlink the throwaway site.
10. `tail ~/.paddock/logs/api-audit.log`: changes are listed, no token or password appears.
