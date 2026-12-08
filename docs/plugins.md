# Plugins

A plugin is a folder with `paddock-plugin.toml`. It can add commands, lifecycle
hooks, scheduled jobs, MCP tools, a dashboard page or site tab, services and
project templates.

**Plugins run as you, with your files, your network and your keys. This is not a
sandbox.** Approving a plugin is the same decision as running a script someone
gave you. Read it first.

## Commands

| Command | What it does |
| --- | --- |
| `paddock plugin new <name>` | Start a plugin folder |
| `paddock plugin install <folder\|git url>` | Copy or clone it. Runs nothing; it stays off |
| `paddock plugin list` / `info <name>` | State, everything it declares, files, hash |
| `paddock plugin approve <name>` | Show all of it, ask, turn it on |
| `paddock plugin enable` / `disable <name>` | On and off (only approved plugins turn on) |
| `paddock plugin update <name>` | Fetch the source again; changes need approving |
| `paddock plugin remove <name>` | Delete it and its data |
| `paddock <plugin>:<command> [args]` | Run a command (or `paddock plugin run`) |
| `paddock plugin template <plugin>:<template> <folder>` | New project from a template |

In the app: **Settings > Plugins**, and a **Plugins** tab on each site when a
plugin has a site page.

## Trying the examples

```sh
paddock plugin install plugins/env-check   # command, link hook, read-only MCP tool
paddock plugin approve env-check
paddock env-check:check ~/Sites/blog

paddock plugin install plugins/disk-report # site tab, dashboard page, daily job
paddock plugin install plugins/starters    # project templates
```

## The manifest

```toml
name = "my-plugin"          # lowercase, digits, `-`; not a built-in command
version = "0.1.0"
description = "What it does"

[commands.hello]
run = ["sh", "hello.sh"]    # argv, no shell. "./bin/x" is a file in the plugin
description = "Say hello"

[[hooks]]
on = "site.linked"          # site.created, .linked, .unlinked, .secured, .unsecured
command = "hello"

[[schedules]]
every = "1h"                # 5m, 2h, 1d
command = "hello"

[[mcp]]
name = "hello"              # appears as plugin_my-plugin_hello
command = "hello"
description = "Says hello"
read_only = true            # a claim; you decide whether to accept it

[[pages]]
id = "report"
title = "Report"
command = "hello"           # stdout is the page's HTML
site = false                # true: a tab on every site

[[services]]                # same fields as [[services.custom]] in config.toml
name = "mything"
versions = ["1"]
port = 9000
start = ["mything", "--port", "{port}"]

[[templates]]
name = "blank"
path = "templates/blank"
```

Everything that runs goes through `[commands]`, so the approval screen lists
every command line. Unknown keys are rejected.

## What a command gets

The working directory is the installed plugin folder, so `sh hello.sh` means the
approved file. Environment: `PADDOCK_PLUGIN_DIR`, `PADDOCK_PLUGIN_DATA` (write
here), `PADDOCK_BIN`, `PADDOCK_CONFIG_DIR` (pass as `--config-dir` when not
empty), `PADDOCK_CWD` (where you ran it), and for hooks, schedules, pages and
MCP calls `PADDOCK_EVENT`, `PADDOCK_SITE`, `PADDOCK_SITE_PATH` where known. MCP
input arrives as JSON on stdin.

Do not write into the plugin folder: that changes the files and turns the plugin
off. Hooks, pages and MCP tools are stopped after 60 seconds, scheduled jobs
after 5 minutes.

## The rules

- **Nothing runs until you approve it.** Install only copies files (or runs
  `git clone` with hooks off, https or ssh only, no submodules).
- **Approval covers the exact files.** It stores a hash of every file's name,
  content and executable bit, checked before each run. Any change turns the
  plugin off, even if you change it back.
- **Git installs are pinned** to the commit cloned. Nothing moves until
  `plugin update`, and a changed update needs approval again.
- **Only you approve.** The API and MCP have no plugin operations, and processes
  started by the daemon, the MCP server or a plugin are refused `install`,
  `approve`, `enable`, `update` and `remove`. That refusal is an environment
  marker: it stops mistakes and tools that stay within Paddock, not hostile code
  that already has a shell as you.
- **MCP tools** need a write-capable server (`--allow-actions` or
  `--allow-manage`), unless the tool says `read_only` and you accepted that at
  approval. Paddock cannot check the claim.
- **Never as root.** Plugin code runs in `paddock` processes as your user, never
  in the helper and never inside the daemon. A daemon running as root starts no
  scheduled jobs, and `sudo paddock x:y` is refused.
- **Pages are static.** No JavaScript, forms or network: the HTML is framed with
  an empty `sandbox` and a `default-src 'none'` policy. It cannot reach the API
  token or the app. Inline CSS and `data:` images work.
- **Names and files.** Links and special files are refused, paths may not leave
  the plugin, control and text-direction characters are refused, and a plugin
  cannot take a built-in command's name. Limit 2000 files / 20 MB.

## What approval does not cover

The hash covers the plugin's own files. It does not cover what a command calls
outside them: programs on your `PATH` or at absolute paths, files named in
arguments (`["sh", "/somewhere/x.sh"]`), or anything downloaded when it runs.

## What triggers hooks and schedules

Hooks fire from the `paddock` command line after `new`, `link`, `unlink`,
`secure` and `unsecure` succeed, which includes those switches in the app.
Changes made straight through the daemon (the HTTP API, dashboard, most MCP
tools, parked folders) do not fire them. `paddock repo setup` runs the command
line for its link and HTTPS steps, so those do, however it was started. Only `link` knows the folder
(`PADDOCK_SITE_PATH`).

Scheduled jobs run while the daemon is running: it starts `paddock plugin tick`
once a minute. Missed runs are not replayed.

## Not included

- **Supervised services.** A plugin service is listed by `paddock services
  custom` and usable with `paddock wire`, like your own custom services, but
  Paddock does not start or stop it yet.
- **Scripted pages**, and pages that call Paddock.
- **A catalogue** or search. Install from a folder or git URL.
