//! `paddock import herd|valet|laragon|xampp|lerd|flock` — pull another local dev
//! tool's sites into paddock. Each importer reads that tool's own files and
//! produces a [`Plan`] (parked directories, linked sites, per-site PHP pins and
//! secure flags). The default is a dry run that prints the plan; `--apply`
//! hands it to the daemon. The other tool is never stopped or modified.
//!
//! Every format parser here is a pure function over file text (see the tests);
//! only the `discover_*` functions touch the filesystem. Herd/Valet/Laragon/
//! XAMPP follow documented layouts; Lerd and Flock configs are read
//! best-effort with a tolerant JSON/YAML/TOML-ish scanner.

use anyhow::{bail, Result};
use paddock_core::ipc::{Request, Response};
use serde::Serialize;
use std::path::{Path, PathBuf};

use crate::daemon;

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct PlanLink {
    pub name: String,
    pub path: String,
    pub exists: bool,
}

/// A per-site setting to carry over (`php` pin and/or HTTPS).
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct SiteSetting {
    pub name: String,
    pub php: Option<String>,
    pub secure: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Plan {
    pub tool: String,
    pub installed: bool,
    pub root: Option<String>,
    pub tld: Option<String>,
    pub parked: Vec<String>,
    pub links: Vec<PlanLink>,
    pub settings: Vec<SiteSetting>,
    pub notes: Vec<String>,
}

// ----------------------------------------------------------- pure parsers

/// `php@8.2`, `8.2`, `php-8.2.12`, `82`, `v8.3` -> `8.2`. Otherwise `None`.
pub fn normalize_php(s: &str) -> Option<String> {
    let t = s.trim().trim_matches(|c| c == '"' || c == '\'');
    let t = t.strip_prefix("php").unwrap_or(t);
    let t = t.trim_start_matches(['@', '-', '_', 'v']);
    if t.contains('.') {
        let mut it = t.split('.');
        let (a, b) = (it.next()?, it.next()?);
        let b: String = b.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !a.is_empty() && a.chars().all(|c| c.is_ascii_digit()) && !b.is_empty() {
            return Some(format!("{a}.{b}"));
        }
        return None;
    }
    if (t.len() == 2 || t.len() == 3) && t.chars().all(|c| c.is_ascii_digit()) {
        return Some(format!("{}.{}", &t[..1], &t[1..]));
    }
    None
}

/// Find the first `php<sep>N.N` (or `phpNN` socket name) inside free text.
pub fn find_php_version(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("php") {
        let start = from + i + 3;
        let rest: String = lower[start..]
            .chars()
            .skip_while(|c| matches!(c, '-' | '@' | '_' | ' ' | '/' | '\\'))
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        if let Some(v) = normalize_php(rest.trim_end_matches('.')) {
            return Some(v);
        }
        from = start;
    }
    None
}

/// Valet/Herd per-site nginx file: HTTPS if it has an SSL listener, PHP pin
/// from the isolation marker or the FPM socket name.
pub fn parse_valet_nginx(text: &str) -> (bool, Option<String>) {
    let secure = text.contains("ssl_certificate")
        || text.lines().any(|l| {
            let l = l.trim();
            l.starts_with("listen") && l.contains("443")
        });
    let mut php = None;
    for line in text.lines() {
        let low = line.to_lowercase();
        if let Some(i) = low
            .find("isolated php version")
            .or_else(|| low.find("isolated_php_version"))
        {
            let after = &line[i..];
            if let Some(j) = after.find([':', '=']) {
                php = find_php_version(&format!("php{}", &after[j + 1..]))
                    .or_else(|| normalize_php(after[j + 1..].trim()));
            }
        }
        if php.is_none() && low.contains("fastcgi_pass") {
            // valet82.sock / herd82.sock / php@8.2
            let tail = low.rsplit('/').next().unwrap_or("");
            let digits: String = tail
                .chars()
                .skip_while(|c| !c.is_ascii_digit())
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if tail.contains(".sock") && !digits.is_empty() {
                php = normalize_php(&digits);
            }
        }
    }
    (secure, php)
}

/// `isolated_versions` style map in a config.json: `{"site.test": "8.2"}`.
pub fn parse_isolated_map(config: &str) -> Vec<(String, String)> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(config) else {
        return vec![];
    };
    for key in ["isolated_versions", "isolatedVersions", "isolated"] {
        if let Some(m) = v.get(key).and_then(|m| m.as_object()) {
            return m
                .iter()
                .filter_map(|(k, val)| Some((k.clone(), normalize_php(val.as_str()?)?)))
                .collect();
        }
    }
    vec![]
}

