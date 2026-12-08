//! Whole-setup export/import (`paddock export`, `paddock import-setup`).
//!
//! The document is built from the existing config structs ([`LocalConfig`],
//! [`Link`], [`ServiceInstance`], [`SiteSpec`]) so it stays in step with them, but
//! it is a *portable* projection: paths under the home directory become `~/...`
//! tokens, and anything that could carry a secret is stripped. It never contains
//! `.env` contents, service passwords, dply tokens, or a proxy URL's credentials.
//!
//! Pure: [`build`] and [`plan`] read nothing but the project folders they are
//! handed (for Node pins); applying the plan is the CLI's job.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::adapter::Adapter;
use crate::config::{LocalConfig, ServiceInstance, ServicesConfig};
use crate::organize::{normalize_name, SiteLinks};
use crate::spec::SiteSpec;

pub const FORMAT: u32 = 1;
pub const REDACTED: &str = "<redacted>";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteEntry {
    pub name: String,
    /// Project root, `~/`-relative when under the home directory.
    pub path: String,
    pub tags: Vec<String>,
    /// PHP / HTTPS / runtime / Xdebug / profiler / preload / branch database / dev
    /// script — the same record `paddock.toml` uses.
    pub spec: SiteSpec,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyEntry {
    pub name: String,
    /// Target URL with any credentials and query string removed.
    pub target: String,
    pub secure: bool,
    pub cwd: Option<String>,
    /// Start command with secret-looking `KEY=value` pairs redacted.
    pub command: Option<String>,
    pub idle_timeout: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NodePin {
    pub site: String,
    pub version: String,
    pub source: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SetupDoc {
    pub format: u32,
    pub paddock_version: String,
    pub exported_at: String,
    pub tlds: Vec<String>,
    pub resolution: Option<String>,
    pub default_php: Option<String>,
    pub parked: Vec<String>,
    pub sites: Vec<SiteEntry>,
    /// Tags for every site, including parked ones (which have no link).
    pub tags: BTreeMap<String, Vec<String>>,
    /// Site -> project / group name (same keying as `tags`).
    pub projects: BTreeMap<String, String>,
    pub groups: BTreeMap<String, String>,
    /// Site -> production/staging/… links, owner and notes. Re-validated on import.
    pub links: BTreeMap<String, SiteLinks>,
    pub proxies: Vec<ProxyEntry>,
    /// User-defined site types; their `env` is omitted (it may hold secrets).
    pub adapters: BTreeMap<String, Adapter>,
    /// Installed PHP versions (`major.minor`).
    pub php: Vec<String>,
    pub node: Vec<NodePin>,
    /// Engine, version and port only — never credentials or data.
    pub services: Vec<ServiceInstance>,
    /// Tool name -> version string, for `doctor`-style comparison on import.
    pub tools: BTreeMap<String, String>,
    /// Things that won't travel cleanly (e.g. a path outside the home directory).
    pub warnings: Vec<String>,
}

/// What the exporting machine contributes beyond the config files.
pub struct ExportEnv {
    pub home: PathBuf,
    pub php_versions: Vec<String>,
    pub tools: BTreeMap<String, String>,
    pub exported_at: String,
    /// Include proxy/adapter commands (redacted, best effort). Default: omit.
    pub include_commands: bool,
}

// ------------------------------------------------------------ path tokens

/// `/Users/me/Code/x` -> `~/Code/x` when under `home` (on a path-component
/// boundary: `/Users/me` does not match `/Users/mem/x`). The flag is false when
/// the path is outside home and stays absolute.
pub fn tokenize_path(path: &Path, home: &Path) -> (String, bool) {
    // Site paths are stored canonical, so a home reached through a symlink
    // (macOS /var -> /private/var, a symlinked /home) must match by its real path too.
    let rel = path
        .strip_prefix(home)
        .ok()
        .map(Path::to_path_buf)
        .or_else(|| {
            let real = home.canonicalize().ok()?;
            path.strip_prefix(real).ok().map(Path::to_path_buf)
        });
    if let Some(rel) = rel {
        let rel = rel.to_string_lossy().replace('\\', "/");
        return if rel.is_empty() {
            ("~".into(), true)
        } else {
            (format!("~/{rel}"), true)
        };
    }
    (path.to_string_lossy().replace('\\', "/"), false)
}

/// The inverse: `~` / `~/x` -> under `home`; anything else is returned as is.
pub fn expand_path(token: &str, home: &Path) -> PathBuf {
    if token == "~" {
        return home.to_path_buf();
    }
    match token.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(token),
    }
}

// -------------------------------------------------------------- redaction

/// What an exported command becomes unless the user opts in with
/// `--include-commands` (fail closed: commands are where secrets hide).
pub const OMITTED: &str = "<omitted: re-add with paddock proxy>";

fn secret_key(name: &str) -> bool {
    let n = name.to_uppercase();
    [
        "KEY", "SECRET", "TOKEN", "PASS", "CRED", "AUTH", "DSN", "URL", "BEARER", "SIGN", "PWD",
    ]
    .iter()
    .any(|k| n.contains(k))
}

/// Remove credentials, query and fragment from a URL: `http://u:p@h:3000/x?t=1`
/// -> `http://h:3000/x`.
///
/// Fails closed. Everything up to the *last* `@` after the scheme is treated as
/// userinfo (so a password containing `/`, `?`, `#` or `@` can't leak a prefix),
/// at the cost of mangling the rare URL with an `@` in its path or query. Returns
/// [`REDACTED`] if what is left is empty or still contains an `@`.
pub fn redact_url(url: &str) -> String {
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (format!("{s}://"), r),
        None => (String::new(), url),
    };
    let rest = rest.rsplit_once('@').map_or(rest, |(_, after)| after);
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let host_ok = rest
        .split('/')
        .next()
        .is_some_and(|h| !h.is_empty() && !h.contains('@'));
    if !host_ok || rest.contains('@') {
        return REDACTED.into();
    }
    format!("{scheme}{rest}")
}

/// Quote-aware, shell-like split: whitespace of any kind separates words;
/// single quotes are literal, double quotes allow `\"`/`\\`, a bare backslash
/// escapes the next character. An unterminated quote ends the word at EOF.
pub fn shell_split(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut have = false;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if have {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            '\'' => {
                have = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    cur.push(q);
                }
            }
            '"' => {
                have = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' if matches!(chars.peek(), Some('"' | '\\' | '$' | '`')) => {
                            cur.push(chars.next().unwrap());
                        }
                        _ => cur.push(q),
                    }
                }
            }
            '\\' => {
                have = true;
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            _ => {
                have = true;
                cur.push(c);
            }
        }
    }
    if have {
        out.push(cur);
    }
    out
}

