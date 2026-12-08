# Automatic backups

Paddock backs data up before it destroys or overwrites it. If the backup fails, the command stops and nothing changes. Each command prints where the backup is and how to get it back.

| Command | Backup |
| --- | --- |
| `paddock service purge <name>` | The instance folder is moved to `~/.paddock/backups/purged/` |
| `paddock db drop <db>` | SQL dump in `~/.paddock/backups/auto/` |
| `paddock db restore <db>`, `paddock service load` | SQL dump of the database being loaded into |
| `paddock db drop-branch`, `paddock db prune` | SQL dump of each parked branch database |
| `paddock worktree remove --drop-db` | Same as `db drop` |
| `paddock wp import` | `wp db export` of the current database |
| `paddock service restore`, `db import`, `snapshot restore`, `repo reset` | A pre-restore backup or snapshot |

Not covered: statements you run yourself (`db shell`, `db browse --write`, Tinker), deleting a Redis key, deleting mail or snapshots, test databases made by `db test` (copies), and boxes (disposable by design).

## Getting a purged instance back

Run the line printed by `purge`. It moves the folder back and creates the instance again with the same engine, version and port; an existing data folder is reused, not initialised.

Backups use disk space until `paddock cleanup` removes them.

## Upgrading a database server

```
paddock service install postgres@17
paddock service upgrade shop-db 17
paddock service rollback shop-db     # if something is wrong
```

The new version is built next to the old one and filled by dump and restore. Every database, object count and table row count must match, or the upgrade stops and the old server is left as it was. After the switch the old data folder sits untouched in `~/.paddock/backups/upgrades/`.

Stop your apps from writing while it runs. Not carried over: `postgresql.conf` edits, and MySQL/MariaDB accounts other than root (Postgres roles are copied). Rollback returns to the old data, so keep in mind that writes made after the upgrade stay in `~/.paddock/backups/purged/`, not in the server. Other engines (Redis, MongoDB, search) are not supported.
