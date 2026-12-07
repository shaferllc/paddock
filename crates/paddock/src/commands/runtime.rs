//! `paddock runtime list|install|use|default|remove|which`: the managed
//! language runtimes (Go, Rust, Ruby, Node, Python, Bun, Deno, Java, .NET, Elixir) under
//! `~/.paddock/runtimes`. Everything that decides anything lives in
//! [`paddock_core::runtimes`]; this file is the terminal, the filesystem and
//! the network (the one real [`Fetcher`]).
//!
//! The network rules, all enforced here and in `runtimes::allowed_host`:
//! HTTPS only (every redirect hop too), the vendor's own hosts, a published
//! sha256 checked before anything is unpacked, a size cap and a timeout.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use paddock_core::config::LocalConfig;
use paddock_core::runtimes::{self, Fetcher, InstallOpts, Lang, Platform};
use paddock_core::{paths, sites};

use crate::cli::RuntimeCmd;

const MAX_TEXT: u64 = 16 * 1024 * 1024;
const MAX_FILE: u64 = 1536 * 1024 * 1024;

/// HTTPS to an allow-listed host, nothing else, redirects included.
pub(crate) struct HttpFetcher {
    client: reqwest::blocking::Client,
}

fn https_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty() && !host.contains(['@', ':'])).then_some(host)
}

impl HttpFetcher {
    pub(crate) fn new() -> Result<HttpFetcher> {
        let policy = reqwest::redirect::Policy::custom(|attempt| {
            let ok = attempt.url().scheme() == "https"
                && attempt.url().port().is_none()
                && attempt.url().username().is_empty()
                && attempt
                    .url()
                    .host_str()
                    .is_some_and(runtimes::redirect_host_ok);
            if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else if ok {
                attempt.follow()
            } else {
                attempt.error("refusing a redirect away from the vendor's hosts, or to plain http")
            }
        });
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(900))
            .redirect(policy)
            .https_only(true)
            .user_agent("paddock-runtime")
            .build()
            .context("building the HTTP client")?;
        Ok(HttpFetcher { client })
    }

    fn get(&self, url: &str) -> paddock_core::error::Result<reqwest::blocking::Response> {
        let msg = |s: String| paddock_core::error::CoreError::Message(s);
        if !https_host(url).is_some_and(runtimes::redirect_host_ok) {
            return Err(msg(format!("refusing to fetch {url}")));
        }
        let resp = self
            .client
            .get(url)
            .send()
            .map_err(|e| msg(format!("could not fetch {url}: {e}")))?;
        if !resp.status().is_success() {
            return Err(msg(format!("{url} answered {}", resp.status())));
        }
        Ok(resp)
    }
}

impl Fetcher for HttpFetcher {
    fn text(&self, url: &str) -> paddock_core::error::Result<String> {
        let mut body = String::new();
        self.get(url)?
            .take(MAX_TEXT + 1)
            .read_to_string(&mut body)
            .map_err(|e| paddock_core::error::CoreError::Message(format!("reading {url}: {e}")))?;
        if body.len() as u64 > MAX_TEXT {
            return Err(paddock_core::error::CoreError::Message(format!(
                "{url} is too large"
            )));
        }
        Ok(body)
    }

    fn file(&self, url: &str, dest: &Path) -> paddock_core::error::Result<()> {
        use paddock_core::error::CoreError;
        let resp = self.get(url)?;
        if resp.content_length().is_some_and(|n| n > MAX_FILE) {
            return Err(CoreError::Message(format!(
                "{url} is larger than the {MAX_FILE} byte limit"
            )));
        }
        let mut out = std::fs::File::create(dest).map_err(|e| CoreError::io(dest, e))?;
        let n = std::io::copy(&mut resp.take(MAX_FILE + 1), &mut out)
            .map_err(|e| CoreError::io(dest, e))?;
        if n > MAX_FILE {
            return Err(CoreError::Message(format!(
                "{url} is larger than the {MAX_FILE} byte limit"
            )));
        }
        Ok(())
    }
}

fn load_config(home: Option<&str>) -> LocalConfig {
    paths::local_config(home)
        .ok()
        .and_then(|p| LocalConfig::load(&p).ok())
        .unwrap_or_default()
}

fn parse_lang(s: &str) -> Result<Lang> {
    Lang::parse(s).with_context(|| {
        format!(
            "`{s}` is not a managed runtime ({})",
            Lang::ALL.map(Lang::as_str).join(", ")
        )
    })
}

/// A version argument that is safe to carry into a URL and a directory name:
/// the vendor words, or something `valid_version` accepts once normalised.
fn check_version(v: &str) -> Result<String> {
    let n = runtimes::normalize(v);
    let words = ["latest", "stable", "lts", "current"];
    if words.contains(&n.as_str()) || runtimes::valid_version(&n) {
        Ok(n)
    } else {
        bail!("`{v}` is not a version (try 3.12, 22, 1.23.4, latest)")
    }
}

