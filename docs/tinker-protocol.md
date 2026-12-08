# Paddock Tinker: design and wire protocol

Paddock Tinker is a scratchpad (Tinkerwell-style) that runs code inside a
real application's context and shows structured results. It started as PHP;
other languages speak the same protocol (§12), so no UI renders per language. This document is the
contract between three workstreams that are built in parallel:

* **Engine** (`paddock-core::tinker`, CLI `paddock tinker …`): the runner script,
  framework drivers, local execution, history/snippet storage.
* **Connections** (`paddock-core::tinker::conn`): where the runner executes
  (local, SSH, Docker, Sail, Kubernetes, Forge/Vapor/Cloud import).
* **UI + AI** (`app/src/screens/tinker.ts`, AI settings, MCP tool).

## 1. Execution model

1. The CLI builds the **runner**: one self-contained PHP script
   (`crates/paddock-core/src/tinker/runner.php`, embedded with `include_str!`).
   It never needs to be installed on the target.
2. A **transport** starts a PHP process wherever the app lives and feeds it the
   runner on **stdin** (`php -d display_errors=0 -d error_reporting=-1`, with **no** trailing `-`: PHP treats `-` as a file name and fails with "Could not open input file: -"; with no script argument it reads the script from stdin, so stdin must always be a pipe, never a TTY).
   The user's code and options travel as one JSON object in the environment
   variable `PADDOCK_TINKER_REQ` (base64 of JSON) so stdin stays the script.
   Transports only differ in the argv prefix (see §4).
3. The runner detects the framework (driver), boots it from the working
   directory, evaluates the code, and prints **NDJSON events on stdout**, one
   JSON object per line, nothing else. All user output (`echo`, `print`,
   `var_dump`, warnings) is captured via output buffering and emitted as
   events, never raw.
4. Exit code 0 even when user code throws (that is an `error` event). A non-zero
   exit means the runner itself or the transport failed; stderr then carries the
   reason.

## 2. Request (`PADDOCK_TINKER_REQ`, JSON)

```json
{
  "v": 1,
  "code": "User::count()",
  "cwd": "/abs/path/to/app",
  "driver": "auto",
  "language": "php",
  "options": {
    "trace_queries": true,
    "max_depth": 6,
    "max_items": 200,
    "max_string": 20000,
    "magic_comments": true,
    "timeout_ms": 30000,
    "xdebug": false
  }
}
```

`driver` is `auto` or an explicit driver id (PHP). `language` is a language id
(§12); a request without one is `php`. Unknown option keys are ignored.

## 3. Events (stdout, NDJSON; each has `"t"`)

| `t` | Fields | Meaning |
|---|---|---|
| `start` | `driver`, `php` (version, empty for other languages), `sapi`, `cwd`, `framework_version?`, `language?`, `runtime?` (e.g. `Python 3.14.0`) | first event |
| `stdout` | `line` (int, 1-based, source line that produced it or `null`), `text` | captured echo/print output |
| `result` | `line`, `value` (a *value node*, §3.1), `expr` (source text of the expression, optional) | value of the last expression and of each expression statement in "REPL mode" |
| `dump` | `line`, `value` | `dump()` / `dd()` / `ray()`-style calls |
| `query` | `sql`, `bindings[]`, `ms`, `connection`, `line?` | when `trace_queries` and the driver supports it |
| `mail` | `subject`, `from`, `to[]`, `html?`, `text?`, `line?` | mailables / notifications captured via the driver's mail fake (never sent) |
| `log` | `level`, `message`, `context?` | framework log lines emitted during the run |
| `warning` | `severity`, `message`, `file`, `line` | PHP notices/warnings/deprecations |
| `error` | `class`, `message`, `file`, `line`, `trace[]` (`{file,line,call}`) | uncaught throwable; run ends |
| `completions` | `items[]` | reply to a completion request (§3.2) |
| `end` | `ms`, `memory_peak`, `queries` (count), `ok` (bool) | last event |

### 3.1 Value nodes

Every value is a tagged node so the UI can pick a view (table, graph, scalar):

