# One-click project commands (`paddock repo`)

| Command | What it does |
| --- | --- |
| `paddock repo clone <url> [--dir D] [--name N]` | Clone (https or ssh) into `D/N`, then set up |
| `paddock repo setup [site-or-folder]` | Install pinned runtimes, link, `.env`, services, database, dependencies, migrate, HTTPS, open |
| `paddock repo start` / `stop` `[target]` or `--project P` | Services, dev server, queue worker |
| `paddock repo update [target]` | `git pull --ff-only` (refuses with uncommitted changes), install, migrate, restart |
| `paddock repo reset [target]` | Snapshot the database, then `migrate:fresh --seed` |
| `paddock repo action <name> [target]` | A command from `[actions]` |
| `paddock doctor <site>` | Why a site won't start, with fixes |

Every command that changes something takes `--dry-run`, and `--json` streams the
same events as `paddock new`, plus `confirm`. In the app: **Sites > Clone repo**,
the play button on a site row, **Project** in a site's panel, and **Start all /
Stop all** in a project overview.

## Configuration: `paddock.toml`, not a second file

Paddock already reads `paddock.toml` for PHP and runtime pins, services, the dev
script, queue settings and deploy targets. A `paddock.yml` would overlap all of
that, need a YAML parser, and leave two files to disagree. So the new keys live
in `paddock.toml`:

```toml
php = "8.4"
services = ["postgres", "redis"]
dev = "dev"

# Each list replaces Paddock's default for that phase.
[run]
setup = ["php artisan migrate --seed --force", "npm run build"]
update = ["php artisan migrate --force"]
reset = ["php artisan migrate:fresh --seed --force"]

# Buttons in the app; `paddock repo action <name>`.
[actions]
test = "php artisan test"
sync-staging = "./scripts/sync-staging.sh"
```

Dependencies are always installed (composer, npm/pnpm/yarn/bun, bundle, go,
cargo) before `[run]`. A Paddock older than this one rejects the new tables.

## Trust

A cloned repository is untrusted, and setting it up runs its code. Before the
first run Paddock shows each step and every command in `paddock.toml`,
`composer.json` scripts and `package.json` scripts, and asks. The approval is
stored in `~/.paddock/trusted-repos.json` by folder path and a hash of the
checked-out commit plus the working copies of the files that decide what runs
(`paddock.toml`, manifests and lockfiles, `artisan`, `Makefile`, package manager
config and so on). A new commit, including one pulled by `repo update` (which
asks before installing or migrating), or an edit to those files asks again. Scripts non-interactively
approve with `--approve <token>` from a `--json` run, which fails if the files
changed in between. Lockfiles rewritten by an approved run are
remembered. Installing a runtime always asks.

What approval does **not** cover: installed packages' own scripts and Composer
plugins, and files your commands call (an uncommitted edit to
`./scripts/sync-staging.sh` does not prompt). Approve a repository only if you trust its authors.

The daemon never receives `[run]` or `[actions]`. The dev server and queue
worker you start do run under the daemon, and it keeps running them until you
stop them. A clone inside a parked folder is served as soon as it exists.

The management API, dashboard and MCP run these too, behind the same approval; see [api.md](api.md#repo-actions-and-approval).

## Safety rules

- Git URLs: `https://`, `ssh://`, `user@host:path` only. `ext::`, local paths and
  leading `-` are refused; git runs with `GIT_ALLOW_PROTOCOL=https:ssh`, no
  submodules, no hooks on pull.
- Git runs with hooks, fsmonitor, auto-gc and LFS smudge off. `repo update`
  only runs when the folder is the top of an ordinary checkout (`.git` a real
  folder, so not a linked worktree or submodule), its `.git/config` holds only
  known harmless keys (anything else is refused and named, includes among them)
  and its remotes are https or ssh. LFS files are left as pointers: run
  `git lfs pull` yourself if you trust the repository.
- `.env` is created from `.env.example` only when there is none. An existing one
  is never changed.
- Migrate, and reset, only run against a database on this machine that Paddock
  manages (or SQLite inside the project): no `DB_URL`, no other host or port,
  `APP_ENV` local.
- Reset takes a snapshot first and stops if it fails. Undo with
  `paddock snapshot restore <site>`. A custom `reset` command can do anything,
  including touch other databases; read it before approving.
- Stop leaves databases and Redis running (other sites use them) unless
  `--services`.

## Browser console in the debug stream

`paddock browser-logs on shop` adds a small script to the site's HTML pages.
`console.*`, uncaught errors, rejected promises and resources that fail to load
then appear in the Dumps view as `js` events.

Only for a browser on this machine: nothing is added or accepted for a shared
site, a LAN or tunnelled request, or a box. Pages that send a
`Content-Security-Policy` are left alone. Reports are capped at 16 KB each and
300 a minute per site.

## Auto-start new worktrees

`paddock worktree auto on shop` (or the switch in the site's worktree list)
watches for `git worktree add` in that repository. Each worktree created after
opting in is linked as `<branch>.shop.test` with the site's PHP version and
HTTPS setting. Once its dependencies and `.env` are there, it gets the queue
worker, scheduler and custom workers the site has on (not the Stripe listener,
and not the dev server). Removing the worktree unlinks it.

- A `[workers]` command waits for approval in the new folder.
- Everything else (queue worker, scheduler, workers you typed) runs the new
  branch's code without asking. Do not opt in if you check out branches you do
  not trust.
- Paddock does not write `.env` here. If you copy the site's, the worktree's
  queue worker takes jobs from the same queue: give it its own.

`paddock worktree add` is unchanged and still sets up `.env` and the database.

## Pause

`paddock pause shop` keeps the site registered but answers 503 and stops its
queue worker, scheduler, custom workers, dev server, app server, Reverb and
tunnel. `paddock unpause shop` restores whatever was switched on. Shared
services (databases, Redis) keep running.

## Workers

A worker is a long-running command Paddock keeps up for one site: it starts in
the project folder, restarts with backoff when it exits, and gives up after five
quick failures.

```toml
[workers]
ssr = "php artisan inertia:start-ssr"
```

```bash
paddock worker list shop
paddock worker on shop ssr              # shows the command and asks for approval
paddock worker add shop mail -- 'node mail.js'   # your own; no approval needed
paddock worker stripe shop              # stripe listen -> /stripe/webhook
paddock worker logs shop stripe         # the whsec_ signing secret is printed here
paddock worker off shop ssr
```

A `[workers]` command goes through the same approval as `[actions]`. The daemon
checks it before every start and restart: after a new commit or a change to the
config files, a worker that stops will not start again until you run
`paddock worker on` or `restart` and approve. One that is already running keeps
running unless its command changed, in which case it is stopped.

The Stripe preset needs the Stripe CLI, logged in (`stripe login`). `--path` and
`--events` change the route and the event list.
