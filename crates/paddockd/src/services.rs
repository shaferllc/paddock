//! Local database/cache services — DBngin-style.
//!
//! Two things coexist:
//!  1. **Managed instances** — named `(engine, version, port)` tuples the user
//!     creates (`paddock service create`), each with an isolated data dir under
//!     `~/.paddock/services/<name>`, supervised by the daemon. Multiple versions of
//!     an engine can run at once on different ports. Persisted in
//!     `~/.paddock/services.toml`.
//!  2. **External engines** — a DBngin / Postgres.app / brew instance already
//!     listening on an engine's default port. We detect and use it (databases,
//!     etc.) but don't supervise it.
//!
//! Engine binaries are discovered from Homebrew kegs and DBngin's bundled
//! versions, so `create` can pick any installed version.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use paddock_core::catalog::{self, Conn, Health, Init, ServiceDef, Sql};
use paddock_core::config::{ServiceInstance, ServicesConfig};
use paddock_core::dbtools;
use paddock_core::ipc::{ServiceInfo, VersionInfo};
use tokio::process::{Child, Command};

/// An engine is a row of the shared catalog (`paddock_core::catalog`); this module
/// only knows how to run what the row describes.
type Engine = &'static ServiceDef;

fn engine_by_name(s: &str) -> Option<Engine> {
    catalog::find(s)
}

pub struct Services {
    config: ServicesConfig,
    config_path: PathBuf,
    /// Running managed instances, keyed by instance name.
    running: BTreeMap<String, Child>,
}

impl Services {
    pub fn new() -> Self {
        let config_path = paddock_core::paths::services_config(None).unwrap_or_default();
        let config = ServicesConfig::load(&config_path).unwrap_or_default();
        Services {
            config,
            config_path,
            running: BTreeMap::new(),
        }
    }

    fn save(&self) -> Result<()> {
        self.config
            .save(&self.config_path)
            .context("saving services.toml")
    }

    /// Installed engine versions we can create instances from.
    pub fn available_versions(&self, engine: Option<&str>) -> Vec<VersionInfo> {
        let engines: Vec<Engine> = match engine.and_then(engine_by_name) {
            Some(e) => vec![e],
            None => catalog::CATALOG.iter().collect(),
        };
        let mut out = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for e in engines {
            for dir in engine_bin_dirs(e) {
                if e.server_bins.iter().any(|n| dir.join(n).is_file()) {
                    let version = version_of_bindir(&dir);
                    // Skip Homebrew dirs whose version we can't read (a bare
                    // `postgresql` symlink); our own downloads are always valid.
                    if source_of(&dir) != "paddock"
                        && version != "latest"
                        && !version.chars().next().is_some_and(|c| c.is_ascii_digit())
                    {
                        continue;
                    }
                    if seen.insert((e.name, version.clone())) {
                        out.push(VersionInfo {
                            engine: e.name.to_string(),
                            version,
                            source: source_of(&dir).to_string(),
                        });
                    }
                }
            }
        }
        out
    }

    /// Managed instances plus any external engines found listening.
    pub fn list(&self) -> Vec<ServiceInfo> {
        let mut out: Vec<ServiceInfo> = Vec::new();
        let mut ports_taken = std::collections::BTreeSet::new();

        for inst in &self.config.instances {
            ports_taken.extend(
                engine_by_name(&inst.engine).map_or(vec![inst.port], |e| e.ports(inst.port)),
            );
            out.push(ServiceInfo {
                name: inst.name.clone(),
                engine: inst.engine.clone(),
                port: inst.port,
                installed: true,
                running: if inst.external {
                    port_open(inst.port)
                } else {
                    self.running.contains_key(&inst.name)
                },
                external: inst.external,
                version: inst.version.clone(),
                autostart: inst.autostart,
                adopted: inst.external,
            });
        }

        // External engines (DBngin/Postgres.app/brew): on the default port, and
        // for the database engines a few ports above it, where a second
        // version usually lands.
        // Probed concurrently: ~60 candidate ports, each up to 250 ms when the
        // loopback is filtered (VPN/firewall), made `list()` take seconds.
        let cands: Vec<_> = external_candidates()
            .into_iter()
            .filter(|(_, p)| !ports_taken.contains(p))
            .collect();
        let open: Vec<bool> = std::thread::scope(|s| {
            let hs: Vec<_> = cands
                .iter()
                .map(|(_, p)| s.spawn(move || port_open(*p)))
                .collect();
            hs.into_iter().map(|h| h.join().unwrap_or(false)).collect()
        });
        for ((e, port), open) in cands.into_iter().zip(open) {
            if open && !ports_taken.contains(&port) {
                ports_taken.insert(port);
                out.push(ServiceInfo {
                    name: dbtools::external_name(e, port),
                    engine: e.name.to_string(),
                    port,
                    installed: true,
                    running: true,
                    external: true,
                    version: String::new(),
                    autostart: false,
                    adopted: false,
                });
            }
        }
        out
    }

    /// Start managed instances that should be running; stop removed ones.
    pub fn reconcile(&mut self) -> usize {
        let names: std::collections::BTreeSet<String> = self
            .config
            .instances
            .iter()
            .map(|i| i.name.clone())
            .collect();
        let stale: Vec<String> = self
            .running
            .keys()
            .filter(|n| !names.contains(*n))
            .cloned()
            .collect();
        for n in stale {
            if let Some(c) = self.running.remove(&n) {
                shutdown(c, None);
            }
        }
        let instances = self.config.instances.clone();
        for inst in instances {
            // A server the previous daemon left running holds the port but is
            // not ours to supervise or stop. Replace it with one that is.
            if !inst.external && !self.running.contains_key(&inst.name) {
                if let Some(pid) = left_running(&inst) {
                    stop_pid(pid, engine_by_name(&inst.engine));
                    if let Err(e) = self.spawn_instance(&inst) {
                        tracing::warn!(instance = %inst.name, error = %e, "could not restart instance");
                    }
                    continue;
                }
            }
            // Adopted instances belong to another app; autostart-off ones wait to be started.
            if inst.external || !inst.autostart {
                continue;
            }
            if !self.running.contains_key(&inst.name) && !port_open(inst.port) {
                if let Err(e) = self.spawn_instance(&inst) {
                    tracing::warn!(instance = %inst.name, error = %e, "could not start instance");
                    crate::events::record("service.fail", None, format!("{}: {e}", inst.name));
                }
            }
        }
        self.running.len()
    }

    // ---- instance lifecycle ----

