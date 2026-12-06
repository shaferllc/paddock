# WordPress for local development

Paddock serves WordPress like any PHP site (`paddock link`, `https://<site>.test`) and adds the
pieces a WordPress developer would otherwise assemble by hand: the right document root, big
uploads, a wired `wp-config.php`, mail in the catcher, debug log in Exceptions and Live logs,
cron on the scheduler, a `wp-cli` wrapper that uses the site's PHP, and a dump importer.

```sh
scripts/seed-wordpress.sh            # a real demo site: https://demo-wordpress.test (admin / password)
scripts/seed-wordpress.sh multisite  # a subdomain network: demo-wordpress-ms.test + shop.demo-wordpress-ms.test
```

## What it does

| Area | Behaviour |
|---|---|
| Detection | Site label `WordPress`. Classic (`wp-config.php`, `wp-load.php` or `wp-content` + `wp-includes`, at the root or in `public/`), Bedrock (`web/wp` + `web/app`, docroot `web/`), core in `wordpress/` (`johnpbloch/wordpress`, docroot `wordpress/`). The stack line says `Bedrock` and/or `Multisite (subdomains\|subdirectories)`. Checked before Composer, so a classic site with a dev `composer.json` is still WordPress. |
| PHP limits | Sent per request to WordPress sites only (FastCGI `PHP_VALUE`): `upload_max_filesize=256M`, `post_max_size=256M`, `memory_limit=512M`, `max_execution_time=120`, `max_input_vars=5000`. The proxy still gives up on a request after 60 s. Other sites keep php.ini's values. |
| Uploads | Static files are streamed (never read whole into memory), carry `Accept-Ranges`, answer `Range` with 206/416 (single range), and have MIME types for video, audio, avif, heic, fonts, zip, office files. A 60 MB multipart upload goes through. Files named `*.log`, `*.bak`, `*.orig`, `*.swp`, `*.sql` or `*.sql.gz` anywhere in a WordPress docroot answer 404 (decided on the resolved file, so `/./wp-content/debug.log` and `/sub/wp-content/debug.log` count too), so `debug.log` and a stray `wp db export` are never served or shared through a tunnel. |
| `paddock wire <site> wordpress` | Classic: one marked block in `wp-config.php` (before "stop editing"): `WP_ENVIRONMENT_TYPE=local`, `WP_HOME`/`WP_SITEURL` = `https://<site>.test`, `WP_DEBUG`, `WP_DEBUG_LOG` (to `wp-content/debug.log`), `WP_DEBUG_DISPLAY=false`, `DISABLE_WP_CRON`. Your existing single-line defines of those names are commented out with a `// [paddock] ` prefix and come back on `--remove`. A multisite network pins only `DOMAIN_CURRENT_SITE`. Bedrock: the same names go into `.env` (`WP_ENV`, `WP_HOME`, `WP_SITEURL=${WP_HOME}/wp`, ...). |
| `paddock wire <site> database` | `DB_HOST` (`127.0.0.1:<port>`), `DB_NAME`, `DB_USER`, `DB_PASSWORD` from the running MySQL/MariaDB service (never Postgres). Merged into the same block. |
| `paddock wire <site> mail` | Installs `wp-content/mu-plugins/paddock.php` (Bedrock: `web/app/mu-plugins/`): PHPMailer to the catcher (mailbox = site name), plus `X-Forwarded-Proto: https` -> `$_SERVER['HTTPS']` for share tunnels. The file carries a "Managed by Paddock" marker; a file without it is never overwritten or deleted. |
| `--apply` side effects | Backup of `wp-config.php` in `~/.paddock/state/wire-backups/` (0600, never next to the file: a classic docroot is served). The site is made secure (https) so `WP_HOME` is true, the scheduler is turned on (WP's own pseudo-cron is now off), and a subdomain network gets wildcard domains. Failures of those steps print a `WARNING` line. |
| `paddock wire <site> wordpress --remove` | Takes the block out, restores the lines it disabled byte for byte, deletes the mu-plugin. |
| Cron | `paddock schedule on <site>` (done by `wire --apply`): every minute on the minute, `wp cron event run --due-now` (or `php wp-cron.php` without wp-cli). Shown in the Cron monitor as `<site> . schedule:run` with the site's events from `wp cron event list`. Multisite runs the main site's events only. |
| Logs | `wp-content/debug.log` (Bedrock `web/app/debug.log`) is a Live logs source with levels (`PHP Fatal error` critical, `Warning` warning, `Deprecated` notice, `WordPress database error` error), and feeds Exceptions: fatals, parse errors, warnings and database errors, grouped, with stack frames that open in your editor. Notices and deprecations are not recorded (a stock WordPress on a new PHP prints hundreds). |
| `paddock wp <site> [--] <args>` | wp-cli with the site's PHP first on `PATH` (the same choice as the shims), run in the WordPress directory with `--path` (and `--url` on a network); relative paths inside the wp-cli arguments therefore resolve against that directory (`paddock wp import` is the exception: its dump path is relative to where you ran it). `paddock wp -- plugin list` uses the site of the current directory. Needs `wp` on `PATH`. |
| `paddock wp import <site> <dump.sql\|.sql.gz\|https://...> [--from <old URL>]` | Creates the database if missing, `wp db import`, reads the dump's own `home` from the options table (not `wp option get`, which would answer the new `WP_HOME`), then `wp search-replace` (serialized data is handled by wp-cli) for the old URL, its other scheme and the JSON-escaped form (block editor content); a network also gets the bare host replaced. `--skip-columns=guid`. |
| Multisite | Subdomain networks: `wire --apply` turns on wildcard domains, so `shop.<site>.test` reaches the same docroot (needs wildcard DNS, the default; certificates are issued per host name on demand). Subdirectory networks: `/sub/wp-admin/...`, `/sub/wp-content/...` and `/sub/wp-login.php` resolve to the core files like nginx's rewrite does. |
| Xdebug / SPX | `paddock xdebug on <site>` and `paddock profile on <site>` move the site to its own php-fpm master as for any site; the WordPress limits above apply there too (tested with SPX). |

## Gap audit (before this work)

| Target | Was | Now |
|---|---|---|
| Detection | `wp-config.php`/`wp-load.php` at the root, only without a `composer.json`; docroot always the root or `public/` | layouts above, multisite kind, label before Composer |
| PHP limits | php.ini defaults (2M upload / 8M post) | WordPress limits per request |
| wp-cron | none | `DISABLE_WP_CRON` + scheduler + Cron monitor |
| `wire` | report-only, `--apply` refused, `DB_PASSWORD` hard-coded empty, Postgres could be picked | writes a block, MySQL/MariaDB only, real password from the catalog |
| debug.log | not read (only `storage/logs`) | Live logs + Exceptions |
| Mail | a note | mu-plugin |
| https | proxy already sets `HTTPS=on` | + `WP_HOME` https, forwarded-proto for tunnels |
| wp-cli | none | `paddock wp`, `paddock wp import` |
| Multisite | wildcard domains existed, undetected | detected, wired, subdirectory rewrite |
| Static files | whole file in memory, no ranges, short MIME list | streamed, ranges, longer list |

## Known gaps

- `paddock wp pull` (from a live site) is out of scope.
- Multi-line `define()`s in `wp-config.php` for a managed constant are refused with a message; make them one line.
- A `wp-config.php` with neither a "stop editing" comment nor `require_once ABSPATH . 'wp-settings.php'` is refused.
- Bedrock `--remove` deletes only the mu-plugin; remove the `.env` keys yourself.
- wp-cli's own phar prints PHP deprecations on a new PHP (8.4+); Paddock hides them from its parsing and from the scheduler output, but `paddock wp` shows them and, with `WP_DEBUG_LOG`, they land in `debug.log`.
- Cron for a network runs the main site's events only. The app's site drawer has a WordPress panel on the Server tab (see below); its "Live logs" button opens the tool but cannot preselect the debug.log source.

## In the app

Server tab of a WordPress site, first block: layout (classic, Bedrock, core in `wordpress/`), multisite kind, the PHP limits above, and what `wire` has put in place (settings block, database login, mail mu-plugin, cron on the scheduler, debug.log). Buttons: Wire database, Wire mail, Wire everything (`paddock wire <site> database|mail|all --apply`, each asks first), the cron switch (`paddock schedule on|off`), Import a database dump (file picker, optional old URL, confirm, live progress and the replacement URL), Open wp-admin, Live logs, and a read-only wp-cli box. The box runs only `plugin list`, `theme list`, `option get <name>`, `core version`, `cron event list` and `user list`, with `--format`, `--fields`, `--status` and `--role` flags; the Tauri side enforces the list (no shell, 30 s, 256 KB). `paddock wp status <site>` prints the panel's data as JSON. Manual checks: `docs/manual-tests/wordpress-panel.md`.

## Where to manage it in the app

**Sidebar > WordPress** (also the command palette: "Go to WordPress"). It lists every WordPress site Paddock serves with its layout, multisite kind, WP and PHP version, whether it is wired, whether WP cron runs on the scheduler, and whether a `debug.log` exists. The details come from `paddock wp status` and fill in lazily; the search box filters by name.

- **New WordPress site** opens the New site dialog on the WordPress stack (name, folder, PHP, MySQL or MariaDB), asks to confirm, then runs `paddock new --stack wordpress`. The admin user is chosen on WordPress's own setup screen the first time you open the site; `paddock new` has no admin flags.
- **Add existing folder** links a folder (`paddock link`). If it is WordPress, the app offers **Wire database and mail**.
- **Click a site** for Overview (Open site, Snapshot, debug.log in Live logs, Open in Exceptions, plus the same wiring, cron, import and read-only wp box as the Server tab), **Plugins** and **Themes** (`plugin|theme list --format=json`, with update badges), and **Users** (read-only).
- **Update all plugins** is the one acting wp-cli command. It asks first, and runs `paddock wp <site> -- plugin update --all` through the `wp_act` Tauri command: a named action (no free text), a site name that must be in `paddock sites`, output capped at 256 KB, stopped after 10 minutes.
- Elsewhere: a WordPress button on each WordPress row of the Sites screen, and "Open in WordPress screen" in the Server tab block.
