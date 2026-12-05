# Database sharing and testing

Four things on top of the existing database tooling (branch-aware databases, `paddock db`,
snapshots, the Database viewer):

| | Command | What it is |
|---|---|---|
| A | `paddock db test <site>` | throwaway test databases cloned from the site's database |
| B | `paddock db share <owner> --with <site>` | two sites, one database, nothing copied |
| C | `paddock db export` / `import` | one portable `.paddockdb` file for teammates |
| D | Database viewer, "Test and shared" tab | read-only list of A and B |

## How the existing pieces work (what we reuse)

- `paddock-core::snapshot::detect_db` reads a site's `.env` (`DB_CONNECTION`, `DB_DATABASE`, `DB_PORT`) into an
  engine, name and port. Every new verb resolves its site through it, so snapshots, branch databases and these
  commands agree on which database "the site's database" is.
- The daemon owns the engine clients (`psql`, `mysql`, `pg_dump`, `mysqldump`). The CLI never runs one: it sends
  `Request::Db` (`create`, `drop`, `list`, `backup`, `restore`, `restore-swap`) and `Request::DbQuery` (SQL, read-only
  unless `write`). We add no new IPC variant; the only daemon change is one verb, `backup-schema`
  (`pg_dump --schema-only` / `mysqldump --no-data`).
- Branch-aware databases (`branchdb.rs`) keep the base name holding the checked-out branch and park the rest as
  `<base>@<branch>`. A checkout swaps tables under the base name. That matters for sharing (see B).
- `snapshot::create` takes a database dump plus the `.env`. `import` calls it before replacing anything.
- `paddock wire` edits `.env` with a line-preserving editor and keeps `.env.paddock.bak`. `share` uses the same
  editor and backup (we added `EnvFile::remove`, so `unshare` can put back a key that was absent).

## A. Test databases

`paddock db test <site> [create|refresh|drop|list|env] [--token N | --workers N] [--data]`

- **Names.** `<base>_test`, or `<base>_test_<N>` for a parallel worker. `<base>` is the site's `DB_DATABASE`.
  `--token N` (or `$TEST_TOKEN`, which paratest and Pest set) picks worker N; `--workers N` handles `_test_1` ..
  `_test_N` in one go. Laravel's own `--parallel` uses the same `<db>_test_<token>` pattern.
- **Safety.** Every database the command can drop or overwrite passes `require_test_db`: the name must end in `_test`
  or `_test_<digits>` with a non-empty base. A token that is not digits is refused before any SQL. A site whose own
  database already looks like a test database is refused as a source. The real database is only ever read.
- **Cloning.** Schema only by default (fast, deterministic: tests build their own rows). `--data` copies data too.
  Postgres with data tries `CREATE DATABASE ... TEMPLATE <base>` (file-level copy, fast). Postgres refuses a template
  copy while anything else is connected to the source, and `DbQuery` write statements time out at 30 s, so on any
  failure we fall back to dump and restore. MySQL/MariaDB always dump and restore.
- **Refresh** drops and re-clones from the site's *current* database. That is the point of "template state": after
  you run a migration in dev, `refresh` picks it up. Pass `--data` again to keep data; the mode is not stored.
- **Snippets.** `create`, `refresh` and `env` print the settings for Laravel `.env.testing`, `phpunit.xml`, Go, Rust
  sqlx, Python and Node.

Decision: no per-engine "template database" is kept around. A hidden template would drift from the dev schema and
needs its own lifecycle; re-cloning is as fast on Postgres and simple everywhere.

## B. Sharing a database between sites

`paddock db share <owner> --with <site>` rewrites `<site>`'s `DB_CONNECTION/HOST/PORT/DATABASE/USERNAME/PASSWORD`
to the owner's values (backup in `.env.paddock.bak`). No data moves. `paddock db unshare <site>` restores the old
values byte for byte (keys that were absent are removed). Links live in `~/.paddock/db-shares.json` (0600, it
remembers the old `.env` values). `paddock db shares` and `paddock db list` show who shares what.

