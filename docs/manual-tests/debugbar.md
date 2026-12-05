# Debug bar and Sentry alerts

**Get data in:** link a throwaway demo, never a real site: `paddock link ~/Projects/Apps/paddock-demos/demo-static --name demo-static` (any PHP demo such as `demo-api` also works; for a non-PHP backend run `python3 -m http.server 8123` in a scratch dir and `paddock proxy demo-py 8123`). Turn the bar on with `paddock debugbar on demo-static`. For queries and N+1 counts run `scripts/seed-demo.sh` first (queries are matched to a page by site and time, or by the backend's `X-Request-Id`).

**Debug bar, expected**
- Before `on`: `https://demo-static.test/` has no bar. After `on` (no restart, next page load): a small dark pill sits bottom right showing `NN ms`, the status, `N q / X ms`, `N dup`, `N exc`, memory when the app reports it, and links Timeline, Queries, Exceptions. A `-` appears where a number is unknown (no query events from that backend).
- **Timeline** opens `http://127.0.0.1:9912/timeline?q=/` with the page path prefilled; **Queries** and **Exceptions** open those pages. The x hides the bar for this page view only.
- The bar is inside a shadow root: the page's CSS does not change it and it does not change the page's layout (devtools: a `#paddock-debugbar` element at the end of `<html>`).
- View source: the only addition is one `<script data-paddock-debugbar>` just before the last `</body>`. `Content-Length` matches the new body (`curl -si -H 'Accept: text/html' https://demo-static.test/ | head`), and `ETag` is gone.
- `paddock debugbar status` lists the sites; `paddock debugbar off demo-static` removes it on the next load.

**Negative checks (nothing may be injected)**
- `curl -s https://demo-static.test/` and `curl -s -H 'Accept: application/json' ...` (not a browser navigation): no script. `fetch('/')` from the console: no script in the response text.
- A JSON, image or CSS URL; a 301/302; a page with `Content-Encoding: gzip`; a response with a `Content-Security-Policy` header; an SSE stream; a chunked page; a page over 1 MiB: all arrive byte-for-byte unchanged.
- A site shared with `paddock share` never gets the bar, nor a request that carries `CF-Connecting-IP` or `X-Forwarded-For`.
- Kill-switch: `paddock debugbar off --all` clears every site; or start the daemon with `PADDOCK_DEBUGBAR=0` and `on` has no effect.
- `paddock debugbar on '../x'` is refused.

**Sentry errors in Exceptions**
- Point any Sentry SDK at the ingest port with the site as the DSN key: `SENTRY_DSN=http://demo-static@127.0.0.1:4318/1` (or post an envelope with curl: `curl -s -X POST http://127.0.0.1:4318/api/1/envelope/ --data-binary @envelope.txt`). A key that is not a site-style name files under `sentry`.
- Within a second, `/exceptions` shows a group with a `sentry` badge, the language (Python, Go, Rust, Node, PHP, Ruby, or none), the level (`fatal` shows as CRITICAL), the newest in-app frame first, and "Source: Sentry" in the detail. Frames never offer an editor link (the site root is unknown).
- The Paddock app raises one "New exception" notification. Sending the same error again (digits in the message may differ) bumps the count and does not notify again for five minutes; after that, "Exception again". Warnings are listed but never notify; `info` events are not listed.
- Marking a group ignored in the page stops its alerts. Transactions still appear in `/traces`, not in Exceptions.
- Negative: a garbage body returns 400; a body over 1 MB returns 413; nothing is stored for either.
