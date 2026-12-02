//! Dependency health: does a site's actual environment match what its project
//! declares?
//!
//! The checker is pure. It reads the project's manifests from disk and compares
//! them with [`Facts`] — a plain-data snapshot of the machine (installed PHP
//! versions and their extensions, Node/Go/Rust versions, which ports answer) —
//! that the caller gathers. Tests build `Facts` by hand and never shell out.
//!
//! Every [`Finding`] carries a machine-readable [`Fix`]: an argv for a `paddock`
//! command, never a shell string. `auto` marks the fixes `--fix` may run
//! unattended (switch the pinned PHP, install a known extension, start a
//! declared service); everything else is printed for the user.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::constraint::{Constraint, Dialect, Version};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// A paddock command that resolves a finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fix {
    /// Full argv, starting with `paddock`. Never run through a shell.
    pub argv: Vec<String>,
    /// Safe for `paddock health --fix` to run unattended.
    pub auto: bool,
}

impl Fix {
    fn new(auto: bool, argv: &[&str]) -> Fix {
        Fix {
            auto,
            argv: argv.iter().map(|s| s.to_string()).collect(),
        }
    }
    /// The argv rendered for humans (display only).
    pub fn display(&self) -> String {
        self.argv.join(" ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// Stable id, e.g. `php.version`, `php.ext.redis`.
    pub id: String,
    pub severity: Severity,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<Fix>,
}

fn finding(id: impl Into<String>, severity: Severity, message: impl Into<String>) -> Finding {
    Finding {
        id: id.into(),
        severity,
        message: message.into(),
        fix: None,
    }
}

impl Finding {
    fn with_fix(mut self, fix: Fix) -> Finding {
        self.fix = Some(fix);
        self
    }
}

/// One installed PHP.
#[derive(Debug, Clone, Default)]
pub struct PhpFact {
    /// Full version, `8.3.12`, when known.
    pub full: Option<String>,
    /// Lower-cased, normalised extension names (`php -m`).
    pub extensions: BTreeSet<String>,
}

/// A configured database/cache instance (`services.toml`).
#[derive(Debug, Clone)]
pub struct ServiceFact {
    pub name: String,
    pub engine: String,
    pub port: u16,
}

/// What the machine looks like. Built by the caller; hand-built in tests.
pub struct Facts {
    /// Installed PHP by `major.minor`.
    pub php: BTreeMap<String, PhpFact>,
    /// `major.minor` of the `php` on PATH, for sites that pin nothing.
    pub path_php: Option<String>,
    pub node: Option<String>,
    pub go: Option<String>,
    pub rustc: Option<String>,
    pub services: Vec<ServiceFact>,
    /// Does something accept connections on this local port?
    pub port_open: Box<dyn Fn(u16) -> bool>,
}

impl Facts {
    pub fn empty() -> Facts {
        Facts {
            php: BTreeMap::new(),
            path_php: None,
            node: None,
            go: None,
            rustc: None,
            services: Vec::new(),
            port_open: Box::new(|_| false),
        }
    }
}

/// The site being checked.
pub struct SiteCtx<'a> {
    pub name: &'a str,
    pub path: &'a Path,
    /// The PHP `major.minor` the site runs on (pin, else config default).
    pub php: Option<&'a str>,
}

/// Counts for `sites --json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub ok: bool,
    pub warnings: usize,
    pub errors: usize,
}

pub fn summarize(findings: &[Finding]) -> Summary {
    let warnings = findings
        .iter()
        .filter(|f| f.severity == Severity::Warning)
        .count();
    let errors = findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .count();
    Summary {
        ok: warnings == 0 && errors == 0,
        warnings,
        errors,
    }
}

/// Run every check for one site.
pub fn check(site: &SiteCtx, facts: &Facts) -> Vec<Finding> {
    let mut out = Vec::new();
    let dir = site.path;
    if dir.join("composer.json").is_file() {
        check_php(site, facts, &mut out);
        check_composer_state(dir, &mut out);
    }
    check_env_file(dir, &mut out);
    check_database(site, facts, &mut out);
    check_node(site, facts, &mut out);
    check_go(dir, facts, &mut out);
    check_rust(dir, facts, &mut out);
    out
}