    pub fn create(
        &mut self,
        name: &str,
        engine: &str,
        version: Option<&str>,
        port: Option<u16>,
    ) -> Result<String> {
        valid_name(name)?;
        let e = engine_by_name(engine).with_context(|| format!("unknown engine: {engine}"))?;
        if self.config.instances.iter().any(|i| i.name == name) {
            bail!("an instance named `{name}` already exists");
        }
        // Pick a version: the requested one, else the newest available.
        let versions = self.available_versions(Some(e.name));
        if versions.is_empty() {
            bail!(
                "no {} versions found (install one via DBngin or Homebrew)",
                e.name
            );
        }
        let version = match version {
            Some(v) => versions
                .iter()
                .find(|x| x.version == v)
                .with_context(|| {
                    format!(
                        "{} {v} not installed. Available: {}",
                        e.name,
                        versions
                            .iter()
                            .map(|x| x.version.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?
                .version
                .clone(),
            None => versions[0].version.clone(),
        };
        // Pick a port: the requested one (must be free, else we say which is
        // next) or the first free one from the engine default.
        let port = match port {
            Some(p) => {
                if let Some(msg) = catalog::conflict_message(e, p, |x| self.port_taken(x)) {
                    bail!("{msg}");
                }
                p
            }
            None => catalog::next_free_port(e, e.default_port, |x| self.port_taken(x))
                .context("no free port available")?,
        };

        let inst = ServiceInstance::managed(name, e.name, &version, port);
        self.spawn_instance(&inst)?;
        self.config.instances.push(inst.clone());
        self.save()?;
        let health = wait_healthy(e, port);
        Ok(format!(
            "Created {} instance `{name}` ({} {}) on port {port}{health}.",
            e.name, e.name, inst.version
        ))
    }

    pub fn start(&mut self, name: &str) -> Result<String> {
        // Instance name?
        if let Some(inst) = self
            .config
            .instances
            .iter()
            .find(|i| i.name == name)
            .cloned()
        {
            if inst.external {
                bail!("`{name}` is managed by another app (e.g. DBngin) - start it there.");
            }
            if self.running.contains_key(name) {
                return Ok(format!("`{name}` is already running."));
            }
            let eng = engine_by_name(&inst.engine);
            if let Some(e) = eng {
                // Fail with the next free port rather than a bind error in a log.
                if let Some(msg) = catalog::conflict_message(e, inst.port, port_open) {
                    bail!("cannot start `{name}`: {msg}");
                }
            }
            self.spawn_instance(&inst)?;
            let health = eng.map(|e| wait_healthy(e, inst.port)).unwrap_or_default();
            return Ok(format!("Started `{name}` on port {}{health}.", inst.port));
        }
        // Else an engine name → external default port.
        let e = engine_by_name(name)
            .with_context(|| format!("no instance or engine named `{name}`"))?;
        if port_open(e.default_port) {
            return Ok(format!(
                "{} is already running on port {} (managed externally).",
                e.name, e.default_port
            ));
        }
        bail!("no managed instance `{name}` — create one with `paddock service create {name} --engine {name}`")
    }

    pub fn stop(&mut self, name: &str) -> Result<String> {
        if self
            .config
            .instances
            .iter()
            .any(|i| i.name == name && i.external)
        {
            bail!("`{name}` is managed by another app (e.g. DBngin) - stop it there.");
        }
        match self.running.remove(name) {
            Some(c) => {
                shutdown(c, self.engine_of(name));
                crate::events::record("service.down", None, format!("{name} stopped"));
                Ok(format!("Stopped `{name}`."))
            }
            None => {
                if let Some(e) = engine_by_name(name) {
                    if port_open(e.default_port) {
                        return Ok(format!(
                            "{} is managed externally (e.g. DBngin) — stop it there.",
                            e.name
                        ));
                    }
                }
                Ok(format!("`{name}` was not running."))
            }
        }
    }

    pub fn restart(&mut self, name: &str) -> Result<String> {
        let _ = self.stop(name);
        std::thread::sleep(std::time::Duration::from_millis(400));
        self.start(name)
    }

    pub fn delete(&mut self, name: &str) -> Result<String> {
        if let Some(c) = self.running.remove(name) {
            shutdown(c, self.engine_of(name));
        }
        let before = self.config.instances.len();
        let adopted = self
            .config
            .instances
            .iter()
            .any(|i| i.name == name && i.external);
        self.config.instances.retain(|i| i.name != name);
        if self.config.instances.len() == before {
            bail!("no managed instance `{name}`");
        }
        self.save()?;
        if adopted {
            return Ok(format!(
                "Stopped tracking `{name}`. It is still running, untouched."
            ));
        }
        Ok(format!(
            "Deleted instance `{name}` (data kept under ~/.paddock/services/{name}; `paddock service purge {name}` removes it)."
        ))
    }

    /// The bin dir of the managed instance on `port`, so dumps match its version.
    fn bin_dir_on(&self, port: u16) -> Option<PathBuf> {
        let i = self
            .config
            .instances
            .iter()
            .find(|i| i.port == port && !i.external)?;
        bin_dir_for(engine_by_name(&i.engine)?, &i.version)
    }

    fn engine_of(&self, name: &str) -> Option<Engine> {
        self.config
            .instances
            .iter()
            .find(|i| i.name == name)
            .and_then(|i| engine_by_name(&i.engine))
    }

    /// A port something already listens on, or another instance owns.
    fn port_taken(&self, port: u16) -> bool {
        port_open(port)
            || self.config.instances.iter().any(|i| {
                engine_by_name(&i.engine)
                    .map_or(vec![i.port], |e| e.ports(i.port))
                    .contains(&port)
            })
    }

    fn spawn_instance(&mut self, inst: &ServiceInstance) -> Result<()> {
        if inst.external {
            bail!(
                "`{}` is managed by another app; paddock never starts it",
                inst.name
            );
        }
        let e = engine_by_name(&inst.engine).context("bad engine")?;
        let bin_dir = bin_dir_for(e, &inst.version)
            .with_context(|| format!("{} {} binaries not found", inst.engine, inst.version))?;
        let data = paddock_core::paths::services_dir(None)?
            .join(&inst.name)
            .join("data");
        std::fs::create_dir_all(&data).ok();
        init_instance(e, &bin_dir, &data)?;
        let secrets =
            paddock_core::secrets::ensure(data.parent().context("instance folder has no parent")?)?;
        prepare(e, &bin_dir, &data, inst.port, &secrets)?;
        let child = spawn_server(e, &bin_dir, &data, inst.port, &inst.name, &secrets)?;
        tracing::info!(instance = %inst.name, engine = %inst.engine, version = %inst.version, port = inst.port, "instance started");
        crate::events::record(
            "service.up",
            None,
            format!("{} ({}) started on :{}", inst.name, inst.engine, inst.port),
        );
        self.running.insert(inst.name.clone(), child);
        Ok(())
    }

    // ---- databases ----

    pub fn db(
        &self,
        action: &str,
        engine: &str,
        name: Option<&str>,
        port: Option<u16>,
        file: Option<&str>,
    ) -> Result<String> {
        let e = engine_by_name(engine)
            .with_context(|| format!("db engine must be mysql or postgres, got {engine}"))?;
        if e.sql.is_none() {
            bail!("`db` commands apply to mysql/postgres only, not {engine}");
        }
        let port = port.unwrap_or(e.default_port);
        if !port_open(port) {
            bail!("nothing is listening on {engine} port {port} — start it (or DBngin) first.");
        }
        match action {
            // Only the path, for `db shell`: the CLI checks it and builds the
            // arguments itself.
            "client" => {
                let tool = match e.sql {
                    Some(Sql::Postgres) => "psql",
                    _ => "mysql",
                };
                client_in(e, self.bin_dir_on(port).as_deref(), tool)
                    .map(|p| p.display().to_string())
            }
            "list" => db_list(e, port),
            "create" => db_create(e, port, name.context("database name required")?),
            // The `-scratch` forms skip the safety backup, and only for databases
            // `db test` / `db export` made themselves.
            "drop" | "drop-scratch" => {
                let db = name.context("database name required")?;
                valid_db_name(db)?;
                let kept = if action == "drop" {
                    safety_backup(e, port, db, self.bin_dir_on(port).as_deref())?
                } else {
                    require_scratch(db)?;
                    None
                };
                db_drop(e, port, db).map(|done| with_note(done, kept))
            }
            "vector" => pg_vector(e, port, name.context("database name required")?, true),
            "vector-status" => pg_vector(e, port, name.context("database name required")?, false),
            "backup" => db_backup(e, port, name.context("database name required")?, file),
            "backup-schema" => db_backup_opts(
                e,
                port,
                name.context("database name required")?,
                file,
                None,
                true,
            ),
            "restore" | "restore-scratch" => {
                let db = name.context("database name required")?;
                let file = file.context("--file required")?;
                valid_db_name(db)?;
                std::fs::File::open(file).with_context(|| format!("reading {file}"))?;
                let bin = self.bin_dir_on(port);
                let kept = if action == "restore" {
                    safety_backup(e, port, db, bin.as_deref())?
                } else {
                    require_scratch(db)?;
                    None
                };
                db_restore_in(e, port, db, file, bin.as_deref()).map(|d| with_note(d, kept))
            }
            "restore-limited" => db_restore_limited(
                e,
                port,
                name.context("database name required")?,
                file.context("--file required")?,
            ),
            "restore-swap" => db_restore_swap(
                e,
                port,
                name.context("database name required")?,
                file.context("--file required")?,
            ),
            other => bail!("unknown db action: {other}"),
        }
    }
}

impl Services {
    /// Run SQL through `psql`/`mysql` (stdin, never a shell) and return raw
    /// stdout: CSV for Postgres, tab-separated batch output for MySQL/MariaDB.
    /// Read-only unless `write`: the session itself is put in read-only mode,
    /// so the guard holds even if the caller's own SQL check is bypassed.
    pub fn db_query(
        &self,
        engine: &str,
        port: u16,
        database: &str,
        sql: &str,
        write: bool,
    ) -> Result<String> {
        self.db_exec(engine, port, database, sql, write, None, u64::MAX)
            .map(|(out, _)| out)
    }

    /// `db_query` with a hard `timeout` (the client is killed at the deadline; Postgres also gets
    /// `statement_timeout`, MySQL/MariaDB their own max-execution-time) and at most `max_bytes` of
    /// output read (the client is killed once it is reached). Returns the output and whether it was cut.
    // ponytail: on MySQL the server-side limit only covers SELECT; a killed client can leave an odd
    // statement running until it next writes. The dpl_ro role is read-only, so that is a CPU cost only.
    #[allow(clippy::too_many_arguments)]
    pub fn db_exec(
        &self,
        engine: &str,
        port: u16,
        database: &str,
        sql: &str,
        write: bool,
        timeout: Option<std::time::Duration>,
        max_bytes: u64,
    ) -> Result<(String, bool)> {
        let e = engine_by_name(engine).with_context(|| format!("unknown engine {engine}"))?;
        valid_db_name(database)?;
        if !port_open(port) {
            bail!("nothing is listening on {engine} port {port} - start it first.");
        }
        // Enforce read-only here, at the trust boundary: any IPC client reaches this,
        // not just the CLI whose own guard is only a convenience.
        if !write {
            read_only_check(sql)?;
        }
        let mut cmd;
        let mut input = String::new();
        match e.sql {
            Some(Sql::Postgres) => {
                cmd = std::process::Command::new(client(e, "psql")?);
                cmd.args([
                    "-X",
                    "-q",
                    "--csv",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-h",
                    "127.0.0.1",
                    "-p",
                ])
                .arg(port.to_string())
                .args(["-U", if write { "postgres" } else { "dpl_ro" }])
                .arg(format!("--dbname={database}"));
                if !write {
                    ensure_ro_role(e, port)?;
                }
                let ms = timeout.map_or(30000, |t| t.as_millis());
                let mut opts = format!("-c statement_timeout={ms}");
                if !write {
                    opts.push_str(" -c default_transaction_read_only=on");
                }
                cmd.env("PGOPTIONS", opts);
                // -c sends one query string; psql never parses it for \meta-commands (stdin would).
                cmd.arg("-c").arg(sql);
            }
            Some(Sql::Mysql) => {
                cmd = std::process::Command::new(client(e, "mysql")?);
                cmd.args([
                    "--batch",
                    "--default-character-set=utf8mb4",
                    "-h",
                    "127.0.0.1",
                    "-P",
                ])
                .arg(port.to_string())
                .args(["-u", if write { "root" } else { "dpl_ro" }])
                .arg(format!("--database={database}"));
                if !write {
                    ensure_ro_role(e, port)?;
                    input.push_str("SET SESSION TRANSACTION READ ONLY;\n");
                }
                if let Some(t) = timeout {
                    input.push_str(&if e.name == "mariadb" {
                        format!("SET SESSION max_statement_time={};\n", t.as_secs().max(1))
                    } else {
                        format!("SET SESSION MAX_EXECUTION_TIME={};\n", t.as_millis())
                    });
                }
            }
            None => bail!("this service has no SQL databases"),
        }
        if !matches!(e.sql, Some(Sql::Postgres)) {
            input.push_str(sql);
            input.push('\n');
        }
        run_bounded(cmd, &input, timeout, max_bytes)
    }
}

impl Services {
    /// A read-only ClickHouse query through `clickhouse client` on the native port (`port` is the
    /// HTTP port the catalog lists; the native one is its companion). The fence is the server:
    /// `readonly=1` refuses writes, DDL, setting changes and table functions (`url`, `file`,
    /// `remote`...), `max_execution_time` and `max_result_bytes` bound the work. [`ch_args`] is the
    /// whole argv, so nothing reaches a shell.
    pub fn ch_exec(
        &self,
        port: u16,
        database: &str,
        sql: &str,
        timeout: std::time::Duration,
        max_bytes: u64,
    ) -> Result<(String, bool)> {
        let e = engine_by_name("clickhouse").context("clickhouse is not in the catalog")?;
        valid_db_name(database)?;
        if !port_open(port) {
            bail!("nothing is listening on clickhouse port {port} - start it first.");
        }
        let native = e.aux_port(port).context("no native port")?;
        let mut cmd = std::process::Command::new(client(e, "clickhouse")?);
        cmd.args(ch_args(native, database, sql, timeout, max_bytes))
            .env("LC_ALL", server_locale());
        run_bounded(cmd, "", Some(timeout), max_bytes)
    }
}

/// The argv after the `clickhouse` binary for one read-only query.
fn ch_args(
    native: u16,
    database: &str,
    sql: &str,
    timeout: std::time::Duration,
    max_bytes: u64,
) -> Vec<String> {
    let mut a: Vec<String> = ["client", "--host", "127.0.0.1", "--port"]
        .map(String::from)
        .to_vec();
    a.push(native.to_string());
    a.extend(["--user", "default", "--database"].map(String::from));
    a.push(database.to_string());
    a.extend([
        "--readonly=1".into(),
        format!("--max_execution_time={}", timeout.as_secs().max(1)),
        format!("--max_result_bytes={max_bytes}"),
        "--result_overflow_mode=break".into(),
        "--format=CSVWithNames".into(),
        "--progress=off".into(),
        "--query".into(),
        sql.to_string(),
    ]);
    a
}

/// A read-only query against a SQLite file, by the `sqlite3` shell. `-safe` removes `readfile`,
/// `writefile`, `edit`, `load_extension` and every dot-command, `-readonly` opens the file without
/// write access, `-init /dev/null` skips any `~/.sqliterc`. The caller has already confined `file`
/// to a linked site and classified `sql`.
pub fn sqlite_exec(
    file: &Path,
    sql: &str,
    timeout: std::time::Duration,
    max_bytes: u64,
) -> Result<(String, bool)> {
    let bin = which("sqlite3").context("sqlite3 not found")?;
    let mut cmd = std::process::Command::new(bin);
    cmd.args(sqlite_args(file, sql));
    run_bounded(cmd, "", Some(timeout), max_bytes)
}

fn sqlite_args(file: &Path, sql: &str) -> Vec<String> {
    let mut a: Vec<String> = [
        "-safe",
        "-readonly",
        "-batch",
        "-csv",
        "-header",
        "-nullvalue",
        "NULL",
        "-init",
        "/dev/null",
    ]
    .map(String::from)
    .to_vec();
    a.push(file.to_string_lossy().into_owned());
    a.push(sql.to_string());
    a
}

/// Run a client with `input` on stdin and return its stdout, capped at `max_bytes` (the flag says
/// output was dropped), killed at the deadline. A failing exit becomes its stderr.
fn run_bounded(
    mut cmd: std::process::Command,
    input: &str,
    timeout: Option<std::time::Duration>,
    max_bytes: u64,
) -> Result<(String, bool)> {
    {
        let mut child = cmd
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .context("starting the database client")?;
        {
            use std::io::Write;
            child
                .stdin
                .take()
                .context("no stdin")?
                .write_all(input.as_bytes())
                .context("sending SQL")?;
        }
        // Read both pipes on threads so a full pipe never stalls the client; poll for exit,
        // for the output cap, and for the deadline.
        use std::io::Read;
        let mut so = child.stdout.take().context("no stdout")?;
        let mut se = child.stderr.take().context("no stderr")?;
        let out_t = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut so).take(max_bytes).read_to_end(&mut buf);
            let mut probe = [0u8; 1];
            let more = so.read(&mut probe).map(|n| n > 0).unwrap_or(false);
            (buf, more)
        });
        let err_t = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut se).take(64 * 1024).read_to_end(&mut buf);
            buf
        });
        let deadline =
            timeout.map(|t| std::time::Instant::now() + t + std::time::Duration::from_secs(1));
        let mut out_t = Some(out_t);
        let mut got = (Vec::new(), false);
        let (mut timed_out, mut status) = (false, None);
        while status.is_none() {
            if out_t.as_ref().is_some_and(|t| t.is_finished()) {
                got = out_t.take().and_then(|t| t.join().ok()).unwrap_or_default();
                if got.1 {
                    let _ = child.kill(); // more output than we will keep
                }
                status = Some(child.wait()?);
            } else if deadline.is_some_and(|d| std::time::Instant::now() > d) {
                timed_out = true;
                let _ = child.kill();
                status = Some(child.wait()?);
            } else if let Some(st) = child.try_wait()? {
                status = Some(st);
            } else {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }
        let status = status.unwrap();
        if let Some(t) = out_t {
            got = t.join().unwrap_or_default();
        }
        let (buf, more) = got;
        let stderr = err_t.join().unwrap_or_default();
        if timed_out {
            bail!(
                "the query ran past the {} s limit and was stopped",
                timeout.map_or(0, |t| t.as_secs())
            );
        }
        if !status.success() && !more {
            bail!("{}", String::from_utf8_lossy(&stderr).trim());
        }
        Ok((String::from_utf8_lossy(&buf).into_owned(), more))
    }
}