fn strip_tld<'a>(host: &'a str, tld: &str) -> &'a str {
    host.strip_suffix(&format!(".{tld}")).unwrap_or(host)
}

/// Build a plan from a Valet-shaped install (Valet or Herd).
pub fn plan_valet_like(
    tool: &str,
    root: &Path,
    config_text: &str,
    parked: Vec<String>,
    links: Vec<PlanLink>,
    nginx: &[(String, String)],
) -> Plan {
    let (tld, _) = super::valet::parse_config(config_text);
    let mut settings: Vec<SiteSetting> = Vec::new();
    for (file, text) in nginx {
        let site = strip_tld(file, &tld);
        if site == file {
            continue; // not a `<site>.<tld>` file
        }
        let (secure, php) = parse_valet_nginx(text);
        if secure || php.is_some() {
            settings.push(SiteSetting {
                name: site.to_string(),
                php,
                secure,
            });
        }
    }
    for (host, php) in parse_isolated_map(config_text) {
        let site = strip_tld(&host, &tld).to_string();
        match settings.iter_mut().find(|s| s.name == site) {
            Some(s) => s.php = s.php.take().or(Some(php)),
            None => settings.push(SiteSetting {
                name: site,
                php: Some(php),
                secure: false,
            }),
        }
    }
    settings.sort_by(|a, b| a.name.cmp(&b.name));
    Plan {
        tool: tool.into(),
        installed: true,
        root: Some(root.to_string_lossy().into_owned()),
        tld: Some(tld),
        parked,
        links,
        settings,
        notes: vec![],
    }
}

/// One Apache `<VirtualHost>`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Vhost {
    pub server_name: String,
    pub docroot: String,
    pub secure: bool,
    pub php: Option<String>,
}

/// Parse Apache vhost config (XAMPP `httpd-vhosts.conf`, Laragon
/// `sites-enabled/*.conf`). Commented lines are ignored; blocks without a
/// ServerName or DocumentRoot are dropped.
pub fn parse_apache_vhosts(text: &str) -> Vec<Vhost> {
    let mut out = Vec::new();
    let mut cur: Option<Vhost> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let low = line.to_lowercase();
        if low.starts_with("<virtualhost") {
            cur = Some(Vhost {
                secure: low.contains(":443"),
                ..Default::default()
            });
        } else if low.starts_with("</virtualhost") {
            if let Some(v) = cur.take() {
                if !v.server_name.is_empty() && !v.docroot.is_empty() {
                    out.push(v);
                }
            }
        } else if let Some(v) = cur.as_mut() {
            let (key, val) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let val = val.trim().trim_matches('"');
            match key.to_lowercase().as_str() {
                "servername" => v.server_name = val.to_string(),
                "documentroot" => {
                    v.docroot = val.replace('\\', "/").trim_end_matches('/').to_string()
                }
                "sslengine" => v.secure |= val.eq_ignore_ascii_case("on"),
                "sslcertificatefile" => v.secure = true,
                "fcgidwrapper" | "sethandler" | "addhandler" | "phpinidir" | "define"
                    if v.php.is_none() =>
                {
                    v.php = find_php_version(val);
                }
                _ => {}
            }
        }
    }
    out
}

/// A project directory from a docroot: Laravel-style `.../public` -> parent.
fn project_root(docroot: &str) -> String {
    let d = docroot.trim_end_matches('/');
    match d.rsplit_once('/') {
        Some((parent, "public")) if !parent.is_empty() => parent.to_string(),
        _ => d.to_string(),
    }
}

fn base_name(p: &str) -> &str {
    p.trim_end_matches('/').rsplit('/').next().unwrap_or(p)
}

fn parent_of(p: &str) -> &str {
    p.trim_end_matches('/')
        .rsplit_once('/')
        .map_or("", |(a, _)| a)
}

fn same_path(a: &str, b: &str) -> bool {
    let n = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_lowercase();
    n(a) == n(b)
}