```json
{"k":"null"} {"k":"bool","v":true} {"k":"int","v":1} {"k":"float","v":1.5}
{"k":"string","v":"…","len":123,"truncated":false,"binary":false}
{"k":"array","len":3,"list":true,"items":[{"key":0,"value":<node>}],"truncated":false}
{"k":"object","class":"App\\Models\\User","id":"#12","props":[{"name":"email","vis":"public","value":<node>}],"truncated":false}
{"k":"model","class":"App\\Models\\User","table":"users","attributes":{…<node>…},"relations":{"posts":<node>},"dirty":["name"],"exists":true}
{"k":"collection","class":"Illuminate\\Support\\Collection","len":10,"items":[<node>…],"truncated":false}
{"k":"closure","file":"…","line":12} {"k":"resource","type":"stream"} {"k":"enum","class":"Status","case":"Active","value":"active"}
{"k":"datetime","class":"Carbon\\Carbon","iso":"2026-12-03T10:00:00+00:00","human":"2 hours ago"}
{"k":"html","v":"<p>…</p>"}   // a rendered view/mailable/Response body
{"k":"recursion","ref":"#12"} {"k":"depth","class":"…"}      // cut-offs
```

A `collection`/`array` of homogeneous records is shown as a **table** by the UI
(columns = union of keys), so drivers should emit it as `collection`/`array`
of `model`/`array` nodes, not pre-flattened.

### 3.2 Completions (optional second mode)

Request with `"mode":"complete"` instead of running code: `{"v":1,"mode":"complete","code":"…","cursor":42,"cwd":"…"}`.
The runner boots the app, uses reflection on the receiver type at the cursor
(static `Class::`, `$var->` where `$var` is resolved by evaluating the preceding
statements in a dry boot, `new Class(`, namespaces) and emits one
`completions` event: `items:[{"label":"where","kind":"method|property|class|function|const","detail":"…","insert":"where($1)"}]`, then `end`.

Python, JavaScript/TypeScript and Ruby answer the same request (with
`language`) differently from PHP: they never dry-run the preceding statements.
The text before the cursor (`cursor` counts UTF-16 units) is parsed, receivers
come from imports/`require`s, literals, constructors and assignments, and
members are read without calling getters or properties. Trusted projects also
get the framework boot and their own imports; untrusted ones only the
runtime's and installed libraries. Other languages answer with an empty list.

## 4. Transports (argv prefix; the runner script is piped to stdin)

| Transport | Command shape |
|---|---|
| `local` | `<php-bin> -d …` with `cwd` = app dir, PHP picked from the site's pinned version |
| `ssh` | `ssh -T [-i key] [-p port] [-J jump] user@host 'cd <dir> && <php> -d …'` (uses the system ssh + agent; no passwords stored; `BatchMode=yes`; host-key checking stays on) |
| `docker` | `docker\|podman exec -i [-w dir] <container> php -d …` |
| `sail` | `docker\|podman compose exec -T -w /var/www/html laravel.test php -d …` (service name configurable) |
| `kubectl` | `kubectl exec -i [-n ns] <pod> [-c c] -- php -d …` |
| `forge` | import sites from the Forge API (token in OS keychain) into `ssh` connections |
| `vapor` / `cloud` | documented as "run via `vapor tinker` / `laravel cloud` CLI if installed": spawn that CLI and pipe the runner |

The request env var is passed through each transport's own mechanism (ssh
`SendEnv` is unreliable, so remote transports instead prepend
`PADDOCK_TINKER_REQ=<base64> ` to the remote command string). Base64 only
contains `[A-Za-z0-9+/=]` so it is shell-safe; everything else interpolated into
a remote shell command **must** be single-quote escaped by one shared helper.

`docker` and `sail` connections take `engine = "docker"` (the default, also
OrbStack) or `engine = "podman"` (`paddock tinker conn add … --engine podman`);
nothing else is accepted. Both are found even when `PATH` is short.
`podman compose` needs a compose provider (`docker-compose` or `podman-compose`)
installed, and every engine needs its machine running (`paddock podman status`).
Inside an ordinary container this Mac is `host.containers.internal`.

Connection definitions live in `~/.paddock/tinker/connections.toml`
(`id`, `label`, `kind`, transport fields, `path`, `php`). Secrets (Forge token,
AI keys) live in the OS keychain (macOS `security`, elsewhere a 0600 file under
`~/.paddock/tinker/`), never in TOML, logs, `--json` output or error messages.

## 5. CLI surface (all with `--json`; run output as NDJSON on stdout when `--stream`)