fn shell_quote(w: &str) -> String {
    let safe = !w.is_empty()
        && w.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if safe {
        w.to_string()
    } else {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
}

/// Secret-looking flag names, with or without dashes (`--api-key`, `--token`).
fn secret_flag(flag: &str) -> bool {
    secret_key(&flag.replace('-', "_"))
}

fn redact_token(tok: &str) -> String {
    // Any URL inside the token loses its credentials, wherever it sits
    // (`--url=http://u:p@h`, `curl`'s bare argument, `X=postgres://...`).
    if let Some(i) = tok.find("://") {
        let start = tok[..i]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || "+.-".contains(c)))
            .map_or(0, |p| p + 1);
        let (head, url) = tok.split_at(start);
        // `NAME=<url>` with a secret-looking NAME is redacted whole.
        if let Some(name) = head.strip_suffix('=') {
            if secret_flag(name.trim_start_matches('-')) {
                return format!("{head}{REDACTED}");
            }
        }
        return format!("{head}{}", redact_url(url));
    }
    // `Authorization: Bearer abc` / `X-Api-Key: abc` as a single (quoted) word.
    if let Some((name, _)) = tok.split_once(':') {
        let name = name.trim();
        if !name.is_empty()
            && !name.contains(char::is_whitespace)
            && secret_flag(name)
            && !name.contains('/')
        {
            return format!("{name}: {REDACTED}");
        }
    }
    let low = tok.to_lowercase();
    if low.starts_with("bearer ") || low.starts_with("basic ") {
        let scheme = tok.split(' ').next().unwrap_or("");
        return format!("{scheme} {REDACTED}");
    }
    // `NAME=value` (also `--flag=value`).
    if let Some((k, _)) = tok.split_once('=') {
        let k = k.trim_start_matches('-');
        if !k.is_empty()
            && k.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            && secret_flag(k)
        {
            let dashes = &tok[..tok.len() - tok.trim_start_matches('-').len()];
            return format!("{dashes}{k}={REDACTED}");
        }
    }
    // mysql-style `-pSECRET` (but not `-p3000`).
    if let Some(rest) = tok.strip_prefix("-p") {
        if !rest.is_empty() && !rest.chars().all(|c| c.is_ascii_digit()) && !rest.starts_with('-') {
            return format!("-p{REDACTED}");
        }
    }
    tok.to_string()
}

/// Redact secrets in a shell command: tokenised like a shell, then per word:
/// URL credentials, `NAME=value` / `--flag=value` with a secret-looking name,
/// the argument after a bare secret flag (`--token x`, `-p x`), `Bearer x`, and
/// `Header: value` for secret-looking headers. Best effort: the export omits
/// commands entirely unless `--include-commands` was passed.
pub fn redact_command(cmd: &str) -> String {
    let words = shell_split(cmd);
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    let mut redact_next = false;
    for w in &words {
        if redact_next {
            out.push(shell_quote(REDACTED));
            // `Authorization: Bearer abc` -> the scheme word and its value.
            redact_next = matches!(w.to_lowercase().as_str(), "bearer" | "basic");
            continue;
        }
        let r = redact_token(w);
        // A bare secret flag (or `Bearer`/`Basic`, or a bare `Authorization:`)
        // takes its value from the next word.
        let flag = w.trim_start_matches('-');
        let bare_flag =
            w.starts_with('-') && !w.contains('=') && (w == "-p" || w == "-P" || secret_flag(flag));
        let bare_header = w.ends_with(':') && secret_flag(w.trim_end_matches(':'));
        let bare_scheme = matches!(w.to_lowercase().as_str(), "bearer" | "basic");
        out.push(shell_quote(&r));
        if bare_flag || bare_header || bare_scheme {
            redact_next = true;
        }
    }
    out.join(" ")
}

