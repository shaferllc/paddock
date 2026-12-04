# Feature flags

Local feature flags and env toggles, per site and optionally per git branch. A flag becomes the environment variable `PADDOCK_FLAG_<NAME>` in that site's PHP requests. Nothing is written to the project: no `.env` edit, no file in the repo.

```sh
paddock flags on NEW_CHECKOUT                       # boolean, site = the current directory's
paddock flags off NEW_CHECKOUT shop --branch feat/x # only while feat/x is checked out
paddock flags set MAIL_MODE sandbox shop            # a string
paddock flags unset NEW_CHECKOUT shop --branch feat/x
paddock flags list [site] [--branch feat/x] [--json]
```

In PHP: `getenv('PADDOCK_FLAG_NEW_CHECKOUT')`, `$_SERVER[...]`, or `env('PADDOCK_FLAG_NEW_CHECKOUT')` in Laravel.

## Rules

- Names are upper-cased; `-` and spaces become `_`. Letters, digits and `_`, at most 64, no leading digit.
- `on`/`true` and `off`/`false` make a boolean, injected as the strings `true` / `false` (which Laravel's `env()` casts). Anything else is a string (at most 1024 bytes, no newline).
- A branch flag overrides the site-wide flag of the same name while that branch is checked out (read from `.git/HEAD`; a detached HEAD only sees site-wide flags).
- Changes are live on the site's next PHP request: the proxy passes the flags as FastCGI params, and re-reads the file when it changes. No restart. Sites served by their own runtime (Octane, dev servers, reverse proxies) do not get flags.
- At most 500 flags in total.

## Where it lives

`~/.paddock/flags.json` (mode 0600): `{ site: { "" | branch: { NAME: true | "text" } } }`. The CLI edits it directly, so it works with the daemon stopped.

## The page

`http://127.0.0.1:9912/flags` (Debug tools > Feature flags) lists every flag, toggles booleans and removes flags. Reading is open to the local browser; every write needs the access token, which the Paddock app passes in the URL fragment, like Web Tinker. Loopback only.