```
paddock tinker                      # existing interactive REPL, unchanged
paddock tinker run [SITE] [--conn ID] [--file F | --code S | stdin] [--driver D] [--stream] [--json] [--no-queries] [--timeout MS]
paddock tinker complete [SITE] --code S --cursor N [--lang L]
paddock tinker drivers              # list drivers + detection status per site
paddock tinker conn list|add|remove|test|import-forge
paddock tinker history [SITE] [--limit N] | clear      # ~/.paddock/tinker/history.jsonl (capped, rotated)
paddock tinker snippet list|save|show|delete|import|export   # ~/.paddock/tinker/snippets/*.json (name, code, tags, site?, language?)
```

Tauri side: the UI streams `paddock tinker run --stream` through the existing
`paddock_stream` command and parses NDJSON events as they arrive; Cancel kills
the process group.

## 6. Magic comments (runner feature, on when `magic_comments`)

`//?` after a statement shows that expression's value inline; `// dump`,
`// time` (wall time of the statement), `// queries` (count + total ms),
`// memory`; `// !` skip the line. Lines carry their source line numbers in
events so the UI can render results beside the code.

Python and Ruby (`# ?`) and JavaScript/TypeScript (`//?`) support `?`/`dump`,
`time` and `!`. The host rewrites those lines (`tinker/magic.rs`) into `dump`
calls on the same line, so values and timings arrive as `dump` events. Only a
line that is plainly one whole statement is touched; others run as written.
`queries` and `memory` are PHP only.

## 7. Drivers

`laravel` (also Laravel Zero, Lumen): `bootstrap/app.php` → Kernel bootstrap,
`DB::listen`, `Mail::fake`/`Notification::fake`-style capture, `Log` tap, `app()` and
all facades and models auto-imported by short name (a class-alias loader that
resolves unqualified names against `App\Models\*`, `App\*`, facades).
`wordpress` (`wp-load.php`), `symfony` (`Kernel` + container), `statamic`,
`craft`, `magento2`, `drupal8`, `typo3`, `october`, `prestashop`, `moodle`, `kirby`,
`composer` (any project with `vendor/autoload.php`), `plain` (no project).
Custom drivers: a `paddock-tinker-driver.php` file in the project root returning
`['detect'=>fn($cwd)=>bool,'boot'=>fn($cwd)=>void]`. It is repository-controlled
code, so it is **never executed during detection, `auto`, `complete` or `drivers`**
(those only check that the file exists). It loads only when the user explicitly
selects the `custom` driver **and** the host has trusted the project: the host
stores the file's sha256 in `~/.paddock/tinker/trusted.json` (changing the file
revokes trust), set by `paddock tinker trust <site>`, and passes
`options.custom_driver_trusted: true` only on a hash match. No MCP path can
trust or select it.

## 8. AI assistant

BYO key. Providers: Anthropic, OpenAI, Mistral, Custom (any OpenAI-compatible
Chat Completions URL such as Ollama). Keys in the keychain. Context is opt-in per
message: current code, last run output, and `@file` references from the project.
Nothing leaves the machine unless the user sends a chat message or enables
inline completion. Streaming responses. Backend lives in the Rust CLI/Tauri side
(`paddock tinker ai …` and a Tauri command), not in webview JS, so keys never
enter the page.

## 9. MCP

Running PHP is arbitrary code execution, so it is **off by default** over MCP
and a connected model can never widen it:

* `tinker_run`, `tinker_complete`, `tinker_history` are only registered when the
  server is started with `paddock mcp --allow-tinker` (never added by
  `mcp install` without an explicit `--with-tinker` and a confirmation).
* `tinker_run` takes only `code` and `site`. It runs **local only**, always with
  `options.read_only=true`; the model cannot choose `allow_write` or a remote
  connection. Remote connections are usable only if the user allowlists an id
  at server start (`--tinker-conn <id>`). There is no MCP write mode.
* Read-only is best-effort (DB writes rolled back, obvious write calls
  refused). It is **not a sandbox**: the code can still read files and use the
  network, and the tool description says so.
* Code size and run time are capped, and each MCP-initiated run is recorded in
  history with `source: "mcp"`.

## 10. Engine additions (all backward compatible)

* **No trailing `-`**: php reads the runner from stdin when given no script
  argument (`php -` fails with "Could not open input file: -"). Stdin must be a pipe.