// ---- helpers ----------------------------------------------------------------

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Extension name as composer and `php -m` both spell it, normalised.
pub fn normalize_ext(raw: &str) -> String {
    let s = raw.trim().to_lowercase();
    let s = s.strip_prefix("ext-").unwrap_or(&s);
    let s = s.replace([' ', '-'], "_");
    match s.as_str() {
        "zend_opcache" => "opcache".into(),
        "pdo_mysql_nd" => "pdo_mysql".into(),
        _ => s,
    }
}

/// Extensions PHP ships as part of its own build: if one is missing the PHP
/// install is damaged, not short an optional extension, so `ext-install` is
/// the wrong remedy.
const BUNDLED: &[&str] = &[
    "bcmath",
    "calendar",
    "core",
    "ctype",
    "curl",
    "date",
    "dom",
    "exif",
    "fileinfo",
    "filter",
    "ftp",
    "gd",
    "gettext",
    "hash",
    "iconv",
    "intl",
    "json",
    "libxml",
    "mbstring",
    "mysqli",
    "mysqlnd",
    "opcache",
    "openssl",
    "pcntl",
    "pcre",
    "pdo",
    "pdo_mysql",
    "pdo_pgsql",
    "pdo_sqlite",
    "pgsql",
    "phar",
    "posix",
    "readline",
    "reflection",
    "session",
    "simplexml",
    "soap",
    "sockets",
    "sodium",
    "spl",
    "sqlite3",
    "standard",
    "tokenizer",
    "xml",
    "xmlreader",
    "xmlwriter",
    "xsl",
    "zip",
    "zlib",
];

/// Extensions installable from the `shivammathur/extensions` tap — the ones
/// `paddock php ext-install` can actually fetch.
const TAP_EXTENSIONS: &[&str] = &[
    "amqp",
    "apcu",
    "ast",
    "grpc",
    "igbinary",
    "imagick",
    "memcached",
    "mongodb",
    "msgpack",
    "pcov",
    "protobuf",
    "redis",
    "swoole",
    "xdebug",
    "yaml",
    "zmq",
];

/// Highest installed PHP `major.minor` whose full version satisfies `constraint`.
fn best_php_for(constraint: &Constraint, facts: &Facts) -> Option<String> {
    facts
        .php
        .iter()
        .filter_map(|(mm, f)| {
            let full = f.full.as_deref().unwrap_or(mm);
            Version::parse(full).map(|v| (v, mm))
        })
        .filter(|(v, _)| constraint.matches(v))
        .max_by_key(|(v, _)| *v)
        .map(|(_, mm)| mm.clone())
}

// ---- PHP --------------------------------------------------------------------

fn check_php(site: &SiteCtx, facts: &Facts, out: &mut Vec<Finding>) {
    let composer = read_json(&site.path.join("composer.json")).unwrap_or_default();
    let effective = site
        .php
        .map(str::to_string)
        .or_else(|| facts.path_php.clone());
    let php_fact = effective.as_ref().and_then(|v| facts.php.get(v));
    let running_full = php_fact
        .and_then(|f| f.full.clone())
        .or_else(|| effective.clone());

    if let Some(req) = composer["require"]["php"].as_str() {
        match (Constraint::parse(req, Dialect::Composer), &running_full) {
            (Err(_), _) => out.push(finding(
                "php.version",
                Severity::Info,
                format!("composer.json requires PHP `{req}`, which paddock can't evaluate."),
            )),
            (Ok(_), None) => out.push(finding(
                "php.version",
                Severity::Error,
                format!("This project needs PHP {req}, but no PHP is installed."),
            )),
            (Ok(c), Some(full)) => {
                if let Some(v) = Version::parse(full) {
                    if !c.matches(&v) {
                        let mut f = finding(
                            "php.version",
                            Severity::Error,
                            format!("This project needs PHP {req}, but the site runs PHP {full}."),
                        );
                        match best_php_for(&c, facts) {
                            Some(better) => {
                                f = f.with_fix(Fix::new(
                                    true,
                                    &["paddock", "use", &better, site.name],
                                ));
                                f.message.push_str(&format!(
                                    " PHP {better} is installed and compatible."
                                ));
                            }
                            None => f.message.push_str(" No installed PHP satisfies it."),
                        }
                        out.push(f);
                    }
                }
            }
        }
    }

    if let (Some(platform), Some(eff)) =
        (composer["config"]["platform"]["php"].as_str(), &effective)
    {
        if let Some(pv) = Version::parse(platform) {
            if pv.major_minor() != *eff {
                out.push(finding(
                    "php.platform",
                    Severity::Warning,
                    format!(
                        "composer.json pins config.platform.php to {platform}, but the site \
                         runs PHP {eff}. Dependencies were resolved for a different PHP."
                    ),
                ));
            }
        }
    }

    // Extensions: root requires, plus whatever the locked packages need, minus
    // anything a locked package `provide`s (polyfills).
    let (required, provided) = required_extensions(site.path, &composer);
    let Some(eff) = effective else { return };
    let Some(fact) = php_fact else { return };
    for (ext, dev) in required {
        if provided.contains(&ext) || fact.extensions.contains(&ext) {
            continue;
        }
        let sev = if dev {
            Severity::Warning
        } else {
            Severity::Error
        };
        let mut f = finding(
            format!("php.ext.{ext}"),
            sev,
            format!("PHP extension `{ext}` is required but not loaded in PHP {eff}."),
        );
        if TAP_EXTENSIONS.contains(&ext.as_str()) {
            f = f.with_fix(Fix::new(
                true,
                &["paddock", "php", "ext-install", &eff, &ext],
            ));
        } else if BUNDLED.contains(&ext.as_str()) {
            f = f.with_fix(Fix::new(false, &["paddock", "php", "repair", &eff]));
            f.message
                .push_str(" It ships with PHP, so the install may be damaged.");
        }
        out.push(f);
    }
}

