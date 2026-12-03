# Paddock Tinker: design and wire protocol

Paddock Tinker is a PHP scratchpad (Tinkerwell-style) that runs code inside a
real application's context and shows structured results. This document is the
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
   runner on **stdin** (`php -d display_errors=0 -d error_reporting=-1 -`).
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

`driver` is `auto` or an explicit driver id. Unknown option keys are ignored.

## 3. Events (stdout, NDJSON; each has `"t"`)

| `t` | Fields | Meaning |
|---|---|---|
| `start` | `driver`, `php` (version), `sapi`, `cwd`, `framework_version?` | first event |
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

## 4. Transports (argv prefix; the runner script is piped to stdin)

| Transport | Command shape |
|---|---|
| `local` | `<php-bin> -d … -` with `cwd` = app dir, PHP picked from the site's pinned version |
| `ssh` | `ssh -T [-i key] [-p port] [-J jump] user@host 'cd <dir> && <php> -d … -'` (uses the system ssh + agent; no passwords stored; `BatchMode=yes`; host-key checking stays on) |
| `docker` | `docker exec -i [-w dir] <container> php -d … -` |
| `sail` | `docker compose exec -T -w /var/www/html laravel.test php -d … -` (service name configurable) |
| `kubectl` | `kubectl exec -i [-n ns] <pod> [-c c] -- php -d … -` |
| `forge` | import sites from the Forge API (token in OS keychain) into `ssh` connections |
| `vapor` / `cloud` | documented as "run via `vapor tinker` / `laravel cloud` CLI if installed": spawn that CLI and pipe the runner |

The request env var is passed through each transport's own mechanism (ssh
`SendEnv` is unreliable, so remote transports instead prepend
`PADDOCK_TINKER_REQ=<base64> ` to the remote command string). Base64 only
contains `[A-Za-z0-9+/=]` so it is shell-safe; everything else interpolated into
a remote shell command **must** be single-quote escaped by one shared helper.

Connection definitions live in `~/.paddock/tinker/connections.toml`
(`id`, `label`, `kind`, transport fields, `path`, `php`). Secrets (Forge token,
AI keys) live in the OS keychain (macOS `security`, elsewhere a 0600 file under
`~/.paddock/tinker/`), never in TOML, logs, `--json` output or error messages.

## 5. CLI surface (all with `--json`; run output as NDJSON on stdout when `--stream`)

```
paddock tinker                      # existing interactive REPL, unchanged
paddock tinker run [SITE] [--conn ID] [--file F | --code S | stdin] [--driver D] [--stream] [--json] [--no-queries] [--timeout MS]
paddock tinker complete [SITE] --code S --cursor N
paddock tinker drivers              # list drivers + detection status per site
paddock tinker conn list|add|remove|test|import-forge
paddock tinker history [SITE] [--limit N] | clear      # ~/.paddock/tinker/history.jsonl (capped, rotated)
paddock tinker snippet list|save|show|delete|import|export   # ~/.paddock/tinker/snippets/*.json (name, code, tags, site?)
```

Tauri side: the UI streams `paddock tinker run --stream` through the existing
`paddock_stream` command and parses NDJSON events as they arrive; Cancel kills
the process group.

## 6. Magic comments (runner feature, on when `magic_comments`)

`//?` after a statement shows that expression's value inline; `// dump`,
`// time` (wall time of the statement), `// queries` (count + total ms),
`// memory`; `// !` skip the line. Lines carry their source line numbers in
events so the UI can render results beside the code.

## 7. Drivers

`laravel` (also Laravel Zero, Lumen): `bootstrap/app.php` → Kernel bootstrap,
`DB::listen`, `Mail::fake`/`Notification::fake`-style capture, `Log` tap, `app()` and
all facades and models auto-imported by short name (a class-alias loader that
resolves unqualified names against `App\Models\*`, `App\*`, facades).
`wordpress` (`wp-load.php`), `symfony` (`Kernel` + container), `statamic`,
`craft`, `magento2`, `drupal8`, `typo3`, `october`, `prestashop`, `moodle`, `kirby`,
`composer` (any project with `vendor/autoload.php`), `plain` (no project).
Custom drivers: a `paddock-tinker-driver.php` file in the project root returning
`['detect'=>fn($cwd)=>bool,'boot'=>fn($cwd)=>void]`.

## 8. AI assistant

BYO key. Providers: Anthropic, OpenAI, Mistral, Custom (any OpenAI-compatible
Chat Completions URL such as Ollama). Keys in the keychain. Context is opt-in per
message: current code, last run output, and `@file` references from the project.
Nothing leaves the machine unless the user sends a chat message or enables
inline completion. Streaming responses. Backend lives in the Rust CLI/Tauri side
(`paddock tinker ai …` and a Tauri command), not in webview JS, so keys never
enter the page.

## 9. MCP

Tinker executes PHP, so it is **off over MCP by default**. `paddock mcp --allow-tinker`
is the only way to register `tinker_run`, `tinker_complete` and `tinker_history`; without the
flag they are absent from `tools/list` and uncallable. `paddock mcp install` never adds the
flag unless the user passes `--with-tinker` and types `yes` at an interactive prompt.

With the flag:

* `tinker_run` takes only `code` (max 20 KB), `site` and `timeout_ms` (default and max 10 s).
  It always runs local and read-only (`--read-only`, i.e. `options.read_only=true`) and
  passes `--source mcp` so the engine records the run in history with `"source":"mcp"`.
  The model cannot choose write access: `allow_write`, `read_only` and any other unknown
  property are rejected. There is no write mode over MCP in this version.
* Remote connections are reachable only if the user allowlists ids at server start
  (`--tinker-conn <id>`, repeatable). Only then does the schema gain a `conn` enum, and
  any other value is rejected.
* Read-only mode is best-effort (DB writes rolled back, obvious write calls refused) and
  **not a sandbox**: code can still read files and use the network. The tool description says so.

## 10. Additions from the UI + AI + MCP workstream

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
