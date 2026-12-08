# Paddock debug tools: guided walkthrough

> The same walkthrough now runs inside the app: **Debug > Walkthrough** (demo-data buttons, automatic checks, ratings, Copy report).

## Guided tour (the whole app)

**Debug > Walkthrough > Guided tour** (or "Start the guided tour" in ⌘K). Paddock goes to each screen, tab, site panel, dialog and daemon web page; you say what you think.

- Mark a stop **Good / Don't like / Missing / Broken**, type a comment, press **Next**. It resumes where you left off; the list at the top jumps anywhere.
- Keys: `←` `→` move, `1`-`4` mark, `c` comment, `Esc` leaves the box or closes a dialog, `⌘/Ctrl+Enter` next.
- **Dock** moves the panel (right, bottom, left); **Collapse** shrinks it to a strip.
- Comment on anything, tour or not: the pencil in the top bar or `⌘⇧M` / `Ctrl+Shift+M`. **Note this view** keeps a second, separate note for exactly what is on screen.
- Saved as you type to `~/.paddock/walkthrough-feedback.md` (stop, route, mark, comment, app version). **Copy report** gives the same text.
- While it drives, the app only reads: it never creates, changes, deletes, shares or installs, and opens no confirm dialog. What *you* press is real.
- During the tour dialogs are not modal, so the panel stays usable. Daemon pages open in their own window beside the panel.
- A stop your setup cannot show (no WordPress site, no box, daemon off) says what it needs.
- No stops for pages your *browser* gets from a site: the error page, the injected debug bar, the shared-link password page and the phone-testing page. Comment on those with a note on any screen. Confirm dialogs are also left out on purpose.

Stops live in `app/src/screens/tour-stops.ts`. A new route, tab or daemon page without one fails `tests/tour.spec.ts` or `cargo test`.

## Dashboard and the Sites list

The app opens on the **Dashboard**. Each card loads and fails on its own, and looking changes nothing. It never contacts GitHub by itself: the Updates card shows the last check you ran.

**Sites** sorts by *Recently used* or *Name*, with pinned sites first. "Recently used" is the later of the site's last request (the modification time of `~/.paddock/logs/<site>.log`, so anything that requests the site counts, a load test included) and the last time you opened its panel in the app. Sites with neither follow by name.

## Debug tools checklist

Goal: try every tool once, say what's good, bad or missing. About 45 minutes.

**In the app:** Debug > Walkthrough runs this same list with buttons for the setup steps, automatic checks, ratings and a copyable report. This page is the printable version.

**Automatic checks.** "Set up + run all" links the demo sites, seeds them and runs every check. A missing optional toolchain or service shows as *skipped* with the reason, not as a failure. Setup installs no toolchains or packages, never enables remote ingest or trusts a project, and contacts no staging or production site. (The Go and Rust demos fetch their own modules and crates on first run.) The step debugger is probed with one request and detached (stepping by hand is still yours to try).

The same run from a terminal, against the installed daemon (it changes `demo-*` sites): `cd app/src-tauri && cargo test -- --ignored --nocapture live_setup_and_checks`.

**Setup (2 min)**
1. Install the build, open Paddock, then `scripts/demo-setup.sh` (links every `demo-*` app and pushes sample data).
2. Open the **Debug tools** tab in the app. Tools that act (resolve, replay, restore, record, run, write) only work from there because they need the access token. The hub at `http://127.0.0.1:9912/` is read-only in a normal browser.
3. Automated sanity first: `scripts/smoke-tools.sh` should print `ALL OK`.

For each step: **Do** it, check **Expect**, then write a note in the table at the end. Rate 1-5 for *looks*, *works*, *useful*.

## A. See what your app is doing
| Tool | Do | Expect |
|---|---|---|
| **Query inspector** | Visit `https://demo-queries.test/` a few times | A request row with its query count; "N+1" duplicates flagged; waterfall; `y` copies SQL with bindings; try the Duplicates tab |
| **Dumps** | Visit `https://demo-dumps.test/`, then `/?pause=1` | Green "order", orange "inventory", a ~250 ms timer. The pause request hangs until you press **Continue** |
| **Exceptions** | Visit `https://demo-exceptions.test/` (throws) | A grouped exception with frames; vendor frames collapsed; "Open in editor"; Resolve/Ignore; Copy for AI |
| **Live logs** | Open Live logs, pick demo-exceptions | New log lines appear; level filter and search work; Follow stops when you scroll up |
| **Requests** | Capture `demo-queries` (+ Capture site), reload the site | Rows with status/timing; headers masked until Reveal; Copy as curl; Replay |
| **Timeline** | Run `scripts/seed-timeline.sh`, open Timeline | One request with queries, a dump, a job and a timer on one waterfall; Copy for AI has no bindings |
| **Performance** | Open after the demo-performance traffic | Slowest routes and queries, percentiles |
| **Pulse** | Run `scripts/seed-pulse.sh` | Routes ranked over time, error rate, per-site sparkline |
| **Debugger** | `paddock xdebug on demo-xdebug`, `paddock debug on`, open Debugger, load `https://demo-xdebug.test/` | The request pauses with source, stack and variables; step, set a breakpoint, add a watch. PHP only. See `docs/manual-tests/debugger.md` |
| **Error page** | Walkthrough > Set up demo-errorpage, open `http://demo-errorpage.test/` | Paddock's 500 page; a JSON client gets the plain empty 500 |
| **Exception replay** | Exceptions > pick a demo-exceptions group > Debug in Tinker | A scratch snippet; nothing runs until you press Run |
| **Remote ingest / logs** | `paddock ingest status`; to try it, `docs/manual-tests/environments.md` | Off until you enable it; remote lines appear in Live logs |
| **Traces** | Run `scripts/seed-traces.sh` | A multi-service trace with a red failing span; Sentry error with stack and breadcrumbs. Point a real SDK at `paddock traces url` |