/// `(extension, dev_only)` pairs the project needs, and the set that locked
/// packages provide themselves.
fn required_extensions(
    dir: &Path,
    composer: &serde_json::Value,
) -> (BTreeMap<String, bool>, BTreeSet<String>) {
    let mut req: BTreeMap<String, bool> = BTreeMap::new();
    let mut provided = BTreeSet::new();
    let mut add = |obj: &serde_json::Value, dev: bool| {
        if let Some(map) = obj.as_object() {
            for k in map.keys().filter(|k| k.starts_with("ext-")) {
                let e = req.entry(normalize_ext(k)).or_insert(dev);
                *e = *e && dev;
            }
        }
    };
    add(&composer["require"], false);
    add(&composer["require-dev"], true);
    if let Some(lock) = read_json(&dir.join("composer.lock")) {
        for (key, dev) in [("packages", false), ("packages-dev", true)] {
            for pkg in lock[key].as_array().into_iter().flatten() {
                add(&pkg["require"], dev);
                for k in pkg["provide"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.keys())
                    .chain(
                        pkg["replace"]
                            .as_object()
                            .into_iter()
                            .flat_map(|m| m.keys()),
                    )
                {
                    if k.starts_with("ext-") {
                        provided.insert(normalize_ext(k));
                    }
                }
            }
        }
    }
    (req, provided)
}

fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn check_composer_state(dir: &Path, out: &mut Vec<Finding>) {
    let vendor = dir.join("vendor");
    if !vendor.is_dir() {
        out.push(finding(
            "vendor.missing",
            Severity::Error,
            "Dependencies aren't installed: there's no vendor/ directory. Run `composer install`.",
        ));
        return;
    }
    let lock = dir.join("composer.lock");
    // installed.json is rewritten on every install/update; the vendor directory's
    // own mtime only changes when entries are added or removed.
    let installed = vendor.join("composer/installed.json");
    if let (Some(l), Some(i)) = (mtime(&lock), mtime(&installed)) {
        if l > i {
            out.push(finding(
                "vendor.stale",
                Severity::Warning,
                "composer.lock is newer than vendor/, so installed packages may be out of date. \
                 Run `composer install`.",
            ));
        }
    }
}

// ---- .env -------------------------------------------------------------------

/// Parse a dotenv file into key/value pairs (no interpolation).
pub fn parse_env(text: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        if let Some((k, v)) = line.split_once('=') {
            let mut v = v.trim();
            if let Some(i) = v.find(" #") {
                if !v.starts_with(['"', '\'']) {
                    v = v[..i].trim();
                }
            }
            let v = v.trim_matches(|c| c == '"' || c == '\'');
            m.insert(k.trim().to_string(), v.to_string());
        }
    }
    m
}

fn is_laravel(dir: &Path) -> bool {
    dir.join("artisan").is_file()
}