/// Turn parsed vhosts into a plan. A vhost that merely re-describes a child of
/// a parked dir adds no link (parking covers it) but still carries settings.
pub fn plan_from_vhosts(
    tool: &str,
    root: &Path,
    parked: Vec<String>,
    vhosts: &[Vhost],
    tld: &str,
) -> Plan {
    let mut links: Vec<PlanLink> = Vec::new();
    let mut settings: Vec<SiteSetting> = Vec::new();
    for v in vhosts {
        let host = v.server_name.to_lowercase();
        if host == "localhost" || host.contains("example.com") || host.contains('*') {
            continue;
        }
        let name = match host.rsplit_once('.') {
            Some((a, _)) if !a.is_empty() => a.to_string(),
            _ => host.clone(),
        };
        let path = project_root(&v.docroot);
        let covered = parked.iter().any(|p| same_path(p, parent_of(&path)))
            && base_name(&path).eq_ignore_ascii_case(&name);
        if !covered && !links.iter().any(|l| l.name == name) {
            links.push(PlanLink {
                name: name.clone(),
                path,
                exists: false,
            });
        }
        if (v.secure || v.php.is_some()) && !settings.iter().any(|s| s.name == name) {
            settings.push(SiteSetting {
                name,
                php: v.php.clone(),
                secure: v.secure,
            });
        }
    }
    Plan {
        tool: tool.into(),
        installed: true,
        root: Some(root.to_string_lossy().into_owned()),
        tld: Some(tld.to_string()),
        parked,
        links,
        settings,
        notes: vec![],
    }
}

/// Value of `key=` in an INI-ish file (case-insensitive key).
pub fn parse_ini_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.trim().split_once('=')?;
        (k.trim().eq_ignore_ascii_case(key)).then(|| v.trim().trim_matches('"').replace('\\', "/"))
    })
}

/// A site read from a loosely-structured config (Lerd/Flock).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenericConfig {
    pub parked: Vec<String>,
    pub sites: Vec<GenericSite>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenericSite {
    pub name: String,
    pub path: String,
    pub php: Option<String>,
    pub secure: bool,
}

const PATH_KEYS: [&str; 6] = ["path", "root", "dir", "directory", "docroot", "project"];
const NAME_KEYS: [&str; 4] = ["name", "domain", "host", "site"];
const PHP_KEYS: [&str; 4] = ["php", "php_version", "phpversion", "php-version"];
const SECURE_KEYS: [&str; 6] = ["secure", "secured", "tls", "ssl", "https", "isolated_tls"];
const PARK_KEYS: [&str; 4] = ["parked", "park", "paths", "parked_paths"];

fn truthy(s: &str) -> bool {
    matches!(
        s.trim().trim_matches('"').to_lowercase().as_str(),
        "true" | "yes" | "on" | "1"
    )
}

fn site_from_pairs(
    default_name: &str,
    pairs: &[(String, String)],
    tld: &str,
) -> Option<GenericSite> {
    let get = |keys: &[&str]| {
        pairs
            .iter()
            .find(|(k, _)| keys.contains(&k.to_lowercase().as_str()))
            .map(|(_, v)| v.clone())
    };
    let path = get(&PATH_KEYS)?;
    let name = get(&NAME_KEYS).unwrap_or_else(|| default_name.to_string());
    let name = strip_tld(&name, tld).to_string();
    let name = if name.is_empty() {
        base_name(&path).to_string()
    } else {
        name
    };
    Some(GenericSite {
        name,
        path: path.replace('\\', "/"),
        php: get(&PHP_KEYS).and_then(|v| normalize_php(&v)),
        secure: get(&SECURE_KEYS).is_some_and(|v| truthy(&v)),
    })
}

