//! `service upgrade` / `service rollback`: move a SQL instance to a newer version
//! by dump and restore. The new server is built beside the old one and checked
//! (every database, table and row count) before anything is switched; the old
//! data folder is then set aside untouched, which is what rollback puts back.

use super::*;

const PREVIOUS: &str = "previous.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct Previous {
    version: String,
    data: PathBuf,
}

/// `17.2` > `16`; anything unreadable is not newer.
fn newer(new: &str, old: &str) -> bool {
    let parts = |v: &str| -> Vec<u32> { v.split('.').map_while(|p| p.parse().ok()).collect() };
    let (new, old) = (parts(new), parts(old));
    !new.is_empty() && !old.is_empty() && new > old
}

/// One server as seen through a given set of client tools.
struct Server<'a> {
    engine: Engine,
    port: u16,
    bin: &'a Path,
}

impl Server<'_> {
    fn pg(&self) -> bool {
        matches!(self.engine.sql, Some(Sql::Postgres))
    }

    fn command(&self, tool: &str) -> Result<std::process::Command> {
        let mut c = std::process::Command::new(client_in(self.engine, Some(self.bin), tool)?);
        c.env("LC_ALL", server_locale())
            .args(["-h", "127.0.0.1"])
            .arg(if self.pg() { "-p" } else { "-P" })
            .arg(self.port.to_string())
            .args(if self.pg() {
                ["-U", "postgres"]
            } else {
                ["-u", "root"]
            });
        Ok(c)
    }

    fn query(&self, db: Option<&str>, sql: &str) -> Result<String> {
        let mut c = self.command(if self.pg() { "psql" } else { "mysql" })?;
        if self.pg() {
            c.args(["-X", "-At", "-v", "ON_ERROR_STOP=1"])
                .arg(format!("--dbname={}", db.unwrap_or("postgres")))
                .args(["-c", sql]);
        } else {
            c.args(["-N", "-B", "-e", sql]);
            c.args(db.map(|d| format!("--database={d}")));
        }
        let out = c.output().context("running the database client")?;
        if !out.status.success() {
            bail!(
                "query failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Every database holding user data. A name we can't handle safely stops
    /// the upgrade: skipping it would lose it.
    fn databases(&self) -> Result<Vec<String>> {
        let list = self.query(
            None,
            if self.pg() {
                "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY 1"
            } else {
                "SHOW DATABASES"
            },
        )?;
        list.lines()
            .filter(|d| self.pg() || !dbtools::is_system_db(d))
            .map(|d| {
                if paddock_core::branchdb::safe_identifier(d) && !d.contains(['=', '`']) {
                    Ok(d.to_string())
                } else {
                    bail!("can't safely copy the database named `{d}`; rename it first")
                }
            })
            .collect()
    }

    /// Object counts and the exact row count of every table.
    fn fingerprint(&self, db: &str) -> Result<String> {
        let (objects, tables) = if self.pg() {
            const USER: &str = "n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'";
            (
                format!("SELECT c.relkind, count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE {USER} GROUP BY 1 UNION ALL SELECT 'f', count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE {USER} ORDER BY 1"),
                format!("SELECT CASE WHEN n.nspname || c.relname ~ '[[:cntrl:]]' THEN '!' ELSE format('%I.%I', n.nspname, c.relname) END FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r','p','m') AND {USER} ORDER BY 1"),
            )
        } else {
            (
                "SELECT 'views', COUNT(*) FROM information_schema.views WHERE table_schema = DATABASE() UNION ALL SELECT 'routines', COUNT(*) FROM information_schema.routines WHERE routine_schema = DATABASE() UNION ALL SELECT 'triggers', COUNT(*) FROM information_schema.triggers WHERE trigger_schema = DATABASE() UNION ALL SELECT 'events', COUNT(*) FROM information_schema.events WHERE event_schema = DATABASE()".to_string(),
                "SELECT CASE WHEN table_name REGEXP '[[:cntrl:]]' THEN '!' ELSE CONCAT('`', REPLACE(table_name, '`', '``'), '`') END FROM information_schema.tables WHERE table_schema = DATABASE() AND table_type = 'BASE TABLE' ORDER BY 1".to_string(),
            )
        };
        let mut out = self.query(Some(db), &objects)?;
        for t in self.query(Some(db), &tables)?.lines() {
            // Names are read back one per line and put into SQL again.
            if t == "!" {
                anyhow::bail!("a table name in `{db}` holds a line break or control character; rename it before upgrading");
            }
            let n = self.query(Some(db), &format!("SELECT count(*) FROM {t}"))?;
            out.push_str(&format!("\n{t} {n}"));
        }
        Ok(out)
    }

    /// Run a dump file; `strict` stops at the first error.
    fn load(&self, file: &Path, strict: bool) -> Result<()> {
        let mut c = self.command(if self.pg() { "psql" } else { "mysql" })?;
        if self.pg() {
            c.args(["-X", "-q", "--dbname=postgres"]);
            if strict {
                c.args(["-v", "ON_ERROR_STOP=1"]);
            }
        }
        let out = c
            .stdin(std::fs::File::open(file)?)
            .stdout(std::process::Stdio::null())
            .output()
            .context("loading the dump")?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }
}

/// Run a dump tool into a private file.
fn dump_into(mut cmd: std::process::Command, file: &Path) -> Result<()> {
    let out = cmd
        .stdout(paddock_core::paths::create_private(file)?)
        .stderr(std::process::Stdio::piped())
        .output()
        .context("running the dump tool")?;
    if !out.status.success() {
        bail!(
            "dump failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Copy everything from `old` into the empty `new` and prove it arrived.
fn copy_and_verify(old: &Server, new: &Server, work: &Path) -> Result<Vec<String>> {
    // pg_dump should be the newer one; mysqldump the one matching its server.
    let dumper = Server {
        engine: old.engine,
        port: old.port,
        bin: if old.pg() { new.bin } else { old.bin },
    };
    if old.pg() {
        let file = work.join("globals.sql");
        let mut c = dumper.command("pg_dumpall")?;
        c.arg("--globals-only");
        dump_into(c, &file)?;
        // "role postgres already exists" is expected; a role that really fails
        // to load makes the strict database load below fail.
        new.load(&file, false)?;
    }
    let dbs = old.databases()?;
    for (i, db) in dbs.iter().enumerate() {
        let file = work.join(format!("{i}.sql"));
        let mut c = dumper.command(if old.pg() { "pg_dump" } else { "mysqldump" })?;
        if !old.pg() {
            c.args(["--routines", "--events", "--databases"]);
        } else if db != "postgres" {
            c.arg("--create");
        }
        c.arg("--").arg(db);
        dump_into(c, &file)?;
        new.load(&file, true)
            .with_context(|| format!("loading `{db}` into the new version"))?;
        let (before, after) = (old.fingerprint(db)?, new.fingerprint(db)?);
        if before != after {
            bail!("`{db}` differs after the copy (was anything writing to it?)\nold:\n{before}\nnew:\n{after}");
        }
    }
    Ok(dbs)
}

impl Services {
    pub fn upgrade(&mut self, name: &str, version: &str) -> Result<String> {
        let i = self.managed_idx(name)?;
        let inst = self.config.instances[i].clone();
        let (engine, port, old_bin) = self.sql_target(name)?;
        let old_bin = old_bin.with_context(|| format!("{} binaries not found", inst.version))?;
        if !newer(version, &inst.version) {
            bail!(
                "`{name}` is on {}; upgrade needs a newer version (use `service rollback` to go back)",
                inst.version
            );
        }
        let new_bin = bin_dir_for(engine, version).with_context(|| {
            format!(
                "{} {version} is not installed (`paddock service install {}@{version}`)",
                engine.name, engine.name
            )
        })?;
        let root = paddock_core::paths::services_dir(None)?;
        let dir = root.join(name);
        let tmp_name = format!("{name}-upgrade");
        let tmp_dir = root.join(&tmp_name);
        if tmp_dir.exists() || self.config.instances.iter().any(|x| x.name == tmp_name) {
            bail!(
                "{} is in the way (an earlier upgrade?). Remove it with `paddock service purge {tmp_name}`.",
                tmp_dir.display()
            );
        }
        let tmp_port = catalog::next_free_port(engine, inst.port, |x| self.port_taken(x))
            .context("no free port for the new version")?;
        let tmp_inst = ServiceInstance::managed(&tmp_name, engine.name, version, tmp_port);
        let work = backups_subdir("upgrade-work")?.join(&tmp_name);

        // Build and check the new copy. Nothing below touches the old data.
        let built = (|| -> Result<Vec<String>> {
            std::fs::create_dir_all(&work)?;
            self.spawn_instance(&tmp_inst)?;
            let end = std::time::Instant::now() + std::time::Duration::from_secs(180);
            while !is_healthy(engine, tmp_port) {
                if std::time::Instant::now() > end {
                    bail!("the new server did not start (see `paddock logs`)");
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            let old = Server {
                engine,
                port,
                bin: &old_bin,
            };
            let new = Server {
                engine,
                port: tmp_port,
                bin: &new_bin,
            };
            copy_and_verify(&old, &new, &work)
        })();
        self.stop_and_wait(&tmp_name, tmp_port);
        let _ = std::fs::remove_dir_all(&work);
        let dbs = match built {
            Ok(dbs) => dbs,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return Err(e.context(format!(
                    "upgrade stopped; `{name}` is still on {} and was not changed",
                    inst.version
                )));
            }
        };

        // Switch: set the old folder aside, move the new one into its place.
        self.stop_and_wait(name, inst.port);
        let kept = unique_in(&backups_subdir("upgrades")?, name, "");
        let switched = std::fs::rename(&dir, &kept).and_then(|_| {
            std::fs::rename(&tmp_dir, &dir).inspect_err(|_| {
                let _ = std::fs::rename(&kept, &dir);
            })
        });
        if let Err(e) = switched {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            let _ = self.start_again(&inst);
            return Err(anyhow::Error::new(e).context("switching the data folders failed"));
        }
        let previous = Previous {
            version: inst.version.clone(),
            data: kept.clone(),
        };
        std::fs::write(dir.join(PREVIOUS), serde_json::to_vec(&previous)?)?;
        self.config.instances[i].version = version.to_string();
        self.save()?;
        let upgraded = self.config.instances[i].clone();
        self.start_again(&upgraded).with_context(|| {
            format!("upgraded, but it did not start; run `paddock service rollback {name}`")
        })?;
        let note = if matches!(engine.sql, Some(Sql::Mysql)) {
            " MySQL/MariaDB user accounts other than root are not copied."
        } else {
            " Changes to postgresql.conf are not copied."
        };
        Ok(format!(
            "Upgraded `{name}` from {} to {version} ({} database(s), row counts checked).{note}\nThe old data is untouched at {}.\nTo go back: paddock service rollback {name}",
            inst.version,
            dbs.len(),
            kept.display()
        ))
    }

    /// Put back the data and version from before the last upgrade.
    pub fn rollback(&mut self, name: &str) -> Result<String> {
        let i = self.managed_idx(name)?;
        let inst = self.config.instances[i].clone();
        let dir = paddock_core::paths::services_dir(None)?.join(name);
        let previous: Previous = std::fs::read(dir.join(PREVIOUS))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .with_context(|| format!("`{name}` has no upgrade to roll back"))?;
        let engine = engine_by_name(&inst.engine).context("bad engine")?;
        if !previous.data.is_dir() {
            bail!("the old data at {} is gone", previous.data.display());
        }
        bin_dir_for(engine, &previous.version).with_context(|| {
            format!(
                "{} {} is no longer installed",
                engine.name, previous.version
            )
        })?;
        self.stop_and_wait(name, inst.port);
        if left_running(&inst).is_some() {
            bail!("`{name}` is still running; nothing was changed");
        }
        // The upgraded data may hold newer writes: keep it too.
        let newer_data = unique_in(&backups_subdir("purged")?, name, "");
        std::fs::rename(&dir, &newer_data).context("setting the upgraded data aside")?;
        if let Err(e) = std::fs::rename(&previous.data, &dir) {
            let _ = std::fs::rename(&newer_data, &dir);
            return Err(anyhow::Error::new(e).context("putting the old data back failed"));
        }
        self.config.instances[i].version = previous.version.clone();
        self.save()?;
        let back = self.config.instances[i].clone();
        self.start_again(&back)?;
        Ok(format!(
            "`{name}` is back on {} with the data from before the upgrade.\nThe upgraded data (including anything written since) is kept at {}.",
            previous.version,
            newer_data.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_higher_version_is_newer() {
        use super::newer;
        assert!(newer("17", "16") && newer("17.2", "17") && newer("10", "9.6"));
        assert!(!newer("16", "17") && !newer("17", "17") && !newer("latest", "17"));
    }
}
