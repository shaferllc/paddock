# Sharing a site

`paddock share` gives a linked site a public URL through one of two providers
behind the same verbs (`on`, `off`, `restart`, `status`, `logs`, `qr`).

| Provider | Command | URL |
|---|---|---|
| Jetty (default) | `paddock share on app my-label` | `my-label.tunnels.usejetty.online`, permanent |
| Cloudflare quick | `paddock share on app --provider cloudflare` | random `*.trycloudflare.com`, **changes on every restart** |
| Cloudflare named | `paddock share token set cloudflare < token` then `paddock share on app --provider cloudflare --hostname demo.example.com` | your hostname |

`paddock share providers` shows what is installed. cloudflared is never
installed for you (`brew install cloudflared`). For a named tunnel, point the
hostname's service in Cloudflare at `http://127.0.0.1:<paddock http port>`.

## Extras

* `--auth <user>` puts HTTP basic auth in front of the site (`--password-stdin`
  to choose the password, otherwise a random one is shown once).
  `paddock share auth <site> [--off]` changes it live.
* `--expires 2h` (or `paddock share expires <site> 2h|off`) switches sharing
  off by itself. `share off` also clears auth and expiry.
* `paddock requests on <site>` captures tunnel traffic exactly like local
  traffic, with the same redaction.

## Security notes

* **Token**: stored in the macOS keychain (service `paddock-cloudflared`) or a
  0600 file at `~/.paddock/share/cloudflared.token`; read only by the daemon,
  passed to cloudflared as `TUNNEL_TOKEN`, never in argv, config, logs, errors
  or `--json`. Agent output is scrubbed of it before it is shown.
* **Basic auth** is enforced by the proxy before forwarding; the password is
  stored as salted PBKDF2-HMAC-SHA256 (100,000 iterations, `ring`), compared in
  constant time, answered with `401` + `WWW-Authenticate`, and the
  `Authorization` header is stripped before the request goes upstream (so an
  app's own `Authorization` is not delivered while a site is gated). The gate
  applies to every request for the site, local ones included, because tunnel
  and local traffic are indistinguishable after the Host rewrite.
  `X-Forwarded-For` / `CF-Connecting-IP` are never trusted for anything.
* **Orphans**: cloudflared agents from a crashed daemon are reaped by recorded
  process group only, never by a `ps` scan, so your own `cloudflared` service is
  untouched.
* Sites marked secure are not redirected to `https://<site>.test` while shared:
  the tunnel edge already terminates TLS.
