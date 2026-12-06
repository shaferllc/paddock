# Paddock client kits

Send data from your own app to Paddock's debug tools. One small file per language
(Rust: one crate), no dependencies, MIT. Every call swallows its errors and waits
at most 1 second, so a stopped Paddock never breaks or slows your app. The one
exception is a dump with `pause`, which waits for Continue on purpose.

Where things go: dumps, timers, queries, requests and logs post to the dumps
receiver (`DUMPS_HOST`:`DUMPS_PORT`, default `127.0.0.1:9912`). Errors post a Sentry
envelope to the traces receiver (`PADDOCK_TRACES_PORT`, default `4318`,
`/api/1/envelope/`) and show in Errors. `PADDOCK_SITE` overrides the site name
(default: program or host name). Paddock's php-fpm pools set `DUMPS_*` for you.

Environments: every event carries `environment` (and an `X-Paddock-Env` header),
from `PADDOCK_ENV`, else `APP_ENV` (Node also `NODE_ENV`, Ruby `RAILS_ENV`/`RACK_ENV`,
Python `FLASK_ENV`), normalised to `local` (default), `staging`, `production` or a
custom lowercase name. `PADDOCK_RELEASE` adds a `release`. To send from a real
staging/production app, set `PADDOCK_INGEST_URL` (an https tunnel URL, e.g.
`https://x.example.com/ingest`) and `PADDOCK_INGEST_TOKEN`: dumps go to
`<url>/dumps` and errors to `<url>/api/1/envelope/` with `Authorization: Bearer`.
The token is never logged. The Rust kit has no TLS, so remote ingest needs an
`http://` URL there (a local forwarder).

Remote logs: with the two env vars above set, log lines (`log` helpers, `slog`, `tracing`,
`logging.Handler`, Monolog, Ruby `Logger`) are POSTed one per request to `<url>/logs` as
`{level, message, logger, site, environment, release, time}` (level: error, warning, info,
debug, critical; message cut to 4000 chars; `time` is epoch milliseconds). The kits do not
redact: the daemon masks Bearer, password and token-looking values. Limits: 128 KB per
request and 600 requests per minute per environment. Lines are not batched, so logging at
~10 lines/s hits 429 and the extra lines are dropped silently; log at warning and above in
production. Without the env vars, the same calls post a dump labelled `log:LEVEL` locally.

| | Go | Rust | PHP | Node | Python | Ruby |
|---|---|---|---|---|---|---|
| File | `go/paddock/paddock.go` | `rust/` (crate `paddock-client`) | `php/paddock.php` | `node/paddock.mjs` | `python/paddock.py` | `ruby/paddock.rb` |
| dump (label, color, pause) | `Dump` | `dump!` / `Dump` | `paddock_dump` | `dump` | `dump` | `dump` |
| measure | `Measure` returns stop | guard, stop on drop | `paddock_measure` returns stop | `measure` returns stop | context manager | block, or returns stop |
| query | `Query` | `query` | `paddock_query` | `query` | `query` | `query` |
| request timing | `net/http` `Middleware` | tower/axum `RequestLayer` (feature `axum`) | `paddock_track_request` | Express `expressMiddleware`, `fetchMiddleware` | WSGI + ASGI middleware | Rack `Paddock::Middleware` |
| automatic query capture | `WrapDriver` for `database/sql` | no | `PaddockPDO` | no | no | no |
| uncaught errors | `Recover` / `Capture` | `install_panic_hook` | `paddock_install_exception_handler` | `installExceptionHook` | `install_excepthook` | `install_exception_hook` |
| log forwarding | `Log`, `slog` handler | `log`, `tracing` layer (feature `tracing`) | `paddock_log`, `PaddockMonologHandler` | `log` | `log`, `logging.Handler` | `Paddock.log`, `Paddock::LogDevice` / `Paddock::Logger` |
| non-blocking | async worker (default) | `set_async(true)` | no | async | no | no |
| tests | `go vet`, `go test` | `cargo test` | `test.sh` | `test.sh` | `test.sh` | `test.sh` |

Run `bash clients/test.sh` for a per-language PASS/FAIL summary. It starts a local
capture server, points every kit at it, and checks the posted JSON.

## Quickstarts

### Go

Module `paddock.local/paddock` (copy `clients/go/paddock`, or add
`replace paddock.local/paddock => ../path/to/clients/go`).