/// Read-only queries run as `dpl_ro` (the role name predates the Paddock rename and is
/// kept so existing data directories keep working): no superuser, no FILE, no
/// pg_read_server_files / pg_execute_server_program, only read grants. That is
/// the actual boundary; `read_only_check` is defence in depth, not the fence.
fn ensure_ro_role(e: Engine, port: u16) -> Result<()> {
    let run = |mut cmd: std::process::Command| -> Result<()> {
        let out = cmd.output().context("preparing the read-only role")?;
        if !out.status.success() {
            bail!(
                "couldn't set up the read-only role: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    };
    match e.sql {
        Some(Sql::Postgres) => {
            let mut c = std::process::Command::new(client(e, "psql")?);
            c.args(["-X", "-q", "-v", "ON_ERROR_STOP=1", "-h", "127.0.0.1", "-p"]).arg(port.to_string())
                .args(["-U", "postgres", "-d", "postgres", "-c"])
                .arg("DO $$ BEGIN IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname='dpl_ro') THEN \
                      CREATE ROLE dpl_ro LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION; END IF; END $$; \
                      GRANT pg_read_all_data TO dpl_ro;");
            run(c)
        }
        Some(Sql::Mysql) => {
            let mut c = std::process::Command::new(client(e, "mysql")?);
            c.args(["--batch", "-h", "127.0.0.1", "-P"]).arg(port.to_string()).args(["-uroot", "-e"]).arg(
                "CREATE USER IF NOT EXISTS 'dpl_ro'@'127.0.0.1'; CREATE USER IF NOT EXISTS 'dpl_ro'@'localhost'; \
                 GRANT SELECT, SHOW VIEW ON *.* TO 'dpl_ro'@'127.0.0.1'; GRANT SELECT, SHOW VIEW ON *.* TO 'dpl_ro'@'localhost';",
            );
            run(c)
        }
        None => Ok(()),
    }
}

/// Conservative gate for read-only queries. Rejects anything that could reach a
/// client meta-command, a second statement, a session-setting change, or a
/// server-side file/process primitive. False positives are fine (use --write).
fn read_only_check(sql: &str) -> Result<()> {
    const START: [&str; 8] = [
        "select", "show", "explain", "describe", "desc", "with", "table", "values",
    ];
    const DENY: [&str; 18] = [
        "set_config",
        "pg_read_file",
        "pg_read_binary_file",
        "pg_ls_dir",
        "pg_stat_file",
        "lo_import",
        "lo_export",
        "lo_get",
        "pg_terminate_backend",
        "pg_cancel_backend",
        "pg_reload_conf",
        "dblink",
        "copy ",
        "into outfile",
        "into dumpfile",
        "load_file",
        "sys_exec",
        "sys_eval",
    ];
    let t = sql.trim();
    if t.contains('\\') {
        bail!("backslashes aren't allowed in read-only queries");
    }
    if t.trim_end_matches(';').contains(';') {
        bail!("read-only queries must be a single statement");
    }
    let lower = t.to_ascii_lowercase();
    let first = lower
        .split(|c: char| !c.is_ascii_alphabetic())
        .find(|w| !w.is_empty())
        .unwrap_or("");
    if !START.contains(&first) {
        bail!("read-only queries must start with SELECT, SHOW, EXPLAIN, DESCRIBE, WITH, TABLE or VALUES");
    }
    if lower.starts_with("--") || lower.starts_with("/*") {
        bail!("leading comments aren't allowed in read-only queries");
    }
    if let Some(d) = DENY.iter().find(|d| lower.contains(*d)) {
        bail!("`{}` isn't allowed in read-only queries", d.trim());
    }
    Ok(())
}

// ---- binary discovery ----

pub(crate) fn port_open(port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(250),
    )
    .is_ok()
}

/// Engines (with the port to probe) that another app might be running: every
/// default port, and nine above it for the database engines, where a second
/// version of the same engine usually lands.
fn external_candidates() -> Vec<(Engine, u16)> {
    // An isolated (test) daemon must not probe the machine's real database
    // ports; it scans only the `engine:port,...` list it was handed.
    if crate::proc::isolated() {
        return paddock_core::env::var("PADDOCKD_EXTERNAL_PORTS")
            .unwrap_or_default()
            .split(',')
            .filter_map(|p| {
                let (e, port) = p.trim().split_once(':')?;
                Some((engine_by_name(e)?, port.parse().ok()?))
            })
            .collect();
    }
    let mut v = Vec::new();
    for e in catalog::CATALOG.iter() {
        v.push((e, e.default_port));
        if matches!(
            e.conn,
            Conn::Pgsql | Conn::Mysql(_) | Conn::Redis | Conn::Mongo
        ) {
            for p in e.default_port + 1..e.default_port + 10 {
                v.push((e, p));
            }
        }
    }
    v
}

/// True once the engine answers its catalog health check.
fn is_healthy(engine: Engine, port: u16) -> bool {
    match engine.health {
        Health::Tcp if matches!(engine.conn, Conn::Pgsql) => pg_ready(port),
        Health::Tcp if matches!(engine.conn, Conn::Mysql(_)) => mysql_ready(port),
        Health::Tcp => port_open(port),
        Health::Http(path) => http_ok(port, path),
    }
}

/// Stop a server the way it expects: SIGINT (fast shutdown) for Postgres,
/// SIGTERM for the rest, then SIGKILL if it has not exited after ~10s. A bare
/// SIGKILL forces crash recovery on the next start, and leaks Postgres' SysV
/// shared-memory segment each time; macOS allows only 32 of those machine-wide,
/// after which no Postgres anywhere can start ("No space left on device").
fn shutdown(mut child: Child, engine: Option<Engine>) {
    let sig = if engine.is_some_and(|e| matches!(e.conn, Conn::Pgsql)) {
        "-INT"
    } else {
        "-TERM"
    };
    if let Some(pid) = child.id() {
        let _ = std::process::Command::new("/bin/kill")
            .args([sig, &pid.to_string()])
            .status();
        for _ in 0..100 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    let _ = child.start_kill();
    let _ = child.try_wait();
}

/// The server an earlier daemon started for `inst` and never stopped: it is
/// listening on the instance's port and still writes to the instance's log.
#[cfg(unix)]
fn left_running(inst: &ServiceInstance) -> Option<u32> {
    if !port_open(inst.port) {
        return None;
    }
    let log = paddock_core::paths::logs_dir(None)
        .ok()?
        .join(format!("service-{}.log", inst.name));
    let log = format!("n{}", log.canonicalize().ok()?.display());
    let lsof = |args: &[&str]| {
        let out = std::process::Command::new("lsof")
            .args(args)
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let port = format!("-iTCP:{}", inst.port);
    lsof(&["-nP", "-t", &port, "-sTCP:LISTEN"])?
        .lines()
        .filter_map(|l| l.trim().parse::<u32>().ok())
        .find(|pid| {
            lsof(&["-nP", "-a", "-p", &pid.to_string(), "-d", "1,2", "-Fn"])
                .is_some_and(|files| files.lines().any(|f| f == log))
        })
}

#[cfg(not(unix))]
fn left_running(_: &ServiceInstance) -> Option<u32> {
    None
}

/// [`shutdown`] for a process that is not our child.
fn stop_pid(pid: u32, engine: Option<Engine>) {
    let sig = if engine.is_some_and(|e| matches!(e.conn, Conn::Pgsql)) {
        "-INT"
    } else {
        "-TERM"
    };
    let kill = |sig: &str| {
        std::process::Command::new("/bin/kill")
            .args([sig, &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    kill(sig);
    for _ in 0..100 {
        if !kill("-0") {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    kill("-KILL");
}

/// True once Postgres accepts sessions. The port opens while it is still
/// recovering ("the database system is starting up"), so open the protocol: a
/// startup message is answered with `R` (authentication) when ready and `E`
/// (error) while starting.
fn pg_ready(port: u16) -> bool {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let Ok(mut s) = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(250),
    ) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(1000)));
    let params = b"user\0postgres\0\0";
    let len = (4 + 4 + params.len()) as u32;
    let mut msg = len.to_be_bytes().to_vec();
    msg.extend_from_slice(&196608u32.to_be_bytes());
    msg.extend_from_slice(params);
    if s.write_all(&msg).is_err() {
        return false;
    }
    let mut first = [0u8; 1];
    s.read_exact(&mut first).is_ok() && first[0] == b'R'
}

/// True once MySQL/MariaDB sends its handshake greeting (protocol version 10);
/// before that the socket may accept and then drop the connection.
fn mysql_ready(port: u16) -> bool {
    use std::io::Read;
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let Ok(mut s) = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(250),
    ) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(1000)));
    let mut head = [0u8; 5];
    s.read_exact(&mut head).is_ok() && head[4] == 10
}

/// Wait up to ~8s for the health check; returns a suffix for the status message.
fn wait_healthy(engine: Engine, port: u16) -> String {
    for _ in 0..32 {
        if is_healthy(engine, port) {
            return " (healthy)".into();
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    " (not answering yet - see the service log)".into()
}

/// Minimal HTTP/1.0 GET on loopback; true on any 2xx.
fn http_ok(port: u16, path: &str) -> bool {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let Ok(mut s) = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(250),
    ) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    if s.write_all(format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 16];
    let n = s.read(&mut buf).unwrap_or(0);
    std::str::from_utf8(&buf[..n])
        .is_ok_and(|h| h.starts_with("HTTP/") && h.as_bytes().get(9) == Some(&b'2'))
}

/// Candidate `bin` dirs for an engine, newest-version first: Homebrew kegs then
/// DBngin bundled versions.
fn engine_bin_dirs(engine: Engine) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();

    // Binaries `paddock service install` downloaded: <engines>/<engine>/<version>/bin.
    if let Ok(root) = paddock_core::paths::engines_dir(None) {
        if let Ok(entries) = std::fs::read_dir(root.join(engine.name)) {
            let mut vers: Vec<String> = entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            vers.sort_by(|a, b| version_key(b).cmp(&version_key(a)));
            for v in vers {
                dirs.push(root.join(engine.name).join(v).join("bin"));
            }
        }
    }

    let keg_matches = |dir: &str| {
        dir.starts_with(engine.keg_prefix) && !engine.keg_exclude.iter().any(|x| dir.contains(x))
    };
    for prefix in ["/opt/homebrew/opt", "/usr/local/opt"] {
        if let Ok(entries) = std::fs::read_dir(prefix) {
            let mut kegs: Vec<String> = entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|d| keg_matches(d))
                .collect();
            kegs.sort();
            kegs.reverse();
            for keg in kegs {
                // RabbitMQ's keg keeps its server in `sbin`.
                dirs.push(PathBuf::from(prefix).join(&keg).join("bin"));
                dirs.push(PathBuf::from(prefix).join(keg).join("sbin"));
            }
        }
    }
    // A cask links its binary straight into Homebrew's bin dir (ClickHouse).
    if engine
        .sources
        .iter()
        .any(|s| matches!(s, catalog::Source::BrewCask { .. }))
    {
        dirs.extend(CASK_BIN_DIRS.iter().map(PathBuf::from));
    }

    let dbngin_subs: &[&str] = engine.dbngin_dirs;
    for sub in dbngin_subs.iter() {
        let base = PathBuf::from("/Users/Shared/DBngin").join(sub);
        if let Ok(entries) = std::fs::read_dir(&base) {
            let mut vers: Vec<String> = entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            vers.sort_by(|a, b| version_key(b).cmp(&version_key(a)));
            for v in vers {
                dirs.push(base.join(v).join("bin"));
            }
        }
    }
    dirs
}

/// Where Homebrew links cask binaries (Apple silicon, Intel).
const CASK_BIN_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

fn bin_dir_for(engine: Engine, version: &str) -> Option<PathBuf> {
    engine_bin_dirs(engine).into_iter().find(|d| {
        version_of_bindir(d) == version && engine.server_bins.iter().any(|n| d.join(n).is_file())
    })
}

/// The version label for a bin dir: the parent folder name, keeping the part
/// after `@` for Homebrew kegs (`postgresql@17` → `17`; DBngin `17.0` → `17.0`).
fn version_of_bindir(bin_dir: &Path) -> String {
    // Cask binaries are not versioned by folder.
    if CASK_BIN_DIRS.iter().any(|d| bin_dir == Path::new(d)) {
        return "latest".into();
    }
    let ver = bin_dir
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let label = ver.rsplit('@').next().unwrap_or(&ver).to_string();
    if !label.chars().next().is_some_and(|c| c.is_ascii_digit()) && !ver.contains('@') {
        // `/opt/homebrew/opt/valkey` -> `.../Cellar/valkey/8.1.3`: take the real version.
        if let Some(real) = std::fs::canonicalize(bin_dir)
            .ok()
            .and_then(|p| {
                p.parent()
                    .and_then(|p| p.file_name())
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .filter(|v| v.chars().next().is_some_and(|c| c.is_ascii_digit()))
        {
            return real;
        }
    }
    label
}

fn source_of(bin_dir: &Path) -> &'static str {
    let p = bin_dir.to_string_lossy();
    if p.contains("/DBngin/") {
        "dbngin"
    } else if p.contains("/.paddock/engines/") || p.contains("/.dpl/engines/") {
        // `~/.dpl/engines` is where services.toml may still point after migration.
        "paddock"
    } else {
        "homebrew"
    }
}

fn version_key(v: &str) -> Vec<u32> {
    v.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect()
}

// ---- Databases screen: per-instance operations ----

impl Services {
    /// Index of a managed (not adopted) instance.
    fn managed_idx(&self, name: &str) -> Result<usize> {
        let i = self
            .config
            .instances
            .iter()
            .position(|i| i.name == name)
            .with_context(|| format!("no managed instance `{name}`"))?;
        if self.config.instances[i].external {
            bail!("`{name}` is managed by another app (e.g. DBngin); paddock only points at it");
        }
        Ok(i)
    }

    /// Kill a running instance and wait (up to 10s) for its port to free up.
    fn stop_and_wait(&mut self, name: &str, port: u16) {
        if let Some(c) = self.running.remove(name) {
            shutdown(c, self.engine_of(name));
        }
        for _ in 0..100 {
            if !port_open(port) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    fn start_again(&mut self, inst: &ServiceInstance) -> Result<()> {
        self.spawn_instance(inst)?;
        if let Some(e) = engine_by_name(&inst.engine) {
            wait_healthy(e, inst.port);
        }
        Ok(())
    }

    pub fn set_autostart(&mut self, name: &str, on: bool) -> Result<String> {
        let i = self.managed_idx(name)?;
        self.config.instances[i].autostart = on;
        self.save()?;
        Ok(format!(
            "`{name}` will {} when you log in.",
            if on { "start" } else { "no longer start" }
        ))
    }

    pub fn set_port(&mut self, name: &str, port: u16) -> Result<String> {
        let i = self.managed_idx(name)?;
        let inst = self.config.instances[i].clone();
        if inst.port == port {
            return Ok(format!("`{name}` is already on port {port}."));
        }
        let e = engine_by_name(&inst.engine).context("bad engine")?;
        let own = e.ports(inst.port);
        if let Some(msg) =
            catalog::conflict_message(e, port, |x| !own.contains(&x) && self.port_taken(x))
        {
            bail!("{msg}");
        }
        let was_running = self.running.contains_key(name);
        if was_running {
            self.stop_and_wait(name, inst.port);
        }
        self.config.instances[i].port = port;
        self.save()?;
        if was_running {
            let moved = self.config.instances[i].clone();
            self.start_again(&moved)?;
        }
        Ok(format!(
            "`{name}` now uses port {port}. Update the DB_PORT in any .env that pointed at {}.",
            inst.port
        ))
    }

    /// Copy a managed instance's data into a new instance on the next free
    /// port. The source is stopped for the copy (a live data dir is never
    /// copied) and started again afterwards.
    pub fn clone_instance(&mut self, src: &str, new: &str) -> Result<String> {
        valid_name(new)?;
        if self.config.instances.iter().any(|i| i.name == new) {
            bail!("an instance named `{new}` already exists");
        }
        let i = self.managed_idx(src)?;
        let inst = self.config.instances[i].clone();
        let e = engine_by_name(&inst.engine).context("bad engine")?;
        let root = paddock_core::paths::services_dir(None)?;
        let from = root.join(&inst.name).join("data");
        if !from.is_dir() {
            bail!("`{src}` has no data directory yet - start it once first");
        }
        let to_dir = root.join(new);
        if to_dir.exists() {
            bail!(
                "{} already exists (leftover data of a deleted instance?). Remove it with `paddock service purge {new}`.",
                to_dir.display()
            );
        }
        // The next free port above the source's, so a clone lands beside it.
        let port = catalog::next_free_port(e, inst.port, |x| self.port_taken(x))
            .context("no free port available")?;

        let was_running = self.running.contains_key(src);
        if was_running {
            self.stop_and_wait(src, inst.port);
        }
        let copied = std::fs::create_dir_all(&to_dir)
            .context("creating the clone's folder")
            .and_then(|_| copy_dir(&from, &to_dir.join("data")))
            // The data has the source's credentials baked in.
            .and_then(|_| {
                let secret = root.join(&inst.name).join("secret");
                if secret.is_file() {
                    std::fs::copy(&secret, to_dir.join("secret"))?;
                }
                Ok(())
            });
        if let Err(err) = copied {
            let _ = std::fs::remove_dir_all(&to_dir);
            if was_running {
                let _ = self.start_again(&inst);
            }
            return Err(err);
        }
        dbtools::strip_pid_files(&to_dir.join("data"));
        let mut copy = ServiceInstance::managed(new, &inst.engine, &inst.version, port);
        copy.autostart = inst.autostart;
        self.config.instances.push(copy.clone());
        self.save()?;
        if was_running {
            let _ = self.start_again(&inst);
        }
        self.start_again(&copy)?;
        Ok(format!("Cloned `{src}` to `{new}` on port {port}."))
    }

    /// Register a running service started by another app, without touching it.
    pub fn import_external(&mut self, listed: &str, as_name: Option<&str>) -> Result<String> {
        let found = self
            .list()
            .into_iter()
            .find(|s| s.name == listed && s.external && !s.adopted)
            .with_context(|| format!("no external service named `{listed}` is running"))?;
        let name = as_name.unwrap_or(listed);
        valid_name(name)?;
        if self.config.instances.iter().any(|i| i.name == name) {
            bail!("an instance named `{name}` already exists");
        }
        self.config.instances.push(ServiceInstance {
            name: name.to_string(),
            engine: found.engine.clone(),
            version: String::new(),
            port: found.port,
            autostart: false,
            external: true,
        });
        self.save()?;
        Ok(format!(
            "Added `{name}` ({} on port {}). It stays managed by the app that started it.",
            found.engine, found.port
        ))
    }

    /// Delete an instance. Its data folder is moved into the backups, not erased.
    pub fn purge(&mut self, name: &str) -> Result<String> {
        valid_name(name)?;
        let dir = paddock_core::paths::services_dir(None)?.join(name);
        // A deleted instance leaves its data behind on purpose; purging it by
        // name must still work, or the name can never be reused.
        if !self.config.instances.iter().any(|i| i.name == name) && dir.is_dir() {
            let kept = set_aside(name, &dir, None)?;
            return Ok(format!(
                "Removed the leftover data of deleted instance `{name}`.\n{kept}"
            ));
        }
        let i = self.managed_idx(name)?;
        let inst = self.config.instances[i].clone();
        self.stop_and_wait(name, inst.port);
        if let Some(pid) = left_running(&inst) {
            stop_pid(pid, engine_by_name(&inst.engine));
        }
        if left_running(&inst).is_some() {
            bail!("`{name}` is still running, so its data can't be backed up; nothing was deleted");
        }
        // Back up (move) first: if that fails the instance stays as it was.
        let kept = if dir.is_dir() {
            set_aside(name, &dir, Some(&inst))?
        } else {
            "It had no data to back up.".into()
        };
        self.config.instances.remove(i);
        self.save()?;
        Ok(format!("Deleted `{name}`.\n{kept}"))
    }

    /// Engine, port and the instance's own bin dir, for a running SQL instance.
    fn sql_target(&self, name: &str) -> Result<(Engine, u16, Option<PathBuf>)> {
        let inst = self
            .config
            .instances
            .iter()
            .find(|i| i.name == name)
            .with_context(|| format!("no instance named `{name}`"))?;
        let e = engine_by_name(&inst.engine).context("bad engine")?;
        if e.sql.is_none() {
            bail!(
                "dump, load and backup work on postgres, mysql and mariadb, not {}",
                e.name
            );
        }
        if !port_open(inst.port) {
            bail!("`{name}` is not running - start it first");
        }
        let bin = if inst.external {
            None
        } else {
            bin_dir_for(e, &inst.version)
        };
        Ok((e, inst.port, bin))
    }

    /// Plain-SQL dump of one database, by the instance's own `pg_dump`/`mysqldump`.
    pub fn dump(&self, name: &str, db: &str, file: &str) -> Result<String> {
        let (e, port, bin) = self.sql_target(name)?;
        db_backup_in(e, port, db, Some(file), bin.as_deref())
    }

    /// Load a `.sql`, `.sql.gz` or Postgres custom-format (`.dump`) file into `db`.
    pub fn load(&self, name: &str, db: &str, file: &str) -> Result<String> {
        valid_db_name(db)?;
        let (e, port, bin) = self.sql_target(name)?;
        // Fail on a bad path before dumping anything.
        std::fs::File::open(file).with_context(|| format!("opening {file}"))?;
        let kept = safety_backup(e, port, db, bin.as_deref())?;
        let done = self.load_file(name, db, file)?;
        Ok(with_note(done, kept))
    }

    fn load_file(&self, name: &str, db: &str, file: &str) -> Result<String> {
        let (e, port, bin) = self.sql_target(name)?;
        let mut head = [0u8; 8];
        let n = {
            use std::io::Read;
            std::fs::File::open(file)
                .with_context(|| format!("opening {file}"))?
                .read(&mut head)?
        };
        match dbtools::sniff_dump(&head[..n]) {
            dbtools::DumpFormat::Gzip => {
                let tmp = scratch_file("load.sql");
                paddock_core::snapshot::gunzip_file(Path::new(file), &tmp, true)
                    .map_err(|m| anyhow::anyhow!(m))?;
                let r = self.load_file(name, db, &tmp.to_string_lossy());
                let _ = std::fs::remove_file(&tmp);
                r.map(|_| format!("Loaded {file} into `{db}`."))
            }
            dbtools::DumpFormat::PgCustom => {
                if !matches!(e.sql, Some(Sql::Postgres)) {
                    bail!(
                        "{file} is a PostgreSQL custom-format dump; this is a {} instance",
                        e.name
                    );
                }
                let _ = db_create(e, port, db);
                let tool = client_in(e, bin.as_deref(), "pg_restore")?;
                let out = std::process::Command::new(&tool)
                    .args(["-h", "127.0.0.1", "-p", &port.to_string(), "-U", "postgres"])
                    .args(["--no-owner", "--no-privileges", "-d", db, file])
                    .output()
                    .with_context(|| format!("running {}", tool.display()))?;
                if !out.status.success() {
                    bail!(
                        "pg_restore failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    );
                }
                Ok(format!("Loaded {file} into `{db}`."))
            }
            dbtools::DumpFormat::Sql => db_restore_in(e, port, db, file, bin.as_deref())
                .map(|_| format!("Loaded {file} into `{db}`.")),
        }
    }

    /// Dump every user database into one backup (the snapshot store's builder,
    /// manifest and checksums, rooted in `instance-backups`).
    pub fn backup(&self, name: &str, label: Option<&str>) -> Result<String> {
        use paddock_core::snapshot::{self, EntryKind};
        let (e, port, bin) = self.sql_target(name)?;
        let dbs: Vec<String> = db_list(e, port)?
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|d| !dbtools::is_system_db(d) && valid_db_name(d).is_ok())
            .collect();
        if dbs.is_empty() {
            bail!("`{name}` has no databases to back up yet");
        }
        let root = paddock_core::paths::instance_backups_dir(None)?;
        let mut b = snapshot::Builder::begin(&root, name, label, snapshot::now_unix())
            .map_err(|m| anyhow::anyhow!(m))?;
        for db in &dbs {
            let tmp = scratch_file(&format!("{db}.sql"));
            let dumped = db_backup_in(e, port, db, Some(&tmp.to_string_lossy()), bin.as_deref());
            let added = dumped.and_then(|_| {
                b.add_file(EntryKind::Database, &format!("{db}.sql"), &tmp)
                    .map(|en| {
                        en.engine = Some(e.name.to_string());
                        en.db = Some(db.clone());
                        en.port = Some(port);
                    })
                    .map_err(|m| anyhow::anyhow!(m))
            });
            let _ = std::fs::remove_file(&tmp);
            added?;
        }
        let m = b.finish().map_err(|m| anyhow::anyhow!(m))?;
        Ok(format!(
            "Backed up {} database(s) of `{name}` ({}). Backup id: {}",
            dbs.len(),
            dbs.join(", "),
            m.id
        ))
    }

    /// Restore a backup (default: the latest) into the instance. A
    /// `pre-restore` backup is taken first so this can be undone.
    pub fn restore(&self, name: &str, want: Option<&str>) -> Result<String> {
        use paddock_core::snapshot::{self, EntryKind};
        let (e, port, _) = self.sql_target(name)?;
        let root = paddock_core::paths::instance_backups_dir(None)?;
        let id = snapshot::resolve_id(&root, name, want.unwrap_or("latest"))
            .map_err(|m| anyhow::anyhow!(m))?;
        let m = snapshot::load(&root, name, &id).map_err(|m| anyhow::anyhow!(m))?;
        let problems = snapshot::verify(&root, &m);
        if !problems.is_empty() {
            bail!("backup {id} is damaged: {}", problems.join("; "));
        }
        self.backup(name, Some("pre-restore"))
            .context("could not take the safety backup first, so nothing was changed")?;
        let dir = snapshot::site_dir(&root, name).join(&id);
        let mut restored = Vec::new();
        for en in m.entries.iter().filter(|x| x.kind == EntryKind::Database) {
            let Some(db) = en.db.as_deref() else { continue };
            let tmp = scratch_file(&format!("{db}.sql"));
            snapshot::gunzip_file(&dir.join(&en.file), &tmp, en.file.ends_with(".gz"))
                .map_err(|m| anyhow::anyhow!(m))?;
            let r = db_restore_swap(e, port, db, &tmp.to_string_lossy());
            let _ = std::fs::remove_file(&tmp);
            r?;
            restored.push(db.to_string());
        }
        Ok(format!(
            "Restored {} from backup {id}. The state before is saved as `pre-restore`.",
            restored.join(", ")
        ))
    }
}

mod upgrade;

/// A fresh path in the system temp dir that does not exist yet.
fn scratch_file(tail: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    std::env::temp_dir().join(format!(
        "paddock-{}-{}-{tail}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Copy a directory tree. On macOS `cp -c` makes copy-on-write clones, which
/// is instant and costs no space on APFS; it falls back to a plain copy.
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    if cfg!(target_os = "macos") {
        let ok = std::process::Command::new("cp")
            .arg("-Rc")
            .arg(from)
            .arg(to)
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return Ok(());
        }
        let _ = std::fs::remove_dir_all(to);
    }
    let st = std::process::Command::new("cp")
        .arg("-R")
        .arg(from)
        .arg(to)
        .status()
        .context("running cp")?;
    if !st.success() {
        bail!("copying {} failed", from.display());
    }
    Ok(())
}

// ---- init + spawn ----

/// Homebrew's Java 21 (Keycloak's supported LTS).
fn java_home() -> Option<PathBuf> {
    ["/opt/homebrew/opt", "/usr/local/opt"]
        .iter()
        .map(|p| Path::new(p).join("openjdk@21/libexec/openjdk.jdk/Contents/Home"))
        .find(|p| p.is_dir())
}

/// The per-start config file, then the one-time steps that bake the generated
/// credentials into a new data dir (Kafka format, Neo4j initial password).
fn prepare(
    engine: Engine,
    bin_dir: &Path,
    data: &Path,
    port: u16,
    secrets: &paddock_core::secrets::Secrets,
) -> Result<()> {
    let Some((rel, text)) = catalog::config_file(engine, &data.to_string_lossy(), port) else {
        return Ok(());
    };
    let path = data.join(rel);
    std::fs::create_dir_all(path.parent().unwrap_or(data))?;
    paddock_core::secrets::write_private(&path, &paddock_core::secrets::fill(&text, secrets))
        .with_context(|| format!("writing {}", path.display()))?;
    let tool = |names: &[&str]| {
        names
            .iter()
            .map(|n| bin_dir.join(n))
            .find(|p| p.is_file())
            .with_context(|| format!("{} not found in {}", names[0], bin_dir.display()))
    };
    match engine.conn {
        Conn::Kafka if !data.join("kraft/meta.properties").is_file() => {
            let storage = tool(&["kafka-storage", "kafka-storage.sh"])?;
            let id = output(&storage, &["random-uuid"])?;
            let config = path.to_string_lossy();
            run(&storage, &["format", "-t", id.trim(), "-c", &config])
                .context("formatting Kafka storage")
        }
        Conn::Neo4j if !data.join(".password-set").is_file() => {
            let out = std::process::Command::new(tool(&["neo4j-admin"])?)
                .args(["dbms", "set-initial-password", &secrets[0]])
                .env("NEO4J_CONF", data.join("conf"))
                .output()
                .context("running neo4j-admin")?;
            if !out.status.success() {
                bail!(
                    "setting the Neo4j password failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            std::fs::write(data.join(".password-set"), "")?;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn init_instance(engine: Engine, bin_dir: &Path, data: &Path) -> Result<()> {
    let populated = std::fs::read_dir(data)
        .map(|mut d| d.next().is_some())
        .unwrap_or(false);
    if populated {
        return Ok(());
    }
    match engine.init {
        // These just need their (already-created) data dir.
        Init::None => Ok(()),
        Init::Postgres => {
            let initdb = bin_dir.join("initdb");
            run(
                &initdb,
                &[
                    "-D",
                    &data.to_string_lossy(),
                    "-U",
                    "postgres",
                    "--auth=trust",
                    "-E",
                    "UTF8",
                ],
            )
            .context("initialising PostgreSQL data dir")
        }
        Init::MysqlLike => {
            let installer = ["mariadb-install-db", "mysql_install_db"]
                .iter()
                .map(|t| bin_dir.join(t))
                .find(|p| p.is_file());
            if let Some(installer) = installer {
                run(
                    &installer,
                    &[
                        &format!("--datadir={}", data.display()),
                        "--auth-root-authentication-method=normal",
                    ],
                )
                .or_else(|_| run(&installer, &[&format!("--datadir={}", data.display())]))
                .context("initialising MariaDB/MySQL data dir")
            } else {
                let server = bin_dir.join(server_bin_name(engine, bin_dir));
                run(
                    &server,
                    &[
                        "--initialize-insecure",
                        &format!("--datadir={}", data.display()),
                    ],
                )
                .context("initialising MySQL data dir")
            }
        }
    }
}

fn spawn_server(
    engine: Engine,
    bin_dir: &Path,
    data: &Path,
    port: u16,
    name: &str,
    secrets: &paddock_core::secrets::Secrets,
) -> Result<Child> {
    let server = bin_dir.join(server_bin_name(engine, bin_dir));
    let log = log_file(name)?;
    let errlog = log.try_clone().ok();
    let data_s = data.to_string_lossy();
    let mut cmd = Command::new(&server);
    cmd.args(engine.start_args(&data_s, port).into_iter().map(|a| {
        let a = paddock_core::secrets::fill(&a, secrets);
        // A unix socket path is capped at ~103 bytes; a deep data dir (long
        // home, long instance name) would make mysqld abort at startup. Clients
        // use TCP, so a short port-keyed path in a private directory is fine.
        match a.strip_prefix("--socket=") {
            Some(p) if p.len() > 100 => match short_socket_dir() {
                Some(dir) => format!("--socket={}", dir.join(format!("{port}.sock")).display()),
                None => a,
            },
            _ => a,
        }
    }));
    cmd.envs(
        engine
            .start_env(&data_s, port)
            .into_iter()
            .map(|(k, v)| (k, paddock_core::secrets::fill(&v, secrets))),
    );
    // `kc.sh` takes whatever `java` is on PATH; launchd's has only Apple's stub.
    if engine.conn == Conn::Keycloak {
        if let Some(home) = java_home() {
            cmd.env("JAVA_HOME", home);
        }
    }
    // launchd gives the daemon no locale; Postgres then dies with "postmaster
    // became multithreaded during startup — set LC_ALL" on macOS.
    cmd.env("LC_ALL", server_locale());
    // Some engines write relative paths (logs, pid files) next to the cwd.
    cmd.current_dir(data);
    cmd.stdout(std::process::Stdio::from(log))
        .stderr(
            errlog
                .map(std::process::Stdio::from)
                .unwrap_or_else(std::process::Stdio::null),
        )
        .kill_on_drop(true);
    cmd.spawn()
        .with_context(|| format!("spawning {}", server.display()))
}

/// A short, private directory for unix sockets whose natural path is too long.
///
/// Never a bare, predictable `/tmp/<name>`: another local user could pre-create
/// it (or a symlink) and hijack or redirect the socket. This is a `0700`
/// directory owned by us, created under the per-user temp dir, and re-checked
/// on every use (not a symlink, ours, no group/other access).
#[cfg(unix)]
fn short_socket_dir() -> Option<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let uid = nix::unistd::geteuid().as_raw();
    let dir = std::env::temp_dir().join(format!("paddock-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    let ok = meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0;
    // A directory that is ours but has loose permissions can be tightened;
    // anything else (someone else's, a symlink) is refused.
    if meta.is_dir() && meta.uid() == uid && !ok {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok()?;
        return Some(dir);
    }
    ok.then_some(dir)
}

#[cfg(not(unix))]
fn short_socket_dir() -> Option<PathBuf> {
    None
}

/// A UTF-8 locale that exists on this OS, for the servers we spawn.
fn server_locale() -> &'static str {
    if cfg!(target_os = "macos") {
        "en_US.UTF-8"
    } else {
        "C.UTF-8"
    }
}

/// Which server binary name exists in this bin dir.
fn server_bin_name(engine: Engine, bin_dir: &Path) -> &'static str {
    engine
        .server_bins
        .iter()
        .copied()
        .find(|n| bin_dir.join(n).is_file())
        .unwrap_or(engine.server_bins[0])
}

fn log_file(name: &str) -> Result<std::fs::File> {
    let dir = paddock_core::paths::logs_dir(None)?;
    std::fs::create_dir_all(&dir).ok();
    std::fs::File::create(dir.join(format!("service-{name}.log"))).context("service log")
}

// ---- db client operations ----

fn db_list(engine: Engine, port: u16) -> Result<String> {
    match engine.sql {
        Some(Sql::Postgres) => {
            let psql = client(engine, "psql")?;
            output(
                &psql,
                &[
                    "-h",
                    "127.0.0.1",
                    "-p",
                    &port.to_string(),
                    "-U",
                    "postgres",
                    "-Atc",
                    "SELECT datname FROM pg_database WHERE datistemplate=false ORDER BY datname",
                ],
            )
        }
        Some(Sql::Mysql) => {
            let mysql = client(engine, "mysql")?;
            output(
                &mysql,
                &[
                    "-h",
                    "127.0.0.1",
                    "-P",
                    &port.to_string(),
                    "-uroot",
                    "-N",
                    "-e",
                    "SHOW DATABASES",
                ],
            )
        }
        None => bail!("this service has no SQL databases"),
    }
}

fn db_create(engine: Engine, port: u16, name: &str) -> Result<String> {
    valid_db_name(name)?;
    match engine.sql {
        Some(Sql::Postgres) => {
            let createdb = client(engine, "createdb")?;
            run(
                &createdb,
                &[
                    "-h",
                    "127.0.0.1",
                    "-p",
                    &port.to_string(),
                    "-U",
                    "postgres",
                    "--",
                    name,
                ],
            )?;
        }
        Some(Sql::Mysql) => {
            let mysql = client(engine, "mysql")?;
            run(
                &mysql,
                &[
                    "-h",
                    "127.0.0.1",
                    "-P",
                    &port.to_string(),
                    "-uroot",
                    "-e",
                    &format!("CREATE DATABASE `{name}`"),
                ],
            )?;
        }
        None => bail!("this service has no SQL databases"),
    }
    Ok(format!("Created database `{name}`."))
}

fn db_drop(engine: Engine, port: u16, name: &str) -> Result<String> {
    valid_db_name(name)?;
    match engine.sql {
        Some(Sql::Postgres) => {
            let dropdb = client(engine, "dropdb")?;
            run(
                &dropdb,
                &[
                    "-h",
                    "127.0.0.1",
                    "-p",
                    &port.to_string(),
                    "-U",
                    "postgres",
                    "--if-exists",
                    "--",
                    name,
                ],
            )?;
        }
        Some(Sql::Mysql) => {
            let mysql = client(engine, "mysql")?;
            run(
                &mysql,
                &[
                    "-h",
                    "127.0.0.1",
                    "-P",
                    &port.to_string(),
                    "-uroot",
                    "-e",
                    &format!("DROP DATABASE IF EXISTS `{name}`"),
                ],
            )?;
        }
        None => bail!("this service has no SQL databases"),
    }
    Ok(format!("Dropped database `{name}`."))
}

/// Back up a database to a `.sql` file (plain SQL dump). Defaults the path to
/// `~/.paddock/backups/<engine>-<db>.sql` when none is given.
fn db_backup_in(
    engine: Engine,
    port: u16,
    db: &str,
    file: Option<&str>,
    bin_dir: Option<&Path>,
) -> Result<String> {
    db_backup_opts(engine, port, db, file, bin_dir, false)
}

/// `db_backup_in`, optionally schema-only (`pg_dump --schema-only`, `mysqldump --no-data`).
fn db_backup_opts(
    engine: Engine,
    port: u16,
    db: &str,
    file: Option<&str>,
    bin_dir: Option<&Path>,
    schema_only: bool,
) -> Result<String> {
    valid_db_name(db)?;
    let out_path = match file {
        Some(f) => PathBuf::from(f),
        None => backups_subdir("")?.join(format!("{}-{db}.sql", engine.name)),
    };
    let extra: &[&str] = match (schema_only, engine.sql) {
        (false, _) => &[],
        (true, Some(Sql::Postgres)) => &["--schema-only"],
        (true, _) => &["--no-data"],
    };
    dump_to(engine, port, db, &out_path, bin_dir, extra)?;
    let size = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    Ok(format!(
        "Backed up `{db}` to {} ({} KB).",
        out_path.display(),
        size / 1024
    ))
}

/// Run `pg_dump`/`mysqldump` into `out_path`; a failed dump leaves no file.
/// `db` is already validated (a plain name, or a safe parked-branch identifier).
fn dump_to(
    engine: Engine,
    port: u16,
    db: &str,
    out_path: &Path,
    bin_dir: Option<&Path>,
    extra: &[&str],
) -> Result<()> {
    let (tool, args): (&str, Vec<String>) = match engine.sql {
        Some(Sql::Postgres) => (
            "pg_dump",
            vec![
                "-h".into(),
                "127.0.0.1".into(),
                "-p".into(),
                port.to_string(),
                "-U".into(),
                "postgres".into(),
                "--".into(),
                db.into(),
            ],
        ),
        Some(Sql::Mysql) => (
            "mysqldump",
            vec![
                "-h".into(),
                "127.0.0.1".into(),
                "-P".into(),
                port.to_string(),
                "-uroot".into(),
                "--".into(),
                db.into(),
            ],
        ),
        None => bail!("backup not supported for this service"),
    };
    let mut all: Vec<String> = extra.iter().map(|s| s.to_string()).collect();
    all.extend(args);
    let args = all;
    let bin = client_in(engine, bin_dir, tool)?;
    // Stream straight to the file: a dump can be far bigger than memory.
    let out_file = paddock_core::paths::create_private(out_path)
        .with_context(|| format!("writing {}", out_path.display()))?;
    let dump = std::process::Command::new(&bin)
        .args(&args)
        .stdout(out_file)
        .stderr(std::process::Stdio::piped())
        .output()
        .with_context(|| format!("running {tool}"))?;
    if !dump.status.success() {
        let _ = std::fs::remove_file(out_path);
        bail!(
            "{tool} failed: {}",
            String::from_utf8_lossy(&dump.stderr).trim()
        );
    }
    Ok(())
}

// ---- safety backups before anything destructive ----

/// A private folder under `~/.paddock/backups`.
fn backups_subdir(kind: &str) -> Result<PathBuf> {
    Ok(paddock_core::paths::private_backup_dir(None, kind)?)
}

fn unique_in(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let stem = format!("{stem}-{}", paddock_core::snapshot::now_unix());
    let mut path = dir.join(format!("{stem}{ext}"));
    let mut n = 1;
    while path.exists() {
        n += 1;
        path = dir.join(format!("{stem}-{n}{ext}"));
    }
    path
}

/// Dump `db` before it is dropped or overwritten. `None` when there is no such
/// database. An error here must stop the caller: nothing is destroyed unbacked.
/// The returned text says where the dump is and how to load it back.
fn safety_backup(
    engine: Engine,
    port: u16,
    db: &str,
    bin_dir: Option<&Path>,
) -> Result<Option<String>> {
    let backup = || -> Result<Option<String>> {
        let (exists, extra): (bool, &[&str]) = match engine.sql {
            Some(Sql::Postgres) => (pg_db_exists(port, db)?, &[]),
            Some(Sql::Mysql) => (my_db_exists(port, db)?, &["--routines", "--events"]),
            None => return Ok(None),
        };
        if !exists {
            return Ok(None);
        }
        // `shop@feature/x` can't be a `db restore` target; offer a plain name.
        let plain: String = db
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let path = unique_in(
            &backups_subdir("auto")?,
            &format!("{}-{port}-{plain}", engine.name),
            ".sql",
        );
        dump_to(engine, port, db, &path, bin_dir, extra)?;
        Ok(Some(format!(
            "Backup of `{db}`: {}\nTo get it back: paddock db restore {plain} --engine {} --port {port} --file '{}'",
            path.display(),
            engine.name,
            path.display()
        )))
    };
    backup().with_context(|| format!("backing up `{db}` failed, so nothing was changed"))
}

/// Move a purged instance's folder into the backups (a rename: it is the exact
/// data, costs no extra space and either happens completely or not at all).
fn set_aside(name: &str, dir: &Path, inst: Option<&ServiceInstance>) -> Result<String> {
    let nothing = "so nothing was deleted";
    let dest = unique_in(
        &backups_subdir("purged")
            .with_context(|| format!("backing up `{name}` failed, {nothing}"))?,
        name,
        "",
    );
    std::fs::rename(dir, &dest).with_context(|| {
        format!(
            "backing up {} to {} failed, {nothing}",
            dir.display(),
            dest.display()
        )
    })?;
    let create = match inst {
        Some(i) => format!(
            "paddock service create {name} --engine {} --version {} --port {}",
            i.engine, i.version, i.port
        ),
        None => format!("paddock service create {name} --engine <engine> --version <version>"),
    };
    Ok(format!(
        "Its data was moved to {} (it still uses disk space; `paddock cleanup` removes old backups).\nTo get it back: mv '{}' '{}' && {create}",
        dest.display(),
        dest.display(),
        dir.display()
    ))
}

fn with_note(done: String, note: Option<String>) -> String {
    match note {
        Some(n) => format!("{done}\n{n}"),
        None => done,
    }
}

fn require_scratch(db: &str) -> Result<()> {
    use paddock_core::dbshare as d;
    if d::is_test_db(db) || d::is_export_tmp(db) {
        return Ok(());
    }
    bail!("`{db}` is not a test or export database; use the normal drop/restore, which backs it up")
}

fn db_backup(engine: Engine, port: u16, db: &str, file: Option<&str>) -> Result<String> {
    db_backup_in(engine, port, db, file, None)
}

/// Restore a database from a `.sql` dump (creates the DB if needed).
fn db_restore_in(
    engine: Engine,
    port: u16,
    db: &str,
    file: &str,
    bin_dir: Option<&Path>,
) -> Result<String> {
    valid_db_name(db)?;
    let sql = std::fs::File::open(file).with_context(|| format!("reading {file}"))?;
    // Ensure the target database exists.
    let _ = db_create(engine, port, db);

    let (tool, args): (&str, Vec<String>) = match engine.sql {
        Some(Sql::Postgres) => (
            "psql",
            vec![
                // No ~/.psqlrc, and stop at the first error so a bad statement never lets later lines run.
                "-X".into(),
                "-v".into(),
                "ON_ERROR_STOP=1".into(),
                "-h".into(),
                "127.0.0.1".into(),
                "-p".into(),
                port.to_string(),
                "-U".into(),
                "postgres".into(),
                "-d".into(),
                db.into(),
            ],
        ),
        Some(Sql::Mysql) => (
            "mysql",
            vec![
                "-h".into(),
                "127.0.0.1".into(),
                "-P".into(),
                port.to_string(),
                "-uroot".into(),
                format!("--database={db}"),
            ],
        ),
        None => bail!("restore not supported for this service"),
    };
    let bin = client_in(engine, bin_dir, tool)?;
    let child = std::process::Command::new(&bin)
        .args(&args)
        .stdin(sql)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| format!("running {tool}"))?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "{tool} restore failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(format!("Restored `{db}` from {file}."))
}

fn db_restore(engine: Engine, port: u16, db: &str, file: &str) -> Result<String> {
    db_restore_in(engine, port, db, file, None)
}

/// `DEFINER=` clauses name accounts a limited user may not impersonate. Only
/// schema lines are touched, never data.
fn strip_definers(sql: &str) -> String {
    sql.split_inclusive('\n')
        .map(|line| {
            if !(line.starts_with("CREATE ") || line.starts_with("/*!5")) {
                return line.to_string();
            }
            let Some(i) = line.find("DEFINER=`") else {
                return line.to_string();
            };
            // DEFINER=`user`@`host`: four backticks.
            match line[i..].match_indices('`').nth(3) {
                Some((end, _)) => format!("{}{}", &line[..i], &line[i + end + 1..]),
                None => line.to_string(),
            }
        })
        .collect()
}

/// One per database name, short enough for MySQL's 32 characters.
fn limited_user(db: &str) -> String {
    format!(
        "pdk_{}",
        &paddock_core::snapshot::sha256_hex(db.as_bytes())[..24]
    )
}

/// Load a dump that came from outside: screened for client commands, into a
/// database that must not exist yet, by a new user that owns only that database.
/// Returns `user password`: the app must connect as that user, because triggers,
/// views and functions in the data run with the rights of whoever uses them.
fn db_restore_limited(engine: Engine, port: u16, db: &str, file: &str) -> Result<String> {
    valid_db_name(db)?;
    let sql = std::fs::read_to_string(file).with_context(|| format!("reading {file}"))?;
    let pg = match engine.sql {
        Some(Sql::Postgres) => true,
        Some(Sql::Mysql) => false,
        None => bail!("restore not supported for this service"),
    };
    let screened = if pg {
        paddock_core::dbshare::scan_dump(sql.as_bytes())
    } else {
        paddock_core::dbshare::scan_mysql_dump(sql.as_bytes())
    };
    if let Err(why) = screened {
        bail!("refusing to load this dump: {why}");
    }
    let user = limited_user(db);
    let mut raw = [0u8; 18];
    getrandom::getrandom(&mut raw).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    let password: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let tool = client(engine, if pg { "psql" } else { "mysql" })?;
    let port_s = port.to_string();
    let feed = |args: &[&str], input: &str| -> Result<()> {
        use std::io::Write;
        let mut child = std::process::Command::new(&tool)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        let out = std::thread::scope(|s| {
            // The client may stop reading at its first error.
            s.spawn(move || stdin.write_all(input.as_bytes()));
            child.wait_with_output()
        })?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    };
    if pg {
        let admin = |q: &str| pg_admin(port, q);
        if pg_db_exists(port, db)? {
            bail!("`{db}` already exists");
        }
        // No `IF NOT EXISTS`: a role that is already there is never reused.
        admin(&format!(
            "CREATE ROLE \"{user}\" LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS PASSWORD '{password}'"
        ))
        .with_context(|| format!("creating the role for `{db}` (if left from an earlier import: DROP ROLE \"{user}\")"))?;
        if let Err(e) = admin(&format!("CREATE DATABASE \"{db}\" OWNER \"{user}\"")) {
            let _ = admin(&format!("DROP ROLE \"{user}\""));
            return Err(e);
        }
        let loaded = feed(
            &[
                "-X",
                "-q",
                "-v",
                "ON_ERROR_STOP=1",
                "-h",
                "127.0.0.1",
                "-p",
                &port_s,
                "-U",
                &user,
                "-d",
                db,
            ],
            &sql,
        );
        if loaded.is_err() {
            let _ = admin(&format!("DROP DATABASE \"{db}\""));
            let _ = admin(&format!("DROP ROLE \"{user}\""));
        }
        loaded?;
    } else {
        let admin = |q: &str| feed(&["-h", "127.0.0.1", "-P", &port_s, "-uroot"], q);
        // No `IF NOT EXISTS`: an existing database or user stops us here.
        admin(&format!("CREATE DATABASE `{db}`;"))?;
        let account = format!("'{user}'@'127.0.0.1', '{user}'@'localhost'");
        let create = format!(
            "CREATE USER '{user}'@'127.0.0.1' IDENTIFIED BY '{password}', '{user}'@'localhost' IDENTIFIED BY '{password}';"
        );
        if let Err(e) = admin(&create) {
            let _ = admin(&format!("DROP DATABASE `{db}`;"));
            return Err(e).with_context(|| {
                format!("creating the user for `{db}` (if left from an earlier import: DROP USER {account})")
            });
        }
        let grant = db.replace('_', "\\_");
        let loaded = admin(&format!("GRANT ALL ON `{grant}`.* TO {account};")).and_then(|()| {
            // Triggers from a non-SUPER user need this when binary logging is on.
            // Server-wide, so it is put back afterwards.
            let was = std::process::Command::new(&tool)
                .args(["-h", "127.0.0.1", "-P", &port_s, "-uroot", "-N", "-B", "-e"])
                .arg("SELECT @@GLOBAL.log_bin_trust_function_creators")
                .output()
                .is_ok_and(|o| o.stdout.starts_with(b"1"));
            let _ = admin("SET GLOBAL log_bin_trust_function_creators = 1;");
            let loaded = feed(
                &[
                    "--binary-mode",
                    "--local-infile=0",
                    "--protocol=TCP",
                    "-h",
                    "127.0.0.1",
                    "-P",
                    &port_s,
                    "-u",
                    &user,
                    // Local, throwaway-grade secret, visible in argv only while loading.
                    &format!("--password={password}"),
                    db,
                ],
                &strip_definers(&sql),
            );
            if !was {
                let _ = admin("SET GLOBAL log_bin_trust_function_creators = 0;");
            }
            loaded
        });
        if loaded.is_err() {
            let _ = admin(&format!("DROP DATABASE `{db}`;"));
            let _ = admin(&format!("DROP USER {account};"));
        }
        loaded?;
    }
    Ok(format!("{user} {password}"))
}

/// Restore a dump so a bad dump can't leave a half-loaded live database.
///
/// Postgres: load into `<db>_pdk_tmp` with `ON_ERROR_STOP`, then swap by catalog
/// rename (live -> `_pdk_old`, tmp -> live) and drop the old one. A failed load
/// drops the temp database and the live one is never touched. MySQL/MariaDB
/// have no database rename, so they reload in place (the CLI takes a
/// pre-restore snapshot first; that is the safety net).
fn db_restore_swap(engine: Engine, port: u16, db: &str, file: &str) -> Result<String> {
    valid_db_name(db)?;
    if !matches!(engine.sql, Some(Sql::Postgres)) {
        return db_restore(engine, port, db, file);
    }
    let tmp = format!("{db}_pdk_tmp");
    let old = format!("{db}_pdk_old");
    let _ = pg_ident(&tmp)?;
    let _ = pg_ident(&old)?;
    if pg_db_exists(port, &tmp)? {
        pg_terminate(port, &tmp)?;
        pg_admin(port, &format!("DROP DATABASE \"{tmp}\""))?;
    }
    pg_admin(port, &format!("CREATE DATABASE \"{tmp}\""))?;
    let psql = client(engine, "psql")?;
    let out = std::process::Command::new(&psql)
        .args([
            "-h",
            "127.0.0.1",
            "-p",
            &port.to_string(),
            "-U",
            "postgres",
            "-v",
            "ON_ERROR_STOP=1",
            "-q",
            "-d",
            &tmp,
            "-f",
            file,
        ])
        .stdout(std::process::Stdio::null())
        .output()
        .with_context(|| format!("running {}", psql.display()))?;
    if !out.status.success() {
        let _ = pg_admin(port, &format!("DROP DATABASE IF EXISTS \"{tmp}\""));
        bail!(
            "restore failed, `{db}` untouched: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let had_live = pg_db_exists(port, db)?;
    if had_live {
        pg_terminate(port, db)?;
        if pg_db_exists(port, &old)? {
            pg_admin(port, &format!("DROP DATABASE \"{old}\""))?;
        }
        pg_admin(
            port,
            &format!("ALTER DATABASE \"{db}\" RENAME TO \"{old}\""),
        )?;
    }
    pg_terminate(port, &tmp)?;
    if let Err(e) = pg_admin(
        port,
        &format!("ALTER DATABASE \"{tmp}\" RENAME TO \"{db}\""),
    ) {
        if had_live {
            let _ = pg_admin(
                port,
                &format!("ALTER DATABASE \"{old}\" RENAME TO \"{db}\""),
            );
        }
        return Err(e);
    }
    if had_live {
        let _ = pg_admin(port, &format!("DROP DATABASE IF EXISTS \"{old}\""));
    }
    Ok(format!(
        "Restored `{db}` from {file} (loaded into a temp database, then swapped in)."
    ))
}

/// Dump `db` to `file` without going through a `Services` handle (for the
/// scheduled snapshot job, which must not hold the services lock during a dump).
pub(crate) fn dump_database(engine: &str, port: Option<u16>, db: &str, file: &str) -> Result<()> {
    let e = engine_by_name(engine).with_context(|| format!("unknown db engine {engine}"))?;
    let port = port.unwrap_or(e.default_port);
    if !port_open(port) {
        bail!("nothing is listening on {engine} port {port}");
    }
    db_backup(e, port, db, Some(file)).map(|_| ())
}

/// Load a dump into `db` (swap-style on Postgres, in place on MySQL) without the IPC hop.
pub(crate) fn restore_database(
    engine: &str,
    port: Option<u16>,
    db: &str,
    file: &str,
) -> Result<String> {
    let e = engine_by_name(engine).with_context(|| format!("unknown db engine {engine}"))?;
    let port = port.unwrap_or(e.default_port);
    if !port_open(port) {
        bail!("nothing is listening on {engine} port {port}");
    }
    db_restore_swap(e, port, db, file)
}

/// The default port of an engine named in a `paddock.toml` `services` list.
pub(crate) fn default_port_of(engine: &str) -> Option<u16> {
    engine_by_name(engine).map(|e| e.default_port)
}

// ---- branch-aware databases (Postgres) ----
//
// The scheme (see paddock_core::branchdb): the base database always holds the
// checked-out branch's data; other branches are parked as `<base>@<branch>`.
// A switch is two catalog renames (~100ms); only a branch's first visit pays
// a `CREATE DATABASE ... TEMPLATE` copy (~2.5s per 250MB, measured).

/// Run one SQL statement against the maintenance DB, returning stdout.
fn pg_admin(port: u16, sql: &str) -> Result<String> {
    let psql = client(
        catalog::find("postgres").context("postgres missing from catalog")?,
        "psql",
    )?;
    let out = std::process::Command::new(&psql)
        .args([
            "-h",
            "127.0.0.1",
            "-p",
            &port.to_string(),
            "-U",
            "postgres",
            "-v",
            "ON_ERROR_STOP=1",
            "-d",
            "postgres",
            "-Atc",
            sql,
        ])
        .output()
        .with_context(|| format!("running {}", psql.display()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        bail!(
            "psql failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }
}

/// pgvector, per database: enable it (`CREATE EXTENSION`) or report on it.
fn pg_vector(e: Engine, port: u16, db: &str, enable: bool) -> Result<String> {
    if e.conn != Conn::Pgsql {
        bail!(
            "pgvector is a PostgreSQL extension, not available on {}",
            e.name
        );
    }
    valid_db_name(db)?;
    let psql = |sql: &str| -> Result<String> {
        let out = std::process::Command::new(client(e, "psql")?)
            .args(["-X", "-q", "-t", "-A", "-v", "ON_ERROR_STOP=1"])
            .args(["-h", "127.0.0.1", "-p"])
            .arg(port.to_string())
            .args(["-U", "postgres", "-d", db, "-c", sql])
            .output()
            .context("running psql")?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let installed = psql("SELECT extversion FROM pg_extension WHERE extname='vector'")?;
    if !installed.is_empty() {
        return Ok(format!("pgvector {installed} is enabled in `{db}`."));
    }
    if psql("SELECT 1 FROM pg_available_extensions WHERE name='vector'")?.is_empty() {
        bail!(
            "this PostgreSQL server has no pgvector. `brew install pgvector` builds it for \
             some Homebrew PostgreSQL versions; restart the server afterwards."
        );
    }
    if !enable {
        return Ok(format!("pgvector is available but not enabled in `{db}`."));
    }
    psql("CREATE EXTENSION IF NOT EXISTS vector")?;
    Ok(format!("Enabled pgvector in `{db}`."))
}

fn pg_db_exists(port: u16, name: &str) -> Result<bool> {
    Ok(pg_admin(
        port,
        &format!("SELECT 1 FROM pg_database WHERE datname = '{name}'"),
    )? == "1")
}

/// Kick every session off a database so it can be renamed or templated.
/// In a dev environment this is safe: php-fpm reconnects on the next request.
fn pg_terminate(port: u16, name: &str) -> Result<()> {
    pg_admin(
        port,
        &format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = '{name}' AND pid <> pg_backend_pid()"
        ),
    )?;
    Ok(())
}

/// Guard every name headed into SQL. All callers pass through here.
fn pg_ident(name: &str) -> Result<&str> {
    if paddock_core::branchdb::safe_identifier(name) {
        Ok(name)
    } else {
        bail!("unusable database identifier: {name}")
    }
}

/// Ensure the base database exists (for attach). Returns true if created.
pub fn pg_ensure_db(port: u16, base: &str) -> Result<bool> {
    let base = pg_ident(base)?;
    if pg_db_exists(port, base)? {
        return Ok(false);
    }
    pg_admin(port, &format!("CREATE DATABASE \"{base}\""))?;
    Ok(true)
}

/// Move the live database from branch `from` to branch `to`.
///
/// The base is renamed to park `from`'s data; `to`'s parked data is renamed
/// into place when it exists, else cloned from `from` (a new branch starts
/// from the state you left — matching how the code diverged).
pub fn pg_branch_switch(port: u16, base: &str, from: &str, to: &str) -> Result<String> {
    let base = pg_ident(base)?;
    let park_from = paddock_core::branchdb::branch_db_name(base, from);
    let park_to = paddock_core::branchdb::branch_db_name(base, to);
    let (park_from, park_to) = (pg_ident(&park_from)?, pg_ident(&park_to)?);

    if !pg_db_exists(port, base)? {
        bail!("database `{base}` does not exist — create it (or run migrations) first");
    }

    // Park the live data under its branch. A parked copy of `from` can already
    // exist after an interrupted switch; the live base is the fresher truth.
    pg_terminate(port, base)?;
    if pg_db_exists(port, park_from)? {
        pg_admin(port, &format!("DROP DATABASE \"{park_from}\""))?;
    }
    pg_admin(
        port,
        &format!("ALTER DATABASE \"{base}\" RENAME TO \"{park_from}\""),
    )?;

    // Bring `to`'s data live: instant rename when the branch was visited
    // before, one-time template copy when it's new.
    let created = if pg_db_exists(port, park_to)? {
        pg_terminate(port, park_to)?;
        pg_admin(
            port,
            &format!("ALTER DATABASE \"{park_to}\" RENAME TO \"{base}\""),
        )?;
        false
    } else {
        pg_admin(
            port,
            &format!("CREATE DATABASE \"{base}\" TEMPLATE \"{park_from}\""),
        )?;
        true
    };

    Ok(if created {
        format!("`{base}` now tracks `{to}` (new branch — cloned from `{from}`).")
    } else {
        format!("`{base}` now tracks `{to}` (swapped, `{from}` parked).")
    })
}

/// Parked branch databases for a base, as `branch<TAB>size` lines.
pub fn pg_branch_list(port: u16, base: &str) -> Result<Vec<String>> {
    let base = pg_ident(base)?;
    // Escape LIKE wildcards in the base name (`my_app` contains `_`).
    let pattern = base
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let out = pg_admin(
        port,
        &format!(
            "SELECT datname || E'\\t' || pg_size_pretty(pg_database_size(datname)) \
         FROM pg_database WHERE datname LIKE '{pattern}@%' ESCAPE '\\' ORDER BY datname"
        ),
    )?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let (db, size) = l.split_once('\t')?;
            let branch = paddock_core::branchdb::branch_of_db(base, db)?;
            Some(format!("{branch}\t{size}"))
        })
        .collect())
}

/// Drop one parked branch database. Refuses the live base by construction
/// (only `<base>@<branch>` names are ever dropped).
pub fn pg_branch_drop(port: u16, base: &str, branch: &str) -> Result<String> {
    let base = pg_ident(base)?;
    let park = paddock_core::branchdb::branch_db_name(base, branch);
    let park = pg_ident(&park)?;
    if !pg_db_exists(port, park)? {
        return Ok(format!("no parked database for branch `{branch}`."));
    }
    pg_terminate(port, park)?;
    pg_admin(port, &format!("DROP DATABASE \"{park}\""))?;
    Ok(format!("Dropped parked database for `{branch}`."))
}

/// Drop every parked `<base>@…` database whose name isn't in `keep` (the
/// parked names of branches that still exist). Returns the dropped names.
pub fn pg_branch_prune(
    port: u16,
    base: &str,
    keep: &std::collections::HashSet<String>,
) -> Result<Vec<String>> {
    let base = pg_ident(base)?;
    let pattern = base
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let out = pg_admin(port, &format!(
        "SELECT datname FROM pg_database WHERE datname LIKE '{pattern}@%' ESCAPE '\\' ORDER BY datname"
    ))?;
    let mut dropped = Vec::new();
    for db in out
        .lines()
        .map(str::trim)
        .filter(|d| !d.is_empty() && !keep.contains(*d))
    {
        let db = pg_ident(db)?;
        branch_backup(port, db)?;
        pg_terminate(port, db)?;
        pg_admin(port, &format!("DROP DATABASE \"{db}\""))?;
        dropped.push(db.to_string());
    }
    Ok(dropped)
}

// ---- branch-aware databases (MySQL / MariaDB) ----
//
// MySQL has no database rename, but `RENAME TABLE` moves tables between
// databases as a metadata-only operation, so a switch is: move the live tables
// into the parked database, move the target's tables in. Only a branch's first
// visit pays a dump/restore copy.
// ponytail: base tables only — views, triggers and routines stay behind in the
// live database; extend the move if a project's branches diverge on those.

/// Which engine answers on `port`. MySQL/MariaDB speak first (a handshake whose
/// 5th byte is protocol version 10); Postgres waits for the client. No stored
/// engine, so existing `branch_db` config keeps working unchanged.
fn is_mysql(port: u16) -> bool {
    use std::io::Read;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut s) =
        std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300))
    else {
        return false;
    };
    s.set_read_timeout(Some(std::time::Duration::from_millis(300)))
        .ok();
    let mut buf = [0u8; 5];
    matches!(s.read_exact(&mut buf), Ok(()) if buf[4] == 10)
}

fn mysql_def() -> Result<Engine> {
    catalog::find("mysql").context("mysql missing from catalog")
}

fn my_ident(name: &str) -> Result<&str> {
    if paddock_core::branchdb::safe_identifier(name) && !name.contains('`') {
        Ok(name)
    } else {
        bail!("unusable database identifier: {name}")
    }
}

fn my_admin(port: u16, sql: &str) -> Result<String> {
    let mysql = client(mysql_def()?, "mysql")?;
    let out = std::process::Command::new(&mysql)
        .args([
            "-h",
            "127.0.0.1",
            "-P",
            &port.to_string(),
            "-uroot",
            "-N",
            "-B",
            "-e",
            sql,
        ])
        .output()
        .with_context(|| format!("running {}", mysql.display()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        bail!(
            "mysql failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }
}

fn my_db_exists(port: u16, name: &str) -> Result<bool> {
    Ok(!my_admin(
        port,
        &format!("SELECT 1 FROM information_schema.schemata WHERE schema_name = '{name}'"),
    )?
    .is_empty())
}

/// Move every base table from one database to another in a single statement
/// (foreign keys across the move stay valid when renamed together).
fn my_move_tables(port: u16, from: &str, to: &str) -> Result<()> {
    let tables = my_admin(
        port,
        &format!(
            "SELECT table_name FROM information_schema.tables \
         WHERE table_schema = '{from}' AND table_type = 'BASE TABLE'"
        ),
    )?;
    let pairs: Vec<String> = tables
        .lines()
        .filter(|t| !t.is_empty() && !t.contains('`'))
        .map(|t| format!("`{from}`.`{t}` TO `{to}`.`{t}`"))
        .collect();
    if pairs.is_empty() {
        return Ok(());
    }
    my_admin(
        port,
        &format!(
            "SET foreign_key_checks = 0; RENAME TABLE {}",
            pairs.join(", ")
        ),
    )
    .map(|_| ())
}

/// Copy a whole database with mysqldump | mysql (first visit to a branch).
fn my_copy_db(port: u16, from: &str, to: &str) -> Result<()> {
    my_admin(port, &format!("CREATE DATABASE `{to}`"))?;
    let p = port.to_string();
    let mut dump = std::process::Command::new(client(mysql_def()?, "mysqldump")?)
        .args(["-h", "127.0.0.1", "-P", &p, "-uroot", "--", from])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("running mysqldump")?;
    let load = std::process::Command::new(client(mysql_def()?, "mysql")?)
        .args(["-h", "127.0.0.1", "-P", &p, "-uroot", "--", to])
        .stdin(dump.stdout.take().context("no dump stdout")?)
        .output()
        .context("running mysql")?;
    let dumped = dump.wait_with_output()?;
    if !dumped.status.success() {
        bail!(
            "mysqldump failed: {}",
            String::from_utf8_lossy(&dumped.stderr).trim()
        );
    }
    if !load.status.success() {
        bail!(
            "loading the copy failed: {}",
            String::from_utf8_lossy(&load.stderr).trim()
        );
    }
    Ok(())
}

fn my_branch_switch(port: u16, base: &str, from: &str, to: &str) -> Result<String> {
    let base = my_ident(base)?;
    let park_from = paddock_core::branchdb::branch_db_name(base, from);
    let park_to = paddock_core::branchdb::branch_db_name(base, to);
    let (park_from, park_to) = (my_ident(&park_from)?, my_ident(&park_to)?);
    if !my_db_exists(port, base)? {
        bail!("database `{base}` does not exist — create it (or run migrations) first");
    }
    // Copy first: nothing destructive happens if the clone fails.
    let created = !my_db_exists(port, park_to)?;
    if created {
        my_copy_db(port, base, park_to)?;
    }
    my_admin(
        port,
        &format!("DROP DATABASE IF EXISTS `{park_from}`; CREATE DATABASE `{park_from}`"),
    )?;
    my_move_tables(port, base, park_from)?;
    my_move_tables(port, park_to, base)?;
    my_admin(port, &format!("DROP DATABASE IF EXISTS `{park_to}`"))?;
    Ok(if created {
        format!("`{base}` now tracks `{to}` (new branch — cloned from `{from}`).")
    } else {
        format!("`{base}` now tracks `{to}` (swapped, `{from}` parked).")
    })
}

/// Parked `<base>@…` databases as `(database, bytes)`.
fn my_parked(port: u16, base: &str) -> Result<Vec<(String, u64)>> {
    let base = my_ident(base)?;
    let out = my_admin(
        port,
        "SELECT s.schema_name, COALESCE(SUM(t.data_length + t.index_length), 0) \
        FROM information_schema.schemata s LEFT JOIN information_schema.tables t \
        ON t.table_schema = s.schema_name GROUP BY s.schema_name ORDER BY s.schema_name",
    )?;
    let prefix = format!("{base}@");
    Ok(out
        .lines()
        .filter_map(|l| {
            let (db, bytes) = l.split_once('\t')?;
            db.starts_with(&prefix)
                .then(|| (db.to_string(), bytes.parse().unwrap_or(0)))
        })
        .collect())
}

fn pretty_bytes(b: u64) -> String {
    match b {
        0..=1023 => format!("{b} bytes"),
        1024..=1048575 => format!("{} kB", b / 1024),
        1048576..=1073741823 => format!("{} MB", b / 1048576),
        _ => format!("{} GB", b / 1073741824),
    }
}

// ---- engine-neutral entry points used by branchdb.rs ----

pub fn bdb_ensure_db(port: u16, base: &str) -> Result<bool> {
    if !is_mysql(port) {
        return pg_ensure_db(port, base);
    }
    let base = my_ident(base)?;
    if my_db_exists(port, base)? {
        return Ok(false);
    }
    my_admin(port, &format!("CREATE DATABASE `{base}`"))?;
    Ok(true)
}

pub fn bdb_branch_switch(port: u16, base: &str, from: &str, to: &str) -> Result<String> {
    if is_mysql(port) {
        my_branch_switch(port, base, from, to)
    } else {
        pg_branch_switch(port, base, from, to)
    }
}

pub fn bdb_branch_list(port: u16, base: &str) -> Result<Vec<String>> {
    if !is_mysql(port) {
        return pg_branch_list(port, base);
    }
    Ok(my_parked(port, base)?
        .into_iter()
        .filter_map(|(db, bytes)| {
            Some(format!(
                "{}\t{}",
                paddock_core::branchdb::branch_of_db(base, &db)?,
                pretty_bytes(bytes)
            ))
        })
        .collect())
}

/// Back up a parked branch database before it is dropped.
fn branch_backup(port: u16, db: &str) -> Result<Option<String>> {
    let name = if is_mysql(port) { "mysql" } else { "postgres" };
    let engine = catalog::find(name).context("engine missing from catalog")?;
    safety_backup(engine, port, db, None)
}

pub fn bdb_branch_drop(port: u16, base: &str, branch: &str) -> Result<String> {
    let park = paddock_core::branchdb::branch_db_name(base, branch);
    let kept = branch_backup(port, pg_ident(&park)?)?;
    if !is_mysql(port) {
        return pg_branch_drop(port, base, branch).map(|d| with_note(d, kept));
    }
    let park = paddock_core::branchdb::branch_db_name(my_ident(base)?, branch);
    let park = my_ident(&park)?;
    if !my_db_exists(port, park)? {
        return Ok(format!("no parked database for branch `{branch}`."));
    }
    my_admin(port, &format!("DROP DATABASE `{park}`"))?;
    Ok(with_note(
        format!("Dropped parked database for `{branch}`."),
        kept,
    ))
}

pub fn bdb_branch_prune(
    port: u16,
    base: &str,
    keep: &std::collections::HashSet<String>,
) -> Result<Vec<String>> {
    if !is_mysql(port) {
        return pg_branch_prune(port, base, keep);
    }
    let mut dropped = Vec::new();
    for (db, _) in my_parked(port, base)?
        .into_iter()
        .filter(|(d, _)| !keep.contains(d))
    {
        branch_backup(port, my_ident(&db)?)?;
        my_admin(port, &format!("DROP DATABASE `{db}`"))?;
        dropped.push(db);
    }
    Ok(dropped)
}

pub fn bdb_db_size(port: u16, name: &str) -> Result<String> {
    if !is_mysql(port) {
        return pg_db_size(port, name);
    }
    let name = my_ident(name)?;
    let bytes = my_admin(port, &format!(
        "SELECT COALESCE(SUM(data_length + index_length), 0) FROM information_schema.tables WHERE table_schema = '{name}'"
    ))?;
    Ok(pretty_bytes(bytes.parse().unwrap_or(0)))
}

/// The size of one database, human-formatted (for `branches` output).
pub fn pg_db_size(port: u16, name: &str) -> Result<String> {
    let name = pg_ident(name)?;
    pg_admin(
        port,
        &format!("SELECT pg_size_pretty(pg_database_size('{name}'))"),
    )
}

fn client(engine: Engine, tool: &str) -> Result<PathBuf> {
    client_in(engine, None, tool)
}

/// A client tool, preferring `bin_dir` (an instance's own version, so a dump
/// is made by the `pg_dump` that matches the server) over any other install.
fn client_in(engine: Engine, bin_dir: Option<&Path>, tool: &str) -> Result<PathBuf> {
    if let Some(cand) = bin_dir.map(|d| d.join(tool)).filter(|c| c.is_file()) {
        return Ok(cand);
    }
    for dir in engine_bin_dirs(engine) {
        let cand = dir.join(tool);
        if cand.is_file() {
            return Ok(cand);
        }
    }
    which(tool).with_context(|| format!("{tool} not found (install it or DBngin's client tools)"))
}

fn valid_name(name: &str) -> Result<()> {
    if !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Ok(())
    } else {
        bail!("instance name must be alphanumeric/-/_: {name}")
    }
}

fn valid_db_name(name: &str) -> Result<()> {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(())
    } else {
        bail!("database name must be alphanumeric/underscore: {name}")
    }
}

fn run(program: &Path, args: &[&str]) -> Result<()> {
    let out = std::process::Command::new(program)
        .args(args)
        .env("LC_ALL", server_locale())
        .output()
        .with_context(|| format!("running {}", program.display()))?;
    if out.status.success() {
        Ok(())
    } else {
        bail!(
            "{} failed: {}",
            program.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }
}

fn output(program: &Path, args: &[&str]) -> Result<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("running {}", program.display()))?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(if s.is_empty() { "(none)".into() } else { s })
    } else {
        bail!(
            "{} failed: {}",
            program.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }
}

use paddock_core::tools::which;

#[cfg(test)]
mod read_only_tests {
    use super::read_only_check as ok;
    #[test]
    fn allows_plain_reads() {
        assert!(ok("SELECT * FROM users LIMIT 5;").is_ok());
        assert!(ok("  with a as (select 1) select * from a").is_ok());
        assert!(ok("show tables").is_ok());
    }
    #[test]
    fn blocks_escapes_and_writes() {
        for q in [
            "\\! id",
            "select 1; \\! id",
            "select 1\n\\! id",
            "system id",
            "delete from t",
            "select 1; drop table t",
            "select set_config('default_transaction_read_only','off',false)",
            "select pg_read_file('/etc/passwd')",
            "select lo_import('/etc/passwd')",
            "select load_file('/etc/passwd')",
            "select 1 into outfile '/tmp/x'",
            "/* x */ select 1",
            "copy t to program 'id'",
        ] {
            assert!(ok(q).is_err(), "should reject: {q}");
        }
    }
}

#[cfg(test)]
mod instance_tests {
    use super::*;

    #[test]
    fn clickhouse_argv_is_read_only_and_bounded() {
        let a = ch_args(
            9001,
            "logs",
            "select 1",
            std::time::Duration::from_secs(10),
            4096,
        );
        assert_eq!(a[0], "client");
        for want in [
            "--readonly=1",
            "--max_execution_time=10",
            "--max_result_bytes=4096",
            "--result_overflow_mode=break",
            "--format=CSVWithNames",
        ] {
            assert!(a.iter().any(|x| x == want), "{want}");
        }
        assert_eq!(a[a.len() - 2..], ["--query", "select 1"]);
        let pos = |w: &str| a.iter().position(|x| x == w).unwrap();
        assert_eq!(a[pos("--port") + 1], "9001");
        assert_eq!(a[pos("--database") + 1], "logs");
        assert_eq!(a[pos("--user") + 1], "default");
    }

    #[test]
    fn sqlite_argv_is_safe_and_read_only() {
        let a = sqlite_args(Path::new("/s/app/db.sqlite"), "select 1");
        assert!(a.starts_with(&["-safe".into(), "-readonly".into()]));
        assert_eq!(a[a.len() - 2..], ["/s/app/db.sqlite", "select 1"]);
        let init = a.iter().position(|x| x == "-init").unwrap();
        assert_eq!(a[init + 1], "/dev/null");
    }

    #[test]
    fn cask_binaries_are_labelled_latest_and_servers_may_live_in_sbin() {
        assert_eq!(version_of_bindir(Path::new("/opt/homebrew/bin")), "latest");
        assert_eq!(version_of_bindir(Path::new("/usr/local/bin")), "latest");
        assert_eq!(
            version_of_bindir(Path::new("/opt/homebrew/opt/postgresql@17/bin")),
            "17"
        );
        let ch = engine_by_name("clickhouse").unwrap();
        assert!(engine_bin_dirs(ch)
            .iter()
            .any(|d| d == Path::new("/opt/homebrew/bin")));
        let pg = engine_by_name("postgres").unwrap();
        assert!(!engine_bin_dirs(pg)
            .iter()
            .any(|d| d == Path::new("/opt/homebrew/bin")));
    }

    /// The real `sqlite3` with the real argv: reads work, file-writing functions and ATTACH do not.
    #[test]
    fn sqlite_exec_reads_and_cannot_write() {
        let Some(bin) = which("sqlite3") else { return };
        let dir = std::env::temp_dir().join(format!("paddock-sqlite-exec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("app.sqlite");
        let st = std::process::Command::new(bin)
            .arg(&db)
            .arg("create table users(id integer primary key, name text); insert into users(name) values ('ada'),('bob');")
            .status()
            .unwrap();
        assert!(st.success());
        let t = std::time::Duration::from_secs(10);
        let (out, more) =
            sqlite_exec(&db, "select id, name from users order by id", t, 1 << 20).unwrap();
        // Older sqlite3 shells (Ubuntu's) end `-csv` rows with LF, newer ones with CRLF.
        let lf = |s: String| s.replace("\r\n", "\n");
        assert_eq!((lf(out).as_str(), more), ("id,name\n1,ada\n2,bob\n", false));
        // The runner's classifier refuses these first; the shell flags are the second lock.
        let target = dir.join("pwned.txt");
        let w = format!("select writefile('{}', 'x')", target.display());
        assert!(sqlite_exec(&db, &w, t, 1 << 20).is_err());
        assert!(!target.exists(), "writefile must not run under -safe");
        assert!(sqlite_exec(&db, "select readfile('/etc/passwd')", t, 1 << 20).is_err());
        assert!(sqlite_exec(&db, "insert into users(name) values ('eve')", t, 1 << 20).is_err());
        assert!(sqlite_exec(&db, ".shell touch pwned2", t, 1 << 20).is_err());
        assert!(!dir.join("pwned2").exists());
        let (out, _) = sqlite_exec(&db, "select count(*) from users", t, 1 << 20).unwrap();
        assert_eq!(lf(out), "count(*)\n2\n");
        // Output is capped.
        let (_, cut) = sqlite_exec(&db, "with recursive n(i) as (select 1 union all select i+1 from n where i < 100000) select i from n", t, 1000).unwrap();
        assert!(cut);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn short_socket_dir_is_private_and_ours() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = short_socket_dir().expect("a short socket dir");
        let meta = std::fs::symlink_metadata(&dir).unwrap();
        assert!(meta.is_dir());
        assert_eq!(meta.uid(), nix::unistd::geteuid().as_raw());
        assert_eq!(
            meta.permissions().mode() & 0o077,
            0,
            "no group/other access"
        );
        // Loosened permissions are tightened on the next use, not trusted.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let again = short_socket_dir().expect("still usable");
        assert_eq!(again, dir);
        let mode = std::fs::symlink_metadata(&again)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }

    /// A registry kept in a temp file, never the real `~/.paddock`.
    fn registry(instances: Vec<ServiceInstance>) -> (Services, PathBuf) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "paddock-svc-test-{}-{}.toml",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        (
            Services {
                config: ServicesConfig { instances },
                config_path: path.clone(),
                running: BTreeMap::new(),
            },
            path,
        )
    }

    fn adopted(name: &str, port: u16) -> ServiceInstance {
        ServiceInstance {
            external: true,
            autostart: false,
            ..ServiceInstance::managed(name, "postgres", "", port)
        }
    }

    #[test]
    fn autostart_is_saved_and_listed() {
        let (mut s, path) = registry(vec![ServiceInstance::managed(
            "pg", "postgres", "17", 54999,
        )]);
        assert!(s.list().iter().find(|i| i.name == "pg").unwrap().autostart);
        s.set_autostart("pg", false).unwrap();
        assert!(!s.list().iter().find(|i| i.name == "pg").unwrap().autostart);
        let on_disk = ServicesConfig::load(&path).unwrap();
        assert!(!on_disk.instances[0].autostart);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn adopted_instances_are_never_touched() {
        let (mut s, path) = registry(vec![adopted("dbngin-pg", 54998)]);
        for r in [
            s.start("dbngin-pg"),
            s.stop("dbngin-pg"),
            s.restart("dbngin-pg"),
            s.set_port("dbngin-pg", 54997),
            s.set_autostart("dbngin-pg", true),
            s.clone_instance("dbngin-pg", "copy"),
            s.purge("dbngin-pg"),
        ] {
            let msg = format!("{:#}", r.unwrap_err());
            assert!(msg.contains("another app"), "{msg}");
        }
        // The config still holds it, unchanged.
        assert_eq!(s.config.instances.len(), 1);
        assert!(s.config.instances[0].external);
        // Listing shows it as adopted + external, and spawn is refused outright.
        let row = s
            .list()
            .into_iter()
            .find(|i| i.name == "dbngin-pg")
            .unwrap();
        assert!(row.external && row.adopted && !row.autostart);
        let inst = s.config.instances[0].clone();
        assert!(s.spawn_instance(&inst).is_err());
        // Deleting only unregisters.
        let msg = s.delete("dbngin-pg").unwrap();
        assert!(msg.contains("untouched"), "{msg}");
        assert!(s.config.instances.is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn import_needs_a_running_external_service() {
        let (mut s, path) = registry(vec![]);
        let msg = format!(
            "{:#}",
            s.import_external("postgres-5439", None).unwrap_err()
        );
        assert!(msg.contains("no external service"), "{msg}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn an_adopted_port_is_listed_once_and_not_offered_again() {
        // A real listener stands in for DBngin's server.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (mut s, path) = registry(vec![]);
        s.config.instances.push(adopted("x", port));
        let msg = format!("{:#}", s.import_external("x", None).unwrap_err());
        assert!(msg.contains("no external service"), "{msg}");
        let rows: Vec<_> = s.list().into_iter().filter(|i| i.port == port).collect();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].running && rows[0].adopted);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn port_change_refuses_a_busy_port_before_touching_anything() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let busy = l.local_addr().unwrap().port();
        let (mut s, path) = registry(vec![ServiceInstance::managed(
            "pg", "postgres", "17", 54990,
        )]);
        let msg = format!("{:#}", s.set_port("pg", busy).unwrap_err());
        assert!(msg.contains("already in use"), "{msg}");
        assert_eq!(s.config.instances[0].port, 54990);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn clone_rejects_taken_and_invalid_names() {
        let (mut s, path) = registry(vec![ServiceInstance::managed(
            "pg", "postgres", "17", 54991,
        )]);
        assert!(s.clone_instance("pg", "pg").is_err());
        assert!(s.clone_instance("pg", "bad name!").is_err());
        assert!(s.clone_instance("nope", "x").is_err());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn external_scan_covers_default_ports_and_a_window_for_databases() {
        let c = external_candidates();
        let has = |e: &str, p: u16| c.iter().any(|(d, port)| d.name == e && *port == p);
        assert!(has("postgres", 5432) && has("postgres", 5433) && has("postgres", 5441));
        assert!(!has("postgres", 5442));
        assert!(has("meilisearch", 7700));
        assert!(
            !has("meilisearch", 7701),
            "only database engines get a window"
        );
    }

    #[test]
    fn dump_and_backup_refuse_non_sql_and_stopped_instances() {
        let (s, path) = registry(vec![
            ServiceInstance::managed("cache", "valkey", "8", 54992),
            ServiceInstance::managed("pg", "postgres", "17", 54993),
        ]);
        assert!(s.dump("cache", "x", "/tmp/x.sql").is_err());
        let msg = format!("{:#}", s.backup("pg", None).unwrap_err());
        assert!(msg.contains("not running"), "{msg}");
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod branch_db_tests {
    use super::*;

    #[test]
    fn pretty_bytes_scales() {
        assert_eq!(pretty_bytes(10), "10 bytes");
        assert_eq!(pretty_bytes(2048), "2 kB");
        assert_eq!(pretty_bytes(5 * 1048576), "5 MB");
    }

    #[test]
    fn mysql_identifiers_reject_backticks() {
        assert!(my_ident("app@feature/x").is_ok());
        assert!(my_ident("a`; DROP").is_err());
    }

    /// Needs a scratch MySQL/MariaDB: `PADDOCK_TEST_MYSQL_PORT=33999 cargo test -p dpld -- --ignored mysql_branch`.
    #[test]
    #[ignore]
    fn mysql_branch_round_trip() {
        let port: u16 = std::env::var("PADDOCK_TEST_MYSQL_PORT")
            .unwrap()
            .parse()
            .unwrap();
        let q = |sql: &str| my_admin(port, sql).unwrap();
        q("DROP DATABASE IF EXISTS bt; DROP DATABASE IF EXISTS `bt@feat`; DROP DATABASE IF EXISTS `bt@main`");
        assert!(bdb_ensure_db(port, "bt").unwrap());
        q("CREATE TABLE bt.t (id INT); INSERT INTO bt.t VALUES (1)");
        // New branch: cloned from main, then diverges.
        bdb_branch_switch(port, "bt", "main", "feat").unwrap();
        assert_eq!(q("SELECT COUNT(*) FROM bt.t"), "1");
        q("INSERT INTO bt.t VALUES (2)");
        // Back to main: its parked data returns, feat is parked.
        bdb_branch_switch(port, "bt", "feat", "main").unwrap();
        assert_eq!(q("SELECT COUNT(*) FROM bt.t"), "1");
        let list = bdb_branch_list(port, "bt").unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].starts_with("feat\t"));
        bdb_branch_switch(port, "bt", "main", "feat").unwrap();
        assert_eq!(q("SELECT COUNT(*) FROM bt.t"), "2");
        // main is parked now; prune with only feat kept drops it.
        let keep = [paddock_core::branchdb::branch_db_name("bt", "feat")]
            .into_iter()
            .collect();
        assert_eq!(bdb_branch_prune(port, "bt", &keep).unwrap(), ["bt@main"]);
        q("DROP DATABASE bt");
    }
}

#[cfg(test)]
mod definer_tests {
    #[test]
    fn long_database_names_do_not_share_a_user() {
        let a = super::limited_user(&format!("{}_one", "x".repeat(40)));
        let b = super::limited_user(&format!("{}_two", "x".repeat(40)));
        assert!(a != b && a.len() <= 32 && a.starts_with("pdk_"), "{a} {b}");
    }

    #[test]
    fn definers_are_removed_from_schema_lines_only() {
        let sql = "CREATE DEFINER=`root`@`%` PROCEDURE p()\n/*!50003 CREATE*/ /*!50017 DEFINER=`a`@`b`*/ /*!50003 TRIGGER t\nINSERT INTO x VALUES ('DEFINER=`root`@`%`');\n";
        let out = super::strip_definers(sql);
        assert_eq!(out.matches("DEFINER=").count(), 1, "{out}");
        assert!(out.contains("CREATE  PROCEDURE p()"));
    }
}