// ------------------------------------------------------------------ build

/// Project a config into a portable, secret-free document.
pub fn build(config: &LocalConfig, services: &ServicesConfig, env: &ExportEnv) -> SetupDoc {
    let mut warnings = Vec::new();
    let mut tok = |p: &Path, what: &str| -> String {
        let (s, portable) = tokenize_path(p, &env.home);
        if !portable {
            warnings.push(format!(
                "{what} {s} is outside your home directory and will only import onto a machine with the same path"
            ));
        }
        s
    };

    let parked: Vec<String> = config.parked.iter().map(|p| tok(p, "parked dir")).collect();

    let mut sites = Vec::new();
    let mut node = Vec::new();
    for (name, link) in &config.links {
        let spec = SiteSpec {
            name: None,
            php: link.php.clone(),
            secure: link.secure,
            runtime: link.runtime.clone(),
            watch: link.watch,
            xdebug: link.xdebug.clone(),
            profile: link.profile,
            preload: link
                .preload
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            database: link.database.clone(),
            db_port: link.db_port,
            services: Vec::new(),
            dev: link.dev.clone(),
            queue: None,
            schedule: None,
            deploy: None,
            go: None,
            rust: None,
            ruby: None,
            node: None,
            run: None,
            actions: Default::default(),
            workers: Default::default(),
        };
        if let Some(pin) = crate::node::read_pin(&link.path) {
            node.push(NodePin {
                site: name.clone(),
                version: pin.version,
                source: pin.source.as_str().into(),
            });
        }
        sites.push(SiteEntry {
            name: name.clone(),
            path: tok(&link.path, &format!("site `{name}`:")),
            tags: config.tags.get(name).cloned().unwrap_or_default(),
            spec,
        });
    }

    let proxies = config
        .proxies
        .iter()
        .map(|(name, target)| {
            let o = config.proxy_opts.get(name).cloned().unwrap_or_default();
            ProxyEntry {
                name: name.clone(),
                target: redact_url(target),
                secure: o.secure,
                cwd: o
                    .cwd
                    .as_ref()
                    .map(|c| tok(c, &format!("proxy `{name}` cwd:"))),
                command: o.command.as_deref().map(|c| {
                    if env.include_commands {
                        redact_command(c)
                    } else {
                        OMITTED.to_string()
                    }
                }),
                idle_timeout: o.idle_timeout,
            }
        })
        .collect();

    let adapters = config
        .adapters
        .iter()
        .map(|(n, a)| {
            let mut a = a.clone();
            if env.include_commands {
                a.command = redact_command(&a.command);
                a.install = a.install.as_deref().map(redact_command);
            } else {
                if !a.command.is_empty() {
                    a.command = OMITTED.into();
                }
                a.install = None;
            }
            a.env.clear();
            (n.clone(), a)
        })
        .collect();

    if env.include_commands {
        warnings.push(
            "commands were included with best-effort secret redaction; review the file before sharing it"
                .into(),
        );
    }
    SetupDoc {
        format: FORMAT,
        paddock_version: env!("CARGO_PKG_VERSION").into(),
        exported_at: env.exported_at.clone(),
        tlds: config.tlds.clone(),
        resolution: config.resolution.clone(),
        default_php: config.default_php.clone(),
        parked,
        sites,
        tags: config.tags.clone(),
        projects: config.projects.clone(),
        groups: config.groups.clone(),
        links: config
            .site_links
            .iter()
            .map(|(k, v)| (k.clone(), v.sanitized()))
            .filter(|(_, v)| !v.is_empty())
            .collect(),
        proxies,
        adapters,
        php: env.php_versions.clone(),
        node,
        services: services.instances.clone(),
        tools: env.tools.clone(),
        warnings,
    }
}

pub fn to_toml(doc: &SetupDoc) -> Result<String, String> {
    let body = toml::to_string_pretty(doc).map_err(|e| e.to_string())?;
    Ok(format!(
        "# paddock-setup.toml — portable Paddock setup. Contains no secrets.\n\
         # Import with `paddock import-setup <file>` (dry run) then `--apply`.\n{body}"
    ))
}

pub fn from_str(text: &str, json: bool) -> Result<SetupDoc, String> {
    let doc: SetupDoc = if json {
        serde_json::from_str(text).map_err(|e| e.to_string())?
    } else {
        toml::from_str(text).map_err(|e| e.to_string())?
    };
    if doc.format == 0 || doc.format > FORMAT {
        return Err(format!(
            "setup file format {} is not supported (this paddock reads format {FORMAT})",
            doc.format
        ));
    }
    Ok(doc)
}

