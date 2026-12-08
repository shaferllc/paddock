//! Boxes: a disposable, isolated copy of a site where a coding agent can work.
//!
//! The box is treated as hostile. It sits on a network with no route anywhere;
//! its only neighbours are its own database and a gateway (`gateway.py`) that
//! Paddock owns and the box cannot change. Nothing of the host is mounted.
//! Design and threat model: docs/boxes.md.

pub mod agent;
pub mod code;
mod engine;

pub use engine::{backend, default_backend, dockerfile, Apple, Backend, Docker};

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// What a box may talk to besides its own database and Paddock's ingest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Net {
    /// Nothing.
    Off,
    /// HTTP(S) to the allow-list.
    #[default]
    Allow,
    /// HTTP(S) to any public host. Never private, loopback or metadata addresses.
    Open,
}

impl Net {
    pub fn parse(s: &str) -> Result<Net> {
        Ok(match s {
            "off" => Net::Off,
            "allow" | "allow-list" => Net::Allow,
            "open" => Net::Open,
            _ => bail!("network is off, allow or open"),
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Net::Off => "off",
            Net::Allow => "allow",
            Net::Open => "open",
        }
    }
}

pub const RUNTIMES: &[&str] = &["php", "node", "python", "ruby", "go", "rust", "base"];

/// The version a runtime gets when the project doesn't say.
pub fn default_version(runtime: &str) -> &'static str {
    match runtime {
        "php" => "8.4",
        "node" => "22",
        "python" | "ruby" => "3",
        "go" | "rust" => "1",
        _ => "",
    }
}

/// Package registries and model APIs. A leading dot allows subdomains.
pub const DEFAULT_ALLOW: &[&str] = &[
    "registry.npmjs.org",
    "registry.yarnpkg.com",
    "repo.packagist.org",
    "packagist.org",
    "api.github.com",
    "codeload.github.com",
    "objects.githubusercontent.com",
    "pypi.org",
    "files.pythonhosted.org",
    "rubygems.org",
    "index.rubygems.org",
    "index.crates.io",
    "static.crates.io",
    "proxy.golang.org",
    "sum.golang.org",
    "api.anthropic.com",
    "api.openai.com",
];

