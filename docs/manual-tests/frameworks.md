# Framework site types

Reference: `docs/site-types.md` (the table of built-in types). Automated: `cargo test -p paddock-core adapter` (a fixture project per framework, precedence, wildcard markers) and `cargo test -p paddockd --test e2e_frameworks` (real Node and Go servers; Rails when opted in).

**Get data in:** pick a framework below, make a throwaway app under `~/Projects/Apps/paddock-demos/demo-<name>`, link it by absolute path, then:

```sh
paddock link /Users/<you>/Projects/Apps/paddock-demos/demo-rails --name demo-rails
paddock adapters                       # the type is listed
paddock adapter set demo-rails rails   # linking only suggests; this enables it
open http://demo-rails.test            # first visit shows "starting", then the app
```

## Rails (the one proven end to end)

1. `paddock runtime install ruby 3.3` (builds from source, sha256-verified; or Homebrew's `ruby`), `gem install rails`.
2. `paddock new demo-rails --stack rails --dir ~/Projects/Apps/paddock-demos` (thin wrapper of `rails new`; SQLite unless a Postgres/MySQL service is running). Or `rails new demo-rails --minimal` by hand.
3. Copy `clients/ruby/paddock.rb` to `lib/paddock.rb` and `clients/ruby/rails_initializer.rb` to `config/initializers/paddock.rb`. Add a controller that reads a model and a `/boom` route that raises.

**Expected:**
- `http://demo-rails.test` renders (no "Blocked host" page). `paddock adapter set` printed "now a rails site".
- Debug tools > Queries lists the ActiveRecord SELECT/INSERT with timing; Requests/Performance list `GET /`; visiting `/boom` shows a `RuntimeError` in Exceptions under site `demo-rails`, with in-app frames first.
- `.ruby-version` in the project picks the Ruby from `paddock runtime list`, not the system Ruby: put `puts RUBY_VERSION` in the initializer and check the Live logs.
- Gemfile with `pg`/`mysql2` and a running service: `DATABASE_URL` is handed to Rails (print `ENV["DATABASE_URL"]` in the initializer); a SQLite Gemfile is left alone; a `DATABASE_URL` you export yourself wins.
- Kill `ruby`/`puma` by hand: the next visit restarts it. Leave the site idle for an hour (or set `idle_timeout`): it stops.

**Negative:**
- With no Ruby that satisfies the project, the site's log (Live logs) shows Bundler's error and the "starting" page keeps retrying with backoff; fix it with `paddock runtime install ruby 3.3`.
- `rails_initializer.rb` is development-only: `RAILS_ENV=production` posts nothing.

## Per framework: what to click

For each, link the app, `paddock adapter set <site> <type>`, open `http://<site>.test`, then check **start**, **live reload** (edit a source file, the page updates without a manual refresh, which proves the websocket upgrade works through the proxy), **host check** and **debug tools**.

| Type | Create it with | Host check: what failing looks like | Debug tools |
| --- | --- | --- | --- |
| `nextjs` | `npm create next-app` | console warns about `allowedDevOrigins`; add `["*.test"]` | `paddock.mjs` `query`, `installExceptionHook` |
| `nuxt` | `npm create nuxt` | "Blocked request. This host is not allowed" (Vite); should not appear | same |
| `sveltekit` | `npx sv create` | same Vite message | same |
| `remix` | `npm create react-router@latest` | same Vite message | same |
| `astro` | `npm create astro@latest` | same Vite message | same |
| `vite` | `npm create vite@latest` | same Vite message; HMR socket connects | same |
| `node-server` / `nestjs` | Express/Fastify/Hono or `nest new` (listen on `process.env.PORT`) | n/a | `expressMiddleware` |
| `fresh` / `deno` | `deno run -A -r jsr:@fresh/create` | Fresh 1.x ignores `PORT` (known gap) | post JSON to `$DUMPS_PORT` |
| `bun` | `bun init` (`Bun.serve`) | n/a | `paddock.mjs` |
| `fastapi` | `pip install fastapi uvicorn` in a `.venv` | n/a; the venv Python is used | ASGI middleware |
| `flask` | `pip install flask` in a `.venv`, `app.py` | n/a | WSGI middleware |
| `django` | `django-admin startproject` | `Invalid HTTP_HOST header`: read `DJANGO_ALLOWED_HOSTS` in settings or add `".test"` | WSGI middleware |
| `gin`/`echo`/`fiber`/`chi` | `go mod init`, `go get <framework>` (listen on `os.Getenv("ADDR")`) | n/a | `paddock.Middleware`, `Recover` |
| `axum`/`actix`/`rocket` | `cargo new`, `cargo add <crate>` (bind `BIND_ADDR`) | n/a | `RequestLayer`, panic hook |
| `phoenix` | `mix phx.new` and the one-line `config/dev.exs` port change | n/a (`check_origin: false` in dev) | raw JSON POST |
| `spring-boot` | start.spring.io, Maven or Gradle | n/a | raw JSON POST |
| `aspnet` | `dotnet new web` | n/a | raw JSON POST |
| `sinatra` | `Gemfile` with `sinatra` and `app.rb` | Sinatra < 4.1 has no host check | `Paddock::Middleware` |

**Negative:**
- A folder with only `package.json` `{}`, a `requirements.txt` without a framework, or a `pom.xml` without Spring is not suggested any type.
- A project with `composer.json` is never suggested an adapter (PHP is served by php-fpm).
- A user adapter of the same name in `~/.paddock/config.toml` replaces the built-in one.

## What was and was not run

Run for real in this repo's tests: Rails 8.1 on Ruby 4.0.5 (opt-in e2e, `PADDOCK_E2E_RAILS_DIR`, see `crates/paddockd/tests/e2e_frameworks.rs`), a Node server pinned by `.nvmrc` to a managed runtime, and a Go server. Every other row is detection plus rendered command/env under unit test only; the commands follow each framework's own documentation but were not booted here (no Elixir, Java or .NET on the build machine).