/// Tolerant reader: JSON if it parses, else a YAML/TOML-ish line scanner.
pub fn parse_generic_sites(text: &str, tld: &str) -> GenericConfig {
    let mut cfg = GenericConfig::default();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
        let scalar = |v: &serde_json::Value| match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Bool(b) => Some(b.to_string()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        let pairs_of = |o: &serde_json::Map<String, serde_json::Value>| -> Vec<(String, String)> {
            o.iter()
                .filter_map(|(k, v)| Some((k.clone(), scalar(v)?)))
                .collect()
        };
        for key in PARK_KEYS {
            if let Some(a) = v.get(key).and_then(|a| a.as_array()) {
                cfg.parked
                    .extend(a.iter().filter_map(|x| x.as_str().map(String::from)));
            }
        }
        match v.get("sites") {
            Some(serde_json::Value::Array(a)) => {
                for o in a.iter().filter_map(|x| x.as_object()) {
                    cfg.sites.extend(site_from_pairs("", &pairs_of(o), tld));
                }
            }
            Some(serde_json::Value::Object(m)) => {
                for (name, o) in m {
                    if let Some(o) = o.as_object() {
                        cfg.sites.extend(site_from_pairs(name, &pairs_of(o), tld));
                    }
                }
            }
            _ => {}
        }
        return cfg;
    }

    // Line scanner. Records start at `- `, `[[x]]`, `[sites.NAME]` or an
    // indented bare key under a `sites:` section.
    let mut section = String::new();
    let mut rec: Option<(String, Vec<(String, String)>)> = None;
    let flush = |rec: &mut Option<(String, Vec<(String, String)>)>, cfg: &mut GenericConfig| {
        if let Some((name, pairs)) = rec.take() {
            cfg.sites.extend(site_from_pairs(&name, &pairs, tld));
        }
    };
    for raw in text.lines() {
        let indent = raw.len() - raw.trim_start().len();
        let mut line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with("[[") || (line.starts_with('[') && line.ends_with(']')) {
            flush(&mut rec, &mut cfg);
            let h = line.trim_matches(|c| c == '[' || c == ']');
            let (sec, name) = h.split_once('.').unwrap_or((h, ""));
            section = sec.to_string();
            if section.eq_ignore_ascii_case("sites") {
                rec = Some((name.trim_matches('"').to_string(), vec![]));
            }
            continue;
        }
        let mut item = false;
        if let Some(rest) = line.strip_prefix("- ") {
            line = rest.trim();
            item = true;
        }
        let kv = line.split_once(':').or_else(|| line.split_once('='));
        let in_parked = PARK_KEYS.contains(&section.to_lowercase().as_str());
        match kv {
            // `- /some/path` under a parked section (no key/value).
            _ if item
                && in_parked
                && kv.is_none_or(|(k, _)| k.len() <= 1 || line.contains(":\\")) =>
            {
                cfg.parked.push(line.trim_matches('"').to_string());
            }
            Some((k, v)) => {
                let (k, v) = (
                    k.trim().trim_matches('"'),
                    v.trim().trim_matches(|c| c == '"' || c == '\''),
                );
                if indent == 0 && !item && v.is_empty() {
                    flush(&mut rec, &mut cfg);
                    section = k.to_string();
                } else if indent == 0
                    && !item
                    && PARK_KEYS.contains(&k.to_lowercase().as_str())
                    && v.starts_with('[')
                {
                    cfg.parked.extend(
                        v.trim_matches(|c| c == '[' || c == ']')
                            .split(',')
                            .map(|s| s.trim().trim_matches('"').to_string())
                            .filter(|s| !s.is_empty()),
                    );
                } else if section.eq_ignore_ascii_case("sites") {
                    if item {
                        flush(&mut rec, &mut cfg);
                        rec = Some((String::new(), vec![]));
                    }
                    if v.is_empty() && !item {
                        flush(&mut rec, &mut cfg);
                        rec = Some((k.to_string(), vec![]));
                    } else if let Some((_, pairs)) = rec.as_mut() {
                        pairs.push((k.to_string(), v.to_string()));
                    }
                }
            }
            None => {}
        }
    }
    flush(&mut rec, &mut cfg);
    cfg
}

pub fn plan_from_generic(tool: &str, root: &Path, cfg: GenericConfig) -> Plan {
    let mut plan = Plan {
        tool: tool.into(),
        installed: true,
        root: Some(root.to_string_lossy().into_owned()),
        parked: cfg.parked,
        ..Default::default()
    };
    for s in cfg.sites {
        if plan.links.iter().any(|l| l.name == s.name) {
            continue;
        }
        if s.php.is_some() || s.secure {
            plan.settings.push(SiteSetting {
                name: s.name.clone(),
                php: s.php,
                secure: s.secure,
            });
        }
        plan.links.push(PlanLink {
            name: s.name,
            path: s.path,
            exists: false,
        });
    }
    plan.notes.push(format!(
        "{tool}'s config format is read best-effort; check the plan before --apply."
    ));
    plan
}

// ---------------------------------------------------------- discovery (fs)

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn not_installed(tool: &str, hint: &str) -> Plan {
    Plan {
        tool: tool.into(),
        installed: false,
        notes: vec![hint.into()],
        ..Default::default()
    }
}

fn finish(mut plan: Plan) -> Plan {
    for l in &mut plan.links {
        l.exists = Path::new(&l.path).is_dir();
    }
    plan.parked.retain(|p| Path::new(p).is_dir());
    // Keep only settings for sites that will exist after the import.
    let parked = plan.parked.clone();
    let links: Vec<String> = plan.links.iter().map(|l| l.name.clone()).collect();
    plan.settings.retain(|s| {
        links.contains(&s.name) || parked.iter().any(|p| Path::new(p).join(&s.name).is_dir())
    });
    plan
}

fn valet_like(tool: &str, dir: &Path) -> Plan {
    let config = read(&dir.join("config.json"));
    let info = super::valet::discover_at(dir);
    let links = info
        .linked
        .iter()
        .map(|l| PlanLink {
            name: l.name.clone(),
            path: l.path.clone(),
            exists: l.exists,
        })
        .collect();
    let nginx: Vec<(String, String)> = std::fs::read_dir(dir.join("Nginx"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                read(&e.path()),
            )
        })
        .collect();
    plan_valet_like(tool, dir, &config, info.parked, links, &nginx)
}