* **Request**: `mode` may be `run` (default), `complete`, or `detect` (emit one
  `drivers` event, boot nothing). Extra `nonce` (per-run secret) and options
  `read_only` (Laravel: wrap the default connection in a rolled-back transaction
  and block write statements), `max_nodes` (global node budget, default 20000),
  `custom_driver_trusted` (set only by the host, see below).
* **Nonce**: when set, the runner stamps every event with `"n":"<nonce>"`
  (always the last key). The CLI accepts only stamped lines as events, strips the
  stamp, and re-emits any other stdout line (user code writing to STDOUT) as a
  `stdout` event with `line:null`. `paddock tinker run --stream` therefore always
  emits clean NDJSON that starts with `start` and ends with exactly one `end`
  (synthesised `error`+`end` when php died, timed out, or was cancelled; error
  classes `RunnerError`, `Timeout`, `Cancelled`).
* **Events**: `drivers` (`selected`, `drivers[{id,label,detected,present?,trusted?}]`);
  `completions` gains `prefix`; `result` for a magic comment (`// time`,
  `// queries`, `// memory`) carries `magic` plus numeric fields (`ms`, `count`,
  `bytes`/`peak`/`delta`) and a human string value; string nodes may carry
  `encoding:"base64"` (binary) and `class`; int nodes outside the JS safe range
  carry `s` (decimal string); float nodes for NAN/INF have `v:null,repr`;
  object/model nodes carry `id`; model nodes carry `key`. Intermediate (non-last)
  expression statements that evaluate to `null` are not reported unless marked
  `//?`; the last expression always is. User-code frames/files are named `tinker`.
* **Custom driver trust** (`paddock-tinker-driver.php` is repository-controlled code):
  detection, `auto`, `complete` and `drivers` never execute it (`custom` is shown
  as `present`, never `detected`). It loads only for an explicit `driver:"custom"`
  when the host sets `options.custom_driver_trusted` because
  `~/.paddock/tinker/trusted.json` (canonical project path -> sha256) matches the
  file; editing the file revokes trust. Otherwise the runner emits a `warning`
  telling the user to run `paddock tinker trust <site>` and falls back to `auto`.
  Only the interactive/`--yes` `trust` CLI command writes the store; connections
  other than local never get `custom_driver_trusted`.
* **CLI**: `paddock tinker run [SITE] ... [--read-only] [--no-history]`,
  `complete [SITE] --code S [--cursor N] [--lang L]` (prints NDJSON), `drivers [SITE]`,
  `history [SITE|clear] [--limit N]`, `snippet list|save|show|delete|import|export`,
  `trust [SITE] [--yes]`, `untrust [SITE]`. With `--json` (no `--stream`) `run`
  prints `{ok, events[]}`. Exit status: 0 when the code ran fine, 1 when it
  errored (non-stream mode).
* **Rust**: `paddock_core::tinker::{run, execute, locate, php_args, transport_for}`;
  `Transport::remote_cwd()` (default `None`) lets a transport supply the app
  directory on the target.

## 11. Additions from the UI + AI + MCP workstream

* **`options.read_only`** (request option, bool, default false). When true the runner must
  run the user code inside a database transaction that is always rolled back (or the
  driver's equivalent), refuse obvious writes (`file_put_contents`, `unlink`, `Storage::put`,
  `Mail::send`, queue dispatch…) with an `error` event, and never send mail/notifications.
  CLI: `paddock tinker run … --read-only` sets it. The MCP `tinker_run` tool passes it
  (the MCP server never offers a way to turn it off).
* **`--source mcp|ui|cli`** on `tinker run`: stored as `source` in the history entry.
* **stdin code**: `paddock tinker run [SITE] [--conn ID] [--read-only] [--source S] [--timeout MS] --stream`
  reads the code from stdin when neither `--code` nor `--file` is given (the MCP tools and the
  UI rely on this so code never appears in argv). `paddock tinker complete [SITE] --cursor N --json`
  likewise reads the code from stdin when `--code` is omitted.
