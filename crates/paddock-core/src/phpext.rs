//! PHP extensions per PHP version, and per site.
//!
//! Homebrew PHP loads every installed extension globally, through live
//! `conf.d/*.ini` files that Paddock never edits. PHP has no directive to
//! unload an extension, so "off" is done by giving a pool a private mirror of
//! the system `conf.d` with the extension's line commented out
//! ([`write_effective`]), reached through `PHP_INI_SCAN_DIR` without the usual
//! leading `:`. "On" adds a `zz-paddock-ext.ini` to that same mirror.
//!
//! Two layers of intent, both Paddock-owned:
//! - global, per PHP binary: [`ExtState`] in `~/.paddock/php/<key>/ext-state.json`
//! - per site: `Link.php_ext_on` / `php_ext_off` in the site config
//!
//! [`effective_tokens`] folds both into a sorted list of `+name`/`-name` tokens.
//! The daemon keys a php-fpm master by that list, so sites with no overrides
//! keep sharing one master and nothing here runs for them.
//!
//! Installs go through Homebrew only (the `shivammathur/extensions` tap, which
//! is what the installed PHP is built against), with argv arrays and a strict
//! allow-list of names. PECL is deliberately not used: Homebrew's `pecl` writes
//! into the keg and edits `php.ini`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};

/// One extension Paddock knows how to install.
pub struct Allowed {
    /// The name `php -m` reports (lowercase).
    pub name: &'static str,
    /// Formula base in the tap: the formula is `<tap>/<formula>@<major.minor>`.
    pub formula: &'static str,
    /// Loaded with `zend_extension` rather than `extension`.
    pub zend: bool,
    /// Homebrew formulae the extension links against, for `doctor`.
    pub libs: &'static [&'static str],
    /// Extra advice shown by `doctor` (taps, licences).
    pub note: &'static str,
}

/// The allow-list. Names outside it are never passed to Homebrew. `openswoole`
/// has no formula in the tap, so it is not offered (use `swoole`).
pub const ALLOWED: &[Allowed] = &[
    a("redis", "phpredis", &[], ""),
    a("imagick", "imagick", &["imagemagick"], ""),
    z(
        "xdebug",
        "xdebug",
        "Xdebug is switched per site with `paddock xdebug mode`, not here.",
    ),
    a("swoole", "swoole", &["openssl@3", "pcre2"], ""),
    a("mongodb", "mongodb", &["openssl@3", "icu4c"], ""),
    a("apcu", "apcu", &[], ""),
    a("memcached", "memcached", &["libmemcached", "zlib"], ""),
    a("igbinary", "igbinary", &[], ""),
    a("msgpack", "msgpack", &[], ""),
    a("pcov", "pcov", &[], ""),
    a(
        "grpc",
        "grpc",
        &["openssl@3"],
        "grpc compiles from source and can take 10+ minutes.",
    ),
    a("protobuf", "protobuf", &[], ""),
    a("yaml", "yaml", &["libyaml"], ""),
    a("ssh2", "ssh2", &["libssh2"], ""),
    a("sqlsrv", "sqlsrv", &["unixodbc"], MSSQL_NOTE),
    a("pdo_sqlsrv", "pdo_sqlsrv", &["unixodbc"], MSSQL_NOTE),
    a(
        "spx",
        "spx",
        &["zlib"],
        "SPX is switched per site with `paddock profile`.",
    ),
];

const MSSQL_NOTE: &str = "Needs Microsoft's ODBC driver: `brew tap microsoft/mssql-release` then \
`HOMEBREW_ACCEPT_EULA=Y brew install msodbcsql18` (Paddock will not accept the EULA for you).";

const fn a(
    name: &'static str,
    formula: &'static str,
    libs: &'static [&'static str],
    note: &'static str,
) -> Allowed {
    Allowed {
        name,
        formula,
        zend: false,
        libs,
        note,
    }
}
const fn z(name: &'static str, formula: &'static str, note: &'static str) -> Allowed {
    Allowed {
        name,
        formula,
        zend: true,
        libs: &[],
        note,
    }
}

/// The Homebrew tap extensions install from.
pub const TAP: &str = "shivammathur/extensions";

pub fn allowed(name: &str) -> Option<&'static Allowed> {
    let n = name.trim().to_ascii_lowercase();
    ALLOWED.iter().find(|e| e.name == n)
}