## B. Fake and inspect the outside world
| Tool | Do | Expect |
|---|---|---|
| **Webhooks** | `paddock webhooks url`, curl it; then **Test events** → Stripe `payment_intent.succeeded` to `demo-webhooks` | Captures listed; JSON pretty-printed; signature badge after pasting the secret; Compare two; Replay |
| **Mocks** | `curl --resolve stripe.mock.test:80:127.0.0.1 http://stripe.mock.test/v1/charges/ch_1` | Canned response; request counter and last request; try latency/failure via the `paddock mock add ... --fail-pct` command shown |
| **Mail** | Visit `https://demo-mail.test/` | Message arrives; HTML preview with remote images blocked; Links tab flags the broken link; Checks flags the missing text part |
| **API client** | Link `demo-api`, open API client, send the sample request, Discover its spec, Create mock | Response with time/size; secrets masked; 6 operations by tag; foreign hosts refused |
| **Outbound** | `paddock outbound on demo-outbound`, visit `https://demo-outbound.test/` | Calls grouped by host; https as a tunnel unless Inspect is on; private targets refused |

## C. Data, workers, files
| Tool | Do | Expect |
|---|---|---|
| **Database** | `scripts/seed-database.sh`, open Database | Tables with row counts; sortable paged rows; SQL tab runs SELECT; a multi-statement or `DROP` is refused |
| **Redis** | Open Redis (demo-redis seeds keys) | Key tree; values rendered by type; TTL badges; delete needs the token |
| **Queues** | Open Queues, pick a Laravel/Sidekiq/Bull site | Counts per queue; failed job detail; retry/delete (token). "No backend detected" is correct for sites without one |
| **Snapshots** | `paddock snapshot create demo-branchdb` then open Snapshots | Listed with size/branch; Restore asks for an inline confirm and takes a safety snapshot first |
| **Feature flags** | `paddock flags on NEW_CHECKOUT demo-flags`, reload `https://demo-flags.test/` | Output flips to `'true'` on the very next request; try a `--branch` flag |
| **Cron monitor** | Link `demo-cron`, enable its scheduler, wait a few minutes | Jobs with last/next run, failure streak, masked output tail; ping a job to `/fail` and it turns red |
| **Storage (MinIO)** | `paddock service create minio`, `paddock minio bucket create demo`, `scripts/seed-storage.sh` | Buckets/objects browser, Load more after 200, secret masked without the token |
| **WordPress** | `scripts/seed-wordpress.sh`, open `https://demo-wordpress.test/` and `/wp-admin/` (admin / password), `paddock wp demo-wordpress -- option get home` | https with no mixed content; uploads over 2 MB work and videos seek (206); the seeded PHP fatal/warning show in Exceptions and Live logs, the email in Mail, the WordPress events in Cron monitor; `wp-content/debug.log` answers 404. Full list: `docs/manual-tests/wordpress.md` |

| **Projects and links** | Walkthrough > File the demo sites, open Sites | A paddock-demos project; a repo link on demo-static |
| **Export and import** | `paddock export --out setup.toml`, `paddock import-setup setup.toml` | No secrets; the dry run changes nothing |
| **SQLite and engines** | Walkthrough > Make a demo SQLite site, open Database | demo-sqlite's users table |
| **WordPress screen** | After `scripts/seed-wordpress.sh`, open WordPress in the sidebar | Plugins, themes, users |

### Project commands

Open Sites, open demo-flags, find **Project** and press "Why won't it start?". Run `paddock repo setup demo-flags --dry-run` (changes nothing). Expect the Start, Stop, Update, Set up and Reset database buttons, and every command listed but not run. See [repo-commands.md](repo-commands.md).

## D. Speed and load
| Tool | Do | Expect |
|---|---|---|
| **Remote page speed** | Only for a site you own: `paddock lighthouse <site> --env staging --i-own-this` | Refused without the flag, and for local or private addresses |
| **Page speed** | Open Lighthouse, audit `demo-static` | Score with findings (no title/description/viewport, blocking script, image without alt/size, missing security headers); run twice for a diff |
| **Load test** | Open Load test from the app, site `demo-performance`, 10 s / 8 connections | Live latency graph, p50/p95/p99, status histogram; run again and use "vs" to compare |
| **Frontend** | Open Frontend | Per-site dev-server state; "Scan bundle" on a built site lists biggest assets with a baseline diff |
| **Processes** | Link `demo-profile`, hit `/heavy`, open Processes | CPU/RSS sparklines, `/metrics` scrape, stored profile with flame graph |

## E. Run code
| Tool | Do | Expect |
|---|---|---|
| **Web Tinker** | Open from the app, site `demo-tinker`, run `echo 6*7;` with Cmd+Enter | `42`; history of runs |
| **Audit (CLI)** | `paddock audit demo-audit` | Findings: env not git-ignored, loose `.env` perms, APP_KEY, debug in production, exposed files |
| **Tinker languages** | Web Tinker, `demo-tinker`, switch language | Each installed language runs |
| **Runtimes** | `paddock runtime list` | Ten languages, including .NET and Elixir |
| **PHP extensions** | `paddock php ext list` | Extensions with status |
| **Framework site types** | `paddock adapters` | Built-in types listed |

## General feedback prompts
- Which tool did you reach for first, and which did you never open?
- Anything that looked broken, unreadable or too empty? (screenshots welcome)
- Which pages should also be a native window or tray item?
- What did you expect to click that wasn't there?

## Feedback table (copy into a note)
| Tool | Looks 1-5 | Works 1-5 | Useful 1-5 | Notes |
|---|---|---|---|---|
