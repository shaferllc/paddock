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

PHP (any site; `DUMPS_HOST`/`DUMPS_PORT` are set by Paddock's php-fpm pools):

```php
function paddock_dump($value, ?string $label = null, ?string $color = null, bool $pause = false, array $extra = []): void {
    $body = json_encode(['type' => 'dump', 'site' => $_SERVER['HTTP_HOST'] ?? php_sapi_name(), 'request' => $_SERVER['REQUEST_URI'] ?? null,
        'value' => $value, 'label' => $label, 'color' => $color, 'pause' => $pause] + $extra, JSON_PARTIAL_OUTPUT_ON_ERROR);
    $ctx = stream_context_create(['http' => ['method' => 'POST', 'header' => "Content-Type: application/json\r\n", 'content' => $body,
        'timeout' => $pause ? 65 : 1, 'ignore_errors' => true]]);
    @file_get_contents('http://' . (getenv('DUMPS_HOST') ?: '127.0.0.1') . ':' . (getenv('DUMPS_PORT') ?: '9912') . '/', false, $ctx);
}
// paddock_dump($order, 'order', 'green'); paddock_dump($state, 'before save', 'red', pause: true);
// paddock_dump(null, extra: ['type'=>'measure','name'=>'q','action'=>'start','time_ms'=>microtime(true)*1000,'memory'=>memory_get_usage()]);
```

Node:

```js
const dump = (value, o = {}) => fetch("http://127.0.0.1:9912/", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ type: "dump", value, ...o }) }).catch(() => {});
// await dump({ a: 1 }, { label: "state", color: "blue", pause: true });
```

Python:

```python
import json, urllib.request
def dump(value, **o):
    req = urllib.request.Request("http://127.0.0.1:9912/", json.dumps({"type": "dump", "value": value, **o}, default=str).encode(), {"content-type": "application/json"})
    try: urllib.request.urlopen(req, timeout=65 if o.get("pause") else 1)
    except Exception: pass
```

Ruby:

```ruby
require "net/http"; require "json"
def dump(value, **o) = (Net::HTTP.post(URI("http://127.0.0.1:9912/"), { type: "dump", value: value }.merge(o).to_json, "content-type" => "application/json") rescue nil)
```

Go:

```go
func dump(value any, o map[string]any) {
	m := map[string]any{"type": "dump", "value": value}
	for k, v := range o { m[k] = v }
	b, _ := json.Marshal(m)
	http.Post("http://127.0.0.1:9912/", "application/json", bytes.NewReader(b)) // blocks while paused
}
```