* **AI backend** (`crates/paddock/src/commands/tinker_ai.rs`):
  * `paddock tinker ai key set|clear <anthropic|openai|mistral|custom>`: key on stdin
    (macOS Keychain service `paddock-ai` via `security -i`, else `~/.paddock/tinker/ai-keys.json`, mode 0600);
    `paddock tinker ai key status` prints `{"anthropic":true,…}` (never a key).
  * `paddock tinker ai chat --provider P --model M [--base-url U] [--dry-run]`: stdin is
    `{"messages":[{"role","content"}],"context":{"code?","output?","files?":[{"path","content"}],"site?"},"max_tokens?"}`;
    stdout is NDJSON `{"t":"delta","text"}` … `{"t":"done"}` or `{"t":"error","message"}`.
    `--dry-run` prints `{"t":"request","provider","url","body"}` (no key) so the UI can show exactly what will be sent.
  * `paddock tinker ai files --root DIR [--query Q]` (JSON array of relative paths) and
    `paddock tinker ai file --root DIR --path REL` (`{path,size,truncated,content}`): project
    files under the site root only; `.env*`, keys, `vendor/`, `node_modules/`, symlinks and
    files over 64 KiB (truncated) are refused or skipped.
* The Tauri `paddock_stream` command gained an optional `stdin` string and a `paddock_cancel`
  command (kills the child by stream id) so the UI can send code on stdin and Cancel a run.

## 12. Languages

`language` is one of `php`, `python`, `javascript`, `typescript`, `ruby`, `go`,
`rust`, `java`, `csharp`, `elixir`, `swift`, `lua`, `perl`, `bash`, `sql`.
`paddock tinker run --lang auto` (the default) detects it from marker files only
(PHP wins ties; a connection means PHP). `paddock tinker languages [SITE] --json`
returns `{detected, trusted, languages:[{id,label,starter,available}]}`.

| Language | How it runs | Project context | Queries |
|---|---|---|---|
| python | runner on stdin; project `.venv`, else the site's Python | Django (`django.setup`, models imported), Flask app context, FastAPI import | Django, SQLAlchemy |
| javascript, typescript | runner on stdin; bun or deno when the project has their lock/config file, else node | `require`/`import` resolve from the project; top-level await | `pg`, `mysql2`, `better-sqlite3` |
| ruby | runner on stdin | Rails (`config/environment`, after `bundler/setup`), Sinatra, `lib/` | ActiveRecord |
| go | temp module plus a `go.work` that uses the project | import the project's packages (not `main`) | none |
| rust | temp crate with a path dependency; cached target dir under `~/.paddock/tinker/build` | the project's library target | Diesel 2.2+, sqlx |
| java | `javac` + `java` in a temp dir | `target/classes`, `build/classes`, `lib/*` (build it first) | none |
| csharp | `dotnet build` of a temp console project | the root project's built assemblies in `bin/` (build it first) | none |
| swift | `swiftc` in a temp dir | none | none |
| elixir | `mix compile` + `mix run` (build output in `~/.paddock/tinker/build`; rebar3 dependencies may still cache under `deps/`), or `elixir` | the Mix app | Ecto |
| lua, perl | runner on stdin | `lib/` (perl) | none |
| bash | `bash -s` | in the project directory once trusted | none |
| sql | `sqlite3`, `psql` or `mysql` against the database in `.env` | none | the statement |

* **Last expression** is the `result`. Compiled languages try wrapping the last
  statement and fall back to the code as written. `dump(x)` works in Python,
  JavaScript, Ruby, Go, Lua, Java, C#, Swift; `dump!(x)` in Rust; `dd(x)` in Perl.
* **Events** from runners carry the nonce. Output without a newline in front of
  an event is split off; lines from compilers, shells and database clients are
  never events. A run that streams more than 8 MB is killed.
* **Errors**: `file` is `tinker` and `line` the user's line when known; a build
  failure is `CompileError`.
* **Value nodes** (§3.1) are unchanged. Rust has no reflection: when the trusted
  project's `Cargo.lock` has `serde` and `serde_json`, `Serialize` values are
  expandable (type name on the outermost one); otherwise numbers and booleans
  are typed and everything else is its `{:#?}` text. SQL rows are a
  `collection` of `array`s.
