# Outbound proxy

`paddock outbound` shows the HTTP(S) calls your local apps make to third parties (Stripe, Mailgun, ...), at `http://127.0.0.1:9912/outbound`.

```
paddock outbound url          # http://127.0.0.1:9914 (or PADDOCK_OUTBOUND_PORT; a free port if taken)
paddock outbound on <site>    # route that site through it (in memory; a daemon restart turns it off)
paddock outbound off <site>
paddock outbound status | open
```

## How a site is routed

For a site that is on, the daemon adds FastCGI params to its PHP requests: `PADDOCK_OUTBOUND_PROXY`, `HTTP_PROXY`, `HTTPS_PROXY` (and lowercase), and `NO_PROXY=127.0.0.1,localhost,::1`. The proxy URL is `http://<site>@127.0.0.1:<port>`; the user name only labels the calls. Be aware that PHP does not hand FastCGI params to libcurl's own environment lookup, and Guzzle ignores `HTTP_PROXY` outside the CLI (httpoxy). The reliable way is to pass the proxy explicitly:

```php
$proxy = $_SERVER['PADDOCK_OUTBOUND_PROXY'] ?? null;      // null when the site isn't routed
curl_setopt($ch, CURLOPT_PROXY, $proxy);                  // curl
Http::withOptions(['proxy' => $proxy])->get(...);          // Laravel / Guzzle
```

Node, Python and anything you start yourself: `HTTPS_PROXY=$(paddock outbound url) node app.js` (Node needs a proxy-aware client, e.g. undici `ProxyAgent`). Supervised node/python processes are not injected automatically.

## What is recorded

* Plain `http://`: method, URL, masked headers, status, timing, sizes. Bodies only while "Capture text bodies" is on (text, under 32 KB, not compressed; secrets in JSON/form bodies are masked on display).
* `https://` (CONNECT): host, port, bytes each way, duration. The traffic stays encrypted.
* Per-host "Inspect": the proxy terminates TLS with a leaf certificate for that host from the local CA, then makes its own verified TLS connection upstream (system web roots) and records the decrypted calls. Off by default, token required, DNS names only, at most 32 hosts, never for hosts you did not toggle. The app must trust `~/.paddock/certs/ca.pem` (`NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE` / `REQUESTS_CA_BUNDLE`, php.ini `curl.cainfo`, `curl --cacert`). If it does not, the call shows as a failed tunnel.

## Not an open relay

Binds 127.0.0.1 only. Refuses loopback, private, link-local, CGNAT and other reserved targets (after DNS resolution, and it connects to the address it checked). `.test` sites go to the daemon's own proxy. Caps: 128 connections, 8 MiB per body, 256 MiB per tunnel direction, 120 s idle, 15 min per connection, 300 calls kept. `PADDOCK_OUTBOUND_RESOLVE=api.stripe.com=127.0.0.1:9955` maps a name to an explicit local stub (for tests).

Mock this: with the token, a captured response becomes a `paddock mock` route (the stored body is the raw response, so it can contain whatever the API returned).