/// `major.minor`, digits only. Everything that reaches a path or an argv goes
/// through this or [`allowed`].
pub fn valid_version(v: &str) -> bool {
    let Some((a, b)) = v.split_once('.') else {
        return false;
    };
    let ok = |s: &str| !s.is_empty() && s.len() <= 2 && s.bytes().all(|c| c.is_ascii_digit());
    ok(a) && ok(b)
}

/// Any extension name we will touch in an ini or a state file: lowercase
/// letters, digits, `_`. (Allow-list names always satisfy this; names that are
/// merely *loaded* by the system also do.)
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 40
        && n.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

// ---------------------------------------------------------------- running

/// What a finished process said.
#[derive(Debug, Clone, Default)]
pub struct RunOut {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// The seam for every process we start (`php`, `php-fpm`, `brew`), so tests run
/// without touching the machine.
pub trait Runner {
    /// Run `prog` with `args` (an argv array, never a shell string) and `env`
    /// overrides; `None` removes a variable. Output is bounded.
    fn run(&self, prog: &Path, args: &[String], env: &[(String, Option<String>)]) -> RunOut;
}

/// The real thing.
pub struct SystemRunner;

const MAX_OUT: usize = 256 * 1024;

impl Runner for SystemRunner {
    fn run(&self, prog: &Path, args: &[String], env: &[(String, Option<String>)]) -> RunOut {
        let mut cmd = std::process::Command::new(prog);
        cmd.args(args);
        for (k, v) in env {
            match v {
                Some(v) => cmd.env(k, v),
                None => cmd.env_remove(k),
            };
        }
        match cmd.output() {
            Ok(o) => RunOut {
                ok: o.status.success(),
                stdout: bounded(&o.stdout),
                stderr: bounded(&o.stderr),
            },
            Err(e) => RunOut {
                ok: false,
                stdout: String::new(),
                stderr: e.to_string(),
            },
        }
    }
}

fn bounded(b: &[u8]) -> String {
    String::from_utf8_lossy(&b[..b.len().min(MAX_OUT)]).into_owned()
}

fn s(v: &str) -> String {
    v.to_string()
}

/// Environment for a `php` that should see exactly `scan` (or the system's own
/// scan dir when `None`).
pub fn scan_env(scan: Option<&str>) -> Vec<(String, Option<String>)> {
    vec![("PHP_INI_SCAN_DIR".into(), scan.map(s))]
}

/// The modules `php -m` reports (lowercase, both `[PHP Modules]` and
/// `[Zend Modules]`), plus anything it complained about while starting.
pub fn loaded(r: &dyn Runner, php: &Path, scan: Option<&str>) -> (BTreeSet<String>, Vec<String>) {
    let out = r.run(
        php,
        &[
            "-d".into(),
            "display_errors=stderr".into(),
            "-d".into(),
            "error_reporting=E_ALL".into(),
            "-m".into(),
        ],
        &scan_env(scan),
    );
    let mods = out
        .stdout
        .lines()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty() && !l.starts_with('['))
        .collect();
    let warns = out
        .stderr
        .lines()
        .filter(|l| l.contains("Unable to load") || l.contains("Warning") || l.contains("Fatal"))
        .map(|l| l.trim().to_string())
        .take(10)
        .collect();
    (mods, warns)
}

// ---------------------------------------------------------------- ini parsing

/// The extension an ini line loads, if it is an `extension=`/`zend_extension=`
/// line (commented or not): `(name, zend, commented, value)`.
pub fn parse_ext_line(line: &str) -> Option<(String, bool, bool, String)> {
    let t = line.trim();
    let commented = t.starts_with(';');
    let body = t.trim_start_matches([';', ' ', '\t']);
    let (key, value) = body.split_once('=')?;
    let zend = match key.trim().to_ascii_lowercase().as_str() {
        "extension" => false,
        "zend_extension" => true,
        _ => return None,
    };
    let value = value.trim().trim_matches(['"', '\'']).to_string();
    let base = value.rsplit('/').next()?;
    let base = base
        .strip_suffix(".so")
        .or_else(|| base.strip_suffix(".dll"))
        .unwrap_or(base);
    let name = base
        .strip_prefix("php_")
        .unwrap_or(base)
        .to_ascii_lowercase();
    valid_name(&name).then_some((name, zend, commented, value))
}

