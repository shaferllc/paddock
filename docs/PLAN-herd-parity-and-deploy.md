# Plan: Laravel Herd parity, and deploying to Forge, Laravel Cloud, dply Edge and dply

Source for Herd's feature list: herd.laravel.com docs read on 2026-12-03 (landing
page, CLI reference, services, sharing, PHP extensions, Windows install).
Status key: **HAVE** = shipped and live-verified, **BUILT** = shipped, not yet
exercised on real projects, **PARTIAL**, **GAP** = missing, **SKIP** = deliberately
not doing (with reason). Deploy API details marked *(confirm)* must be checked
against the provider's official docs when that work item starts, not guessed.

## A. Herd parity matrix

### A1. Sites
| Herd | Paddock | Status | Work |
|---|---|---|---|
| park / parked / forget / paths | `park`, `unpark`, `paths` | HAVE | alias `forget`, add `parked` list |
| link / links / unlink / sites / open | same | HAVE | |
| One app under several domains | aliases? | GAP | `paddock link --alias` (multi-host per site) |
| `edit` (open in IDE), `ini` (open php.ini) | none | GAP | `paddock edit [site]` with configured IDE (VS Code, PhpStorm, Zed, Cursor, Sublime), `paddock php ini` |
| `which`, `site:info` | `sites --json` | PARTIAL | `paddock which [site]` and `site info` |
| `site:env list|get|set|unset` | `wire` only | GAP | `paddock site env …` (comment-preserving, `.env.paddock.bak`, redacts secrets in `list` unless `--reveal`) |
| `site:services`, per-site services | `wire`, service picker | PARTIAL | persist per-site service assignment in config, show in drawer, one-click rewire |
| Isolate PHP per site | `use` | HAVE | |
| Isolate Node per site | `node use` | HAVE | |
| Workspaces (branch copy on own domain, `--database=clone`, switch/open/merge/delete) | `worktree` + `db attach/switch` | BUILT | add `workspace merge --push --delete`, DB clone flag, UI parity |
| `herd.yml` shared project config, `init`, `init:fresh` | `paddock.toml`, `up --save` | BUILT | `paddock init` (detect + write), `init --fresh`, document the format |
| Proxy sites | `proxy`, `unproxy`, `proxies` | HAVE | |
| `loopback`, `directory-listing` | none | GAP | per-site `directory_listing` toggle; `loopback` setting (default 127.0.0.1) |
| Per-site nginx config | own proxy, no nginx | GAP | per-site advanced settings in the proxy: max body size, timeouts, extra response headers, CORS, rewrite/try_files override, gzip. UI: site drawer → Server → Advanced |
| Static PHP binaries bundled (no Homebrew) | Homebrew PHP | GAP (big) | download static PHP builds (static-php-cli compatible) into `~/.paddock/php/<ver>`; makes Windows/Linux work without brew and enables extension toggles. Biggest open-source/Windows enabler |

### A2. PHP, Node and the terminal
| Herd | Paddock | Status | Work |
|---|---|---|---|
| `php:list|install|update`, `use`, `which-php` | `php available|install|upgrade|use` | HAVE | |
| **Terminal shims**: `php`, `composer`, `node`, `npm` follow the site's pinned version | none | **GAP (headline)** | `~/.paddock/bin` with shims for `php`, `php-config`, `phpize`, `composer`, `node`, `npm`, `npx`, `pnpm`, `yarn`, `bun` that resolve the version from the cwd's site (pin → `.php-version`/`composer.json` → default). `paddock shell-init` prints PATH setup for zsh/bash/fish/PowerShell; setup offers to add it. `paddock which php` explains the choice |
| Extensions (long bundled list, custom via pecl) | `php ext-install/available`, `fix`, `repair` | PARTIAL | per-version extension manager UI (toggle, install via pecl, show which are loaded), parity with Forge's default extension set as a checklist |
| `php.ini` per version | none | GAP | `php ini` edit + per-site `php_ini` overrides (memory_limit, upload size, max_execution_time) applied through the fpm pool |
| `composer` wrapper using site PHP | none | GAP | covered by shims; `paddock composer` explicit form |
| PHP 7.4 / 8.6 RC | 8.0–8.5 | PARTIAL | list legacy/RC in `php available` when the installer supports them |
| Node install/list/isolate | `node` | HAVE | |
| Rust, Go runtimes | adapters | HAVE | |

### A3. HTTPS, DNS
| Herd | Paddock | Status | Work |
|---|---|---|---|
| `secure/unsecure/secured` (+expiry) | `secure/unsecure` | HAVE | add `secured` list with cert expiry and auto-renew |
| dnsmasq `.test` | built-in DNS + resolver | HAVE (+Linux/Windows paths) | |
| Hosts-file mode (Private Relay safe) | `resolution hosts` | HAVE | |

