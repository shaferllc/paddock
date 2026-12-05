# Dumps page

`http://127.0.0.1:9912/dumps-view` (Debug tools > Dumps in the app) shows what
sites post to the dumps receiver: colored cards, labels, collapsible
pretty-printed arrays and objects, search, grouping by site or request, copy as
JSON, `measure` timers, screens, and a real pause.

Ingest is unchanged: `POST http://127.0.0.1:9912/` with JSON and no `Origin`
header. Every field below is optional, so existing payloads still work.

| Field | Meaning |
|---|---|
| `value` (or `data`, `payload`, `dump`) | What to show. Anything JSON. |
| `label` | Bold title on the card. |
| `color` | `red`, `green`, `blue`, `orange`, `purple`, `gray`. Anything else is dropped. |
| `site`, `request` | Used for filtering and grouping. |
| `screen` | A name starts a labeled section; `"clear"` starts a new screen and hides what came before (tick "Earlier screens" to see it). |
| `pause: true` | Holds the request that posted the dump. See below. |
| `type: "measure"` | Timer. `name`, `action: "start"` or `"stop"`, optional `time_ms` and `memory` (bytes). |

## Pause

A dump with `"pause": true` keeps the poster's HTTP request open until you click
Continue on the page or 60 seconds pass, then answers `ok`. Continue needs the
access token, so open the page from the app (or with `paddock tinker --web`'s
URL); without it the button is disabled. At most 64 requests are held at once.

## Measure

Post `start`, then `stop` with the same `site`, `request` and `name`. The stop
card shows elapsed ms and the memory delta. If both posts carry `time_ms` the
client's clock is used, otherwise the daemon's receive times. Unmatched stops show
"no matching start"; at most 256 timers stay open.

## Client snippets

Ready-made, dependency-free kits for Go, Rust, PHP, Node, Python and Ruby live in
[`clients/`](../clients/README.md): dump, measure, query, request middleware,
exception hooks and log forwarding. The one-liners below are the protocol with
no kit at all (`DUMPS_HOST`/`DUMPS_PORT` are set by Paddock's php-fpm pools).

PHP:

```php
require 'clients/php/paddock.php';
paddock_dump($order, 'order', 'green');            // paddock_dump($state, 'before save', 'red', pause: true);
$stop = paddock_measure('checkout'); /* ... */ $stop();
```

Node:

```js
import { dump } from "./clients/node/paddock.mjs";
dump({ a: 1 }, { label: "state", color: "blue", pause: true });
```

Python:

```python
import paddock
paddock.dump({"a": 1}, label="state", color="blue")
with paddock.measure("q"): ...
```

Ruby:

```ruby
require_relative "clients/ruby/paddock"
Paddock.dump({ a: 1 }, label: "state", color: "blue")
```

Go (module `paddock.local/paddock`; copy `clients/go/paddock` or use a `replace` directive):

```go
paddock.Dump(order, paddock.Label("order"), paddock.Color("green"))
defer paddock.Measure("checkout")()
```

Rust (crate `paddock-client`, path dependency):

```rust
paddock_client::dump!(order, "order", "green");
let _t = paddock_client::measure("checkout"); // stop is sent on drop
```

Raw protocol, any language: `POST http://127.0.0.1:9912/` with
`{"type":"dump","value":...,"label":"..","color":"green"}` and no `Origin` header.