fn discover_valet(over: Option<&str>) -> Plan {
    let h = home_dir();
    let cands: Vec<PathBuf> = match (over, &h) {
        (Some(p), _) => vec![PathBuf::from(p)],
        (None, Some(h)) => vec![h.join(".config/valet"), h.join(".valet")],
        _ => vec![],
    };
    match cands.into_iter().find(|d| d.join("config.json").is_file()) {
        Some(d) => finish(valet_like("valet", &d)),
        None => not_installed(
            "valet",
            "No Laravel Valet install found (looked in ~/.config/valet and ~/.valet).",
        ),
    }
}

fn discover_herd(over: Option<&str>) -> Plan {
    let h = home_dir();
    let cands: Vec<PathBuf> = match (over, &h) {
        (Some(p), _) => vec![PathBuf::from(p)],
        (None, Some(h)) => vec![
            h.join("Library/Application Support/Herd/config/valet"),
            h.join(".config/herd/config/valet"),
        ],
        _ => vec![],
    };
    match cands.into_iter().find(|d| d.join("config.json").is_file()) {
        Some(d) => finish(valet_like("herd", &d)),
        None => not_installed("herd", "No Laravel Herd install found (looked in ~/Library/Application Support/Herd/config/valet)."),
    }
}

fn install_candidates(env: &str, over: Option<&str>, defaults: &[&str]) -> Vec<PathBuf> {
    if let Some(p) = over {
        return vec![PathBuf::from(p)];
    }
    let mut v: Vec<PathBuf> = std::env::var_os(env)
        .map(PathBuf::from)
        .into_iter()
        .collect();
    v.extend(defaults.iter().map(PathBuf::from));
    v
}