### A4. Services (Herd Pro: MySQL, MariaDB, Postgres, MongoDB, Redis, Valkey, Reverb, Typesense, Meilisearch, MinIO, RustFS)
| Item | Status | Work |
|---|---|---|
| All engines above except MinIO | HAVE/BUILT | add **MinIO** to the catalog (S3-compatible, with console port and `.env` for AWS_* keys) |
| Create/start/stop/clone/delete/versions | HAVE | add `service update` (patch upgrade keeping data), `service logs` |
| Auto-start, ports, copy connection URL, `.env` snippets | HAVE | |
| Reverb as a service | BUILT | |
| DBngin-style Databases screen | HAVE | |

### A5. Debugging (Herd Pro: Insights, Mail, Tinker, Logs, Xdebug; Profiler free)
| Herd | Paddock | Status | Work |
|---|---|---|---|
| Insights: dumps, queries, logs, jobs, HTTP requests, cache events | Debug screen types dump/query/log/mail/job | PARTIAL | add HTTP-client requests and cache events; **`paddock insights list|watch|analyze|status|capture on|off|clear`** (watch = NDJSON stream) |
| `insights:analyze`: N+1, duplicate queries, slow queries, errors, slow requests with file:line | none | GAP | analyzer over captured events, shown as findings in the Debug screen and exposed via MCP |
| Mail: list/show/latest/wait/links/attachments/mailboxes/delete/clear/config | list/show/attachments/save/links/send/clear/mailboxes | PARTIAL | add `mail latest`, `mail wait [--timeout]` (essential for tests and agents), `mail delete <id>`, `mail config`; Helo-style viewer in progress |
| Tinker | in progress | BUILT soon | see docs/tinker-protocol.md |
| Log viewer for Laravel logs (`herd logs`) | request log only | GAP | parse `storage/logs/*.log` (Monolog line + stack trace grouping), filter by level, tail, search, "open file:line in editor" |
| Xdebug: `debug`, `debug:start/stop`, `coverage` | `xdebug` per site, pcov detected | PARTIAL | `paddock coverage [site] [-- args]` (pcov/xdebug driver, pest/phpunit), `paddock debug <cmd>` CLI with debug ini |
| Profiler (free) | SPX | HAVE | |

### A6. Sharing (Herd uses Expose)
| Item | Status | Work |
|---|---|---|
| Public URL, subdomain, basic auth, region | in progress | Jetty + Cloudflare (quick, named), basic auth, expiry, inspector via `requests` |
| ngrok fallback | GAP | optional provider `ngrok` (`ngrok http --host-header=rewrite`) using the user's own authtoken |
| `fetch-share-url` | GAP | `paddock share url <site>` plain output for scripts |

### A7. Studio, agents, dev stack (Herd Studio is free; Pro adds agent runtime context)
| Herd | Paddock | Status | Work |
|---|---|---|---|
| `processes` (app, dev, vite, pail, queue) with start/stop/output | dev servers, queue, schedule, reverb each separate | PARTIAL | unify: `paddock processes [site]`, `start|stop|restart|output <name>`; one "Dev stack" panel per site (vite, queue, schedule, pail/log tail, reverb, custom) |
| Agent integration (Boost uses Herd CLI for dumps, queries, mail, https) | MCP server | PARTIAL | MCP tools parity: insights list/analyze, mail latest/wait/links, secure, site env, services, logs, tinker_run, deploy (read-only status by default). Ship `paddock mcp install` for Claude Code, Cursor, Codex, OpenCode config |
| Runtime context for agents | none | GAP | `paddock context [site] --json`: stack, PHP, services, URLs, recent errors/queries/mail, failing health checks (one call an agent can read) |
| Herd Studio: live preview, element picker, diffs, commit/push | none | SKIP for v1 | large and editor-shaped; revisit after Tinker. Provide "Open in <agent>" actions instead |
| Valet migration | `import` | HAVE | |
| Updates, `laravel:update` | `update`, `laravel` | PARTIAL | `paddock laravel update` for the installer |
| `status --json`, start/stop/restart per component | `status`, `start/stop/restart/reload` | PARTIAL | per-component (`restart php|dns|proxy`) |
| Teams / licence portal | n/a | SKIP | open source, no licences |
| Linux | HAVE (Herd has none) | | |

## B. Deploying from Paddock

Existing: `paddock dply …` (edge:*, servers:*, sites:*; login/whoami), `paddock keel …`
(Keel Cloud), `paddock parity` (local vs dply site diff), `paddock tinker conn`
(planned Forge import for SSH connections). No Forge or Laravel Cloud deploys yet.

### B1. One abstraction: Deploy targets
A **target** = (provider, remote site id, branch, options), stored per site in
`paddock.toml` (`[[deploy.targets]]`) and in config; credentials in the OS
keychain (never in files, argv, logs or `--json`). Providers:

| Provider | Mechanism | Capabilities |
|---|---|---|
| **dply** (servers/sites) | existing `dply sites:*` API client | deploy, deployments list/detail/log stream, commits, domains, basic-auth, env keys, rollback if the API has it, servers run command, firewall |
| **dply Edge** | existing `dply edge:*` | deploy, deployments, **rollback**, **previews (per-branch)**, env, domains/aliases, access, usage, logs, purge, `edge:lint` as preflight |
| **Laravel Forge** | Forge API with API token *(confirm v1 vs newer API, scopes, rate limits)* | list servers/sites, trigger deploy (deploy script), deployment log, quick-deploy toggle, env read/update (keys-only diff by default), run commands/daemons status, SSL, `forge ssh` shortcut through Tinker's ssh connection import |
| **Laravel Cloud** | Cloud API / `cloud` CLI if installed *(confirm; delegate to the official CLI when present, else API with token)* | list apps/environments, deploy a branch/commit, deployment status + logs, env vars, domains |
| (later) Vapor, generic SSH + git pull hook | | |

Uniform trait in Rust (`paddock-core::deploy::Provider`): `whoami`, `list_targets`,
`preflight`, `deploy`, `deployment_status`, `stream_log`, `rollback?`, `env_keys`,
`set_env?`, `previews?`. Each capability optional and surfaced in UI only when present.

### B2. Deploy flow (the same for every provider)
1. **Preflight** (all local, fast, reuses existing features): git clean and pushed (offer commit/push), branch matches target, `paddock health`, `paddock parity` (PHP version, extension and env-**key** diff, never values), dependency health, optional test command from `paddock.toml` (`[deploy] pre = "composer test"`), provider-specific lint (`edge:lint`), migrations pending summary.
2. **Confirm** screen: target, branch, commit, what preflight found, "deploy" (explicit; deploys are never automatic or triggered by agents without `allow_deploy`).
3. **Run**: stream the provider's deployment log into the app/CLI (NDJSON events like Tinker), status pill, link to the remote URL, duration.
4. **After**: record in a deploy history (`~/.paddock/deploys.jsonl`: target, commit, result, who/when; no secrets), notify, optional smoke check URL, **rollback** where supported.
5. Env sync: show **key-only diff** local vs remote; pushing values requires an explicit per-key confirm and is off by default.

### B3. Surfaces
* CLI: `paddock deploy [site] [--to target] [--preview] [--yes]`, `deploy status|log|history|rollback`, `deploy targets list|add|remove|test`, `deploy login <provider>` (token on stdin → keychain), all with `--json`/NDJSON.
* App: site drawer **Deploy** tab (targets, preflight checklist, Deploy button, live log, history, rollback), a global **Deployments** screen, palette actions, deploy-ready badge in the Sites list.
* MCP: `deploy_status`, `deploy_targets`, `deploy_preflight` (read-only); `deploy_run` only with `allow_deploy: true` and a confirm token.
* `paddock new`: optional "connect to Forge/Cloud/dply Edge" step after creation.

### B4. Security rules for all deploy work
Tokens only in keychain (stdin in, never echoed); no secret values read from `.env` unless the user asks for an env push; remote responses rendered as text only; HTTPS only, certificate verification on; no auto-deploy; deploy and rollback require an explicit confirm in UI and `--yes` in CLI; every network call user-initiated.

## C. Build order (each item independently shippable and tested)

1. **Terminal shims + `shell-init` + `which`** (A2 headline; unblocks "just works" in terminals)
2. **`site env`, `edit`, `init`, `loopback`, `directory-listing`, `secured`, `parked`, `php ini`** (small CLI parity batch)
3. **Insights CLI + analyzer, `mail latest|wait|delete|config`, Laravel log viewer, `coverage`** (debug parity)
4. **`processes` + Dev stack panel + `context` + MCP parity + `mcp install`**
5. **Deploy core** (provider trait, targets, preflight, history, keychain) + **dply and dply Edge** providers (APIs already wrapped)
6. **Forge provider**, then **Laravel Cloud provider**
7. **Per-site advanced proxy settings**, MinIO, `service update/logs`, ngrok provider, share url
8. **Static PHP binaries** (largest; makes Windows/Linux first-class without Homebrew)
9. (later) Herd-Studio-like preview/agent surface

In progress right now: Tinker (engine, connections, UI+AI), tunnels (Jetty + Cloudflare), Helo-style mail viewer.

## D. Definition of done per item
Rust unit tests, an isolated-daemon e2e test where a daemon is involved, golden
contract file + mock parity for any new `--json` surface, Playwright test for any
new screen, security review notes for anything touching credentials, network or
untrusted content, and an entry in `Paddock-feature-map.xlsx`.
