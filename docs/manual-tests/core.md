# Core tools: manual checks (after `scripts/seed-demo.sh`)

**Hub `/`** - 17 cards in groups; `/` focuses search; Enter opens the first match; badges show counts.
**Hub `/`** - 18 cards in groups; `/` focuses search; Enter opens the first match; badges show counts.
**Queries** - one request row "13 queries, 12 dup"; waterfall bars; "Repeated: 12x select * from users where id = ?"; Duplicates tab groups by shape; `y` copies SQL with bindings inlined (the `it's 50% off\` binding must come out with `\\`).
**Dumps** - only dumps appear (no query/request rows); green "order", red "before save", blue "cart" under screen "checkout"; the `import` timer stop card shows 250 ms and +2 MB. Negative: Continue is disabled without a token.
**Webhooks** - two captures (`/h/stripe`, `/h/github`); JSON body pretty-printed; Compare picks another capture; replay needs the token.
**Mocks** - `stripe.mock` with GET /v1/charges/:id, request count >= 1, last request preview.
**Performance** - Routes tab lists GET /orders (812 ms), Queries tab shows the slow `orders` query.
**Exceptions / Logs** - need a Laravel site with `storage/logs/laravel.log` (demo-exceptions): groups appear, vendor frames collapsed, editor links only for files inside the site.
**Requests** - tick "+ Capture site" for `demo-queries`, `curl -sk https://demo-queries.test/` and the row appears; headers masked until "Reveal secrets" (token).
**Negative checks (all tools)** - `curl -H 'Sec-Fetch-Site: cross-site' http://127.0.0.1:9912/exceptions.json` is 403; POST without token to any acting endpoint is 403.