fn check_env_file(dir: &Path, out: &mut Vec<Finding>) {
    let env = dir.join(".env");
    let example = dir.join(".env.example");
    if !env.is_file() {
        if example.is_file() {
            out.push(finding(
                "env.missing",
                Severity::Error,
                "There's no .env file. Copy .env.example to .env and fill it in.",
            ));
        }
        return;
    }
    if is_laravel(dir) {
        let vars = std::fs::read_to_string(&env)
            .map(|t| parse_env(&t))
            .unwrap_or_default();
        if vars.get("APP_KEY").map(|v| v.is_empty()).unwrap_or(true) {
            out.push(finding(
                "env.app_key",
                Severity::Error,
                "APP_KEY is empty in .env, so encrypted values and sessions will fail. \
                 Run `php artisan key:generate`.",
            ));
        }
    }
}

// ---- database ---------------------------------------------------------------

/// A database a project's `.env` points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbDecl {
    /// `mysql` | `postgres`.
    pub engine: String,
    pub host: String,
    pub port: u16,
}

/// Work out the database a `.env` declares, or `None` for sqlite/unknown.
pub fn declared_database(vars: &BTreeMap<String, String>) -> Option<DbDecl> {
    let from_url = |url: &str| -> Option<DbDecl> {
        let (scheme, rest) = url.split_once("://")?;
        let engine = engine_of(scheme)?;
        let auth_host = rest.split(['/', '?']).next()?;
        let host_port = auth_host.rsplit('@').next()?;
        let (host, port) = match host_port.rsplit_once(':') {
            Some((h, p)) if p.parse::<u16>().is_ok() => (h, p.parse().ok()),
            _ => (host_port, None),
        };
        Some(DbDecl {
            port: port.unwrap_or_else(|| default_port(engine)),
            engine: engine.into(),
            host: host.to_string(),
        })
    };
    if let Some(url) = vars.get("DATABASE_URL").filter(|u| !u.is_empty()) {
        return from_url(url);
    }
    let conn = vars.get("DB_CONNECTION")?;
    let engine = engine_of(conn)?;
    let host = vars
        .get("DB_HOST")
        .filter(|h| !h.is_empty())
        .cloned()
        .unwrap_or_else(|| "127.0.0.1".into());
    let port = vars
        .get("DB_PORT")
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| default_port(engine));
    Some(DbDecl {
        engine: engine.into(),
        host,
        port,
    })
}

fn engine_of(s: &str) -> Option<&'static str> {
    match s.to_lowercase().as_str() {
        "mysql" | "mariadb" => Some("mysql"),
        "pgsql" | "postgres" | "postgresql" => Some("postgres"),
        _ => None,
    }
}

fn default_port(engine: &str) -> u16 {
    if engine == "postgres" {
        5432
    } else {
        3306
    }
}

fn check_database(site: &SiteCtx, facts: &Facts, out: &mut Vec<Finding>) {
    let Ok(text) = std::fs::read_to_string(site.path.join(".env")) else {
        return;
    };
    let Some(db) = declared_database(&parse_env(&text)) else {
        return;
    };
    if !matches!(
        db.host.as_str(),
        "127.0.0.1" | "localhost" | "::1" | "[::1]"
    ) {
        return;
    }
    if (facts.port_open)(db.port) {
        return;
    }
    let mut f = finding(
        "db.not_running",
        Severity::Error,
        format!(
            ".env points at a local {} database on port {}, but nothing is listening there.",
            db.engine, db.port
        ),
    );
    // A configured instance of the same engine family on that port can be started.
    fn family(e: &str) -> &str {
        match e {
            "mariadb" | "mysql" => "mysql",
            "postgres" => "postgres",
            other => other,
        }
    }
    if let Some(svc) = facts
        .services
        .iter()
        .find(|s| s.port == db.port && family(&s.engine) == db.engine)
    {
        f = f.with_fix(Fix::new(true, &["paddock", "service", "start", &svc.name]));
        f.message.push_str(&format!(
            " The `{}` service is configured for that port.",
            svc.name
        ));
    } else {
        f.message.push_str(
            " No paddock service is configured for it; create one with `paddock service create`.",
        );
    }
    out.push(f);
}

// ---- node -------------------------------------------------------------------