/// The directory a command is about: a registered site, a path, or here.
/// Returns `(dir, top, site name)`.
fn target(
    home: Option<&str>,
    site: Option<&str>,
    path: Option<&Path>,
) -> Result<(PathBuf, Option<PathBuf>, Option<String>)> {
    if let Some(name) = site {
        let cfg = load_config(home);
        let s = sites::resolve_one(&cfg, name)
            .with_context(|| format!("no site named `{name}` (see `paddock sites`)"))?;
        let dir = s.path.canonicalize().unwrap_or(s.path);
        return Ok((dir.clone(), Some(dir), Some(name.to_string())));
    }
    let dir = match path {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().context("cannot read the current directory")?,
    };
    let dir = dir
        .canonicalize()
        .with_context(|| format!("no such folder: {}", dir.display()))?;
    // Inside a registered site, its root bounds the search like a shim's.
    let found = paddock_core::shims::find_site(&load_config(home), &dir);
    let top = found
        .as_ref()
        .map(|s| s.path.canonicalize().unwrap_or_else(|_| s.path.clone()))
        .unwrap_or_else(|| dir.clone());
    Ok((dir, Some(top), found.map(|s| s.name)))
}

fn say(msg: &str) {
    eprintln!("{msg}");
}

pub fn run(home: Option<&str>, cmd: RuntimeCmd, json: bool) -> Result<()> {
    match cmd {
        RuntimeCmd::List { lang, available } => list(home, lang.as_deref(), available, json),
        RuntimeCmd::Install { lang, version } => install(home, &lang, version.as_deref(), json),
        RuntimeCmd::Use {
            lang,
            version,
            site,
            path,
        } => use_version(
            home,
            &lang,
            &version,
            site.as_deref(),
            path.as_deref(),
            json,
        ),
        RuntimeCmd::Default {
            lang,
            version,
            clear,
        } => set_default(home, &lang, version.as_deref(), clear, json),
        RuntimeCmd::Remove { lang, version } => remove(home, &lang, &version, json),
        RuntimeCmd::Which { lang, site, path } => which(
            home,
            lang.as_deref(),
            site.as_deref(),
            path.as_deref(),
            json,
        ),
    }
}

fn list(home: Option<&str>, lang: Option<&str>, available: bool, json: bool) -> Result<()> {
    let langs: Vec<Lang> = match lang {
        Some(l) => vec![parse_lang(l)?],
        None => Lang::ALL.to_vec(),
    };
    let fetcher = if available {
        Some(HttpFetcher::new()?)
    } else {
        None
    };
    let mut rows = Vec::new();
    for l in langs {
        let inst = runtimes::installed(home, l);
        let def = runtimes::default_of(home, l);
        let avail = match &fetcher {
            Some(f) => match runtimes::available(l, f, 12) {
                Ok(v) => Some(v),
                Err(e) => {
                    say(&format!("{}: could not list versions: {e}", l.label()));
                    None
                }
            },
            None => None,
        };
        rows.push((l, inst, def, avail));
    }
    if json {
        let v: Vec<_> = rows
            .iter()
            .map(|(l, inst, def, avail)| {
                serde_json::json!({
                    "lang": l.as_str(),
                    "label": l.label(),
                    "default": def,
                    "installed": inst.iter().map(|i| serde_json::json!({
                        "version": i.version, "dir": i.dir, "default": def.as_deref() == Some(i.version.as_str()),
                    })).collect::<Vec<_>>(),
                    "available": avail,
                })
            })
            .collect();
        println!("{}", serde_json::to_string(&v)?);
        return Ok(());
    }
    for (l, inst, def, avail) in rows {
        println!("{}", l.label());
        if inst.is_empty() {
            println!(
                "  (none installed; `paddock runtime install {} <version>`)",
                l.as_str()
            );
        }
        for i in &inst {
            let star = if def.as_deref() == Some(i.version.as_str()) {
                "  (default)"
            } else {
                ""
            };
            println!("  {}{}  {}", i.version, star, i.dir.display());
        }
        if let Some(a) = avail {
            println!("  available: {}", a.join(", "));
        }
    }
    Ok(())
}

fn install(home: Option<&str>, lang: &str, version: Option<&str>, json: bool) -> Result<()> {
    let lang = parse_lang(lang)?;
    let want = check_version(version.unwrap_or("latest"))?;
    let fetcher = HttpFetcher::new()?;
    let plan = runtimes::plan_for(lang, &want, Platform::current(), &fetcher)?;
    let (algo, sum) = plan.digest();
    say(&format!(
        "{} {}: {} ({algo} {sum})",
        lang.label(),
        plan.version,
        plan.url
    ));
    if let Some(x) = &plan.extra {
        say(&format!(
            "with Erlang/OTP {}: {} (sha256 {})",
            x.version, x.url, x.sha256
        ));
    }
    let progress = |m: &str| say(m);
    let opts = InstallOpts {
        fetcher: &fetcher,
        ruby_build: paddock_core::tools::which("ruby-build"),
        progress: &progress,
    };
    let inst = runtimes::install(home, &plan, &opts)?;
    // The first install of a language becomes its default, so a shim has
    // something to run outside any pinned project.
    let made_default = runtimes::default_of(home, lang).is_none();
    if made_default {
        runtimes::set_default(home, lang, Some(&inst.version))?;
    }
    if json {
        println!(
            "{}",
            serde_json::json!({"lang": lang.as_str(), "version": inst.version, "dir": inst.dir, "default": made_default})
        );
    } else {
        println!(
            "Installed {} {} at {}",
            lang.label(),
            inst.version,
            inst.dir.display()
        );
        if made_default {
            println!("It is now the default {}.", lang.label());
        }
    }
    Ok(())
}

