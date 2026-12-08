# Boxes

A box is a disposable, isolated copy of a site where a coding agent (Claude Code, Codex, or any command) can work: the code, its runtime and a copy of the database, served at `<site>--<task>.test`. When it is done you read the diff and keep it as a branch, or throw it away.

Boxes need Docker Engine 28 or newer (OrbStack or Docker Desktop), or Podman 6 or newer (see [Backends](#backends)).

## Using one

```sh
paddock box create shop fix-checkout --agent claude     # or a folder instead of `shop`
paddock box agent shop--fix-checkout --pass ANTHROPIC_API_KEY -- claude
paddock box attach shop--fix-checkout                   # detach with Ctrl-b d
paddock box logs shop--fix-checkout --gateway           # what it tried to reach
paddock box diff shop--fix-checkout
paddock box keep shop--fix-checkout                     # branch box/shop--fix-checkout
paddock box discard shop--fix-checkout
```

Also: `list`, `exec`, `start`, `stop` (alias `kill`; `--all`), `db-reset`. The app has the same under **Boxes**.

### Empty boxes

```sh
paddock box create --empty spike --runtime python    # box `empty--spike`
paddock box diff empty--spike
paddock box keep empty--spike --to ~/Sites/spike     # a folder that doesn't exist yet
```

A new git workspace in `/work` with only a `.gitignore`: no code, `.env` or database of yours. Runtimes: `php`, `node`, `python`, `ruby`, `go`, `rust`, `base` (default). `keep --to` writes the work as a new repository under the same import rules as a branch (see Finishing) and never writes into anything that exists. Only a terminal or the app can do it, not the API or MCP.

Run several agents in one box (`agent` again) or several boxes side by side.

### What goes in

- **Code.** The files git tracks plus untracked files that aren't ignored, including your uncommitted changes. No history, no remotes, no `.git` of yours. For PHP, `vendor/` too (without symlinks, nested `.git` folders or credential files). `node_modules` is not copied; install it in the box.
- **Secret files** are left out: `.env*` (except examples), `auth.json`, `.npmrc`, `.netrc`, `*.pem`, `*.key`, `*.p12`, SSH keys. A package that ships such a file needs `composer install` in the box.
- **`.env`** is rebuilt. Every key is there, but only plain settings (`APP_ENV`, `CACHE_STORE`, ...) keep their value; the rest are blank. `--pass-env-key NAME` keeps one. `APP_KEY` is new; database and mail point inside the box. A secret written into a tracked file (say `config/services.php`) is copied like any code: Paddock doesn't scan contents.
- **Database.** `--db copy` (default) takes a copy with secret-looking columns (passwords, tokens, secrets, API keys, emails) replaced, using the same rules as `paddock db export --redact`. Names, addresses and other personal data are **not** redacted. `--db raw` copies everything; `--db none` copies nothing. SQLite is a file in the box (needs `sqlite3`); Postgres, MySQL and MariaDB get their own server in the box (Postgres at your major version; `mysql:8.4` and `mariadb:11` may differ from yours). Extensions the stock image lacks, such as pgvector, don't load: a warning says how many statements failed and need Paddock running for the export. `db-reset` goes back to the starting copy.

### Network

| `--net` | The box can reach |
|---|---|
| `off` | its own database, and Paddock's capture |
| `allow` (default) | the above, plus HTTP and HTTPS to package registries and model APIs (`DEFAULT_ALLOW` in `crates/paddock-core/src/boxes/mod.rs`) and any `--allow-host` |
| `open` | the above, plus HTTP and HTTPS to any public host |

Only ports 80 and 443, only by host name, only IPv4. There is no SSH, no direct TCP and no external DNS in any mode. Tools must honour `HTTP_PROXY`/`HTTPS_PROXY`.

A **local model** is opt-in: `--model-port 11434` lets the box reach that one port on your machine as `paddock-gw:11434` (`OLLAMA_HOST` is set). Whatever listens there is exposed to the box, including an API that can pull or delete models.

### Watching and stopping

- `paddock box logs` is the app's output; `--gateway` shows every allowed and refused connection.
- Dumps, queries, errors and logs sent by a Paddock client or dumps package show in Paddock's Debug screens, filed under the box's name and a `box-…` environment. This uses remote ingest (`paddock ingest status` lists the token); `--no-capture` turns it off. Paddock must be running.
- Mail the app sends over SMTP appears as a dump labelled `mail: <subject>`. It does **not** show in the Mail screen.
- Limits: `--cpus` (2), `--memory` (4g), 1024 processes. Disk is not limited.
- `paddock box stop` kills the box, its database and its network path at once.

### Finishing

`diff` and `keep` read the box's files; nothing of the box's is run or written to your disk as a file. `keep` creates `box/<name>` (or `--branch`) and never merges, checks out, pushes or overwrites a branch. Its first commit is the uncommitted work you had when the box was made. Symlinks the box added or changed, special files, files over 20 MB and secret file names are left out, with a warning.

`diff` lists changed files that can run code on your machine (`composer.json`, `package.json`, Makefiles, editor and agent settings, hooks, CI files, `paddock.toml`, scripts, ...). The list can't be complete: **a kept branch is untrusted code**. Read it before you check it out and run it.

## API and MCP

`GET /api/v1/boxes`, `.../{box}/diff`, `POST /api/v1/boxes`, `.../exec`, `.../stop`, `.../keep`, `DELETE .../{box}` (`confirm`). `POST /api/v1/boxes/empty` makes an empty one. In MCP the two reads are always there; the rest need `--allow-manage` (for boxes alone, see below).

The API can only make `allow` or `off` boxes with a redacted or empty database. It cannot pass credentials or `.env` keys. And it cannot run in, diff or keep a box you gave more to (open network, raw data, extra hosts, a model port, `.env` keys) or have used yourself: any `exec`, `agent` or `attach` from your terminal. It can still stop or discard it.

The reverse also holds. Once the API or MCP has run a command in a box, `--pass`, `agent` and `attach` are **refused** there: it could have left a process, shell file or `PATH` wrapper waiting for your credentials, and a restart would not remove the files. Keep the work if you want it and make a fresh box. A plain `exec` still works, with a warning.

An API or MCP create runs as a job with a 30 minute limit. If a first image build were killed at that limit, `paddock box discard` may not know the box: remove leftovers with `docker ps -a --filter label=paddock.box` (or `podman ps …`).

## Agents making their own boxes

An assistant on your machine can be given boxes and nothing else:

```sh
paddock mcp install --with-boxes        # or run `paddock mcp --allow-boxes`
paddock box allow shop                  # optional: let it copy this site (`deny` withdraws)
paddock box audit                       # what agents did, refusals included
```

The tools are `box_create`, `box_list`, `box_exec`, `box_diff`, `box_stop`, `box_discard`. No other Paddock tool is offered, and the flag can't be combined with `--allow-manage`, `--allow-actions` or `--allow-tinker`. The client's `paddock` entry is replaced, so it loses the read-only tools.

The rules are enforced where boxes are made and used (`crates/paddock-core/src/boxes/agent.rs`), not by the tool list:

- Network `allow` (the default list only) or `off`. Never `open`, extra hosts or a model port.
- No `.env` values, no unredacted database, no credentials, no agent install, no capture into Paddock, no `.test` address (it answers on `127.0.0.1` only).
- Empty, or a copy of a site you allowed (by folder: re-pointing the name doesn't carry it over). A site's database is copied only if the agent asks, and redacted as above; **names and other personal data are not redacted**, and the agent reads them.
- 3 live boxes across all agents (10 on disk), 2 CPUs and 2 GB each, 60 minutes unless it asks for up to 240. `exec` stops after 5 minutes and returns at most 25 KB per stream.
- It sees, runs in, diffs, stops and discards only boxes made by the same server process. Restarting the client ends that: when it closes the server's input, its boxes are stopped and left for you to keep or discard. A client that kills the server instead leaves them running, and holding their slots, until they expire.
- `keep` is yours, unless you ran `paddock box allow <site> --keep`, which adds a `box_keep` tool that saves a branch in that site only. Empty boxes are never kept by an agent.
- Once you `exec` in or `start` one of its boxes, the box is yours: the agent can then only stop or discard it. `agent`, `attach` and `--pass` are refused there.

Expired boxes are stopped by the daemon (every minute), by the MCP server while it runs, and by any `paddock box` command. With none of those running, a box outlives its deadline. `paddock box stop --all` stops everything, whoever made it.

**This limits what an assistant can do through MCP.** An assistant that also has a shell on your machine can run `paddock box` as you, and none of the above holds it.

## Backends

- **docker** (default): Docker Engine 28+.
- **podman**: Podman 6+ with netavark, in a **rootful** `podman machine` on macOS. Anything else (rootless, Linux, a remote connection) is refused because it has not been verified. Tested with client 6.0.0, server 6.0.1, netavark 2.0. `CONTAINER_HOST`, `CONTAINER_CONNECTION` and `CONTAINER_SSHKEY` are ignored: boxes use your default connection.

`--backend docker|podman` picks one (also in the app, API and MCP). Without it, `[boxes] backend = "podman"` in `~/.paddock/config.toml` is used if set; otherwise Docker, and Podman only when it is the only engine installed.
- **apple** (Apple `container`, a VM per box): **refused in every mode**. Its `--internal` network is documented as host-only, so a guest could still reach this Mac, and Paddock won't claim an isolation it can't enforce. Not tested against a real install.

## Threat model

Assume everything inside a box is hostile: the agent, its dependencies, the app.

### How it is contained

- The box is on a per-box network that is `--internal`: no default route, no external DNS, no host-side address. Unsetting the proxy variables leaves it with nothing. Docker does this with an isolated gateway.
- **Podman** needs more. With DNS on, the machine's VM keeps an address on the network and its SSH server answers the box, so the network has DNS off (the box, database and gateway get fixed addresses). The VM's side of the bridge still has an IPv6 link-local address that its SSH server answers, so IPv6 is disabled inside every container of a box, which cannot turn it back on. A box is also refused if your `containers.conf` adds mounts to every container, and proxy settings are not copied in.
- Its neighbours are its database and a **gateway** container (`gateway.py`) that the box cannot change. The gateway allows only listed host names on 80/443, resolves the name itself, refuses unless every address is public, and connects to the address it checked (so DNS rebinding doesn't help).
- Capture goes through the gateway, which forwards only the ingest paths to Paddock's token-gated ingest port and adds the token itself. The box never has the token and cannot reach Paddock's API, dashboard or any viewer route, so it cannot control Paddock or create boxes.
- No mounts of any kind: not your home folder, the Docker socket, SSH keys or the checkout. No capabilities, `no-new-privileges`, non-root, with CPU, memory and process limits.
- Credentials passed with `--pass` go to that one process, by name, through `docker exec`; they are not in the image, the container config or Paddock's files.
- Paddock's debug bar and error page are never added to a box's `.test` pages.
- Coming back, the box's tar is never extracted: it is streamed into `git fast-import` in a private repository, with your git config and hooks off.

`scripts/test-boxes.sh` and `scripts/test-boxes-agent.sh` check these against a real engine (`PADDOCK_BOX_ENGINE=podman` for Podman).

### What it does not protect against

- **A container is not a VM.** A kernel or engine escape defeats all of this. On macOS the engine's own Linux VM is in between, but it is not a wall: a default `podman machine` mounts `/Users` (your home folder) into that VM, and a rootful machine runs containers as the VM's root, so an escape there reads and writes your files. Docker Desktop and OrbStack share folders with their VMs too.
- **The Podman gateway can reach every port on this Mac,** including services listening only on `127.0.0.1`. Its refusal of non-public addresses (and forwarding nothing but capture and the model port) is what keeps a box off them.
- **Exfiltration through allowed hosts.** Anything the box can read (code, database copy, passed credentials) can be sent to an allowed host: publishing a package, calling a model API or GitHub API with the attacker's key. The gateway sees host names, not what is sent, and can't stop domain fronting inside one CDN. Use `--net off` when that matters.
- **Passed credentials** are readable by everything in the box and could be written into the work. Use a key you can revoke, with a spend limit.
- **The app in your browser.** `<site>--<task>.test` runs the box's code in your browser like any web page: don't type real passwords into it.
- **Captured data is the box's word.** It can send fake or noisy dumps and errors (rate limited).
- **The kept branch** is code written by something you don't trust (see Finishing).
- **Disk.** A box can fill the engine's disk.
- A public address that belongs to your own network (a routable IP on your router or machine) counts as public in `allow`/`open`.
