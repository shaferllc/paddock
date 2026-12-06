# Webhook inbox

Capture webhooks from Stripe, GitHub and friends on your machine, inspect them,
and replay them to a local site.

```
paddock webhooks url stripe     # http://127.0.0.1:9913/h/stripe  -> give this to the sender
paddock webhooks list           # newest first (--json for the raw list)
paddock webhooks open           # the inbox in your browser
paddock webhooks share stripe   # expose the capture port publicly (see below)
```

`ANY /h/<name>[/anything]` on port 9913 (`PADDOCK_HOOKS_PORT`) stores the method,
path, query, headers and body and answers `200 {"ok":true}`. Names are 1-64 of
`A-Za-z0-9_-`; anything else on that port is a 404.

## The inbox

`http://127.0.0.1:9912/webhooks` (open it with `paddock webhooks open`; the
access token rides in the URL fragment, like Web Tinker). Filter by hook, click a
request for headers and the pretty-printed body, and **Replay** it to one of your
local sites. Replay sends the stored method, headers and body to the daemon's own
proxy with `Host: <site>.<tld>`, to the path after `/h/<name>` (or a path you type).
It can only reach local sites; it needs the token and a same-origin request.
Secure sites may answer with their http-to-https redirect.

## Limits

200 captures in total, at most 64 distinct hook names, 1 MB per body (longer bodies
are cut and flagged), 32 MB overall; the oldest captures go first. Headers, path
and query are clamped, at most 64 connections are served at once, and slow
connections are dropped. Captures live in memory and vanish when the daemon restarts.

## Sharing

`paddock webhooks share [name] [--label L]` runs a tunnel agent in the foreground
(Ctrl-C stops it): a Cloudflare quick tunnel by default (needs `cloudflared`;
random URL), or Jetty with `--label` (a subdomain you reserved; uses `jetty` or
`cpx`). It tunnels port 9913 only; the command takes no port argument and refuses
to run if the capture port is ever configured to equal the dumps/viewer port.
Append `/h/<name>` to the URL it prints.

Unlike `paddock share on <site>`, this tunnel is not supervised by the daemon: it
is not restarted if it drops and does not survive a reboot.

**The capture URL has no authentication.** Anyone who has it can post to it, which
can fill the ring and push out real captures. Use an unguessable hook name
(`paddock webhooks url stripe-8f3k2x9q`) and never treat captured data as trusted.

## Replaying to a real site

Replay goes to a local site by default. To send a capture to a staging or production URL (preview, typed host confirmation, header stripping, rate cap), see "Webhook replay" in [environments.md](environments.md#webhook-replay): `paddock webhooks replay <id> --env staging --path /hooks/stripe --preview`, then `--confirm-host <host>`.
