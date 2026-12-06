# PHP extensions: manual checks

Use a scratch demo site, never a real one: `mkdir -p ~/Projects/Apps/paddock-demos/demo-ext` with an `index.php` of
`<?php echo implode(',', get_loaded_extensions());`, then `paddock link /Users/<you>/Projects/Apps/paddock-demos/demo-ext --name demo-ext`
(absolute path). Needs Homebrew PHP and a daemon (or the e2e harness: `cargo test -p paddockd --test e2e_phpext`).
Do not run `ext install` against your real Homebrew unless you want the extension; use `--dry-run`.

**Read only**
- `paddock php ext list --php 8.4` shows add-ons only (installable, available, loaded by your ini); `--json` has every module, each with `status`, `system`, `global`, `installable`, `note`.
- `paddock php ext list --site demo-ext` adds a SITE column; with `--json`, each row has `site` (`on`/`off`/empty).
- `paddock php ext doctor` on a healthy PHP prints "no extension problems found". Break one (temporarily rename a keg's `.so` in a *copy*, not your install) and it prints the missing library with `brew install <formula>`.

**Install (confirm first)**
- `paddock php ext install redis --php 8.4 --dry-run` prints `brew tap shivammathur/extensions` and `brew install shivammathur/extensions/phpredis@8.4` and runs nothing.
- Without `--yes` on a terminal it asks `Proceed? [y/N]`; `n` exits non-zero. With stdin not a terminal and no `--yes` it refuses.
- `paddock php ext install not-listed` and `... --php "8.4; x"` fail before printing a plan; `openswoole` is refused (no formula).
- App: Runtimes > PHP > Extensions > Install shows the same two commands in a confirm; Cancel installs nothing.

**Per site**
- With an extension your ini loads (say redis): load `http://demo-ext.test/` (it lists redis). `paddock php ext disable redis --site demo-ext` prints `redis is off for demo-ext.test`; reload: redis is gone; `paddock fpm` shows a second pool whose mode reads `off+ext(-redis)`; every other site still has redis.
- `paddock php ext reset redis --site demo-ext` brings it back and the extra pool disappears after the next reconcile.
- An installed but unloaded one (`imagick` if you installed it with its ini commented out): `enable imagick --site demo-ext` loads it for that site only.
- App: site > Server > PHP extensions: the per-site select (Same as PHP x / On / Off) asks to confirm; Cancel leaves it.

**Global**
- `paddock php ext disable redis --php 8.4` then `list`: GLOBAL shows `off` and every PHP 8.4 site loses redis; Homebrew's ini files are untouched (`git diff`/mtime). `enable redis` restores it. Disabling something not loaded says "already not loaded".
- `paddock php ext enable xdebug` is refused and points at `paddock xdebug mode`.

**Failure and rollback**
- Make `php -m` fail: put a file named like an enabled extension's `.so` that is not a valid library, then `enable` it. The command prints `not changed: ...`, exits non-zero, `ext-state.json` is unchanged, no site override is recorded.
- `paddock php use 8.3 demo-ext` after enabling an extension for the site that 8.3 lacks prints a warning with `paddock php ext install <name> --php 8.3`.
