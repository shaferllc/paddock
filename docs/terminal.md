# Terminal shims

Type `php`, `composer`, `node` or `npm` in a site's directory and get that
site's versions, with no switching step. Paddock does this with small launchers
in `~/.paddock/bin` (on Windows `%LOCALAPPDATA%\paddock\bin`) that you put first
on `PATH`.

## Set up

```sh
paddock shell-init --install --dry-run   # show exactly what would change
paddock shell-init --install             # do it, then open a new terminal
paddock which php                        # check
```

`--install` appends one marked block to your shell's rc file and creates the
shims. It never runs unless you ask. Shell and file:

| Shell | File |
|---|---|
| zsh | `$ZDOTDIR/.zshrc`, else `~/.zshrc` |
| bash | `~/.bash_profile` on macOS, `~/.bashrc` elsewhere |
| fish | `$XDG_CONFIG_HOME/fish/config.fish`, else `~/.config/fish/config.fish` |
| powershell | `~/Documents/PowerShell/Microsoft.PowerShell_profile.ps1` on Windows, `~/.config/powershell/...` elsewhere |

The block sits between `# >>> paddock shell-init >>>` and
`# <<< paddock shell-init <<<`. Running `--install` again changes nothing (or
refreshes the block if the shims directory moved). `paddock shell-init
--uninstall` removes it again; a half-deleted block is reported, never guessed
at. With `--config-dir` set, `$ZDOTDIR` and `$XDG_CONFIG_HOME` are ignored so a
sandbox cannot edit your real rc file.

Prefer to wire it yourself? `paddock shell-init [bash|zsh|fish|powershell]`
only prints the PATH snippet (and makes sure `~/.paddock/bin` exists):

```sh
eval "$(paddock shell-init zsh)"        # in .zshrc
paddock shell-init fish | source        # in config.fish
```

## Tools

| Follows PHP | Follows Node |
|---|---|
| `php`, `php-config`, `phpize`, `composer`, `laravel` | `node`, `npm`, `npx`, `pnpm`, `yarn` |

`php-config` and `phpize` come from the chosen PHP's own `bin/`. `composer` and
`laravel` are PHP scripts, so Paddock runs them through the chosen `php`.

## Which PHP

For the directory you are in, first match wins:

1. **The site's pin**: the PHP set with `paddock php use` for the registered
   site containing the directory (the deepest one, if sites nest).
2. **`.php-version`**: nearest file, from here up to the site root (or the
   filesystem root outside any site). `8.3`, `v8.3.12` and `8` are accepted.
3. **`composer.json`** `require.php`: the newest installed PHP that satisfies
   it.
4. **Paddock's default PHP** (`paddock use --default 8.4`).
5. **The `php` on your `PATH`**, never one of the shims.

A pin that names a PHP you have not installed prints a one-line warning on
stderr and falls through to the next rule (silence it with
`PADDOCK_SHIM_QUIET=1`).

## Which Node

Node is left to the manager you already use. The nearest `.nvmrc`,
`.node-version` or `package.json` `engines.node` (up to the site root) selects
the version, and the command runs under `fnm exec` or an nvm-sourced shell. No
manager, or no pin: the `node` on `PATH` runs, as if the shim were not there.

## `paddock which`

```
$ cd ~/Sites/blog && paddock which php
php 8.3 -> /opt/homebrew/opt/php@8.3/bin/php
  why:     site "blog" is pinned to PHP 8.3
  site:    blog
  project: /Users/me/Sites/blog
  source:  site pin
```

`--json` prints the same as an object: `tool`, `version`, `binary`, `program`,
`prefix`, `source` (`site-pin`, `php-version-file`, `composer-constraint`,
`default`, `path`, `node-pin`), `site`, `project`, `reason`, `warnings`. It
never answers with a shim.

## Housekeeping

`paddock shims` lists the launchers and whether each is current;
`paddock shims sync` rewrites them (run it after moving or reinstalling
Paddock, since each launcher records the path of the `paddock` binary).

## How it works, and what it costs

A launcher is `exec '/path/to/paddock' __shim php "$@"`. `paddock __shim`
reads `~/.paddock/config.toml` and the project's files directly, with no
daemon round trip, picks the binary and `exec`s it, so signals, the terminal
and the exit status are the real tool's. Expect roughly 10 to 15 ms on top of
the tool's own start-up. An exact pin (`8.3`) is found by its Homebrew keg name
without running anything; a `composer.json` constraint or a bare `8` has to
list installed versions, which uses the cached version probes.

The shims directory is skipped whenever Paddock looks for a tool on `PATH`, and
a nesting counter stops a runaway loop, so a shim can never end up running
itself. Children of a shimmed command keep `PATH` as it was, so a build script
that calls `php` gets the same version.

Windows launchers are `.cmd` files calling `paddock.exe __shim`; the
PowerShell snippet adds the directory with `[IO.Path]::PathSeparator`. They are
generated and unit-tested, but have not been run on Windows yet.

## Database shell

`paddock db shell [database] [--engine postgres|mysql|mariadb] [--port N]` runs the engine's own client on a running server, using the version that matches the instance. Piped SQL works: `echo 'select 1' | paddock db shell shop`.

## Shell completions

```
paddock completions zsh  > "${fpath[1]}/_paddock"      # then restart the shell
paddock completions bash > ~/.local/share/bash-completion/completions/paddock
paddock completions fish > ~/.config/fish/completions/paddock.fish
```