// ------------------------------------------------------------------- plan

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Action {
    AddTld {
        name: String,
    },
    SetDefaultPhp {
        version: String,
    },
    Park {
        path: String,
    },
    Link {
        name: String,
        path: String,
    },
    ApplySpec {
        name: String,
        path: String,
    },
    SetTags {
        site: String,
        tags: Vec<String>,
    },
    SetOrg {
        kind: String,
        site: String,
        name: String,
    },
    /// Only the links this machine doesn't already have.
    SetLinks {
        site: String,
        links: SiteLinks,
    },
    AddProxy {
        name: String,
        target: String,
    },
    CreateService {
        name: String,
        engine: String,
        version: String,
        port: u16,
    },
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Plan {
    pub actions: Vec<Action>,
    /// Things the user must do (or that can't be recreated), phrased as actions.
    pub missing: Vec<String>,
    /// Facts worth knowing that need no action.
    pub notes: Vec<String>,
}

/// What this machine already has.
pub struct LocalState {
    pub home: PathBuf,
    pub config: LocalConfig,
    pub services: ServicesConfig,
    pub php_installed: Vec<String>,
    /// Tool name -> present.
    pub tools_present: BTreeMap<String, bool>,
}

/// Decide what importing `doc` would do here, and what's missing for it to be
/// complete. Idempotent: anything already in place yields no action.
pub fn plan(doc: &SetupDoc, here: &LocalState) -> Plan {
    let mut p = Plan::default();
    let cfg = &here.config;

    for t in &doc.tlds {
        if !cfg.tlds().iter().any(|x| x == t) {
            p.actions.push(Action::AddTld { name: t.clone() });
        }
    }
    if let Some(mode) = &doc.resolution {
        if cfg.resolution.as_deref() != Some(mode) {
            p.missing.push(format!(
                "set resolution to `{mode}` (needs your approval: `paddock resolution {mode}`)"
            ));
        }
    }
    if let Some(v) = &doc.default_php {
        if cfg.default_php.as_ref() != Some(v) {
            p.actions.push(Action::SetDefaultPhp { version: v.clone() });
        }
    }

    for v in &doc.php {
        if !here.php_installed.iter().any(|i| i == v) {
            p.missing
                .push(format!("install PHP {v} (`paddock php install {v}`)"));
        }
    }
    // A site pinned to a PHP that isn't installed is called out even if the
    // exporter didn't list that version.
    for s in &doc.sites {
        if let Some(v) = &s.spec.php {
            if !here.php_installed.iter().any(|i| i == v) && !doc.php.contains(v) {
                p.missing
                    .push(format!("install PHP {v} (pinned by site `{}`)", s.name));
            }
        }
    }

    for dir in &doc.parked {
        let path = expand_path(dir, &here.home);
        if cfg.parked.contains(&path) {
            continue;
        }
        if path.is_dir() {
            p.actions.push(Action::Park {
                path: path.to_string_lossy().into_owned(),
            });
        } else {
            p.missing.push(format!(
                "create or clone the parked folder {dir}, then re-run"
            ));
        }
    }

    for s in &doc.sites {
        let path = expand_path(&s.path, &here.home);
        let path_s = path.to_string_lossy().into_owned();
        if !path.is_dir() {
            p.missing.push(format!(
                "clone the project for site `{}` to {} (not found here), then re-run",
                s.name, s.path
            ));
            continue;
        }
        let existing = cfg.links.get(&s.name);
        if existing.map(|l| l.path != path).unwrap_or(false) {
            p.missing.push(format!(
                "site `{}` is already linked to {} here; unlink it first if you want {}",
                s.name,
                existing.unwrap().path.display(),
                path_s
            ));
            continue;
        }
        if existing.is_none() {
            p.actions.push(Action::Link {
                name: s.name.clone(),
                path: path_s.clone(),
            });
        }
        if s.spec != SiteSpec::default() {
            p.actions.push(Action::ApplySpec {
                name: s.name.clone(),
                path: path_s,
            });
        }
    }

    for (site, tags) in &doc.tags {
        if !tags.is_empty() && cfg.tags.get(site) != Some(tags) {
            // Tags on a site that won't exist here are skipped silently.
            let known = doc.sites.iter().any(|s| &s.name == site)
                || doc
                    .parked
                    .iter()
                    .any(|d| expand_path(d, &here.home).join(site).is_dir());
            if known {
                p.actions.push(Action::SetTags {
                    site: site.clone(),
                    tags: tags.clone(),
                });
            }
        }
    }

    // Projects, groups and links: the file is untrusted, so every name and URL
    // goes through the same validators the daemon uses. Invalid entries are
    // reported and skipped. Existing local values are never overwritten: a
    // project/group is only set when the site has none, links only fill gaps.
    let known = |site: &str| {
        doc.sites.iter().any(|s| s.name.eq_ignore_ascii_case(site))
            || doc
                .parked
                .iter()
                .any(|d| expand_path(d, &here.home).join(site).is_dir())
    };
    let shown = |s: &str| s.chars().take(40).collect::<String>();
    for (kind, map, local) in [
        ("project", &doc.projects, &cfg.projects),
        ("group", &doc.groups, &cfg.groups),
    ] {
        for (site, raw) in map {
            let site = site.to_lowercase();
            let Some(name) = normalize_name(raw) else {
                p.notes.push(format!(
                    "skipped invalid {kind} `{}` for `{}`",
                    shown(raw),
                    shown(&site)
                ));
                continue;
            };
            if !known(&site) {
                continue;
            }
            match local.get(&site) {
                Some(l) if *l == name => {}
                Some(l) => p.notes.push(format!(
                    "kept `{site}` in {kind} `{l}` (file says `{name}`)"
                )),
                None => p.actions.push(Action::SetOrg {
                    kind: kind.into(),
                    site,
                    name,
                }),
            }
        }
    }
    for (site, raw) in &doc.links {
        let site = site.to_lowercase();
        let clean = raw.sanitized();
        let count = |l: &SiteLinks| {
            l.urls().len() + l.owner.is_some() as usize + l.notes.is_some() as usize
        };
        if count(&clean) < count(raw) {
            p.notes.push(format!(
                "skipped {} invalid link(s) for `{}`",
                count(raw) - count(&clean),
                shown(&site)
            ));
        }
        if clean.is_empty() || !known(&site) {
            continue;
        }
        let mut merged = cfg.site_links.get(&site).cloned().unwrap_or_default();
        let before = merged.clone();
        for k in crate::organize::URL_KEYS {
            if let (None, Some(v)) = (merged.url(k), clean.url(k)) {
                let _ = merged.set(k, v);
            }
        }
        if merged.owner.is_none() {
            merged.owner = clean.owner.clone();
        }
        if merged.notes.is_none() {
            merged.notes = clean.notes.clone();
        }
        for c in &clean.custom {
            if !merged
                .custom
                .iter()
                .any(|m| m.label.eq_ignore_ascii_case(&c.label))
            {
                let _ = merged.add_custom(&c.label, &c.url);
            }
        }
        if merged != before {
            p.actions.push(Action::SetLinks {
                site,
                links: merged,
            });
        }
    }

    for pr in &doc.proxies {
        if cfg.proxies.contains_key(&pr.name) {
            continue;
        }
        if pr
            .command
            .as_deref()
            .is_some_and(|c| c.contains(REDACTED) || c == OMITTED)
        {
            p.missing.push(format!(
                "proxy `{}` has no usable start command in the file (omitted or redacted); re-add it with `paddock proxy`",
                pr.name
            ));
        } else {
            p.actions.push(Action::AddProxy {
                name: pr.name.clone(),
                target: pr.target.clone(),
            });
        }
    }

    for sv in &doc.services {
        if here.services.instances.iter().any(|i| i.name == sv.name) {
            continue;
        }
        p.actions.push(Action::CreateService {
            name: sv.name.clone(),
            engine: sv.engine.clone(),
            version: sv.version.clone(),
            port: sv.port,
        });
        p.missing.push(format!(
            "install {} {} if absent (`paddock service install {}@{}`); data is not exported",
            sv.engine, sv.version, sv.engine, sv.version
        ));
    }

    for n in &doc.node {
        p.notes.push(format!(
            "site `{}` pins Node {} via {} (travels with the project; install it with your Node manager)",
            n.site, n.version, n.source
        ));
    }
    for (tool, version) in &doc.tools {
        if here.tools_present.get(tool) == Some(&false) {
            p.missing
                .push(format!("install {tool} (exporter had {version})"));
        }
    }
    if !doc.adapters.is_empty() {
        p.notes.push(format!(
            "{} custom adapter(s) in the file are not applied automatically; copy [adapters.*] into config.toml if wanted (their env was not exported)",
            doc.adapters.len()
        ));
    }
    for w in &doc.warnings {
        p.notes.push(w.clone());
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Link, ProxyOpts};

    fn env(home: &str) -> ExportEnv {
        ExportEnv {
            home: PathBuf::from(home),
            php_versions: vec!["8.3".into(), "8.4".into()],
            tools: BTreeMap::from([("composer".to_string(), "2.7.1".to_string())]),
            exported_at: "2026-01-01T00:00:00Z".into(),
            include_commands: false,
        }
    }

    #[test]
    fn tokenises_on_component_boundaries() {
        let home = Path::new("/Users/tom");
        assert_eq!(
            tokenize_path(Path::new("/Users/tom/Code/a"), home),
            ("~/Code/a".into(), true)
        );
        assert_eq!(
            tokenize_path(Path::new("/Users/tom"), home),
            ("~".into(), true)
        );
        // A longer sibling must not match.
        assert_eq!(
            tokenize_path(Path::new("/Users/tomshafer/Code"), home),
            ("/Users/tomshafer/Code".into(), false)
        );
        assert_eq!(
            tokenize_path(Path::new("/srv/www"), home),
            ("/srv/www".into(), false)
        );
        let other = Path::new("/home/ann");
        assert_eq!(
            expand_path("~/Code/a", other),
            PathBuf::from("/home/ann/Code/a")
        );
        assert_eq!(expand_path("~", other), PathBuf::from("/home/ann"));
        assert_eq!(expand_path("/srv/www", other), PathBuf::from("/srv/www"));
    }

    #[cfg(unix)]
    #[test]
    fn a_home_behind_a_symlink_still_tokenizes_canonical_site_paths() {
        let base = std::env::temp_dir().join(format!("paddock-tok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("real/Sites/a")).unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
        let canonical = base.join("real").canonicalize().unwrap().join("Sites/a");
        assert_eq!(
            tokenize_path(&canonical, &base.join("link")),
            ("~/Sites/a".into(), true)
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn redact_url_fails_closed() {
        assert_eq!(
            redact_url("http://u:pw@localhost:3000/api?token=abc#x"),
            "http://localhost:3000/api"
        );
        assert_eq!(redact_url("http://localhost:3000"), "http://localhost:3000");
        // Credentials containing / ? # @ must not leak any prefix.
        for (url, want) in [
            ("https://user:pa/ss@host/x", "https://host/x"),
            ("https://user:pa?ss@host/x", "https://host/x"),
            ("https://user:pa#ss@host/x", "https://host/x"),
            ("https://user:p@ss@host:8080/x", "https://host:8080/x"),
            ("https://:onlypw@host", "https://host"),
        ] {
            let got = redact_url(url);
            assert_eq!(got, want, "{url}");
            assert!(!got.contains("pa") || got.contains("path"), "{got}");
        }
        assert_eq!(redact_url("https://user:secret@"), REDACTED);
        assert_eq!(redact_url("https://user:secret@/x"), REDACTED);
        assert_eq!(redact_url("user:secret@host"), "host");
    }

    #[test]
    fn redact_command_handles_adversarial_forms() {
        let secrets = ["abc", "hunter2", "topsecret", "pw", "s3cr3t", "xyz", "tab"];
        let cases = [
            r#"env "TOKEN=abc" node server.js"#,
            "env 'API_KEY=abc' node server.js",
            "env\tTOKEN=abc\tnode",
            "node --token=abc",
            "node --token abc",
            "node --password hunter2 --api-key topsecret",
            "node --api_key=topsecret",
            "node --secret=topsecret",
            r#"curl -H "Authorization: Bearer abc" http://x"#,
            "curl -H 'X-Api-Key: abc' http://x",
            "curl -H Authorization: Bearer abc http://x",
            "curl --header 'Authorization: Basic abc'",
            "mysql -u root -ps3cr3t",
            "mysql -u root -p s3cr3t",
            r"env TO\KEN=abc node",
            "curl https://user:pw@host/x",
            "curl --url=https://user:pw@host/x",
            "DATABASE_URL=postgres://u:pw@db/x node",
            "node -e 'fetch(\"https://u:pw@h/\")'",
            "sh -c \"API_TOKEN=abc node\"",
            "a\nTOKEN=abc",
            "export SECRET_X=xyz && node",
        ];
        for c in cases {
            let r = redact_command(c);
            for s in secrets {
                // `tab`/`xyz` etc. only count if they were secrets in that case.
                if c.contains(s) && !["node", "curl", "mysql", "env"].contains(&s) {
                    assert!(!r.contains(s), "leaked `{s}` from {c:?} -> {r:?}");
                }
            }
        }
        // Non-secrets survive, including a port.
        assert_eq!(
            redact_command("cargo run --release --port 3000 -p 3000"),
            "cargo run --release --port 3000 -p '<redacted>'"
        );
        assert_eq!(
            redact_command("PORT=3000 npm run dev"),
            "PORT=3000 npm run dev"
        );
        assert_eq!(
            redact_command("npm run dev -- --host 'my host'"),
            "npm run dev -- --host 'my host'"
        );
        assert_eq!(redact_command("API_TOKEN=abc123"), "'API_TOKEN=<redacted>'");
        // Tokeniser basics.
        assert_eq!(
            shell_split(r#"a "b c" 'd e' f\ g"#),
            ["a", "b c", "d e", "f g"]
        );
        assert_eq!(shell_split("a\t b\nc"), ["a", "b", "c"]);
    }

    #[test]
    fn export_is_portable_and_secret_free() {
        let home = std::env::temp_dir().join(format!("paddock-setup-test-{}", std::process::id()));
        let proj = home.join("Code/blog");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join(".env"),
            "DB_PASSWORD=hunter2\nAPP_KEY=base64:zzz\n",
        )
        .unwrap();
        std::fs::write(proj.join(".nvmrc"), "20\n").unwrap();

        let mut cfg = LocalConfig::default();
        cfg.tlds = vec!["test".into()];
        cfg.parked = vec![home.join("Sites"), PathBuf::from("/srv/www")];
        cfg.resolution = Some("hosts".into());
        cfg.links.insert(
            "blog".into(),
            Link {
                path: proj.clone(),
                php: Some("8.3".into()),
                secure: true,
                runtime: Some("octane-swoole".into()),
                watch: None,
                dev: Some("dev".into()),
                share: Some("my-label".into()),
                share_opts: Default::default(),
                xdebug: None,
                profile: false,
                preload: None,
                php_ext_on: Vec::new(),
                php_ext_off: Vec::new(),
                database: Some("blog".into()),
                db_branch: Some("main".into()),
                db_port: Some(5433),
            },
        );
        cfg.tags.insert("blog".into(), vec!["client-x".into()]);
        cfg.proxies
            .insert("api".into(), "http://svc:pw@localhost:4000/?k=1".into());
        cfg.proxy_opts.insert(
            "api".into(),
            ProxyOpts {
                secure: true,
                cwd: Some(home.join("Code/api")),
                command: Some("SECRET_KEY=abc node server.js".into()),
                idle_timeout: Some(60),
            },
        );
        let svc = ServicesConfig {
            instances: vec![ServiceInstance::managed("pg", "postgres", "17.0", 5433)],
        };
        let doc = build(&cfg, &svc, &env(home.to_str().unwrap()));
        let text = to_toml(&doc).unwrap();

        for leak in [
            "hunter2",
            "base64:zzz",
            "svc:pw",
            "SECRET_KEY=abc",
            "my-label",
            home.to_str().unwrap(),
        ] {
            assert!(!text.contains(leak), "leaked {leak}:\n{text}");
        }
        assert!(text.contains("~/Code/blog"));
        assert!(text.contains("~/Sites"));
        assert!(text.contains("/srv/www"));
        assert!(doc.warnings.iter().any(|w| w.contains("/srv/www")));
        assert_eq!(doc.node[0].version, "20");
        assert_eq!(doc.sites[0].spec.php.as_deref(), Some("8.3"));
        assert_eq!(doc.proxies[0].target, "http://localhost:4000/");

        assert_eq!(doc.proxies[0].command.as_deref(), Some(OMITTED));
        let mut inc = env(home.to_str().unwrap());
        inc.include_commands = true;
        let doc2 = build(&cfg, &svc, &inc);
        let text2 = to_toml(&doc2).unwrap();
        assert!(!text2.contains("SECRET_KEY=abc"), "{text2}");
        assert!(doc2.warnings.iter().any(|w| w.contains("best-effort")));

        // Round trips through both formats.
        let back = from_str(&text, false).unwrap();
        assert_eq!(back.sites[0].spec, doc.sites[0].spec);
        let json = serde_json::to_string(&doc).unwrap();
        assert_eq!(from_str(&json, true).unwrap().services.len(), 1);
        assert!(from_str("format = 99", false).is_err());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn plan_reports_whats_missing_and_is_idempotent() {
        let src_home = PathBuf::from("/Users/tom");
        let dst_home =
            std::env::temp_dir().join(format!("paddock-plan-test-{}", std::process::id()));
        std::fs::create_dir_all(dst_home.join("Code/blog")).unwrap();

        let doc = SetupDoc {
            format: FORMAT,
            tlds: vec!["test".into(), "localhost".into()],
            resolution: Some("hosts".into()),
            php: vec!["8.3".into(), "8.4".into()],
            parked: vec!["~/Sites".into()],
            sites: vec![
                SiteEntry {
                    name: "blog".into(),
                    path: "~/Code/blog".into(),
                    tags: vec![],
                    spec: SiteSpec {
                        php: Some("8.3".into()),
                        secure: true,
                        ..Default::default()
                    },
                },
                SiteEntry {
                    name: "gone".into(),
                    path: "~/Code/gone".into(),
                    ..Default::default()
                },
            ],
            tags: BTreeMap::from([("blog".to_string(), vec!["x".to_string()])]),
            services: vec![ServiceInstance::managed("pg", "postgres", "17.0", 5433)],
            tools: BTreeMap::from([("composer".to_string(), "2".to_string())]),
            ..Default::default()
        };
        let _ = src_home;
        let here = LocalState {
            home: dst_home.clone(),
            config: LocalConfig::default(),
            services: ServicesConfig::default(),
            php_installed: vec!["8.4".into()],
            tools_present: BTreeMap::from([("composer".to_string(), false)]),
        };
        let p = plan(&doc, &here);
        let missing = p.missing.join("\n");
        assert!(missing.contains("install PHP 8.3"), "{missing}");
        assert!(!missing.contains("install PHP 8.4"));
        assert!(missing.contains("clone the project for site `gone`"));
        assert!(missing.contains("parked folder ~/Sites"));
        assert!(missing.contains("resolution"));
        assert!(missing.contains("install composer"));
        assert!(p.actions.contains(&Action::AddTld {
            name: "localhost".into()
        }));
        assert!(p
            .actions
            .iter()
            .any(|a| matches!(a, Action::Link { name, .. } if name == "blog")));
        assert!(p
            .actions
            .iter()
            .any(|a| matches!(a, Action::ApplySpec { name, .. } if name == "blog")));
        assert!(p
            .actions
            .iter()
            .any(|a| matches!(a, Action::SetTags { .. })));
        assert!(p
            .actions
            .iter()
            .any(|a| matches!(a, Action::CreateService { .. })));

        // Once the link exists, it is not planned again.
        let mut cfg = LocalConfig::default();
        cfg.links.insert(
            "blog".into(),
            Link {
                path: dst_home.join("Code/blog"),
                php: None,
                secure: false,
                runtime: None,
                watch: None,
                dev: None,
                share: None,
                share_opts: Default::default(),
                xdebug: None,
                profile: false,
                preload: None,
                php_ext_on: Vec::new(),
                php_ext_off: Vec::new(),
                database: None,
                db_branch: None,
                db_port: None,
            },
        );
        let here2 = LocalState {
            config: cfg,
            ..here
        };
        let p2 = plan(&doc, &here2);
        assert!(!p2.actions.iter().any(|a| matches!(a, Action::Link { .. })));
        let _ = std::fs::remove_dir_all(&dst_home);
    }

    fn org_state(name: &str) -> (PathBuf, LocalState) {
        let home = std::env::temp_dir().join(format!("paddock-org-{name}-{}", std::process::id()));
        std::fs::create_dir_all(home.join("Code/blog")).unwrap();
        let st = LocalState {
            home: home.clone(),
            config: LocalConfig::default(),
            services: ServicesConfig::default(),
            php_installed: vec![],
            tools_present: BTreeMap::new(),
        };
        (home, st)
    }

    fn blog() -> SiteEntry {
        SiteEntry {
            name: "blog".into(),
            path: "~/Code/blog".into(),
            ..Default::default()
        }
    }

    #[test]
    fn projects_groups_links_round_trip_and_never_overwrite() {
        let mut cfg = LocalConfig::default();
        cfg.projects.insert("blog".into(), "acme".into());
        cfg.groups.insert("blog".into(), "internal".into());
        let mut l = SiteLinks::default();
        l.set("prod", "https://acme.com").unwrap();
        l.set("owner", "Ann").unwrap();
        l.add_custom("Figma", "https://figma.com/x").unwrap();
        cfg.site_links.insert("blog".into(), l);
        let env = ExportEnv {
            home: PathBuf::from("/nowhere"),
            php_versions: vec![],
            tools: BTreeMap::new(),
            exported_at: String::new(),
            include_commands: false,
        };
        let doc = build(&cfg, &ServicesConfig::default(), &env);
        let doc = from_str(&to_toml(&doc).unwrap(), false).unwrap();
        let doc = from_str(&serde_json::to_string(&doc).unwrap(), true).unwrap();
        assert_eq!(doc.projects["blog"], "acme");
        assert_eq!(
            doc.links["blog"].production.as_deref(),
            Some("https://acme.com")
        );

        let mut doc = doc;
        doc.sites = vec![blog()];
        let (_h, mut here) = org_state("rt");
        let p = plan(&doc, &here);
        let n = |k: &str| {
            p.actions
                .iter()
                .filter(|a| matches!(a, Action::SetOrg { kind, .. } if kind == k))
                .count()
        };
        assert_eq!((n("project"), n("group")), (1, 1));
        let sl = p
            .actions
            .iter()
            .find_map(|a| match a {
                Action::SetLinks { links, .. } => Some(links.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(sl.custom.len(), 1);

        // Local values win; only gaps are filled.
        here.config.projects.insert("blog".into(), "mine".into());
        let mut mine = SiteLinks::default();
        mine.set("production", "https://mine.com").unwrap();
        here.config.site_links.insert("blog".into(), mine);
        let p = plan(&doc, &here);
        assert_eq!(
            p.actions
                .iter()
                .filter(|a| matches!(a, Action::SetOrg { kind, .. } if kind == "project"))
                .count(),
            0
        );
        let sl = p
            .actions
            .iter()
            .find_map(|a| match a {
                Action::SetLinks { links, .. } => Some(links.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(sl.production.as_deref(), Some("https://mine.com"));
        assert_eq!(sl.owner.as_deref(), Some("Ann"));
    }

    #[test]
    fn hostile_organisation_is_skipped_not_fatal() {
        let mut doc = SetupDoc {
            format: FORMAT,
            sites: vec![blog()],
            ..Default::default()
        };
        doc.projects.insert("blog".into(), "x".repeat(500));
        doc.groups.insert("blog".into(), "   ".into());
        doc.projects.insert("ghost".into(), "acme".into());
        let mut l = SiteLinks::default();
        l.production = Some("javascript:alert(1)".into());
        l.staging = Some("https://u:pw@evil.com".into());
        l.repo = Some(format!("https://x.com/{}", "a".repeat(5000)));
        l.notes = Some("n".repeat(100_000));
        l.health = Some("https://ok.example/health".into());
        l.custom = (0..50)
            .map(|i| crate::organize::CustomLink {
                label: format!("l{i}"),
                url: "data:text/html,x".into(),
            })
            .collect();
        doc.links.insert("blog".into(), l);
        let (_h, here) = org_state("bad");
        let p = plan(&doc, &here);
        assert!(!p.actions.iter().any(|a| matches!(a, Action::SetOrg { .. })));
        let sl = p
            .actions
            .iter()
            .find_map(|a| match a {
                Action::SetLinks { links, .. } => Some(links.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(sl.health.as_deref(), Some("https://ok.example/health"));
        assert!(sl.production.is_none() && sl.staging.is_none() && sl.repo.is_none());
        assert!(sl.notes.is_none() && sl.custom.is_empty());
        assert!(p.notes.iter().any(|n| n.contains("invalid link")));
        assert!(
            p.notes
                .iter()
                .filter(|n| n.contains("invalid project") || n.contains("invalid group"))
                .count()
                == 2
        );
    }

    #[test]
    fn old_and_newer_files_still_read() {
        let old = "format = 1\n[[sites]]\nname = \"blog\"\npath = \"~/Code/blog\"\n";
        let d = from_str(old, false).unwrap();
        assert!(d.projects.is_empty() && d.links.is_empty());
        let newer = "format = 1\nfuture_field = 3\n[links.blog]\nbogus = \"x\"\nproduction = \"https://a.com\"\n";
        assert!(from_str(newer, false).is_ok());
    }
}