fn check_node(site: &SiteCtx, facts: &Facts, out: &mut Vec<Finding>) {
    let dir = site.path;
    let pkg = read_json(&dir.join("package.json"));
    if let Some(pin) = crate::node::read_pin(dir) {
        let raw = pin.version.trim();
        let dialect = Dialect::Npm;
        // `lts/*`, `node`, `latest` etc. can't be evaluated without a manager.
        let parsed = Constraint::parse(raw, dialect).ok().filter(|_| {
            raw.chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit() || "^~<>=v*xX".contains(c))
        });
        match (parsed, &facts.node) {
            (Some(c), Some(have)) => {
                if let Some(v) = Version::parse(have) {
                    if !c.matches(&v) {
                        let mut f = finding(
                            "node.version",
                            Severity::Warning,
                            format!(
                                "This project wants Node {raw} (from {}), but Node {} is active.",
                                pin.source.as_str(),
                                have.trim_start_matches('v')
                            ),
                        );
                        if let Some(n) = crate::node::normalize_range(raw) {
                            f = f.with_fix(Fix::new(false, &["paddock", "node", "install", &n]));
                        }
                        out.push(f);
                    }
                }
            }
            (Some(_), None) => out.push(
                finding(
                    "node.version",
                    Severity::Warning,
                    format!("This project wants Node {raw}, but Node isn't installed."),
                )
                .with_fix(Fix::new(
                    false,
                    &[
                        "paddock",
                        "node",
                        "install",
                        &crate::node::normalize_range(raw).unwrap_or_else(|| "lts".into()),
                    ],
                )),
            ),
            _ => {}
        }
    }
    if let Some(pkg) = pkg {
        let has_deps = ["dependencies", "devDependencies"]
            .iter()
            .any(|k| pkg[k].as_object().is_some_and(|m| !m.is_empty()));
        if has_deps && !dir.join("node_modules").is_dir() {
            out.push(
                finding(
                    "node.modules_missing",
                    Severity::Warning,
                    "package.json declares dependencies but node_modules/ is missing.",
                )
                .with_fix(Fix::new(
                    false,
                    &["paddock", "node", "deps", "--site", site.name],
                )),
            );
        }
    }
}

// ---- go / rust --------------------------------------------------------------

fn check_go(dir: &Path, facts: &Facts, out: &mut Vec<Finding>) {
    let Ok(text) = std::fs::read_to_string(dir.join("go.mod")) else {
        return;
    };
    let want = text.lines().find_map(|l| {
        let l = l.trim();
        l.strip_prefix("go ")
            .map(|v| v.trim().to_string())
            .filter(|v| v.chars().next().is_some_and(|c| c.is_ascii_digit()))
    });
    let Some(want) = want else { return };
    let Some(want_v) = Version::parse(&want) else {
        return;
    };
    match facts.go.as_deref().and_then(Version::parse) {
        None => out.push(finding(
            "go.version",
            Severity::Warning,
            format!("go.mod needs Go {want}, but Go isn't installed."),
        )),
        Some(have) if have < want_v => out.push(finding(
            "go.version",
            Severity::Warning,
            format!(
                "go.mod needs Go {want} or newer, but Go {have} is installed. (Go 1.21+ can fetch \
                 the toolchain itself when GOTOOLCHAIN allows it.)"
            ),
        )),
        _ => {}
    }
}

fn check_rust(dir: &Path, facts: &Facts, out: &mut Vec<Finding>) {
    let have = facts.rustc.as_deref().and_then(Version::parse);
    // Cargo `rust-version` is a minimum.
    if let Ok(text) = std::fs::read_to_string(dir.join("Cargo.toml")) {
        if let Some(want) = toml_str(&text, "package", "rust-version") {
            if let Some(w) = Version::parse(&want) {
                match have {
                    None => out.push(finding(
                        "rust.version",
                        Severity::Warning,
                        format!("Cargo.toml needs Rust {want}, but rustc isn't installed."),
                    )),
                    Some(h) if h < w => out.push(finding(
                        "rust.version",
                        Severity::Warning,
                        format!(
                            "Cargo.toml needs Rust {want} or newer, but rustc {h} is installed."
                        ),
                    )),
                    _ => {}
                }
            }
        }
    }
    // rust-toolchain(.toml): only numeric channels can be compared to rustc.
    let channel = std::fs::read_to_string(dir.join("rust-toolchain.toml"))
        .ok()
        .and_then(|t| toml_str(&t, "toolchain", "channel"))
        .or_else(|| {
            std::fs::read_to_string(dir.join("rust-toolchain"))
                .ok()
                .map(|t| t.trim().to_string())
        });
    if let Some(ch) = channel {
        if let (Some(w), Some(h)) = (Version::parse(&ch), have) {
            if ch.chars().next().is_some_and(|c| c.is_ascii_digit()) && w.0[..2] != h.0[..2] {
                out.push(finding(
                    "rust.toolchain",
                    Severity::Warning,
                    format!("The project pins Rust {ch}, but the active rustc is {h}."),
                ));
            }
        }
    }
}

