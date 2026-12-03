# Deploying from Paddock

`paddock deploy` sends a site to **dply** (servers/sites) or **dply Edge**. Forge and
Laravel Cloud will slot into the same provider trait later. Nothing deploys unless a
person explicitly confirms it.

## Targets

A target lives in the project's committable `paddock.toml`. It holds no credentials,
and unknown keys (a `token`, say) are rejected.

```toml
[deploy]
pre = "composer test"        # optional; run only by `preflight --run-pre`

[[deploy.targets]]
name = "production"
provider = "dply-edge"       # or "dply"
remote = "my-site"           # the platform's site id or slug
branch = "main"              # optional; checked against your checkout
host = "https://dply.io"     # optional; https only (http only for localhost)
```

```sh
paddock deploy add production --site shop --provider dply-edge --remote my-site --branch main
paddock deploy targets --site shop        # also: show, remove
```

`--site` defaults to the site linked at the current directory. With one target, `--to`
is optional.

## The flow

```sh
paddock deploy preflight --site shop      # the checklist
paddock deploy run --site shop            # a DRY RUN: prints the plan, deploys nothing
paddock deploy run --site shop --confirm  # deploys; add --wait to poll for the result
paddock deploy status --site shop         # ask the platform
paddock deploy history                    # what this machine deployed
```

* `run` without `--confirm` prints exactly what confirming would do and exits 0.
* With `--confirm` on a terminal you must also type the target's name. With no terminal
  (scripts, the app, whose confirm dialog is its own gate) `--confirm` alone is enough.
* A failed preflight check blocks the deploy even with `--confirm`.
* Every command takes `--json`.

### Preflight checks

Git repo; clean working tree (modified tracked files fail, untracked warn); pushed to
upstream (unpushed commits fail); branch matches the target; build scripts present
(informational); sign-in and remote site exist; remote branch; PHP version from
`composer.json` against the remote's; environment **key names** (never values) set
locally but missing remotely; dply Edge config lint (`dply.yaml|yml|json`); and the
project's `[deploy] pre` command, which is **never run unless you pass `--run-pre`**
(it is a command from a committed file, and a plan must not execute code).

dply sites deploy whatever their configured branch points at, so Paddock can't pin a
commit there. dply Edge is sent the full commit hash and branch.

## Credentials

Paddock does not store dply tokens itself. They live in dply's own
`~/.dply/config.json` (mode 0600, shared with the PHP `dply` CLI): sign in with
`paddock dply login`. `$DPLY_TOKEN` also works for your own default host.
`paddock-core::deploy::secrets` is the generic store (macOS keychain through
`security -i` on stdin, a 0600 file elsewhere) that the Forge and Cloud providers will
use; tokens there are read from stdin only.

## Security rules

* A token is never in argv, output, `--json`, history, config or an error message. The
  provider scrubs the bearer token out of every remote string, and errors never include
  response bodies.
* The host that receives a token must be `https://` (plain `http://` only for
  `localhost`/`127.0.0.1`/`::1`, for tests and local development), with no credentials
  or path.
* A host named in `paddock.toml` came from the repo, not from you: `$DPLY_TOKEN` is
  never sent to it. Only a token you stored by logging in to that exact host is.
* Remote responses are hostile: bodies over 4 MiB are refused, strings are stripped of
  control characters and capped, and the UI renders them with `textContent`. Remote ids
  are validated before they go into a URL path.
* Project files are untrusted. Every file the flow reads (`composer.json`,
  `package.json`, `.env`, `dply.yaml`...) goes through one reader that refuses symlinks
  and paths resolving outside the project, opens with `O_NOFOLLOW`, checks "regular
  file" and a 256 KiB cap on the open handle, and reports a refusal as a failed check.
  A symlinked `dply.yaml` is never uploaded.
* No deploy is started by the daemon, a file watcher, a hook or an MCP tool (there are
  no deploy MCP tools), and the app's "run a doctor fix" path refuses `paddock deploy`.
* History (`~/.paddock/deploys.jsonl`, mode 0600, rotated at 512 KiB to one `.1`
  generation) records target, commit, result, deployment id, duration and OS user. No
  secrets.

## The app

Site drawer, **Deploy** tab: target picker, preflight checklist, "what will happen",
a Deploy button that opens a confirm dialog repeating the plan, and the history.

## Not verified

The dply and dply Edge response field names (`id`, `status`, `git_commit`, `log`, ...)
follow what the existing CLI reads, with the aliases it tolerates. They have not been
checked against a live server, and the tests use local fakes only.