```go
import "paddock.local/paddock/paddock"

paddock.Dump(order, paddock.Label("order"), paddock.Color("green")) // paddock.Pause() holds until Continue
defer paddock.Measure("checkout")()
paddock.Query("select * from users where id = ?", []any{1}, 12*time.Millisecond)

http.ListenAndServe(":8080", paddock.Middleware(mux))      // request events
defer paddock.Recover()                                    // panic -> Errors page, with stack (swallows; RecoverRepanic keeps crashing)
slog.SetDefault(slog.New(paddock.SlogHandler()))           // logs -> Dumps
sql.Register("pg+paddock", paddock.WrapDriver(pqDriver))   // every query -> Queries
paddock.Log("warning", "disk 91% full")                    // remote: POST /logs, local: a log:WARNING dump
defer paddock.Flush()                                      // before exit; posts are queued
```

### Rust

```toml
paddock-client = { path = "clients/rust", features = ["tracing", "axum"] }  # features optional
```

```rust
paddock_client::install_panic_hook();
paddock_client::set_async(true);                    // servers: post from a background thread
paddock_client::dump!(order, "order", "green");     // value is shown with {:#?}; Dump::json(&v) with feature `serde`
let _t = paddock_client::measure("checkout");       // stop is sent on drop
paddock_client::query("select 1", &["1"], std::time::Duration::from_millis(3));
tracing_subscriber::registry().with(paddock_client::TracingLayer).init();
let app = Router::new().layer(paddock_client::RequestLayer);
paddock_client::log("warning", "disk 91% full");  // remote: POST /logs
paddock_client::flush();                            // before exit
```

### PHP

```php
require_once 'clients/php/paddock.php';
paddock_dump($order, 'order', 'green');             // pause: true to hold
$stop = paddock_measure('checkout'); /* ... */ $stop();
paddock_query('select * from users where id = ?', [1], 12.5);
paddock_track_request();                            // request event at shutdown
paddock_install_exception_handler();
paddock_log('warning', 'disk 91% full', 'app');   // remote: POST /logs
$pdo = new PaddockPDO($dsn, $user, $pass);          // queries recorded automatically
// Laravel: DB::listen(fn ($q) => paddock_query($q->sql, $q->bindings, $q->time));
```

### Node (18+)

```js
import { dump, measure, query, expressMiddleware, fetchMiddleware, installExceptionHook, flush } from "./paddock.mjs";
dump({ a: 1 }, { label: "state", color: "blue" });
const stop = measure("checkout"); stop();
query("select 1", [], 3);
app.use(expressMiddleware());                       // Express / Connect
export default { fetch: fetchMiddleware(handler) }; // Bun / Deno / Workers style
log("warning", "disk 91% full", "app");          // import { log }; remote: POST /logs
installExceptionHook();                             // uncaught exceptions + unhandled rejections
await flush();                                      // before exit
```

### Python (3.9+)

```python
import paddock
paddock.dump({"a": 1}, label="state", color="blue")    # pause=True to hold
with paddock.measure("checkout"): ...
paddock.query("select 1", [], 3)
app = paddock.WSGIMiddleware(app)                      # or paddock.ASGIMiddleware(app)
paddock.install_excepthook()
logging.getLogger().addHandler(paddock.Handler())       # or paddock.log("warning", "msg", "name")
```

### Ruby (2.6+)

```ruby
require_relative "clients/ruby/paddock"
Paddock.dump({ a: 1 }, label: "state", color: "blue")  # pause: true to hold
Paddock.measure("checkout") { ... }                    # or stop = Paddock.measure("x"); stop.call
Paddock.query("select 1", [], 3)
use Paddock::Middleware                                # Rack, Rails, Sinatra
Paddock.install_exception_hook
Paddock.log("warning", "disk 91% full", "app")         # remote: POST /logs
Logger.new(Paddock::LogDevice.new)                    # or Paddock::Logger.new, which keeps the severity
```

Monolog (PHP):

```php
$logger->pushHandler(new PaddockMonologHandler(Monolog\Level::Warning)); // Monolog 3; Monolog 2: Monolog\Logger::WARNING
// Laravel config/logging.php: 'paddock' => ['driver' => 'monolog', 'handler' => PaddockMonologHandler::class, 'level' => 'warning']
```

## Notes

- Errors use the Sentry envelope format (no length field), oldest stack frame first.
- Node reports crashes through `uncaughtExceptionMonitor`, so Node still exits as it normally would.
- Python, Ruby and PHP post synchronously; with Paddock stopped the connect fails instantly.
- Event shapes: `dump {value,label,color,pause,screen}`, `measure {name,action,time_ms,memory}`,
  `query {sql,bindings,time_ms}`, `request {method,url,status,time_ms}`; all carry `site` and,
  where known, `request`. Full protocol: [docs/dumps-view.md](../docs/dumps-view.md).
