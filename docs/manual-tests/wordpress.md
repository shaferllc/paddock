# WordPress support: manual checks

**Get data in:** `scripts/seed-wordpress.sh` (needs wp-cli, a running MySQL/MariaDB service, network for `wp core download`; it only touches `~/Projects/Apps/paddock-demos/demo-wordpress` and the `demo_wordpress` database). For a network: `scripts/seed-wordpress.sh multisite`. Use a daemon built from this branch: the limits, ranges, scheduler and log parsing live in `paddockd`.

**Expected:**
- `paddock sites` lists `demo-wordpress`; the site detail says WordPress. The multisite one says `Multisite (subdomains)`.
- `https://demo-wordpress.test/` renders the Twenty Twenty-Five theme with no browser mixed-content warning (view source: no `http://demo-wordpress.test`). `/hello-from-paddock/` (a pretty permalink) is 200 and `/wp-admin/` redirects to the login (admin / password).
- Media > Add New: a photo larger than 2 MB uploads (php.ini's stock limit would refuse it). `paddock wp demo-wordpress -- eval 'echo ini_get("upload_max_filesize");'` prints `2M` in the CLI (the 256M applies to web requests; check it from `Tools > Site Health > Info > Server` in wp-admin).
- `curl -sk -r 0-99 -D- -o /dev/null https://demo-wordpress.test/wp-content/uploads/demo-clip.bin` answers `206`, `Content-Range: bytes 0-99/3145728`, 100 bytes. `-r 9999999-` is 416. A video in Media plays and can be scrubbed.
- `wp-config.php` has one block between `// BEGIN Paddock` and `// END Paddock`; the constants it replaced are commented `// [paddock] define(...)`. `~/.paddock/state/wire-backups/demo-wordpress-wp-config.php.bak` exists (0600); no `.bak` sits in the site folder.
- Exceptions (`http://127.0.0.1:9912/exceptions`): `Exception: seeded failure` (critical) with a stack and `PHP Warning: Undefined variable $seed`. Live logs: source `demo-wordpress . wp-content/debug.log` shows them with levels. Add `trigger_error('boom', E_USER_WARNING);` to the theme's `functions.php`, load a page: a new warning arrives within a few seconds.
- Mail: `Hello from WordPress` is in the `demo-wordpress` mailbox (`paddock mail`). Wp-admin > Users > Lost password sends another.
- Cron monitor: `demo-wordpress . schedule:run`, a run every minute, and a task table with `demo_paddock_hook`, `wp_version_check`, ... (from `wp cron event list`). `paddock schedule status demo-wordpress` is `on`. In wp-admin, schedule a post for two minutes ahead: it publishes without anyone visiting the site.
- `paddock wp demo-wordpress -- option get home` prints `https://demo-wordpress.test`; with and without the `--`. From inside the site folder `paddock wp -- plugin list` works. `paddock wp other-site -- ...` for a non-WordPress site says it is not a WordPress site.
- Import: `paddock wp demo-wordpress -- db export /tmp/d.sql`, change `home`/`siteurl` in the file to `https://old.example.com` (or use a real dump), `paddock wp import demo-wordpress /tmp/d.sql` (a `.sql.gz` and an `https://` URL work too): it prints each `search-replace` with its count; `option get home` is the new URL; serialized options (widgets, theme mods) still load. `--from https://old.example.com` skips reading the table.
- Multisite: `https://shop.demo-wordpress-ms.test/` shows the "Shop" site, `https://demo-wordpress-ms.test/` the main one; `paddock domains list` shows the wildcard.
- Xdebug/SPX: `paddock profile on demo-wordpress`, reload: still 200, and the 256M upload limit still holds; `paddock profile off`.
- Undo: `paddock wire demo-wordpress wordpress --remove` restores `wp-config.php` exactly as before the wire and deletes `wp-content/mu-plugins/paddock.php`.

**Negative checks:**
- `curl -sk -o /dev/null -w '%{http_code}' https://demo-wordpress.test/wp-content/debug.log` is 404; so is any `*.sql`, `*.bak` or `*.log` under `/wp-content/`, and `/wp-config.php.bak`, `/./wp-content/debug.log`, and a `backup.sql` dropped in the site root (on a subdirectory network also `/sub/wp-content/debug.log`).
- A `wp-content/mu-plugins/paddock.php` you wrote yourself (no "Managed by Paddock" line) makes `wire ... mail --apply` fail and `--remove` leave it alone.
- A `wp-config.php` with a multi-line `define( 'DB_NAME',\n 'x' );` makes `wire --apply` stop with a message naming the constant and write nothing.
- `paddock wire demo-wordpress database` never picks a Postgres service, even when it is the only one running ("no such service").
- `paddock wp import` into a site with no database service running fails before touching anything and names the wire command to run first.

**Automated:** `cargo test -p paddock-core wordpress`, `cargo test -p paddockd --test e2e_wordpress` (sandbox daemon, fake WordPress and a fake `wp-cli`), `cargo test -p paddockd proxy`.