* **Queries** are hooked below the ORM. Node: the three drivers above, which
  covers Knex, Drizzle, TypeORM and Sequelize on Postgres/MySQL. Diesel: its
  default instrumentation (bindings are in the SQL text). sqlx: its `log`
  records (no bindings). Ecto: telemetry (no source line). Not captured:
  Prisma (own engine), postgres.js (constructor option only), `sqlite3`
  (Sequelize on SQLite), `node:sqlite`/`bun:sqlite`, Go `database/sql` (no
  global hook; a driver must be wrapped before `sql.Open`), Java, C# and
  Swift. Hooks load only for a trusted project.
  The sqlx hook takes the process's `log` logger: it is skipped when the code
  names a logger setup (`env_logger`, `tracing_subscriber`, ...), but a project
  function that installs one will panic; use `--no-queries` for that.
* **Logs** are `log` events from Python `logging`, Ruby `Logger` (so
  `Rails.logger`), Node `console.warn`/`error` and winston. pino and Elixir
  `Logger` show up as plain output.
* **Build caches** (Rust, Elixir) live in `~/.paddock/tinker/build/<key>`.
  Entries unused for 30 days are removed, then the least recently used until
  the total is under 5 GiB; anything used in the last hour stays.
* **Connections** run PHP and the interpreted languages; see below.
* **Repeat runs** of the same Go, Rust, Java or Swift code skip the compiler: the
  last 32 builds are kept in `~/.paddock/tinker/build/cache`, keyed on the code,
  the runtime files, the toolchain and the build environment. Not kept: builds
  that import the project (Go module, Rust library, Java classpath), since the
  project can change, and Rust code using `include` or `env!`.
* **Completions** (§3.2, this machine only) for Python, JavaScript, TypeScript and Ruby:
  `paddock tinker complete [SITE] --lang L`. Magic comments: §6. Over MCP,
  `tinker_complete` stays PHP only.
* **Snippets** keep `language` (`snippet save --lang`); none means PHP.

### Over a connection

SSH, Docker, Sail and Kubernetes connections run Python, JavaScript, TypeScript,
Ruby, Lua, Perl, Bash and SQL with the same events. Go, Rust, Java, Swift,
Elixir and C# are refused (they would have to be written or built on the target), and
Vapor/Cloud connections run PHP only. `--lang auto` with `--conn` still means PHP.

* The interpreter or database client must already be on the target. Bun and Deno
  are not used there; Python prefers `./.venv/bin/python`.
* User code is never part of a shell string: the runner (or the Bash/SQL text)
  goes on stdin, and the other runners get it base64-encoded in
  `PADDOCK_TINKER_REQ`. Every other word on a remote command line is quoted.
* As with PHP, the app in the connection's directory boots without local trust;
  without a directory nothing boots. Auto-run stays off, and the UI's "Allow
  writes" switch turns off when the target changes.
* SQL reads the target's `.env` and `DB_*`/`DATABASE_URL` variables (a directory
  is required) and is read-only by default with the same guards. The password is
  sent on stdin, not on a command line. SQLite paths are checked as text only, so
  a symlink inside the app directory is followed.
* The target's `timeout`, when it has one, stops the process there; without it a
  cancelled or timed-out run may keep running on the target.

### Trust and safety

* An untrusted C# build inherits only a short list of environment variables,
  because MSBuild reads every variable as a property.
* Project code (framework boot, imports, build scripts, a project venv) runs
  only after `paddock tinker trust <site>`. Until then the run happens in an
  empty temp directory with a `warning` saying so. PHP is unchanged (§7).
* While project code may not run, nothing under the project is executed:
  relative `PATH` entries and entries or tools resolving into the project are
  dropped, and loader variables (`NODE_PATH`, `RUBYLIB`, `PYTHONPATH`,
  `BASH_ENV`, ...) are removed.
* SQL needs no trust because it never runs project code. It runs outside the
  project, ignores `.psqlrc`/`.sqliterc`, and is **read-only** unless
  `options.allow_write` (CLI `--write`; a per-visit switch in the UIs).
  SQLite uses `-readonly -safe`; Postgres and MySQL accept one read statement in
  a read-only session, and client commands (`\!`, `system`) are refused always.
* SQLite files must be inside the site. `INTO OUTFILE`/`DUMPFILE` are refused.
* `--read-only` with Python (Django) or Ruby (ActiveRecord) rolls a transaction
  back. It is a safety net, not a guard: a raw `COMMIT` escapes it. Other
  languages refuse the flag.
* MCP `tinker_run` accepts `language` of `php` or `sql` only.
