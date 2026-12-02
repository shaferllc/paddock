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
use paddock_core::catalog::{self, Health, Init, ServiceDef, Sql};
use paddock_core::config::{ServiceInstance, ServicesConfig};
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

    /// Managed instances plus any external default-port engines.
    pub fn list(&self) -> Vec<ServiceInfo> {
        let mut out: Vec<ServiceInfo> = Vec::new();
        let mut ports_taken = std::collections::BTreeSet::new();

        for inst in &self.config.instances {
            ports_taken.insert(inst.port);
            out.push(ServiceInfo {
                name: inst.name.clone(),
                engine: inst.engine.clone(),
                port: inst.port,
                installed: true,
                running: self.running.contains_key(&inst.name),
                external: false,
                version: inst.version.clone(),
            });
        }

        // External engines on their default port (DBngin/Postgres.app/brew).
        for e in catalog::CATALOG.iter() {
            let port = e.default_port;
            if !ports_taken.contains(&port) && port_open(port) {
                ports_taken.insert(port);
                out.push(ServiceInfo {
                    name: e.name.to_string(),
                    engine: e.name.to_string(),
                    port,
                    installed: true,
                    running: true,
                    external: true,
                    version: String::new(),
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
            if let Some(mut c) = self.running.remove(&n) {
                let _ = c.start_kill();
            }
        }
        let instances = self.config.instances.clone();
        for inst in instances {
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

        let inst = ServiceInstance {
            name: name.to_string(),
            engine: e.name.to_string(),
            version,
            port,
        };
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
        match self.running.remove(name) {
            Some(mut c) => {
                let _ = c.start_kill();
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
        if let Some(mut c) = self.running.remove(name) {
            let _ = c.start_kill();
        }
        let before = self.config.instances.len();
        self.config.instances.retain(|i| i.name != name);
        if self.config.instances.len() == before {
            bail!("no managed instance `{name}`");
        }
        self.save()?;
        Ok(format!(
            "Deleted instance `{name}` (data dir left under ~/.paddock/services/{name})."
        ))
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
        let e = engine_by_name(&inst.engine).context("bad engine")?;
        let bin_dir = bin_dir_for(e, &inst.version)
            .with_context(|| format!("{} {} binaries not found", inst.engine, inst.version))?;
        let data = paddock_core::paths::services_dir(None)?
            .join(&inst.name)
            .join("data");
        std::fs::create_dir_all(&data).ok();
        init_instance(e, &bin_dir, &data)?;
        let child = spawn_server(e, &bin_dir, &data, inst.port, &inst.name)?;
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
            "list" => db_list(e, port),
            "create" => db_create(e, port, name.context("database name required")?),
            "drop" => db_drop(e, port, name.context("database name required")?),
            "backup" => db_backup(e, port, name.context("database name required")?, file),
            "restore" => db_restore(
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
                let mut opts = String::from("-c statement_timeout=30000");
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
            }
            None => bail!("this service has no SQL databases"),
        }
        if !matches!(e.sql, Some(Sql::Postgres)) {
            input.push_str(sql);
            input.push('\n');
        }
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
        let out = child.wait_with_output()?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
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

/// True once the engine answers its catalog health check.
fn is_healthy(engine: Engine, port: u16) -> bool {
    match engine.health {
        Health::Tcp => port_open(port),
        Health::Http(path) => http_ok(port, path),
    }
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
                dirs.push(PathBuf::from(prefix).join(keg).join("bin"));
            }
        }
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

fn bin_dir_for(engine: Engine, version: &str) -> Option<PathBuf> {
    engine_bin_dirs(engine).into_iter().find(|d| {
        version_of_bindir(d) == version && engine.server_bins.iter().any(|n| d.join(n).is_file())
    })
}

/// The version label for a bin dir: the parent folder name, keeping the part
/// after `@` for Homebrew kegs (`postgresql@17` → `17`; DBngin `17.0` → `17.0`).
fn version_of_bindir(bin_dir: &Path) -> String {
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

// ---- init + spawn ----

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
) -> Result<Child> {
    let server = bin_dir.join(server_bin_name(engine, bin_dir));
    let log = log_file(name)?;
    let errlog = log.try_clone().ok();
    let data_s = data.to_string_lossy();
    let mut cmd = Command::new(&server);
    cmd.args(engine.start_args(&data_s, port));
    cmd.envs(engine.start_env(&data_s, port));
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
fn db_backup(engine: Engine, port: u16, db: &str, file: Option<&str>) -> Result<String> {
    valid_db_name(db)?;
    let out_path = match file {
        Some(f) => PathBuf::from(f),
        None => {
            let dir = paddock_core::paths::paddock_dir(None)?.join("backups");
            std::fs::create_dir_all(&dir).ok();
            dir.join(format!("{}-{db}.sql", engine.name))
        }
    };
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
                db.into(),
            ],
        ),
        None => bail!("backup not supported for this service"),
    };
    let bin = client(engine, tool)?;
    let dump = std::process::Command::new(&bin)
        .args(&args)
        .output()
        .with_context(|| format!("running {tool}"))?;
    if !dump.status.success() {
        bail!(
            "{tool} failed: {}",
            String::from_utf8_lossy(&dump.stderr).trim()
        );
    }
    std::fs::write(&out_path, &dump.stdout)
        .with_context(|| format!("writing {}", out_path.display()))?;
    Ok(format!(
        "Backed up `{db}` to {} ({} KB).",
        out_path.display(),
        dump.stdout.len() / 1024
    ))
}

/// Restore a database from a `.sql` dump (creates the DB if needed).
fn db_restore(engine: Engine, port: u16, db: &str, file: &str) -> Result<String> {
    valid_db_name(db)?;
    let sql = std::fs::read(file).with_context(|| format!("reading {file}"))?;
    // Ensure the target database exists.
    let _ = db_create(engine, port, db);

    let (tool, args): (&str, Vec<String>) = match engine.sql {
        Some(Sql::Postgres) => (
            "psql",
            vec![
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
                db.into(),
            ],
        ),
        None => bail!("restore not supported for this service"),
    };
    let bin = client(engine, tool)?;
    let mut child = std::process::Command::new(&bin)
        .args(&args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| format!("running {tool}"))?;
    use std::io::Write;
    child
        .stdin
        .take()
        .context("no stdin")?
        .write_all(&sql)
        .context("piping dump")?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "{tool} restore failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(format!("Restored `{db}` from {file}."))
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

/// The size of one database, human-formatted (for `branches` output).
pub fn pg_db_size(port: u16, name: &str) -> Result<String> {
    let name = pg_ident(name)?;
    pg_admin(
        port,
        &format!("SELECT pg_size_pretty(pg_database_size('{name}'))"),
    )
}

fn client(engine: Engine, tool: &str) -> Result<PathBuf> {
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
