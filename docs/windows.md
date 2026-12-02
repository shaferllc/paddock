# paddock on Windows

Status: implemented, compiles for `x86_64-pc-windows-gnu`, **never run on Windows**.
Expect first-contact bugs; the pieces below are listed with what is most likely to need a fix.

## What maps to what

| Concern | macOS / Linux | Windows |
|---|---|---|
| State / config / logs | `~/.paddock` | `%LOCALAPPDATA%\paddock` (`logs\` inside) |
| Keep paddockd running | LaunchAgent / systemd | per-user Scheduled Task `paddockd` (logon trigger, restart on failure); `HKCU\...\Run` fallback |
| Control channel | unix socket | named pipe `\\.\pipe\paddockd-<hash of state dir>` |
| :80/:443 | launchd / systemd socket activation | paddockd binds directly (no privileged ports on Windows) |
| `*.test` DNS | `/etc/resolver`, systemd-resolved | NRPT rule `Add-DnsClientNrptRule` -> 127.0.0.1, DNS responder on **:53** |
| CA trust | System keychain / ca-certificates | `certutil -addstore Root` (machine store when elevated, else `-user`) |
| Elevation | `sudo paddock-helper ...` | helper relaunched via `Start-Process -Verb RunAs` (UAC) |
| PHP | php-fpm master + forked workers | `php-cgi` worker pool (below) |
| Child cleanup | process groups, `pkill` sweeps | Job Object with kill-on-close (paddockd and all children die together) |

Why a Scheduled Task and not a service: a service needs the SCM protocol and runs in session 0 outside the
user's profile/PATH; paddockd is a per-user daemon spawning the user's PHP/Node/DB engines.

Why no `netsh http urlacl` / firewall rule: paddockd uses its own TCP listener on loopback, not HTTP.sys.
If IIS (`W3SVC`) holds :80, `paddock setup` reports it; stop it with `net stop w3svc`.

Why DNS on :53: an NRPT rule names an address, not a port. Set `PADDOCK_DNS_PORT` only if you know :53 is taken.
Hosts-file mode (`sync-hosts`, sudoers) is Unix-only.

## PHP on Windows: php-cgi pool

php-fpm does not exist on Windows and `php-cgi` cannot fork. `crates/paddockd/src/cgipool.rs` therefore runs up to
`max_children` independent `php-cgi -b 127.0.0.1:<port>` processes (lazily started, recycled via
`PHP_FCGI_MAX_REQUESTS`) behind one front FastCGI listener. The front port is the "pool port" the proxy and
`fastcgi.rs` already use, so nothing above `fpm.rs` changed. `fpm.rs` selects the pool under `cfg(windows)`.

Known gaps, in rough order of importance:
1. `php-cgi.exe` must sit next to `php.exe` (or be on PATH). paddock does not install PHP on Windows yet; point it at a
   PHP from windows.php.net or Scoop.
2. No php-fpm status page: `paddock fpm status` shows the pool's own counters (active / idle / queue); `slow_requests` is 0
   and there is no slowlog.
3. `opcache.preload` is unsupported by PHP on Windows and is ignored.
4. Xdebug / SPX are loaded through `PHP_INI_SCAN_DIR` (`;`-separated), same mechanism as elsewhere; the DLLs
   still have to be installed by the user.
5. Octane / dev servers / Jetty compile, but their binaries (`swoole`, `roadrunner`, `npm` shims) are untested; dev
   servers run through `cmd /C` instead of `sh -lc`, so nvm-style shell setup does not apply.
6. `paddock service install`, the engine downloader and `paddock php` version management are Unix-oriented and untested.

## Verification note

`cargo check --target x86_64-pc-windows-gnu --workspace --all-targets` type-checks everything, but `ring` /
`aws-lc-sys` build C code and no mingw is available on macOS. The check was run with `CC=clang`, stub libc headers
(for `ring`) and `rcgen`/`rustls` temporarily built without their default `aws-lc` backend. Nothing was linked or run.
