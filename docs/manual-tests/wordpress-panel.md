# WordPress panel (app, site drawer, Server tab)

**Get data in:** `scripts/seed-wordpress.sh` makes `demo-wordpress` (classic) and, with `multisite`, `demo-wordpress-ms`; any Bedrock project linked from `~/Projects/Apps/paddock-demos` works too. Link with absolute paths. Do not use your own sites: Wire and Import change files and the database. Run the app against a scratch daemon, not your installed one. Without a daemon, `cd app && npm run dev` shows the same panel on mock sites `wpd-site` (nothing wired) and `bedrock-net` (wired Bedrock multisite); `?wp=fail` and `?pick=cancel` exercise the failure paths.

**Expected on a fresh, unwired classic site**
- Server tab: a WordPress block before Reverb. Header row says `Classic` and `Single site` with the https/http address; **Open wp-admin** opens `<url>/wp-admin/` in the browser.
- PHP limits: uploads 256M, post 256M, memory 512M, seconds 120, input vars 5000.
- Settings, Database, Mail show "not yet"; Cron "off"; debug.log "off" and its Live logs button is disabled.
- `paddock wp status demo-wordpress --json` shows the same facts.

**Buttons (each asks first; Cancel changes nothing)**
- **Wire database**: confirm, toast "Database wired", `wp-config.php` gets a `BEGIN Paddock` block with `DB_*`; Database shows "wired". A backup is in `~/.paddock/state/wire-backups/`.
- **Wire mail**: `wp-content/mu-plugins/paddock.php` appears; send a mail from WordPress (lost password) and it lands in the Mail tool.
- **Wire everything**: block with URLs and `WP_DEBUG_LOG`, mu-plugin, site becomes https, Cron "on" (WP's own cron off). A `WARNING` from any step shows as a red toast.
- **Cron switch**: asks, then `paddock schedule on|off`; Cron monitor lists `demo-wordpress . schedule:run`.
- **Live logs**: after a PHP warning creates `wp-content/debug.log`, the button opens Live logs (pick the site's debug.log there); **copy** puts the path on the clipboard.
- **Import a database dump**: pick a `.sql` or `.sql.gz`; the dialog says it replaces the database. An old URL that is not http(s) is refused. **Replace the database** streams wp-cli output and shows `Replacing <old> with <new>`; the site then serves the dump's content on the new URL. Cancelling the picker opens nothing.
- **wp box**: `plugin list`, `theme list`, `option get siteurl`, `core version`, `cron event list`, `user list` print in the block below. Without wp-cli the message says how to install it.

**Negative checks**
- In the box, `plugin install x`, `db query ...`, `eval 1`, `plugin list; id`, `option update a b` and `plugin list --path=/etc` are all refused ("Only read-only commands run here" or "isn't allowed here"); nothing runs.
- A Laravel site's Server tab has no WordPress block.
- Import a file named `x.txt` (rename a dump): refused before anything starts.
- A site named with a leading dash or spaces never reaches the CLI (`cd app/src-tauri && cargo test` covers the allow-list and argument building).

## WordPress screen (sidebar)

Mock mode (`cd app && npm run dev`): `wpd-site` and `bedrock-net` are listed; `?nowp=1` shows the empty state; `?wp=fail` fails wp-cli. Against a real daemon use the seeded demo sites, never your own.

- **Sidebar > WordPress** (and palette "Go to WordPress") opens the list. Only WordPress sites appear. Each row shows a skeleton, then layout, multisite kind, `WP x.y`, `PHP x.y`, wired or not, "cron on scheduler" and `debug.log` when true. Search filters; no match shows a Clear search button.
- **Empty state** (no WordPress sites): three-line how-it-works plus New WordPress site and Add existing folder.
- **New WordPress site**: no stack picker; a name enables Create site; **Create** asks "Create <name>?" first, Cancel starts nothing; confirming shows progress, then "<name> is ready" with the URL. **Manage it here** returns to the list with the new site.
- **Add existing folder**: pick a WordPress folder; after "Site added" a confirm "Wire <name>'s database and mail?" appears; Cancel writes nothing. A non-WordPress folder is added to Sites but gets no wiring offer.
- **Row buttons**: **Open site** opens the URL; **Open wp-admin** opens `<url>/wp-admin/`.
- **Site dialog**: Overview has Snapshot (asks first), debug.log in Live logs, Open in Exceptions, then the same block as the Server tab (Wire everything, Import a database dump, wp box).
- **Plugins**: active/inactive and "update to x" badges. **Update all plugins** is disabled with nothing to update; otherwise it lists the plugins and asks first; after it runs the badges clear. **Themes** list only. **Users** are read-only.
- Server tab block: **Open in WordPress screen**. Sites screen: a **WordPress** button on each WordPress row.
- Negative: `wp_act` refuses any action but `plugin-update-all` and any site not in `paddock sites` (`cd app/src-tauri && cargo test`).