fn use_version(
    home: Option<&str>,
    lang: &str,
    version: &str,
    site: Option<&str>,
    path: Option<&Path>,
    json: bool,
) -> Result<()> {
    let lang = parse_lang(lang)?;
    let want = check_version(version)?;
    // Pin the installed version the words resolve to, so the file says what runs.
    let all = runtimes::installed(home, lang);
    let hit = runtimes::pick(&all, &want, false).with_context(|| {
        format!(
            "{} {version} is not installed (`paddock runtime install {} {version}`)",
            lang.label(),
            lang.as_str()
        )
    })?;
    let (dir, _, name) = target(home, site, path)?;
    let file = runtimes::write_pin(lang, &dir, &hit.version)?;
    if json {
        println!(
            "{}",
            serde_json::json!({"lang": lang.as_str(), "version": hit.version, "file": file, "site": name})
        );
    } else {
        println!(
            "{} is pinned to {} {} ({})",
            name.as_deref().unwrap_or("this folder"),
            lang.label(),
            hit.version,
            file.display()
        );
    }
    Ok(())
}

fn set_default(
    home: Option<&str>,
    lang: &str,
    version: Option<&str>,
    clear: bool,
    json: bool,
) -> Result<()> {
    let lang = parse_lang(lang)?;
    match (version, clear) {
        (Some(v), false) => runtimes::set_default(home, lang, Some(&check_version(v)?))?,
        (None, true) => runtimes::set_default(home, lang, None)?,
        (None, false) => {
            let d = runtimes::default_of(home, lang);
            if json {
                println!(
                    "{}",
                    serde_json::json!({"lang": lang.as_str(), "default": d})
                );
            } else {
                println!("{}", d.as_deref().unwrap_or("(none)"));
            }
            return Ok(());
        }
        (Some(_), true) => bail!("give a version or --clear, not both"),
    }
    let d = runtimes::default_of(home, lang);
    if json {
        println!(
            "{}",
            serde_json::json!({"lang": lang.as_str(), "default": d})
        );
    } else {
        println!(
            "Default {}: {}",
            lang.label(),
            d.as_deref().unwrap_or("(none)")
        );
    }
    Ok(())
}

fn remove(home: Option<&str>, lang: &str, version: &str, json: bool) -> Result<()> {
    let lang = parse_lang(lang)?;
    let want = check_version(version)?;
    runtimes::remove(home, lang, &want)?;
    if json {
        println!(
            "{}",
            serde_json::json!({"lang": lang.as_str(), "removed": want})
        );
    } else {
        println!("Removed {} {want}", lang.label());
    }
    Ok(())
}

fn which(
    home: Option<&str>,
    lang: Option<&str>,
    site: Option<&str>,
    path: Option<&Path>,
    json: bool,
) -> Result<()> {
    let (dir, top, name) = target(home, site, path)?;
    let langs: Vec<Lang> = match lang {
        Some(l) => vec![parse_lang(l)?],
        None => Lang::ALL.to_vec(),
    };
    let mut rows: Vec<_> = langs
        .into_iter()
        .map(|l| runtimes::report(home, l, &dir, top.as_deref()))
        .collect();
    if lang.is_none() {
        rows.retain(|r| r.detected);
    }
    if json {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({"path": dir, "site": name, "langs": rows}))?
        );
        return Ok(());
    }
    if rows.is_empty() {
        println!("No language detected in {}", dir.display());
    }
    for r in rows {
        let ver = r.version.as_deref().unwrap_or("none");
        let why = match (r.why, &r.file, &r.pin) {
            ("pin", Some(f), Some(p)) => format!("{f} says {p}"),
            ("default", ..) => "Paddock's default".to_string(),
            _ => match (&r.file, &r.pin) {
                (Some(f), Some(p)) => format!("{f} says {p}, which is not installed"),
                _ => "nothing pins it and no default is set".to_string(),
            },
        };
        println!("{} {ver}  ({why})", r.label);
        if let Some(v) = &r.venv {
            println!("  venv: {} (python runs from it)", v.display());
        }
        for w in &r.warnings {
            println!("  warning: {w}");
        }
    }
    Ok(())
}