/// Comment out every live line loading an extension in `disabled`.
fn disable_in(text: &str, disabled: &BTreeSet<String>) -> String {
    let mut out: Vec<String> = text
        .lines()
        .map(|l| match parse_ext_line(l) {
            Some((n, _, false, _)) if disabled.contains(&n) => {
                format!("; disabled by paddock: {l}")
            }
            _ => l.to_string(),
        })
        .collect();
    out.push(String::new());
    out.join("\n")
}

/// The scan dir a PHP reads by default.
fn system_dir(php: &Path) -> Option<PathBuf> {
    crate::xdebug::system_conf_dir(php)
}

/// Where `name`'s shared object is, for this PHP: its extension dir, the
/// Homebrew keg, or the path a system ini mentions (commented-out lines count:
/// that is how `brew` leaves an extension it installed but didn't enable).
pub fn locate(r: &dyn Runner, php: &Path, version: &str, name: &str) -> Option<PathBuf> {
    if !valid_name(name) || !valid_version(version) {
        return None;
    }
    let file = format!("{name}.so");
    let out = r.run(
        php,
        &[
            "-n".into(),
            "-r".into(),
            "echo ini_get('extension_dir');".into(),
        ],
        &scan_env(None),
    );
    let dir = out.stdout.trim();
    if !dir.is_empty() {
        let p = Path::new(dir).join(&file);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(al) = allowed(name) {
        for prefix in crate::php::BREW_PREFIXES {
            let p = Path::new(prefix)
                .join("opt")
                .join(format!("{}@{version}", al.formula))
                .join(&file);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let sys = system_dir(php)?;
    for e in std::fs::read_dir(sys).ok()?.flatten() {
        let Ok(text) = std::fs::read_to_string(e.path()) else {
            continue;
        };
        for l in text.lines() {
            if let Some((n, _, _, v)) = parse_ext_line(l) {
                if n == name && v.starts_with('/') && Path::new(&v).is_file() {
                    return Some(PathBuf::from(v));
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------- state

/// Paddock's global intent for one PHP binary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtState {
    /// Loaded in every pool of this PHP, though the system does not load them.
    #[serde(default)]
    pub enabled: BTreeSet<String>,
    /// Not loaded in any pool, though the system ini loads them.
    #[serde(default)]
    pub disabled: BTreeSet<String>,
}

fn state_file(home: Option<&str>, php: &Path) -> Result<PathBuf> {
    Ok(crate::paths::php_dir(home, php)?.join("ext-state.json"))
}

pub fn load_state(home: Option<&str>, php: &Path) -> ExtState {
    state_file(home, php)
        .ok()
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_state(home: Option<&str>, php: &Path, st: &ExtState) -> Result<()> {
    let f = state_file(home, php)?;
    let dir = f.parent().expect("state file has a parent");
    std::fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
    let tmp = f.with_extension("json.tmp");
    let body = serde_json::to_vec_pretty(st).map_err(|e| CoreError::Message(e.to_string()))?;
    std::fs::write(&tmp, body).map_err(|e| CoreError::io(&tmp, e))?;
    std::fs::rename(&tmp, &f).map_err(|e| CoreError::io(&f, e))
}

/// Global intent plus one site's overrides, as sorted `+name` / `-name` tokens.
/// Empty means "exactly what the system loads" (the shared master).
pub fn effective_tokens(global: &ExtState, site_on: &[String], site_off: &[String]) -> Vec<String> {
    let mut m: BTreeMap<&str, bool> = BTreeMap::new();
    for n in &global.enabled {
        m.insert(n, true);
    }
    for n in &global.disabled {
        m.insert(n, false);
    }
    for n in site_on {
        m.insert(n, true);
    }
    for n in site_off {
        m.insert(n, false);
    }
    m.into_iter()
        .filter(|(n, _)| valid_name(n))
        .map(|(n, on)| format!("{}{n}", if on { '+' } else { '-' }))
        .collect()
}

// ---------------------------------------------------------------- mirror

/// Build the mirror conf.d for `tokens` under `dest/ext-conf.d`, returning that
/// directory and any warnings (an enabled extension whose `.so` is missing).
/// The mirror is rebuilt from scratch each time.
pub fn write_effective(
    r: &dyn Runner,
    php: &Path,
    version: &str,
    tokens: &[String],
    dest: &Path,
) -> Result<(PathBuf, Vec<String>)> {
    write_effective_from(r, php, system_dir(php), version, tokens, dest)
}

fn write_effective_from(
    r: &dyn Runner,
    php: &Path,
    sys: Option<PathBuf>,
    version: &str,
    tokens: &[String],
    dest: &Path,
) -> Result<(PathBuf, Vec<String>)> {
    let dir = dest.join("ext-conf.d");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| CoreError::io(&dir, e))?;
    let disabled: BTreeSet<String> = tokens
        .iter()
        .filter_map(|t| t.strip_prefix('-'))
        .map(s)
        .collect();
    let mut warnings = Vec::new();

    if let Some(sys) = sys {
        if let Ok(rd) = std::fs::read_dir(&sys) {
            let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            files.sort();
            for p in files {
                let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    continue;
                };
                if !name.ends_with(".ini") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&p) else {
                    continue;
                };
                let out = dir.join(&name);
                std::fs::write(&out, disable_in(&text, &disabled))
                    .map_err(|e| CoreError::io(&out, e))?;
            }
        }
    }

    let mut extra = String::from("; Managed by paddock: extensions enabled for this pool.\n");
    let mut any = false;
    for t in tokens {
        let Some(n) = t.strip_prefix('+') else {
            continue;
        };
        // xdebug and spx have their own switches and loaders.
        if n == "xdebug" || n == "spx" {
            continue;
        }
        match locate(r, php, version, n) {
            Some(so) => {
                any = true;
                let key = if allowed(n).is_some_and(|a| a.zend) {
                    "zend_extension"
                } else {
                    "extension"
                };
                extra.push_str(&format!("{key}={}\n", so.display()));
            }
            None => warnings.push(format!(
                "{n}: no shared object found for PHP {version}; not loaded"
            )),
        }
    }
    if any {
        let f = dir.join("zz-paddock-ext.ini");
        std::fs::write(&f, extra).map_err(|e| CoreError::io(&f, e))?;
    }
    Ok((dir, warnings))
}

/// `PHP_INI_SCAN_DIR` that reads exactly `dirs` (no leading separator: the
/// system conf.d is not scanned, because the mirror stands in for it).
pub fn exclusive_scan_env(dirs: &[PathBuf]) -> String {
    let sep = if cfg!(windows) { ";" } else { ":" };
    dirs.iter()
        .map(|d| d.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(sep)
}

// ---------------------------------------------------------------- verify

/// Check that `tokens` produce a PHP that starts cleanly with `want` loaded
/// (`Some(true)`), absent (`Some(false)`) or without an opinion (`None`), and
/// that `php-fpm -t` accepts it. `scratch` is a private directory we own.
pub fn verify(
    r: &dyn Runner,
    php: &Path,
    version: &str,
    tokens: &[String],
    name: &str,
    want: Option<bool>,
    scratch: &Path,
) -> std::result::Result<(), String> {
    let (dir, _) = write_effective(r, php, version, tokens, scratch).map_err(|e| e.to_string())?;
    let env = exclusive_scan_env(std::slice::from_ref(&dir));
    let (mods, warns) = loaded(r, php, Some(&env));
    if let Some(w) = warns
        .iter()
        .find(|w| w.contains("Unable to load") || w.contains("Fatal"))
    {
        return Err(format!(
            "PHP {version} fails to start with this change: {w}"
        ));
    }
    match want {
        Some(true) if !mods.contains(name) => {
            return Err(format!(
                "{name} did not load for PHP {version} (not in `php -m`){}",
                hint_for(&warns)
            ))
        }
        Some(false) if mods.contains(name) => {
            return Err(format!(
            "{name} is still loaded for PHP {version}; its ini is not one Paddock can switch off"
        ))
        }
        _ => {}
    }
    if let Some(fpm) = fpm_binary(php) {
        let conf = scratch.join("verify-fpm.conf");
        let body = format!(
            "[global]\nerror_log = {0}/verify-fpm.log\ndaemonize = no\n[www]\nlisten = 127.0.0.1:19999\npm = ondemand\npm.max_children = 1\n",
            scratch.display()
        );
        std::fs::write(&conf, body).map_err(|e| e.to_string())?;
        let out = r.run(
            &fpm,
            &[
                "-t".into(),
                "-y".into(),
                conf.to_string_lossy().into_owned(),
            ],
            &scan_env(Some(&env)),
        );
        if !out.ok || out.stderr.contains("Unable to load") {
            let first = out
                .stderr
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("php-fpm -t failed");
            return Err(format!("php-fpm rejects this change: {first}"));
        }
    }
    Ok(())
}

fn hint_for(warns: &[String]) -> String {
    warns.first().map(|w| format!(": {w}")).unwrap_or_default()
}

/// The `php-fpm` that belongs to a `php` binary (Homebrew keg layout).
pub fn fpm_binary(php: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(php).unwrap_or_else(|_| php.to_path_buf());
    for base in [php, real.as_path()] {
        let dir = base.parent()?;
        for c in [
            dir.parent().map(|p| p.join("sbin/php-fpm")),
            Some(dir.join("php-fpm")),
        ]
        .into_iter()
        .flatten()
        {
            if c.is_file() {
                return Some(c);
            }
        }
    }
    None
}

/// A fresh private directory (mode 0700) for verification scratch files.
pub fn private_scratch(home: Option<&str>) -> Result<PathBuf> {
    let base = crate::paths::paddock_dir(home)?.join("tmp");
    std::fs::create_dir_all(&base).map_err(|e| CoreError::io(&base, e))?;
    let dir = base.join(format!(
        "ext-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir(&dir).map_err(|e| CoreError::io(&dir, e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

// ---------------------------------------------------------------- listing

/// How one extension stands for one PHP version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtInfo {
    pub name: String,
    /// `loaded` in a plain `php`; `available` (installed, not loaded);
    /// `installable` (allow-listed, not installed).
    pub status: String,
    /// Loaded because the system's ini loads it (Paddock can mask it per pool).
    pub system: bool,
    /// Paddock global intent: `on`, `off`, or empty.
    pub global: String,
    /// Allow-listed for `ext install`.
    pub installable: bool,
    pub note: String,
}

/// Core extensions that ship inside PHP: shown as loaded, never offered.
pub fn list(r: &dyn Runner, home: Option<&str>, php: &Path, version: &str) -> Vec<ExtInfo> {
    let (mods, _) = loaded(r, php, None);
    let st = load_state(home, php);
    let sys_loaded = system_loaded(php);
    let mut out: Vec<ExtInfo> = Vec::new();
    let mut seen = BTreeSet::new();
    for m in &mods {
        seen.insert(m.clone());
        out.push(ExtInfo {
            name: m.clone(),
            status: "loaded".into(),
            system: sys_loaded.contains(m),
            global: if st.disabled.contains(m) {
                "off".into()
            } else {
                String::new()
            },
            installable: false,
            note: String::new(),
        });
    }
    for al in ALLOWED {
        if seen.contains(al.name) {
            if let Some(e) = out.iter_mut().find(|e| e.name == al.name) {
                e.installable = true;
                e.note = al.note.into();
            }
            continue;
        }
        let present = locate(r, php, version, al.name).is_some();
        out.push(ExtInfo {
            name: al.name.into(),
            status: if present { "available" } else { "installable" }.into(),
            system: false,
            global: if st.enabled.contains(al.name) {
                "on".into()
            } else {
                String::new()
            },
            installable: !present,
            note: al.note.into(),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Extension names the system `conf.d` loads on live lines.
fn system_loaded(php: &Path) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let Some(dir) = system_dir(php) else {
        return set;
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return set;
    };
    for e in rd.flatten() {
        if let Ok(t) = std::fs::read_to_string(e.path()) {
            for l in t.lines() {
                if let Some((n, _, false, _)) = parse_ext_line(l) {
                    set.insert(n);
                }
            }
        }
    }
    set
}

// ---------------------------------------------------------------- install

/// The commands an install runs, in order, as argv arrays. Errors on a name
/// outside the allow-list or a malformed version.
pub fn install_plan(version: &str, name: &str) -> std::result::Result<Vec<Vec<String>>, String> {
    if !valid_version(version) {
        return Err(format!("expected a PHP version like 8.3 (got `{version}`)"));
    }
    let Some(al) = allowed(name) else {
        return Err(format!(
            "`{name}` is not on Paddock's install list ({}).",
            ALLOWED
                .iter()
                .map(|a| a.name)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    };
    Ok(vec![
        vec!["brew".into(), "tap".into(), TAP.into()],
        vec![
            "brew".into(),
            "install".into(),
            format!("{TAP}/{}@{version}", al.formula),
        ],
    ])
}

/// Does the tap carry a formula for this extension and version? Reads the
/// tap's checkout; `None` when the tap isn't present yet (it gets tapped).
pub fn tap_has(version: &str, name: &str) -> Option<bool> {
    let al = allowed(name)?;
    for prefix in crate::php::BREW_PREFIXES {
        let f = Path::new(prefix).join("Library/Taps/shivammathur/homebrew-extensions/Formula");
        if f.is_dir() {
            return Some(f.join(format!("{}@{version}.rb", al.formula)).is_file());
        }
    }
    None
}

// ---------------------------------------------------------------- doctor

/// One finding from `ext doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub ext: String,
    pub problem: String,
    pub fix: String,
}

/// Homebrew formulae named by dyld "Library not loaded" lines.
pub fn missing_libs(stderr: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for l in stderr.lines() {
        let Some(i) = l.find("Library not loaded:") else {
            continue;
        };
        let path = l[i + "Library not loaded:".len()..].trim();
        let rest = path
            .rfind("/opt/")
            .map(|j| &path[j + 5..])
            .or_else(|| path.find("/Cellar/").map(|j| &path[j + 8..]));
        if let Some(rest) = rest {
            if let Some(f) = rest.split('/').next() {
                if f.bytes().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, b'@' | b'.' | b'_' | b'+' | b'-')
                }) && !f.is_empty()
                {
                    out.insert(f.to_string());
                }
            }
        }
    }
    out.into_iter().collect()
}

/// Explain what stops extensions from working for one PHP version.
pub fn doctor(r: &dyn Runner, home: Option<&str>, php: &Path, version: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let (_, warns) = loaded(r, php, None);
    for w in &warns {
        let ext = w
            .split('\'')
            .nth(1)
            .and_then(|p| p.rsplit('/').next())
            .map(|b| b.trim_end_matches(".so").to_string())
            .unwrap_or_default();
        out.push(Finding {
            ext,
            problem: w.clone(),
            fix: format!("`paddock php fix {version}` turns off extensions that fail to load."),
        });
    }
    // Libraries a failing load is missing, from the dynamic loader's own words.
    let raw = r.run(
        php,
        &[
            "-d".into(),
            "display_errors=stderr".into(),
            "-r".into(),
            "exit(0);".into(),
        ],
        &scan_env(None),
    );
    for lib in missing_libs(&raw.stderr) {
        out.push(Finding {
            ext: String::new(),
            problem: format!("a shared library is missing: {lib}"),
            fix: format!("brew install {lib}"),
        });
    }
    let st = load_state(home, php);
    for al in ALLOWED {
        let wanted = st.enabled.contains(al.name);
        let present = locate(r, php, version, al.name).is_some();
        if !(wanted || present) {
            continue;
        }
        for lib in al.libs {
            if !crate::php::BREW_PREFIXES
                .iter()
                .any(|p| Path::new(p).join("opt").join(lib).exists())
            {
                out.push(Finding {
                    ext: al.name.into(),
                    problem: format!(
                        "{} needs `{lib}`, which Homebrew does not have installed",
                        al.name
                    ),
                    fix: format!("brew install {lib}"),
                });
            }
        }
        if !al.note.is_empty() && matches!(al.name, "sqlsrv" | "pdo_sqlsrv") {
            out.push(Finding {
                ext: al.name.into(),
                problem: "needs Microsoft's ODBC driver".into(),
                fix: al.note.into(),
            });
        }
        if wanted && !present {
            out.push(Finding {
                ext: al.name.into(),
                problem: format!("enabled by Paddock but not installed for PHP {version}"),
                fix: format!("paddock php ext install {} --php {version}", al.name),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Replays canned outputs keyed by program basename + first arg.
    #[derive(Default)]
    struct Fake {
        calls: RefCell<Vec<Vec<String>>>,
        ext_dir: String,
        modules: String,
        stderr: String,
        fpm_ok: bool,
    }
    impl Runner for Fake {
        fn run(&self, prog: &Path, args: &[String], env: &[(String, Option<String>)]) -> RunOut {
            let mut call = vec![prog.to_string_lossy().into_owned()];
            call.extend(args.iter().cloned());
            self.calls.borrow_mut().push(call);
            let name = prog.file_name().unwrap().to_string_lossy().into_owned();
            if name == "php-fpm" {
                return RunOut {
                    ok: self.fpm_ok,
                    ..Default::default()
                };
            }
            if args.iter().any(|a| a == "-m") {
                // A scan dir with the redis line commented hides it.
                let hide = env.iter().any(|(k, v)| {
                    k == "PHP_INI_SCAN_DIR"
                        && v.as_deref().is_some_and(|d| {
                            std::fs::read_to_string(Path::new(d).join("20-redis.ini")).is_ok_and(
                                |t| {
                                    !t.lines().any(|l| {
                                        matches!(parse_ext_line(l), Some((_, _, false, _)))
                                    })
                                },
                            )
                        })
                });
                let m = if hide {
                    self.modules.replace("redis\n", "")
                } else {
                    self.modules.clone()
                };
                return RunOut {
                    ok: true,
                    stdout: m,
                    stderr: self.stderr.clone(),
                };
            }
            if args.iter().any(|a| a == "-r") {
                return RunOut {
                    ok: true,
                    stdout: self.ext_dir.clone(),
                    ..Default::default()
                };
            }
            RunOut {
                ok: true,
                ..Default::default()
            }
        }
    }

    #[test]
    fn the_mirror_masks_system_extensions_and_adds_enabled_ones() {
        let root = std::env::temp_dir().join(format!("pdk-ext-mirror-{}", std::process::id()));
        let sys = root.join("sys");
        let exts = root.join("exts");
        let dest = root.join("dest");
        std::fs::create_dir_all(&sys).unwrap();
        std::fs::create_dir_all(&exts).unwrap();
        std::fs::write(exts.join("imagick.so"), b"").unwrap();
        std::fs::write(sys.join("20-redis.ini"), "[redis]\nextension=redis.so\n").unwrap();
        std::fs::write(sys.join("php.txt"), "ignored").unwrap();
        let fake = Fake {
            ext_dir: exts.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let tokens = vec![
            "+imagick".to_string(),
            "+apcu".to_string(),
            "-redis".to_string(),
        ];
        let (dir, warns) = write_effective_from(
            &fake,
            Path::new("/x/php"),
            Some(sys.clone()),
            "8.3",
            &tokens,
            &dest,
        )
        .unwrap();
        let redis = std::fs::read_to_string(dir.join("20-redis.ini")).unwrap();
        assert!(redis.contains("; disabled by paddock: extension=redis.so"));
        let extra = std::fs::read_to_string(dir.join("zz-paddock-ext.ini")).unwrap();
        assert!(extra.contains(&format!("extension={}", exts.join("imagick.so").display())));
        assert!(!extra.contains("apcu"));
        assert!(warns.iter().any(|w| w.starts_with("apcu:")));
        assert!(!dir.join("php.txt").exists());
        // The system dir was only read.
        assert_eq!(
            std::fs::read_to_string(sys.join("20-redis.ini")).unwrap(),
            "[redis]\nextension=redis.so\n"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn allow_list_is_strict() {
        assert!(allowed("Redis").is_some());
        assert!(allowed("redis; rm -rf").is_none());
        assert!(allowed("openswoole").is_none());
        assert!(install_plan("8.3", "evil").is_err());
        assert!(install_plan("8.3; x", "redis").is_err());
        assert!(install_plan("../8", "redis").is_err());
    }

    #[test]
    fn install_plan_is_argv_arrays_against_the_tap() {
        let p = install_plan("8.3", "redis").unwrap();
        assert_eq!(p[0], ["brew", "tap", "shivammathur/extensions"]);
        assert_eq!(
            p[1],
            ["brew", "install", "shivammathur/extensions/phpredis@8.3"]
        );
    }

    #[test]
    fn parses_live_and_commented_lines() {
        assert_eq!(parse_ext_line("extension=redis.so").unwrap().0, "redis");
        let (n, z, c, v) =
            parse_ext_line(r#";extension="/opt/homebrew/opt/phpredis@8.5/redis.so""#).unwrap();
        assert_eq!((n.as_str(), z, c), ("redis", false, true));
        assert!(v.starts_with("/opt/"));
        assert!(parse_ext_line("zend_extension=xdebug.so").unwrap().1);
        assert!(parse_ext_line("memory_limit=1G").is_none());
        assert!(parse_ext_line("extension=../../evil;x.so").is_none());
    }

    #[test]
    fn tokens_layer_site_over_global() {
        let g = ExtState {
            enabled: ["imagick".to_string()].into(),
            disabled: ["redis".to_string()].into(),
        };
        assert_eq!(
            effective_tokens(&g, &["redis".into()], &[]),
            ["+imagick", "+redis"]
        );
        assert_eq!(
            effective_tokens(&g, &[], &["imagick".into()]),
            ["-imagick", "-redis"]
        );
        assert!(effective_tokens(&ExtState::default(), &[], &[]).is_empty());
        assert!(effective_tokens(&ExtState::default(), &["Bad Name".into()], &[]).is_empty());
    }

    #[test]
    fn disable_comments_only_live_lines_of_that_extension() {
        let t = "[redis]\nextension=redis.so\n;extension=imagick.so\nextension=imagick.so\n";
        let d: BTreeSet<String> = ["redis".to_string()].into();
        let o = disable_in(t, &d);
        assert!(o.contains("; disabled by paddock: extension=redis.so"));
        assert!(o.lines().any(|l| l == "extension=imagick.so"));
    }

    #[test]
    fn state_round_trips() {
        let home = std::env::temp_dir().join(format!("pdk-ext-state-{}", std::process::id()));
        let h = home.to_string_lossy().into_owned();
        let php = Path::new("/opt/homebrew/opt/php@8.3/bin/php");
        assert_eq!(load_state(Some(&h), php), ExtState::default());
        let st = ExtState {
            enabled: ["apcu".to_string()].into(),
            disabled: Default::default(),
        };
        save_state(Some(&h), php, &st).unwrap();
        assert_eq!(load_state(Some(&h), php), st);
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn missing_libs_come_from_the_dynamic_loader() {
        let e = "PHP Warning: dlopen(/x/imagick.so): Library not loaded: /opt/homebrew/opt/imagemagick/lib/libMagickWand-7.Q16HDRI.10.dylib\n  Referenced from: ...";
        assert_eq!(missing_libs(e), ["imagemagick"]);
        assert!(missing_libs("nothing here").is_empty());
    }

    #[test]
    fn verify_reports_a_mask_that_did_not_take_and_an_ext_that_did_not_load() {
        let scratch = std::env::temp_dir().join(format!("pdk-ext-verify-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        let fake = Fake {
            modules: "[PHP Modules]\nCore\nredis\n".into(),
            fpm_ok: true,
            ..Default::default()
        };
        // No system dir resolves for a fake path, so the mirror is empty: redis stays "loaded".
        let php = Path::new("/nonexistent/php");
        let err = verify(
            &fake,
            php,
            "8.3",
            &["-redis".into()],
            "redis",
            Some(false),
            &scratch,
        )
        .unwrap_err();
        assert!(err.contains("still loaded"));
        let err = verify(
            &fake,
            php,
            "8.3",
            &["+imagick".into()],
            "imagick",
            Some(true),
            &scratch,
        )
        .unwrap_err();
        assert!(err.contains("did not load"));
        assert!(verify(&fake, php, "8.3", &[], "redis", Some(true), &scratch).is_ok());
        let bad = Fake {
            modules: "Core\n".into(),
            stderr: "PHP Warning:  PHP Startup: Unable to load dynamic library 'x.so'".into(),
            ..Default::default()
        };
        assert!(verify(&bad, php, "8.3", &[], "x", None, &scratch)
            .unwrap_err()
            .contains("fails to start"));
        std::fs::remove_dir_all(&scratch).ok();
    }

    #[test]
    fn exclusive_scan_env_has_no_leading_separator() {
        assert_eq!(
            exclusive_scan_env(&[PathBuf::from("/a"), PathBuf::from("/b")]),
            "/a:/b"
        );
    }

    #[test]
    fn version_and_name_validation() {
        assert!(valid_version("8.3") && valid_version("10.0"));
        assert!(
            !valid_version("8")
                && !valid_version("8.3.1")
                && !valid_version("a.b")
                && !valid_version("")
        );
        assert!(
            valid_name("pdo_sqlsrv") && !valid_name("A") && !valid_name("a-b") && !valid_name("")
        );
    }
}