pub fn valid_host(h: &str) -> bool {
    let h = h.strip_prefix('.').unwrap_or(h);
    h.contains('.')
        && h.len() <= 253
        && h.split('.').all(|l| {
            !l.is_empty()
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        // No IP addresses, in any spelling: the last label of a name is never numeric.
        && !h.rsplit('.').next().unwrap_or("").bytes().all(|b| b.is_ascii_digit())
}

/// Ports a "local model" opt-in may never name: Paddock's listeners and the usual databases.
const NEVER_MODEL: &[u16] = &[
    1025, 3128, 3306, 4318, 5432, 6379, 8000, 9000, 9912, 9913, 9914, 9915, 27017,
];

pub fn check_model_port(p: u16) -> Result<()> {
    if p < 1024 || NEVER_MODEL.contains(&p) {
        bail!(
            "port {p} can't be opened to a box (it belongs to Paddock, a database or the gateway)"
        );
    }
    Ok(())
}

/// `<site>--<task>`: one DNS label.
pub fn box_name(site: &str, task: &str) -> Result<String> {
    let slug = crate::worktree::branch_slug;
    let name = format!("{}--{}", slug(site), slug(task));
    if name.len() > 63 {
        bail!("`{name}` is longer than a host name allows; use a shorter task name");
    }
    Ok(name)
}

/// A name that came back from a user, an API call or disk.
pub fn valid_name(n: &str) -> bool {
    n.len() <= 63
        && n.contains("--")
        && !n.starts_with('-')
        && !n.ends_with('-')
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `.env` keys that are settings rather than secrets.
const SAFE_KEYS: &[&str] = &[
    "APP_NAME",
    "APP_ENV",
    "APP_DEBUG",
    "APP_LOCALE",
    "APP_FALLBACK_LOCALE",
    "APP_TIMEZONE",
    "LOG_CHANNEL",
    "LOG_LEVEL",
    "LOG_STACK",
    "DB_CONNECTION",
    "CACHE_STORE",
    "CACHE_DRIVER",
    "SESSION_DRIVER",
    "SESSION_LIFETIME",
    "QUEUE_CONNECTION",
    "FILESYSTEM_DISK",
    "BROADCAST_CONNECTION",
    "NODE_ENV",
    "RAILS_ENV",
    "RACK_ENV",
];

/// Where a quoted value ends on this line. Double quotes can be escaped.
fn closing_quote(s: &str, q: char) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if c == q && !escaped {
            return Some(i);
        }
        escaped = q == '"' && c == '\\' && !escaped;
    }
    None
}

/// The box's `.env`: every key survives so the app boots the same way, but only
/// [`SAFE_KEYS`] and the keys the user named keep their value. Comments go too.
/// Returns the text and the keys that were blanked.
pub fn scrub_env(text: &str, pass: &[String], set: &[(String, String)]) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut blanked = Vec::new();
    let mut done: Vec<&str> = Vec::new();
    // Inside a multi-line quoted value: (quote, key, lines so far if the user passed it).
    let mut open: Option<(char, String, Option<String>)> = None;
    for line in text.lines() {
        if let Some((q, key, mut block)) = open.take() {
            let end = closing_quote(line, q);
            if let Some(b) = block.as_mut() {
                b.push('\n');
                // Only up to the quote: what follows it is not part of the value.
                b.push_str(&line[..end.map_or(line.len(), |i| i + 1)]);
            }
            match (end, block) {
                (None, block) => open = Some((q, key, block)),
                (Some(_), Some(b)) => out.push_str(&format!("{key}={b}\n")),
                (Some(_), None) => {}
            }
            continue;
        }
        let l = line.trim_start();
        let l = l.strip_prefix("export ").unwrap_or(l);
        if l.starts_with('#') {
            continue;
        }
        let Some((key, value)) = l.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let value = value.trim();
        let over = set.iter().find(|(k, _)| k == key);
        let keep = over.is_none() && (pass.iter().any(|p| p == key) || SAFE_KEYS.contains(&key));
        if let Some(q) = value.chars().next().filter(|c| *c == '"' || *c == '\'') {
            if closing_quote(&value[1..], q).is_none() {
                // Runs onto more lines. Only a key the user named keeps such a value.
                let passed = over.is_none() && pass.iter().any(|p| p == key);
                if let Some((k, _)) = over {
                    done.push(k);
                } else if !passed {
                    out.push_str(&format!("{key}=\n"));
                    blanked.push(key.to_string());
                }
                open = Some((q, key.to_string(), passed.then(|| value.to_string())));
                continue;
            }
        }
        match over {
            // Written once, at the end, so the box's value wins.
            Some((k, _)) => done.push(k),
            None if keep => out.push_str(&format!("{key}={value}\n")),
            None => {
                out.push_str(&format!("{key}=\n"));
                if !value.is_empty() {
                    blanked.push(key.to_string());
                }
            }
        }
    }
    if let Some((_, key, Some(_))) = open {
        out.push_str(&format!("{key}=\n"));
        blanked.push(key);
    }
    for (k, v) in set {
        out.push_str(&format!("{k}={v}\n"));
    }
    (out, blanked)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Db {
    /// sqlite | postgres | mysql | mariadb
    pub engine: String,
    /// SQLite: the file's path inside the project.
    #[serde(default)]
    pub file: Option<String>,
    /// The server's major version, so the box runs the same one.
    #[serde(default)]
    pub version: Option<String>,
    /// True when secret-looking columns were scrubbed from the copy.
    pub redacted: bool,
}

impl Db {
    /// The seed kept on the host; `db-reset` loads it again.
    pub fn seed_name(&self) -> &'static str {
        if self.engine == "sqlite" {
            "seed.sqlite"
        } else {
            "seed.sql"
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Meta {
    pub name: String,
    /// Tells apart boxes of different Paddock config folders on one engine.
    pub scope: String,
    pub root: PathBuf,
    pub backend: String,
    pub net: Net,
    pub allow: Vec<String>,
    pub model_port: Option<u16>,
    /// One of [`RUNTIMES`].
    pub runtime: String,
    pub version: String,
    pub serve: Option<String>,
    pub db: Option<Db>,
    /// The ingest environment issued for this box, if capture is on.
    pub capture: Option<String>,
    pub agents: Vec<String>,
    pub cpus: String,
    pub memory: String,
    pub created: u64,
    /// Where the app answers on this machine (127.0.0.1).
    pub port: Option<u16>,
    /// What the user gave this box beyond what the API could have (see [`Meta::beyond_api`]).
    #[serde(default)]
    pub grants: Vec<String>,
    /// An API or MCP caller ran something here. It may have left processes or
    /// files behind, so no secret is ever handed to this box afterwards.
    #[serde(default)]
    pub api_touched: bool,
    /// Who made it: `None` is the user, `api`, or `agent:<id>` (see [`agent`]).
    #[serde(default)]
    pub creator: Option<String>,
    /// Unix time an agent's box is stopped.
    #[serde(default)]
    pub expires: Option<u64>,
    /// No site behind it: `root` is empty and `keep` writes a new folder.
    #[serde(default)]
    pub empty: bool,
}

impl Meta {
    /// Why this box holds more than an API or MCP caller could give one itself.
    /// Such a box is the user's alone: those callers may not run in it or read it.
    pub fn beyond_api(&self) -> Vec<String> {
        let mut v = self.grants.clone();
        if self.net == Net::Open {
            v.push("open network".into());
        }
        if self.db.as_ref().is_some_and(|d| !d.redacted) {
            v.push("unredacted database".into());
        }
        if self.model_port.is_some() {
            v.push("a port on this machine".into());
        }
        if self
            .allow
            .iter()
            .any(|h| !DEFAULT_ALLOW.contains(&h.as_str()))
        {
            v.push("extra allowed hosts".into());
        }
        v
    }

    pub fn id(&self) -> String {
        format!("pbx-{}-{}", self.scope, self.name)
    }
}

/// Is this site name a box? Its pages are hostile: Paddock must not add its own
/// tools (debug bar, error page) to them.
pub fn is_box(home: Option<&str>, name: &str) -> bool {
    valid_name(name) && dir(home, name).is_ok_and(|d| d.is_dir())
}

pub fn root_dir(home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(home)?.join("boxes"))
}

pub fn dir(home: Option<&str>, name: &str) -> Result<PathBuf> {
    if !valid_name(name) {
        bail!(
            "`{}` is not a box name (see `paddock box list`)",
            crate::repo::printable(name)
        );
    }
    Ok(root_dir(home)?.join(name))
}

pub fn scope(home: Option<&str>) -> Result<String> {
    let dir = root_dir(home)?;
    Ok(crate::snapshot::sha256_hex(dir.to_string_lossy().as_bytes())[..6].to_string())
}

pub fn load(home: Option<&str>, name: &str) -> Result<Meta> {
    let p = dir(home, name)?.join("box.json");
    let text = std::fs::read_to_string(&p)
        .with_context(|| format!("no box named `{name}` (see `paddock box list`)"))?;
    Ok(serde_json::from_str(&text)?)
}

pub fn save(home: Option<&str>, m: &Meta) -> Result<()> {
    let d = dir(home, &m.name)?;
    std::fs::create_dir_all(&d)?;
    std::fs::write(d.join("box.json"), serde_json::to_vec_pretty(m)?)?;
    Ok(())
}

pub fn list(home: Option<&str>) -> Vec<Meta> {
    let Ok(entries) = root_dir(home).and_then(|d| Ok(std::fs::read_dir(d)?)) else {
        return Vec::new();
    };
    let mut v: Vec<Meta> = entries
        .flatten()
        .filter_map(|e| load(home, &e.file_name().to_string_lossy()).ok())
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// The environment inside the box. Nothing here is a host secret.
pub fn box_env(m: &Meta) -> Vec<(String, String)> {
    let mut e: Vec<(&str, String)> = vec![
        ("HOME", "/home/box".into()),
        ("PADDOCK_BOX", m.name.clone()),
    ];
    // Conveniences only: unsetting them leaves the box with no route at all.
    if m.net != Net::Off {
        for k in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            e.push((k, "http://paddock-gw:3128".into()));
        }
        let local = "paddock-gw,db,box,localhost,127.0.0.1";
        e.push(("NO_PROXY", local.into()));
        e.push(("no_proxy", local.into()));
    }
    if m.capture.is_some() {
        e.push(("DUMPS_HOST", "paddock-gw".into()));
        e.push(("DUMPS_PORT", "9912".into()));
        e.push(("PADDOCK_INGEST_URL", "http://paddock-gw:9915/ingest".into()));
        // A placeholder: the gateway holds the real token.
        e.push(("PADDOCK_INGEST_TOKEN", "box".into()));
        e.push(("PADDOCK_SITE", m.name.clone()));
    }
    if let Some(p) = m.model_port {
        e.push(("OLLAMA_HOST", format!("http://paddock-gw:{p}")));
    }
    e.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// Keys the box's `.env` gets whatever the original says.
pub fn env_overrides(m: &Meta, url: &str) -> Vec<(String, String)> {
    let mut v: Vec<(&str, String)> = vec![
        ("APP_URL", url.into()),
        ("MAIL_MAILER", "smtp".into()),
        ("MAIL_HOST", "paddock-gw".into()),
        ("MAIL_PORT", "1025".into()),
        ("LOG_CHANNEL", "stderr".into()),
    ];
    // A fresh key: the box never needs to decrypt anything of the original's.
    let mut raw = [0u8; 32];
    getrandom::getrandom(&mut raw).expect("os randomness");
    let key = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, raw);
    v.push(("APP_KEY", format!("base64:{key}")));
    match m.db.as_ref() {
        Some(db) if db.engine == "sqlite" => {
            let file = db.file.as_deref().unwrap_or("database/database.sqlite");
            v.push(("DB_CONNECTION", "sqlite".into()));
            v.push(("DB_DATABASE", format!("/work/{file}")));
        }
        Some(db) => {
            let (conn, port, scheme) = match db.engine.as_str() {
                "postgres" => ("pgsql", "5432", "postgres"),
                e => (e, "3306", "mysql"),
            };
            v.push(("DB_CONNECTION", conn.into()));
            v.push(("DB_HOST", "db".into()));
            v.push(("DB_PORT", port.into()));
            v.push(("DB_DATABASE", "box".into()));
            v.push(("DB_USERNAME", "box".into()));
            v.push(("DB_PASSWORD", "box".into()));
            v.push(("DATABASE_URL", format!("{scheme}://box:box@db:{port}/box")));
        }
        None => {}
    }
    v.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// Someone is about to run something in a box.
pub enum Use {
    /// An `exec` over the API or MCP.
    Api,
    /// An `exec` by the agent session that made the box.
    Agent(String),
    /// The user's own `exec`, `agent` or `attach`. `secrets` when it can carry
    /// credentials in (`--pass`, or a terminal where one can sign in).
    Terminal { what: String, secrets: bool },
}

/// Held until the returned file drops.
fn lock(path: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(path.parent().context("no parent")?)?;
    let f = std::fs::File::create(path)?;
    // SAFETY: flock on a descriptor we own; released when it drops.
    #[cfg(unix)]
    if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&f), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(f)
}

/// Record the use *before* it happens, one caller at a time: the API loses a box
/// once the user has been in it, and secrets never follow the API into one. A
/// restart would not be enough, because planted shell files and `PATH` wrappers
/// survive it.
pub fn claim(home: Option<&str>, name: &str, by: Use) -> Result<Meta> {
    // Not for a box that doesn't exist: that would leave stray lock files.
    load(home, name)?;
    let _lock = lock(&dir(home, name)?.with_extension("lock"))?;
    let mut m = load(home, name)?;
    match by {
        Use::Api => {
            check_api_caller(&m)?;
            m.api_touched = true;
        }
        Use::Agent(id) => {
            agent::authorize(home, &id, name, agent::Action::Exec)?;
            m.api_touched = true;
        }
        Use::Terminal { what, secrets } => {
            if secrets && m.api_touched {
                bail!(
                    "an API or MCP caller has run commands in `{name}`, and could be waiting there \
                     for your credentials. Keep its work (`paddock box keep {name}`) if you want \
                     it, then make a fresh box for the agent"
                );
            }
            if !m.grants.contains(&what) {
                m.grants.push(what);
            }
        }
    }
    save(home, &m)?;
    Ok(m)
}

/// The check every API/MCP operation on an existing box goes through.
pub fn check_api_caller(m: &Meta) -> Result<()> {
    let why = m.beyond_api();
    if !why.is_empty() {
        bail!(
            "box `{}` was given {} by its owner, so it can't be used over the API or MCP; use `paddock box` in a terminal",
            m.name,
            why.join(", ")
        );
    }
    Ok(())
}

/// Everything [`create`] needs that the caller had to ask the daemon or user for.
pub struct Create {
    pub meta: Meta,
    /// The database dump or SQLite file to start from.
    pub seed: Option<PathBuf>,
    pub pass_env: Vec<String>,
    pub url: String,
    /// `(token, port)` of Paddock's ingest listener, held by the gateway only.
    pub ingest: Option<(String, u16)>,
}

pub struct Created {
    pub meta: Meta,
    pub withheld_files: Vec<String>,
    pub blanked_keys: Vec<String>,
}

pub fn create(home: Option<&str>, be: &dyn Backend, req: Create) -> Result<Created> {
    let mut m = req.meta;
    be.supports(m.net)?;
    let d = dir(home, &m.name)?;
    // Claim the name (and an agent's slot) before anything slow happens.
    let slot = lock(&root_dir(home)?.join(".create.lock"))?;
    if d.exists() {
        bail!(
            "box `{}` already exists; pick another task name or discard it",
            m.name
        );
    }
    // An agent's `expires` arrives as a lifetime in seconds from now.
    let lifetime = m.expires.filter(|_| agent::is_agent(&m));
    if agent::is_agent(&m) {
        restart_clock(&mut m, lifetime);
        m.api_touched = true;
        agent::check_create(home, &m, &req.pass_env)?;
    }
    std::fs::create_dir(&d)?;
    #[cfg(unix)]
    std::fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    save(home, &m)?;
    drop(slot);
    let built = (|| -> Result<(Vec<String>, Vec<String>)> {
        let stage = d.join("stage");
        if m.empty {
            code::empty(&d.join("repo.git"), &stage)?;
            m.port = Some(be.up(&m, &d, req.ingest.as_ref())?);
            let _ = std::fs::remove_dir_all(&stage);
            restart_clock(&mut m, lifetime);
            save(home, &m)?;
            return Ok((Vec::new(), Vec::new()));
        }
        let withheld = code::snapshot(&m.root, &d.join("repo.git"), &stage)?;
        let env = [".env", ".env.example"]
            .iter()
            .map(|f| m.root.join(f))
            .find(|f| f.is_file())
            .map(std::fs::read_to_string)
            .transpose()?
            .unwrap_or_default();
        let (env, blanked) = scrub_env(&env, &req.pass_env, &env_overrides(&m, &req.url));
        write_new(&stage.join(".env"), env.as_bytes())?;
        if let (Some(db), Some(seed)) = (&m.db, &req.seed) {
            let kept = d.join(db.seed_name());
            std::fs::copy(seed, &kept)?;
            if db.engine == "sqlite" {
                let rel = db.file.as_deref().unwrap_or("database/database.sqlite");
                if !code::safe_path(rel) {
                    bail!("unsafe SQLite path `{rel}`");
                }
                // A committed symlink on the way would make this write outside the stage.
                if Path::new(rel)
                    .ancestors()
                    .any(|a| !a.as_os_str().is_empty() && stage.join(a).is_symlink())
                {
                    bail!("`{rel}` goes through a symlink");
                }
                let dest = stage.join(rel);
                std::fs::create_dir_all(dest.parent().context("no parent")?)?;
                std::fs::copy(&kept, dest)?;
            }
        }
        // Installed PHP packages are portable; node_modules (native binaries) are not.
        if m.runtime == "php" {
            code::copy_dependencies(&m.root.join("vendor"), &stage.join("vendor"))?;
        }
        save(home, &m)?;
        m.port = Some(be.up(&m, &d, req.ingest.as_ref())?);
        let _ = std::fs::remove_dir_all(&stage);
        restart_clock(&mut m, lifetime);
        save(home, &m)?;
        Ok((withheld, blanked))
    })();
    match built {
        Ok((withheld_files, blanked_keys)) => Ok(Created {
            meta: m,
            withheld_files,
            blanked_keys,
        }),
        Err(e) => {
            let _ = be.remove(&m);
            let _ = std::fs::remove_dir_all(&d);
            Err(e)
        }
    }
}

/// An agent's lifetime counts from when the box is up, not from the image build.
fn restart_clock(m: &mut Meta, lifetime: Option<u64>) {
    if let Some(secs) = lifetime {
        m.expires = Some(secs.saturating_add(crate::snapshot::now_unix().max(0) as u64));
    }
}

/// `.env` in the stage: replace whatever is there (it may be a symlink).
fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let _ = std::fs::remove_file(path);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(data)?;
    Ok(())
}

/// Read the box's work into its private repository. Returns import warnings.
pub fn collect(home: Option<&str>, be: &dyn Backend, m: &Meta) -> Result<Vec<String>> {
    let d = dir(home, &m.name)?;
    // Unique per call: a diff and a keep may run at once.
    let tar = d.join(format!("export-{}.tar", std::process::id()));
    be.export(m, &tar)?;
    let r = std::fs::File::open(&tar)
        .map_err(Into::into)
        .and_then(|f| code::import(&d.join("repo.git"), f, "work"));
    let _ = std::fs::remove_file(&tar);
    r
}

pub fn discard(home: Option<&str>, be: &dyn Backend, m: &Meta) -> Result<()> {
    be.remove(m)?;
    let d = dir(home, &m.name)?;
    std::fs::remove_dir_all(&d)?;
    let _ = std::fs::remove_file(d.with_extension("lock"));
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod env_quotes {
    #[test]
    fn nothing_after_a_quoted_value_leaks() {
        for text in [
            "APP_NAME=\"Shop\" # c\nSECRET=hunter2\n",
            "APP_NAME='Shop' # c\nSECRET=hunter2\n",
            "APP_NAME=\"open\nSECRET=hunter2\n",
            "APP_NAME=\"a\\\"\nSECRET=hunter2\"\n",
        ] {
            let (out, _) = super::scrub_env(text, &[], &[]);
            assert!(!out.contains("hunter2"), "{text:?} -> {out:?}");
        }
        let (out, _) =
            super::scrub_env("KEY=\"l1\nl2\" # x\nSECRET=hunter2\n", &["KEY".into()], &[]);
        assert!(
            out.contains("KEY=\"l1\nl2\"\n") && !out.contains("hunter2"),
            "{out:?}"
        );
    }
}