Refused: sharing with itself, a site that already shares, an owner that itself shares someone else's database
(chains make unshare ambiguous), a site that others share, and SQLite (a file, not a server) or a test database.

**Branch-aware owners.** If the owner has `paddock db attach` on, every `git checkout` swaps the owner's database
contents. The sharing site then sees another branch's data without anything having changed on its side. We warn at
share time and in `db list`, and do not block it: some people want exactly this. `paddock db detach <owner>` stops it.

## C. Bundles for people

`paddock db export <site> [--no-data] [--redact] [--file out.paddockdb]`

A `.paddockdb` is a gzip tarball with exactly two members:

- `manifest.json`: format version, engine and server version, database, site, created time, whether it has data,
  whether and which columns were redacted, per-table row counts, and the SHA-256 of the dump.
- `dump.sql`: plain SQL from `pg_dump` / `mysqldump`.

One dump instead of separate schema and data files: splitting is fragile (foreign-key order, Postgres triggers),
and the manifest says whether data is inside.

**Redaction** never touches the live database. `--redact` clones to a scratch database (`pdk_export_<time>`), runs
`UPDATE`s there, dumps it and drops it. Rules (`dbshare::redact_kind`): a column named like `password`, `passwd`,
`token`, `secret`, `api_key`, `apikey` becomes a hash; `email`, `*_email`, `email_address` becomes
`user_<hash>@example.test`. Only text columns are touched, values are cut to the declared length, NULL stays NULL.
Heuristic by name: it will not find a secret in a column called `notes`. Review before sending data to outsiders.

`paddock db import <bundle> --site <site> [--yes] [--trust]` replaces the site's database:

1. list the tarball and refuse anything but the two expected members, extract into a private temp dir, check both
   are regular files;
2. check format, SHA-256, and that the bundle's engine family matches the site's service;
3. scan the dump (below);
4. show what is replaced and ask for the database name to be typed (or `--yes`; without a terminal `--yes` is required);
5. take a labelled `pre-import` snapshot, then restore (Postgres: load aside and swap by rename; MySQL: drop,
   create, load).

**A bundle is code.** It is SQL that runs against your local server. The scanner refuses client meta-commands
(`\!`, `\copy`, `\i`, `system`, `source`) outside Postgres COPY data, and `COPY ... PROGRAM`, `INTO OUTFILE`,
`LOAD DATA`, `pg_read_file`, `lo_import` and friends. `--trust` skips it. It is a tripwire, not a sandbox: only
import bundles from people you trust.

**Exchanging bundles.** It is one file. Send it with AirDrop, a shared drive, Slack or email, or put it in a bucket
and share a presigned URL yourself. Paddock does not upload anything (out of scope). Unredacted bundles hold real data
and passwords; export prints a warning.

## D. Viewer panel and MCP

The Database viewer has a "Test and shared" tab. It reads `/database/links.json?port=<instance>`: the instance's
`_test` databases (with their base) and the site shares, with saved `.env` values left out. It has no buttons: acting
stays in the CLI, which is where the safety checks live. No MCP tool was added: the existing `db_tables` / `list_services`
tools already see the test databases by name, and the share list is a file nobody needs to query remotely.

## Known gaps

- Sites whose database comes from `DATABASE_URL` only (Go, Rust) are not detected; the `.env` needs `DB_*` keys.
- `refresh` does not remember `--data`; `db test` has no `--json`.
- Postgres template copies and redaction `UPDATE`s share the 30 s write timeout of `DbQuery`; huge databases fall back to dump/restore (redaction on a very large table can time out).
- Only the `public` schema is scanned for redaction and row counts on Postgres.
- Sharing rewrites `.env` only; a site with a cached Laravel config needs `php artisan config:clear`.
