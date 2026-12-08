# Projects, groups and links

Tags say what a site is *for*. Projects, groups and links say **who it belongs to** and **where it lives beyond this Mac**.

## The model

- **Project**: a client or product. A site is in at most one project.
- **Group**: a folder. A site is in at most one group. Groups are independent of projects: a group can sit *inside* a project (the app nests it under the project heading) or stand alone as a collection across projects ("internal", "archive").
- Neither has a record of its own. A project or group exists while a site uses it, so there is nothing to dangle. `delete` just unassigns its sites.
- Names are normalised like tags (lowercase, spaces become `-`, at most 40 characters): `Acme Corp` and `acme-corp` are one project.
- Stored in `~/.paddock/config.toml`, keyed by site name (so parked sites work too): `[projects]`, `[groups]`, `[site_links.<site>]`.
- Unlinking a site, or unparking its folder, drops its project, group and links with it (and its tags). Sites on an unmounted drive are left alone.

## CLI

```
paddock project [list]                    # projects with their sites, plus what's unassigned
paddock project add <name> <site>...      # alias: assign. Creates the project; moves a site that was elsewhere
paddock project remove <site>...          # alias: unassign
paddock project rename <from> <to>
paddock project delete <name>             # sites stay, unassigned
paddock project show <name>
paddock group ...                         # same verbs
```

All of them take `--json`.

```
paddock links [list] [site]               # everyone's, or one site's in full
paddock links set <site> <key> <value>    # empty value clears
paddock links add <site> <label> <url>    # custom labelled link (max 20)
paddock links unset <site> <key|label>
paddock links open <site> [key|label]     # default: production
paddock links check [site]                # GET health (or production) URLs; exit 1 if any fail
```

Keys: `production` (`prod`, `live`), `staging` (`stage`), `preview` (`dev`), `repo`, `ci`, `monitoring` (`dashboard`), `issues`, `hosting`, `health`, and the text fields `owner` (`client`) and `notes`.

## Validation

Every URL must be `http://` or `https://` with a host, at most 2048 characters, no spaces or control characters, and **no credentials** (`https://user:pw@host` and `https://good.com@evil.com` are refused). `javascript:`, `data:`, `file:` and friends never get in. Owner is capped at 120 characters, notes at 2000, labels at 40.

The check runs in the CLI, again in the daemon when the links are stored (the only way into the config), again when the daemon reads them back (a hand-edited config can't smuggle a bad link into the app), in the app before it shows an Open button, and in `paddock links open` before the OS opens anything.

`links check` does not follow redirects (a 3xx counts as answering), ignores proxy settings and gives up after 5 seconds. It only ever contacts URLs you stored.

## Export and import

`paddock export` writes each site's project, group and links into the setup file (`[projects]`, `[groups]`, `[links.<site>]`, keyed by site name like tags). `paddock import-setup <file>` is a dry run until `--apply`; for these fields it:

- never trusts the file: names are re-normalised (40 characters) and links re-validated with the same rules as above. An invalid project, group or link is skipped and reported as a note; the rest of the import carries on.
- only touches sites that exist here (linked by the import, or inside a parked folder). Entries for other sites are ignored silently, as tags are.
- never overwrites: a site that already has a project or group keeps it (a note says so), and links only fill gaps (existing keys, owner, notes and custom labels win). There is no `--merge`/`--replace` flag. Tags still replace as before.
- stays on setup format 1: old files import with none of this, and older Paddock versions ignore the new tables.

## In the app

- **Sites** screen: *By project* / *By group* / *All*, project filter chips, collapsible sections (remembered), `prod` and `staging` badges that open the live site, and an *Overview* button on each project (every site with its live and staging link and owner). Search matches project, group and owner.
- **Site drawer, Overview**: *Links and environments* with a Project and Group picker and an inline-editable field per link; Open appears for valid URLs only.
- Mock mode (`vite dev`) ships sample data: `acme`, `northwind` and an `internal` group.

## Known gaps

- Assignment is from the drawer or CLI; there is no drag and drop.
- Health checks are on demand; nothing polls them.

## Importing a Laravel Sail or docker compose project

```bash
sail stop                                  # a running database is refused
paddock import sail --path ~/Projects/shop              # preview
paddock import sail --path ~/Projects/shop --apply      # link and copy data
paddock import sail --path ~/Projects/shop --apply --write-env
```

The folder is linked as a site with Sail's PHP version, and each MySQL, MariaDB
or PostgreSQL database named in the compose file is copied into a running
Paddock service of the same engine (`--into <service>` picks one).

The compose file is treated as untrusted. `--apply` shows the images and data
sources and asks first (scripts pass the printed `--approve` token). Paddock
never runs the image the project names, only the official `postgres`, `mysql`
or `mariadb` image matching the data (so data needing extensions such as
pgvector or PostGIS cannot be dumped). Data folders must resolve inside the
project; external volumes, and volumes created from another folder, are
refused. A dump containing client commands or file/program access is refused,
and it is loaded by a new user (`pdk_<hash of the database name>`) that owns
only that database. `--write-env` points the app at that user with a generated
password, never at `postgres`/`root`; an existing user of that name is refused.
Triggers, views and functions in the data run with the rights of whoever uses
them, so opening an untrusted import as `postgres`/`root` (including Paddock's
own database browser) runs them with full rights.

The source is only read: its volume is mounted read-only and copied into a
temporary volume, a temporary server with no network dumps that copy, and both
are removed afterwards (they carry the label `dev.paddock.import=1` if an
interrupted run leaves them). An existing database of the same name is never
overwritten. `.env` changes only with `--write-env`, which keeps
`.env.sail-backup`. Redis, Mailpit and Meilisearch get `.env` entries but their
data is not copied. Other containers are listed and skipped.
