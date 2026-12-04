# API client + OpenAPI (`/api`)

**Get data in:** link the demo (`demo-api`, in `~/Projects/Apps/paddock-demos/demo-api`) and run `scripts/seed-api.sh` (writes the `sample` collection under `~/.paddock/api/`; `SITE_HOST` overrides `demo-api.test`). Open the page from the Paddock app so the URL carries the token (`/api#<token>`); without the token everything is read-only.

**Client tab, expected with the seed and demo-api linked**
- Collection `sample` is selected with three requests (`list-users`, `get-user`, `create-user`) and environments `local` and `staging`. **Variables** shows `base` and `token`; `token` is a password field that says "set (hidden)".
- Open `list-users`, press **Send** (or Ctrl+Enter): `200`, a few ms, JSON `{"users": [...]}` pretty printed; **Headers** lists `content-type: application/json`. History (left) shows `GET https://demo-api.test/api/users?limit=5 200`; it contains no token value. **Copy curl** puts `Authorization: Bearer {{token}}` on the clipboard, not the real token.
- Open `create-user`, Send: `201` with the created user. Change the URL to `{{base}}/api/missing`: `404` (a 4xx is still a normal response). Delete the `{{token}}` header and Send `list-users` again: `401` from the demo.
- Switch the environment to `staging` and Send: "`staging.demo-api.test` is not one of your Paddock sites" (only registry sites are called).
- Save a request under a new name (type "Get user 2" in the name box: it is stored as `get-user-2`), reload the page: it is in the list. **Save as example** on a response stores it in the request file (`~/.paddock/api/sample/<name>.json`, newest 5 kept, `Set-Cookie` and `Authorization` response headers dropped).
- Files are plain JSON, mode 0600, in directories 0700; `git diff` them freely.

**OpenAPI tab**
- Pick `demo-api`, press **Find spec**: "6 operations from /openapi.json" (the demo serves it there). The list groups by tag (`users`, `health`); pick `POST /api/users`: required body example `{"name": "...", "email": "..."}`, parameters table, responses with examples, **Schema** disclosures.
- **Try it** switches to the Client tab with method, URL (`https://demo-api.test/api/users`, path params filled from examples), headers and body pre-filled and the request named after the operation id. Send works without edits except that the demo wants the bearer header: add `Authorization` / `Bearer demo-token`.
- **Create mock** (name `demo-api` is suggested): "Mock demo-api created with 6 routes"; `paddock mock list` shows it and `curl http://demo-api.mock.test/api/users` returns the spec's example. Press it again: "a mock named `demo-api` already exists"; tick **overwrite** to replace it.
- A site with no spec (for example `demo-static`): "no OpenAPI spec found" with the list of paths tried.

**Negative checks**
- Open `/api` without `#token`: Send, Save, Find spec and Create mock are disabled; collections and history still show.
- `curl -s -o /dev/null -w '%{http_code}' -X POST -d '{}' http://127.0.0.1:9912/api/send` is `403` (same for `/api/save`, `/api/discover`, `/api/mock`).
- With the token: a URL of `https://example.com/`, `http://127.0.0.1:9912/` or `https://demo-api.test:8443/` is refused with a message (nothing is sent); `{{missing}}` in a URL says which variable is undefined.
- A collection named `../x` is refused; nothing appears outside `~/.paddock/api`.
- A YAML spec says "not JSON (only JSON specs are supported)".