fn toml_str(text: &str, table: &str, key: &str) -> Option<String> {
    let v: toml::Value = toml::from_str(text).ok()?;
    v.get(table)?.get(key)?.as_str().map(str::to_string)
}

/// Parse the output of `php -m` into normalised extension names.
pub fn parse_php_modules(output: &str) -> BTreeSet<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('['))
        .map(normalize_ext)
        .collect()
}

/// Pull a bare version number out of `node -v` / `go version` / `rustc -V` output.
pub fn extract_version(output: &str) -> Option<String> {
    output
        .split(|c: char| c.is_whitespace())
        .map(|w| w.trim_start_matches(['v', 'V']).trim_start_matches("go"))
        .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()) && w.contains('.'))
        .map(str::to_string)
}

/// Where a project's path lives, for callers that only have a string.
pub fn path_of(p: &str) -> PathBuf {
    PathBuf::from(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Tmp {
            let p = std::env::temp_dir().join(format!(
                "paddock-health-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn write(&self, rel: &str, body: &str) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn php(full: &str, exts: &[&str]) -> PhpFact {
        PhpFact {
            full: Some(full.into()),
            extensions: exts.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn facts() -> Facts {
        let mut f = Facts::empty();
        f.php
            .insert("8.1".into(), php("8.1.30", &["json", "mbstring"]));
        f.php
            .insert("8.3".into(), php("8.3.12", &["json", "mbstring", "redis"]));
        f
    }

    fn run(t: &Tmp, php: Option<&str>, f: &Facts) -> Vec<Finding> {
        check(
            &SiteCtx {
                name: "app",
                path: &t.0,
                php,
            },
            f,
        )
    }

    fn ids(v: &[Finding]) -> Vec<&str> {
        v.iter().map(|f| f.id.as_str()).collect()
    }

    #[test]
    fn php_version_mismatch_offers_compatible_installed() {
        let t = Tmp::new();
        t.write("composer.json", r#"{"require":{"php":"^8.2"}}"#);
        t.write("vendor/composer/installed.json", "{}");
        let found = run(&t, Some("8.1"), &facts());
        let f = found.iter().find(|f| f.id == "php.version").unwrap();
        assert_eq!(f.severity, Severity::Error);
        let fix = f.fix.as_ref().unwrap();
        assert_eq!(fix.argv, ["paddock", "use", "8.3", "app"]);
        assert!(fix.auto);
    }

    #[test]
    fn php_version_ok_and_unsatisfiable() {
        let t = Tmp::new();
        t.write("composer.json", r#"{"require":{"php":"^8.1"}}"#);
        t.write("vendor/composer/installed.json", "{}");
        assert!(run(&t, Some("8.3"), &facts()).is_empty());
        t.write("composer.json", r#"{"require":{"php":"^9.0"}}"#);
        let found = run(&t, Some("8.3"), &facts());
        assert!(found[0].fix.is_none());
        assert!(found[0].message.contains("No installed PHP"));
    }

    #[test]
    fn unpinned_site_uses_path_php_and_platform_mismatch_warns() {
        let t = Tmp::new();
        t.write(
            "composer.json",
            r#"{"require":{"php":">=8.0"},"config":{"platform":{"php":"8.1.0"}}}"#,
        );
        t.write("vendor/composer/installed.json", "{}");
        let mut f = facts();
        f.path_php = Some("8.3".into());
        let found = run(&t, None, &f);
        assert_eq!(ids(&found), ["php.platform"]);
        assert_eq!(found[0].severity, Severity::Warning);
    }

    #[test]
    fn missing_extension_from_require_and_lock_with_polyfill_provide() {
        let t = Tmp::new();
        t.write(
            "composer.json",
            r#"{"require":{"php":"^8.1","ext-redis":"*","ext-intl":"*","ext-mbstring":"*"}}"#,
        );
        t.write(
            "composer.lock",
            r#"{"packages":[
                {"name":"a/b","require":{"ext-imagick":"*","ext-ctype":"*"}},
                {"name":"symfony/polyfill-ctype","provide":{"ext-ctype":"*"}}],
              "packages-dev":[{"name":"c/d","require":{"ext-pcov":"*"}}]}"#,
        );
        t.write("vendor/composer/installed.json", "{}");
        let found = run(&t, Some("8.1"), &facts());
        let mut got = ids(&found);
        got.sort();
        assert_eq!(
            got,
            [
                "php.ext.imagick",
                "php.ext.intl",
                "php.ext.pcov",
                "php.ext.redis"
            ]
        );
        let by = |id: &str| found.iter().find(|f| f.id == id).unwrap();
        // tap extension: auto-installable; bundled one: repair, manual; dev-only: warning.
        assert_eq!(
            by("php.ext.redis").fix.as_ref().unwrap().argv,
            ["paddock", "php", "ext-install", "8.1", "redis"]
        );
        assert!(by("php.ext.redis").fix.as_ref().unwrap().auto);
        assert!(!by("php.ext.intl").fix.as_ref().unwrap().auto);
        assert_eq!(by("php.ext.pcov").severity, Severity::Warning);
        assert_eq!(by("php.ext.imagick").severity, Severity::Error);
    }

    #[test]
    fn extension_names_normalise() {
        assert_eq!(normalize_ext("ext-Zend-OPcache"), "opcache");
        assert_eq!(normalize_ext("Zend OPcache"), "opcache");
        assert_eq!(normalize_ext("ext-pdo_mysql"), "pdo_mysql");
        let m = parse_php_modules(
            "[PHP Modules]\nCore\nZend OPcache\nredis\n\n[Zend Modules]\nZend OPcache\n",
        );
        assert!(m.contains("opcache") && m.contains("redis") && m.contains("core"));
    }

    #[test]
    fn vendor_missing_and_stale() {
        let t = Tmp::new();
        t.write("composer.json", r#"{"require":{}}"#);
        assert_eq!(ids(&run(&t, Some("8.3"), &facts())), ["vendor.missing"]);

        t.write("vendor/composer/installed.json", "{}");
        t.write("composer.lock", "{}");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let f = std::fs::File::options()
            .write(true)
            .open(t.0.join("vendor/composer/installed.json"))
            .unwrap();
        f.set_modified(old).unwrap();
        assert_eq!(ids(&run(&t, Some("8.3"), &facts())), ["vendor.stale"]);

        let l = std::fs::File::options()
            .write(true)
            .open(t.0.join("composer.lock"))
            .unwrap();
        l.set_modified(old - std::time::Duration::from_secs(60))
            .unwrap();
        assert!(run(&t, Some("8.3"), &facts()).is_empty());
    }

    #[test]
    fn env_missing_and_app_key() {
        let t = Tmp::new();
        t.write(".env.example", "APP_KEY=\n");
        assert_eq!(ids(&run(&t, None, &facts())), ["env.missing"]);
        // No .env.example and no .env: nothing to say.
        let t2 = Tmp::new();
        assert!(run(&t2, None, &facts()).is_empty());
        // Laravel with empty key.
        t.write(".env", "APP_KEY=\nAPP_ENV=local\n");
        t.write("artisan", "");
        assert_eq!(ids(&run(&t, None, &facts())), ["env.app_key"]);
        t.write(".env", "APP_KEY=base64:abc=\n");
        assert!(run(&t, None, &facts()).is_empty());
        // Non-Laravel projects don't need an APP_KEY.
        let t3 = Tmp::new();
        t3.write(".env", "FOO=1\n");
        assert!(run(&t3, None, &facts()).is_empty());
    }

    #[test]
    fn database_declared_but_down_offers_service_start() {
        let t = Tmp::new();
        t.write(
            ".env",
            "DB_CONNECTION=mysql\nDB_HOST=127.0.0.1\nDB_PORT=3307\n",
        );
        let mut f = facts();
        f.services.push(ServiceFact {
            name: "mariadb-11".into(),
            engine: "mariadb".into(),
            port: 3307,
        });
        let found = run(&t, None, &f);
        assert_eq!(ids(&found), ["db.not_running"]);
        assert_eq!(
            found[0].fix.as_ref().unwrap().argv,
            ["paddock", "service", "start", "mariadb-11"]
        );
        // Running: no finding.
        f.port_open = Box::new(|p| p == 3307);
        assert!(run(&t, None, &f).is_empty());
        // No matching service: finding without a fix.
        let found = run(&t, None, &facts());
        assert!(found[0].fix.is_none());
    }

    #[test]
    fn database_url_sqlite_and_remote_hosts() {
        let mk = |s: &str| declared_database(&parse_env(s));
        assert_eq!(
            mk("DATABASE_URL=postgresql://u:p@localhost:5433/db").unwrap(),
            DbDecl {
                engine: "postgres".into(),
                host: "localhost".into(),
                port: 5433
            }
        );
        assert_eq!(mk("DATABASE_URL=mysql://u@db/x").unwrap().port, 3306);
        assert!(mk("DB_CONNECTION=sqlite\n").is_none());
        let t = Tmp::new();
        t.write(".env", "DB_CONNECTION=pgsql\nDB_HOST=db.internal\n");
        assert!(run(&t, None, &facts()).is_empty());
        t.write(".env", "DB_CONNECTION=pgsql\n# DB_HOST=x\n");
        assert_eq!(ids(&run(&t, None, &facts())), ["db.not_running"]);
    }

    #[test]
    fn node_version_and_modules() {
        let t = Tmp::new();
        t.write(".nvmrc", "20\n");
        t.write("package.json", r#"{"dependencies":{"vue":"^3"}}"#);
        let mut f = facts();
        f.node = Some("v18.19.0".into());
        let found = run(&t, None, &f);
        assert_eq!(ids(&found), ["node.version", "node.modules_missing"]);
        assert_eq!(
            found[0].fix.as_ref().unwrap().argv,
            ["paddock", "node", "install", "20"]
        );
        assert!(!found[0].fix.as_ref().unwrap().auto);
        t.write("node_modules/.keep", "");
        f.node = Some("v20.11.0".into());
        assert!(run(&t, None, &f).is_empty());
        // `lts/*` can't be evaluated: stay quiet.
        t.write(".nvmrc", "lts/*\n");
        f.node = Some("v18.0.0".into());
        assert!(run(&t, None, &f).is_empty());
    }

    #[test]
    fn node_engines_range_is_checked() {
        let t = Tmp::new();
        t.write("package.json", r#"{"engines":{"node":">=18 <21"}}"#);
        let mut f = facts();
        f.node = Some("v22.1.0".into());
        assert_eq!(ids(&run(&t, None, &f)), ["node.version"]);
        f.node = None;
        assert_eq!(ids(&run(&t, None, &f)), ["node.version"]);
        f.node = Some("20.0.0".into());
        assert!(run(&t, None, &f).is_empty());
    }

    #[test]
    fn go_directive() {
        let t = Tmp::new();
        t.write("go.mod", "module x\n\ngo 1.22\n\ntoolchain go1.22.3\n");
        let mut f = facts();
        f.go = Some("1.21.5".into());
        assert_eq!(ids(&run(&t, None, &f)), ["go.version"]);
        f.go = Some("1.23.0".into());
        assert!(run(&t, None, &f).is_empty());
        f.go = None;
        assert_eq!(ids(&run(&t, None, &f)), ["go.version"]);
    }

    #[test]
    fn rust_version_and_toolchain() {
        let t = Tmp::new();
        t.write(
            "Cargo.toml",
            "[package]\nname=\"x\"\nrust-version=\"1.80\"\n",
        );
        t.write("rust-toolchain.toml", "[toolchain]\nchannel = \"1.75.0\"\n");
        let mut f = facts();
        f.rustc = Some("1.78.0".into());
        let mut got = ids(&run(&t, None, &f))
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        got.sort();
        assert_eq!(got, ["rust.toolchain", "rust.version"]);
        f.rustc = Some("1.82.0".into());
        // Newer than the minimum, but not the pinned channel.
        assert_eq!(ids(&run(&t, None, &f)), ["rust.toolchain"]);
        // "stable"/"nightly" are not comparable.
        t.write("rust-toolchain", "stable\n");
        std::fs::remove_file(t.0.join("rust-toolchain.toml")).unwrap();
        assert!(run(&t, None, &f).is_empty());
    }

    #[test]
    fn summary_counts() {
        let fs = vec![
            finding("a", Severity::Warning, "w"),
            finding("b", Severity::Error, "e"),
            finding("c", Severity::Info, "i"),
        ];
        assert_eq!(
            summarize(&fs),
            Summary {
                ok: false,
                warnings: 1,
                errors: 1
            }
        );
        assert!(summarize(&[]).ok);
    }

    #[test]
    fn extracts_tool_versions() {
        assert_eq!(extract_version("v20.11.0\n").unwrap(), "20.11.0");
        assert_eq!(
            extract_version("go version go1.22.3 darwin/arm64").unwrap(),
            "1.22.3"
        );
        assert_eq!(
            extract_version("rustc 1.78.0 (9b00956e5 2024-04-29)").unwrap(),
            "1.78.0"
        );
    }
}
