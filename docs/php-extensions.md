# PHP extensions and PHP versions per site

Extensions belong to a PHP version (`php@8.3` has its own redis, `php@8.4` its own), and Paddock lets you
turn them on or off for a whole version or for one site.

```
paddock php ext list [--php 8.3] [--site shop]     what is loaded / installed / installable (JSON with --json)
paddock php ext install <name> [--php 8.3] [--yes] [--dry-run]
paddock php ext enable  <name> [--php 8.3] [--site shop]
paddock php ext disable <name> [--php 8.3] [--site shop]
paddock php ext reset   <name> --site shop         the site follows the PHP version's setting again
paddock php ext doctor  [--php 8.3]                missing system libraries, with the `brew install` to fix them
paddock php use <version> [<site>]                 unchanged; now also warns about site extensions the new version lacks
```

`--php` defaults to the site's pin (with `--site`), else the default version. The old `php ext-available`,
`ext-install` and `ext-uninstall` still work (hidden), but `ext-install` now takes only the install list below.

## Audit: what existed before

| Piece | State |
|---|---|
| `php.rs` | Detects Homebrew/PATH PHPs, resolves a pinned `major.minor` to a binary, catalog of installable lines, `startup_load_errors`. No extension knowledge. |
| `php use <site> <v>` | `Link.php` pin; the daemon runs the site on that binary's php-fpm master. Unchanged. |
| `fpm.rs` (daemon) | One php-fpm master per `(php binary, xdebug mode, SPX, preload)`; the master gets `PHP_INI_SCAN_DIR=":<paddock dir>"` (leading `:` keeps the system dir) only to load the Xdebug/SPX loader inis. Pool config is generated under `~/.paddock/php/<key>/fpm-<slug>/`. |
| `php ext-available/ext-install/ext-uninstall` | `brew install shivammathur/extensions/<name>@<v>` for *any* alphanumeric name; no check afterwards, no enable/disable, nothing per site. |
| `php fix` | Comments out failing `extension=` lines in Homebrew's own inis. |
| App | Runtimes > PHP > Advanced > Extensions dialog: search and Install buttons. |
| `runtimes.rs`, `node.rs`, `shims.rs`, `adapter.rs`, `catalog.rs`, `services.rs` | Language runtimes, shims, site types and service engines. Not about PHP extensions; nothing to reuse except the "downloads are verified" conventions (this feature downloads nothing itself: Homebrew does). |

Two facts from the audit shaped the design:

1. Homebrew's `shivammathur/extensions` formulae write a live `conf.d/ext-<name>.ini`, so an installed extension is
   loaded *everywhere*, and PHP cannot unload an extension. A leading `:` in `PHP_INI_SCAN_DIR` can only add.
2. `php --ini` prints the scan dir in quotes on current Homebrew PHP. `xdebug::system_conf_dir` did not strip
   them (so it silently fell back to the keg path); it does now.

## How it works

* **Install** (`phpext::install_plan`): names come from an allow-list, versions must be `N.N`, and the plan is two
  argv arrays (`brew tap shivammathur/extensions`, `brew install shivammathur/extensions/<formula>@<v>`), printed
  before anything runs. The CLI asks `Proceed? [y/N]` (or needs `--yes`; with no terminal and no `--yes` it refuses).
  The app shows the same text in a confirm dialog. Afterwards it checks that PHP still starts, `php-fpm -t`
  accepts the config, and the shared object exists, and prints the `brew uninstall` that undoes it if not.
  No shell strings, no PECL (Homebrew's `pecl` edits `php.ini` and the keg), no remote scripts.
  Allow-list: redis (formula `phpredis`), imagick, xdebug, swoole, mongodb, apcu, memcached, igbinary, msgpack, pcov,
  grpc, protobuf, yaml, ssh2, sqlsrv, pdo_sqlsrv, spx. `openswoole` is not offered: the tap has no formula.
* **Global enable/disable** writes `~/.paddock/php/<key>/ext-state.json` (Paddock-owned) and never touches
  Homebrew's files. A pool whose extension set differs from the system's reads a **private mirror** of the
  system `conf.d` (`.../fpm-<slug>-ext-<hash>/ext-conf.d`) in which a masked extension's line is commented out and
  enabled ones are added via `zz-paddock-ext.ini`; `PHP_INI_SCAN_DIR` has *no* leading `:` for such pools so the
  mirror replaces the system dir. Sites with no overrides keep the normal shared pool and pay nothing.
* **Per site** (`Link.php_ext_on` / `php_ext_off`, `Request::SetSitePhpExt`): the site's effective set (global state
  layered with its own) becomes part of the php-fpm master key, so it gets its own pool. A changed set starts a new
  pool before the old one is dropped. Xdebug and SPX keep their own switches (`paddock xdebug mode`, `paddock profile`).
* **Verification and rollback**: before a change is kept, the CLI builds the mirror in a private 0700 scratch dir
  with the exact `PHP_INI_SCAN_DIR` the pool will get, runs `php -m` (the extension must be present or absent as
  intended, and no "Unable to load" warnings) and `php-fpm -t`. If either fails nothing was written (global state is
  saved only after the check; a site override is sent to the daemon only after it) and the change is refused.
* **`php use` and extensions**: extensions are per version. After `paddock php use <v> <site>` any extension the site
  enables for itself that is not installed for `<v>` is listed with the install command.

## Known gaps

* The `php` on your PATH (CLI scripts, artisan, composer) is not affected by per-site or global Paddock switches;
  only pools are. Homebrew's own ini decides what the CLI loads.
* A system-loaded extension is masked per pool, not uninstalled; `ext uninstall` is still the hidden `ext-uninstall`.
* PECL and non-Homebrew PHPs (`php` from PATH only) are not supported for installs.
* `sqlsrv`/`pdo_sqlsrv` need Microsoft's ODBC driver (EULA); `doctor` prints the commands, Paddock never accepts it.
