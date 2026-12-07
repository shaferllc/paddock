# Open in…

Open a site or database in the apps already on your Mac. Only installed apps are offered.

```sh
paddock open shop                      # browser, as before
paddock open shop --in editor          # your default editor
paddock open shop --in ghostty         # a specific app
paddock open shop --in db              # your database app, on the site's database
paddock open --list                    # installed apps; * marks what a category means
paddock open --set-default phpstorm    # default for its category
paddock service open pg17 --with tableplus
```

In the desktop app: the folder button on a site row, **Open in…** in the site drawer, a database's
detail dialog, and the command palette. Defaults are saved in `~/.paddock/open-defaults.json`.

## Security

- Only the app ids below can be launched, always as an argument list, never through a shell or AppleScript.
- Connection URLs are percent-encoded and never printed.
- A password is included only when the database is on `127.0.0.1`, `localhost` or `::1`. While the app
  starts, that password is visible in the Mac's process list.

## Terminals

The terminal opens in the project folder. Paddock does not inject a `PATH`: run
`paddock shell-init --install` once and its shims pick each site's PHP and Node by folder.

## How each app is launched

"Vendor docs" means the vendor documents the mechanism; the rest are weaker, as noted.

| App (id) | Mechanism | Basis |
| --- | --- | --- |
| `vscode`, `sublime`, `tower` | command-line tool inside the app bundle | vendor docs |
| `cursor` | bundled `cursor` | vendor docs; recent versions may open the Agents window |
| `zed` | bundled `Contents/MacOS/cli` | CLI documented; bundle path from Zed's source |
| `intellij` and other JetBrains (`phpstorm`, `webstorm`, `pycharm`, `goland`, `rubymine`, `rustrover`, `clion`, `rider`) | `open -na <app> --args <dir>` | vendor docs (IntelliJ page; same pattern assumed for the rest) |
| `warp` | `warp://action/new_window?path=` | vendor docs |
| `ghostty` | `open -na … --args --working-directory=` | vendor docs |
| `kitty` | bundled `kitty --directory` | vendor docs |
| `tableplus`, `sequel-ace`, `postico` | `open -a <app> <connection URL>` (TablePlus also takes a SQLite file) | vendor docs |
| `dbeaver` | bundled `dbeaver -con "driver=…\|host=…"` | vendor docs (they do not say how a running DBeaver treats `-con`) |
| `compass` | bundled binary with the connection string | vendor docs |
| `redis-insight` | `redisinsight://databases/connect?redisUrl=` | vendor source only |
| `github-desktop` | `--args --cli-open=<dir>` | vendor source only |
| `terminal`, `iterm` | `open -a <app> <folder>` | the app declares that it opens folders; no vendor page |
| browsers, `finder` | `open -a <browser> <URL>`, `open <folder>` | standard macOS |
| `xcode` | `open -a Xcode <folder>` | partial: Apple documents `xed` for files |
| `nova` | `open -a Nova <folder>` | unverified: Panic documents its `nova` command instead |
| `fork`, `sourcetree` | `open -a <app> <folder>` | unverified: no vendor page |
| `datagrip`, `medis`, `dbngin` | app is opened only | no documented way to pass a connection |

Postman, Bruno and Insomnia are not offered: none documents a way to open a local folder or a site address.
