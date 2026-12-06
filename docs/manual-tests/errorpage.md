# Error page

The proxy shows a Paddock error page instead of a blank screen when a site fails on a browser page load. It is a feature of the proxy, not a viewer page. Automated: `cargo test -p paddockd errorpage` (renderer, escaping, source confinement) and `cargo test -p paddockd --test e2e_errorpage` (fake backends, opt-outs).

## Get data in

1. Link a throwaway site: `paddock link ~/Projects/Apps/paddock-demos/demo-errorpage --name demo-errorpage` (a Laravel-style tree with `storage/logs/laravel.log` and one throwing file), or `paddock proxy demo-go 8099` pointing at any process that answers `500` with an empty body.
2. Make the site fail (a PHP fatal with `display_errors` off, `kill -9` the php-fpm master, or the Go handler panics).
3. Open `http://demo-errorpage.test/` in a browser.

## What you should see

- Big status code, what failed (php-fpm not answering, timeout, backend unreachable, or empty response) and the request line.
- "Latest exception for this site" (class, message, language badge) when one was captured in the last minute, the top in-app source with the failing line highlighted, and a stack list with vendor frames collapsed.
- Request table: headers listed, `Cookie`/`Authorization`/token headers and `?token=` values show `[REDACTED]`.
- Buttons: Open in editor (VS Code, with a PhpStorm link beside it), Copy for AI (paste somewhere to check), Open in Exceptions, Open in Timeline, Retry (reloads).
- Light and dark follow the system setting. Nothing loads from the network.

## Negative checks (what must be refused)

- A site whose app renders its own 500 page (Laravel/Symfony Whoops, any non-blank HTML body): your page is untouched.
- `curl -H 'Accept: application/json' http://demo-errorpage.test/` and `fetch()` calls: the original empty 500, not the page.
- Reached through a tunnel (`paddock share`) or from another machine on the LAN: no page (it would show local paths and source).
- `paddock errorpage off demo-errorpage`: blank again on the next load; `paddock errorpage on demo-errorpage` brings it back; `paddock errorpage status` lists opt-outs.
- `PADDOCK_ERRORPAGE=0` in the daemon's environment: off for every site.
- A stack frame pointing outside the site root, at a symlink out of it, or at `.env`: no source is shown.
- Exception text such as `<script>alert(1)</script>`: shown as text.
