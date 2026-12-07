# New project from a template

```
paddock new <name> --stack <template> [--dir <folder>] [--dry-run] [--json]
```

The app's New site dialog runs the same command. `--dry-run` prints every step and command, plus anything missing and how to install it. Nothing is installed globally for you (`npx`, `npm create` and `uvx` only fetch into their caches).

Steps run with Paddock's managed runtimes first on `PATH` (`paddock runtime`).

| `--stack` | Created with | Needs |
|---|---|---|
| `laravel` (`--starter react|vue|livewire`) | `laravel new`, else `composer create-project laravel/laravel` or `laravel/<kit>-starter-kit` | PHP, Composer; npm for a kit |
| `symfony` | `composer create-project symfony/skeleton` | PHP, Composer |
| `wordpress` | `wp core download`, else Composer | PHP, MySQL or MariaDB |
| `bedrock` | `composer create-project roots/bedrock` | PHP, Composer, MySQL or MariaDB |
| `nextjs` | `npm create next-app@latest` | Node |
| `nuxt` | `npm create nuxt@latest` | Node |
| `sveltekit` | `npx sv@latest create` | Node |
| `astro` | `npm create astro@latest` | Node |
| `vite-react` | `npm create vite@latest` (react-ts) | Node |
| `nestjs` | `npx @nestjs/cli@latest new` | Node |
| `django` | `.venv`, then `django-admin startproject config .` (SQLite) | Python |
| `fastapi` | `uvx fastapi-new` | uv |
| `flask` | `.venv` and a starter `app.py` written by Paddock | Python |
| `rails` | `rails new` | Ruby with the rails gem |
| `phoenix` | `mix phx.new` (SQLite) | Elixir and the `phx_new` archive |
| `go` | a starter `main.go` written by Paddock, `go mod init` | Go |
| `axum` | `cargo new`, `cargo add`, a starter `main.rs` | Rust |
| `dotnet` | `dotnet new web` | .NET SDK |
| `static`, `php`, `node`, `laravel-go`, `laravel-rust` | as before | |

Sites that run their own process get a "start" step that waits until `name.test` answers, then HTTPS is turned on.

Next.js, Nuxt and Django need `name.test` allowed by their dev server; Paddock writes that into `next.config.ts`, `nuxt.config.ts` (one line added to each) and `config/settings.py`.

If creating the project fails, a folder Paddock made is removed. A later failure keeps your files; resume with `--from <step>`. A folder that already has files is never written to.