fn discover_laragon(over: Option<&str>) -> Plan {
    let mut cands = install_candidates("LARAGON_ROOT", over, &["C:\\laragon", "C:/laragon"]);
    if over.is_none() {
        cands.extend(home_dir().map(|h| h.join("laragon")));
    }
    let Some(root) = cands
        .into_iter()
        .find(|d| d.join("etc").is_dir() || d.join("www").is_dir())
    else {
        return not_installed(
            "laragon",
            "No Laragon install found (set LARAGON_ROOT or pass --path C:\\laragon).",
        );
    };
    let ini = read(&root.join("usr/laragon.ini"));
    let www = parse_ini_value(&ini, "DocumentRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| root.join("www"));
    let tld = parse_ini_value(&ini, "Tld")
        .map(|t| t.trim_start_matches('.').to_string())
        .unwrap_or_else(|| "test".into());
    let mut vhosts = Vec::new();
    for e in std::fs::read_dir(root.join("etc/apache2/sites-enabled"))
        .into_iter()
        .flatten()
        .flatten()
    {
        if e.path().extension().is_some_and(|x| x == "conf") {
            vhosts.extend(parse_apache_vhosts(&read(&e.path())));
        }
    }
    let mut plan = plan_from_vhosts(
        "laragon",
        &root,
        vec![www.to_string_lossy().into_owned()],
        &vhosts,
        &tld,
    );
    plan.notes.push(
        "Laragon's PHP version isn't pinned per site in its files unless a vhost names one.".into(),
    );
    finish(plan)
}

fn discover_xampp(over: Option<&str>) -> Plan {
    let cands = install_candidates(
        "XAMPP_ROOT",
        over,
        &[
            "/Applications/XAMPP/xamppfiles",
            "/opt/lampp",
            "C:\\xampp",
            "C:/xampp",
        ],
    );
    let Some(root) = cands.into_iter().find(|d| d.join("htdocs").is_dir()) else {
        return not_installed("xampp", "No XAMPP install found (looked in /Applications/XAMPP, /opt/lampp, C:\\xampp; or pass --path).");
    };
    let mut vhosts = Vec::new();
    for rel in [
        "etc/extra/httpd-vhosts.conf",
        "apache/conf/extra/httpd-vhosts.conf",
    ] {
        vhosts.extend(parse_apache_vhosts(&read(&root.join(rel))));
    }
    let htdocs = root.join("htdocs").to_string_lossy().into_owned();
    let mut plan = plan_from_vhosts("xampp", &root, vec![htdocs], &vhosts, "test");
    plan.notes.push("htdocs is parked, so XAMPP's own folders (dashboard, img, ...) appear as sites too; drop them with `paddock unlink` if unwanted.".into());
    finish(plan)
}

fn discover_generic(tool: &str, over: Option<&str>, dirs: &[&str]) -> Plan {
    let h = home_dir();
    let cands: Vec<PathBuf> = match (over, &h) {
        (Some(p), _) => vec![PathBuf::from(p)],
        (None, Some(h)) => dirs.iter().map(|d| h.join(d)).collect(),
        _ => vec![],
    };
    let Some(dir) = cands.into_iter().find(|d| d.is_dir()) else {
        return not_installed(
            tool,
            &format!("No {tool} config directory found (pass --path)."),
        );
    };
    let mut cfg = GenericConfig::default();
    let mut seen = false;
    for f in [
        "sites.json",
        "sites.yaml",
        "sites.yml",
        "sites.toml",
        "config.json",
        "config.yaml",
        "config.yml",
        "config.toml",
    ] {
        let text = read(&dir.join(f));
        if text.is_empty() {
            continue;
        }
        seen = true;
        let c = parse_generic_sites(&text, "test");
        cfg.parked.extend(c.parked);
        cfg.sites.extend(c.sites);
    }
    let mut plan = plan_from_generic(tool, &dir, cfg);
    if !seen {
        plan.notes.push(format!(
            "{} exists but no sites/config file was recognised.",
            dir.display()
        ));
    }
    finish(plan)
}

pub fn discover(tool: &str, path: Option<&str>) -> Result<Plan> {
    Ok(match tool.to_lowercase().as_str() {
        "valet" => discover_valet(path),
        "herd" => discover_herd(path),
        "laragon" => discover_laragon(path),
        "xampp" => discover_xampp(path),
        "lerd" => discover_generic(
            "lerd",
            path,
            &[
                ".config/lerd",
                ".local/share/lerd",
                "Library/Application Support/lerd",
                ".lerd",
            ],
        ),
        "flock" => discover_flock(path),
        other => bail!("unknown tool `{other}` (herd | valet | laragon | xampp | lerd | flock)"),
    })
}

fn discover_flock(path: Option<&str>) -> Plan {
    discover_generic(
        "flock",
        path,
        &[
            ".config/flock",
            ".local/share/flock",
            "Library/Application Support/Flock",
            ".flock",
        ],
    )
}

// ------------------------------------------------------------------ command

pub fn render_plan(p: &Plan, apply: bool) -> String {
    let mut o = Vec::new();
    if !p.installed {
        o.extend(p.notes.iter().cloned());
        return o.join("\n");
    }
    o.push(format!(
        "{} at {}{}",
        p.tool,
        p.root.as_deref().unwrap_or("?"),
        p.tld
            .as_ref()
            .map(|t| format!("  (TLD .{t})"))
            .unwrap_or_default()
    ));
    o.push(format!("\nParked directories ({}):", p.parked.len()));
    o.extend(p.parked.iter().map(|x| format!("  {x}")));
    o.push(format!("\nLinked sites ({}):", p.links.len()));
    for l in &p.links {
        o.push(format!(
            "  {:<28} {}{}",
            l.name,
            l.path,
            if l.exists { "" } else { "  (missing, skipped)" }
        ));
    }
    o.push(format!("\nPer-site settings ({}):", p.settings.len()));
    for s in &p.settings {
        o.push(format!(
            "  {:<28} php {}  {}",
            s.name,
            s.php.as_deref().unwrap_or("-"),
            if s.secure { "https" } else { "" }
        ));
    }
    o.extend(p.notes.iter().map(|n| format!("\nnote: {n}")));
    if !apply {
        o.push(format!("\nDry run - nothing changed. Re-run with `paddock import {} --apply` to link these. {} is left running; if it owns ports 80/443, paddock will be on its own port until you stop it.", p.tool, p.tool));
    }
    o.join("\n")
}

pub fn run(
    home: Option<&str>,
    tool: &str,
    apply: bool,
    path: Option<&str>,
    match_tld: bool,
    json: bool,
) -> Result<()> {
    let plan = discover(tool, path)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
    } else {
        println!("{}", render_plan(&plan, apply));
    }
    if !apply || !plan.installed {
        return Ok(());
    }
    if match_tld {
        if let Some(tld) = plan.tld.clone() {
            let _ = daemon::call(
                Request::Tld {
                    action: "add".into(),
                    name: Some(tld.clone()),
                },
                home,
            );
            let _ = daemon::call(
                Request::Tld {
                    action: "primary".into(),
                    name: Some(tld),
                },
                home,
            );
        }
    }
    let links = plan
        .links
        .iter()
        .filter(|l| l.exists)
        .map(|l| (l.name.clone(), l.path.clone()))
        .collect();
    match daemon::call(
        Request::ImportSites {
            parked: plan.parked.clone(),
            links,
        },
        home,
    )? {
        Response::Message { text } => println!("{text}"),
        Response::Ok => {}
        other => return crate::commands::unexpected(other),
    }
    for s in &plan.settings {
        if let Some(v) = &s.php {
            if let Err(e) = daemon::call(
                Request::UsePhp {
                    version: v.clone(),
                    site: Some(s.name.clone()),
                },
                home,
            ) {
                eprintln!("warning: couldn't pin php {v} for {}: {e}", s.name);
            }
        }
        if s.secure {
            if let Err(e) = daemon::call(
                Request::Secure {
                    name: s.name.clone(),
                    secure: true,
                },
                home,
            ) {
                eprintln!("warning: couldn't secure {}: {e}", s.name);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn php_versions() {
        assert_eq!(normalize_php("php@8.2").as_deref(), Some("8.2"));
        assert_eq!(normalize_php("8.3.4").as_deref(), Some("8.3"));
        assert_eq!(normalize_php("82").as_deref(), Some("8.2"));
        assert_eq!(normalize_php("\"v7.4\"").as_deref(), Some("7.4"));
        assert_eq!(normalize_php("latest"), None);
        assert_eq!(
            find_php_version(
                "FcgidWrapper \"C:/laragon/bin/php/php-8.1.10-Win32/php-cgi.exe\" .php"
            )
            .as_deref(),
            Some("8.1")
        );
        assert_eq!(find_php_version("nothing here"), None);
    }

    const SECURE_NGINX: &str = "# Valet isolated PHP version : php@8.2\nserver {\n    listen 443 ssl http2;\n    ssl_certificate \"/x/foo.test.crt\";\n    location ~ \\.php$ { fastcgi_pass unix:/x/valet82.sock; }\n}\n";
    const PLAIN_NGINX: &str = "server {\n    listen 80;\n    location ~ \\.php$ { fastcgi_pass unix:/x/valet.sock; }\n}\n";

    #[test]
    fn valet_nginx() {
        assert_eq!(parse_valet_nginx(SECURE_NGINX), (true, Some("8.2".into())));
        assert_eq!(parse_valet_nginx(PLAIN_NGINX), (false, None));
        let sock_only = "listen 80;\nfastcgi_pass unix:/Users/a/herd83.sock;";
        assert_eq!(parse_valet_nginx(sock_only), (false, Some("8.3".into())));
        assert_eq!(
            parse_valet_nginx("# ISOLATED_PHP_VERSION=8.1\nlisten 80;")
                .1
                .as_deref(),
            Some("8.1")
        );
    }

    #[test]
    fn valet_like_plan() {
        let cfg = r#"{"tld":".test","paths":["/Users/a/Sites"],"isolated_versions":{"legacy.test":"php@7.4"}}"#;
        let nginx = vec![
            ("foo.test".to_string(), SECURE_NGINX.to_string()),
            ("bar.test".to_string(), PLAIN_NGINX.to_string()),
            ("notasite".to_string(), SECURE_NGINX.to_string()),
        ];
        let links = vec![PlanLink {
            name: "foo".into(),
            path: "/p/foo".into(),
            exists: true,
        }];
        let plan = plan_valet_like(
            "herd",
            Path::new("/h"),
            cfg,
            vec!["/Users/a/Sites".into()],
            links,
            &nginx,
        );
        assert_eq!(plan.tld.as_deref(), Some("test"));
        assert_eq!(
            plan.settings,
            vec![
                SiteSetting {
                    name: "foo".into(),
                    php: Some("8.2".into()),
                    secure: true
                },
                SiteSetting {
                    name: "legacy".into(),
                    php: Some("7.4".into()),
                    secure: false
                },
            ]
        );
    }

    const VHOSTS: &str = r#"
# <VirtualHost *:80>
<VirtualHost *:80>
    ServerName blog.test
    DocumentRoot "C:/laragon/www/blog/public"
</VirtualHost>
<VirtualHost *:443>
    ServerName shop.test
    DocumentRoot "C:\xampp\htdocs\shop"
    SSLEngine on
    FcgidWrapper "C:/laragon/bin/php/php-8.2.1/php-cgi.exe" .php
</VirtualHost>
<VirtualHost *:80>
    ServerName dummy-host.example.com
    DocumentRoot "/x"
</VirtualHost>
<VirtualHost *:80>
    ServerName nodocroot.test
</VirtualHost>
"#;

    #[test]
    fn apache_vhosts() {
        let v = parse_apache_vhosts(VHOSTS);
        assert_eq!(v.len(), 3);
        assert_eq!(
            v[0],
            Vhost {
                server_name: "blog.test".into(),
                docroot: "C:/laragon/www/blog/public".into(),
                secure: false,
                php: None
            }
        );
        assert!(v[1].secure);
        assert_eq!(v[1].php.as_deref(), Some("8.2"));
        assert_eq!(v[1].docroot, "C:/xampp/htdocs/shop");
    }

    #[test]
    fn vhost_plan_dedupes_parked_children() {
        let v = parse_apache_vhosts(VHOSTS);
        let plan = plan_from_vhosts(
            "laragon",
            Path::new("C:/laragon"),
            vec!["C:/laragon/www".into()],
            &v,
            "test",
        );
        // blog lives under the parked www (docroot /public stripped) -> no link.
        assert_eq!(
            plan.links
                .iter()
                .map(|l| l.name.as_str())
                .collect::<Vec<_>>(),
            vec!["shop"]
        );
        assert_eq!(plan.links[0].path, "C:/xampp/htdocs/shop");
        assert_eq!(
            plan.settings,
            vec![SiteSetting {
                name: "shop".into(),
                php: Some("8.2".into()),
                secure: true
            }]
        );
    }

    #[test]
    fn ini_values() {
        let ini = "[General]\nDocumentRoot=C:\\laragon\\www\nTld = .test\n";
        assert_eq!(
            parse_ini_value(ini, "documentroot").as_deref(),
            Some("C:/laragon/www")
        );
        assert_eq!(parse_ini_value(ini, "Tld").as_deref(), Some(".test"));
        assert_eq!(parse_ini_value(ini, "Nope"), None);
    }

    #[test]
    fn generic_json() {
        let j = r#"{"parked":["/a/Sites"],"sites":[{"name":"app.test","path":"/a/app","php":"8.3","secure":true},{"domain":"x","path":"/a/x"}]}"#;
        let c = parse_generic_sites(j, "test");
        assert_eq!(c.parked, vec!["/a/Sites"]);
        assert_eq!(
            c.sites[0],
            GenericSite {
                name: "app".into(),
                path: "/a/app".into(),
                php: Some("8.3".into()),
                secure: true
            }
        );
        assert_eq!(c.sites[1].name, "x");
        // Map form.
        let m = parse_generic_sites(r#"{"sites":{"blog":{"path":"/b","tls":"true"}}}"#, "test");
        assert!(m.sites[0].secure && m.sites[0].name == "blog");
    }

    #[test]
    fn generic_yaml_and_toml() {
        let y = "parked:\n  - /home/a/code\nsites:\n  - name: api.test\n    path: /home/a/api\n    php: \"8.2\"\n    secure: true\n  - path: /home/a/web\n    name: web\n";
        let c = parse_generic_sites(y, "test");
        assert_eq!(c.parked, vec!["/home/a/code"]);
        assert_eq!(c.sites.len(), 2);
        assert_eq!(
            c.sites[0],
            GenericSite {
                name: "api".into(),
                path: "/home/a/api".into(),
                php: Some("8.2".into()),
                secure: true
            }
        );
        assert_eq!(c.sites[1].name, "web");

        let map = "sites:\n  blog:\n    path: /b\n    php: 8.1\n";
        let c = parse_generic_sites(map, "test");
        assert_eq!(
            c.sites,
            vec![GenericSite {
                name: "blog".into(),
                path: "/b".into(),
                php: Some("8.1".into()),
                secure: false
            }]
        );

        let t = "paths = [\"/x\", \"/y\"]\n\n[[sites]]\nname = \"one\"\npath = \"/one\"\nhttps = true\n\n[[sites]]\nname = \"two\"\npath = \"/two\"\n";
        let c = parse_generic_sites(t, "test");
        assert_eq!(c.parked, vec!["/x", "/y"]);
        assert_eq!(c.sites.len(), 2);
        assert!(c.sites[0].secure && !c.sites[1].secure);
    }

    #[test]
    fn render() {
        let p = not_installed("herd", "nope");
        assert_eq!(render_plan(&p, false), "nope");
        let mut p = plan_from_generic("lerd", Path::new("/l"), GenericConfig::default());
        p.links.push(PlanLink {
            name: "a".into(),
            path: "/a".into(),
            exists: false,
        });
        let r = render_plan(&p, false);
        assert!(r.contains("(missing, skipped)") && r.contains("Dry run"));
        assert!(!render_plan(&p, true).contains("Dry run"));
    }
}
