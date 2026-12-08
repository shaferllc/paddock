# Fixing, reporting, cleaning up

## `paddock doctor --fix`

Runs only `paddock reload` and `paddock service start <name>` when a check asks for them. Anything that installs, removes, needs sudo or edits your project is listed for you to run.

## `paddock bug-report [--file out.txt]`

Writes a text file with the version, health check, PHP default, service engines and versions, and the end of the daemon log. It never includes `.env` files, config files or database logs. Values found in Paddock's credential stores and state (the list is `SECRET_STORES` and `MIXED_STORES` in `paddock-core/src/scrub.rs`), in each site's `.env*` files and git remotes, plus site names, your home path, URL logins, paths and query strings, known key formats, long random strings and emails are masked, and a line that mentions a password or token is removed. If a credential file cannot be read, no report is written; if another state file is too large to check, the logs are left out. Read the file before sharing it: redaction cannot recognise every secret.

## `paddock cleanup [--apply] [--older-than 30]`

Lists what it would free; `--apply` does it. Covers automatic backups (`backups/auto`, `backups/purged`, `backups/upgrades`) and bug reports older than the limit, and empties logs over 20 MB. Removing an old upgrade backup means that upgrade can no longer be rolled back. Live data, snapshots, `service backup` backups and dumps you made are never touched.
