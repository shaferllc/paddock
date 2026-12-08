//! `paddock wp <site> [--] <wp-cli args>` and `paddock wp import <site> <dump|url>`.
//!
//! wp-cli runs with the site's own PHP (the same one the shims and the daemon
//! pick: the site's pin, else the default) at the head of `PATH`, in the
//! WordPress directory, with `--path` (and `--url` on a network) filled in.
//! Nothing here talks to the daemon.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use paddock_core::wordpress::{self, Layout, Multisite};

struct Ctx {
    name: String,
    url: String,
    layout: Layout,
    php_dir: Option<PathBuf>,
    wp: PathBuf,
}

fn load(home: Option<&str>, site: &str) -> Result<Ctx> {
    let cfg = paddock_core::config::LocalConfig::load(&paddock_core::paths::local_config(home)?)?;
    let name = site
        .trim_end_matches(&format!(".{}", cfg.primary_tld()))
        .to_lowercase();
    let resolved = paddock_core::sites::resolve_one(&cfg, &name)
        .with_context(|| format!("no site named `{name}` (see `paddock sites`)"))?;
    let layout = wordpress::detect(&resolved.path).with_context(|| {
        format!(
            "`{name}` is not a WordPress site (no wp-config.php or wp-content in {})",
            resolved.path.display()
        )
    })?;
    // The shim planner reads the current directory: ask it from inside the site.
    std::env::set_current_dir(&layout.core).ok();
    let php_dir = super::terminal::php_for(home).and_then(|p| p.parent().map(Path::to_path_buf));
    let wp = paddock_core::tools::which("wp").or_else(|| paddock_core::tools::which("wp-cli")).context(
        "wp-cli not found. Install it (`brew install wp-cli`, or https://wp-cli.org) and try again",
    )?;
    // The URL wire put in wp-config (https), else what the site is served on.
    let url = std::fs::read_to_string(&layout.config)
        .ok()
        .and_then(|t| wordpress::define_value(&t, "WP_HOME"))
        .filter(|u| u.starts_with("http"))
        .unwrap_or_else(|| resolved.url());
    Ok(Ctx {
        name,
        url,
        layout,
        php_dir,
        wp,
    })
}

impl Ctx {
    fn command(&self, args: &[String]) -> Command {
        let mut cmd = Command::new(&self.wp);
        cmd.args(wordpress::wp_args(&self.layout, &self.url, args))
            .current_dir(&self.layout.core);
        if let Some(dir) = &self.php_dir {
            // wp-cli is a phar with `#!/usr/bin/env php`: the first `php` on PATH runs it.
            let mut paths = vec![dir.clone()];
            paths.extend(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            ));
            if let Ok(joined) = std::env::join_paths(paths) {
                cmd.env("PATH", joined);
            }
        }
        cmd
    }

    /// Run wp-cli and capture stdout; stderr passes through.
    fn capture(&self, args: &[&str]) -> Result<String> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let out = self
            .command(&args)
            .stderr(Stdio::inherit())
            .output()
            .context("running wp-cli")?;
        if !out.status.success() {
            bail!("`wp {}` failed", args.join(" "));
        }
        Ok(answer(&String::from_utf8_lossy(&out.stdout)))
    }

    fn run(&self, args: &[&str]) -> Result<()> {
        println!("$ wp {}", args.join(" "));
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let st = self.command(&args).status().context("running wp-cli")?;
        if !st.success() {
            bail!("`wp {}` failed ({st})", args.join(" "));
        }
        Ok(())
    }
}

/// The answer in wp-cli's stdout: its last line that is not a PHP notice or a
/// MySQL client warning (a new PHP makes the wp-cli phar print deprecations on
/// stdout before the real output).
fn answer(stdout: &str) -> String {
    stdout
        .lines()
        .map(str::trim)
        .rfind(|l| {
            !l.is_empty()
                && !["Deprecated:", "Warning:", "WARNING:", "Notice:", "PHP "]
                    .iter()
                    .any(|p| l.starts_with(p))
        })
        .unwrap_or("")
        .to_string()
}

pub fn run(home: Option<&str>, mut args: Vec<String>) -> Result<()> {
    if args.first().map(String::as_str) == Some("import") {
        args.remove(0);
        return import(home, args);
    }
    // `paddock wp status <site>`: what the app's WordPress panel shows. JSON always.
    if args.first().map(String::as_str) == Some("status") {
        args.remove(0);
        args.retain(|a| a != "--json");
        let [site] = &args[..] else {
            bail!("usage: paddock wp status <site> [--json]")
        };
        return status(home, site);
    }
    // `paddock wp -- plugin list` (no site) means the site in the current directory.
    let site = match args.first() {
        Some(a) if !a.starts_with('-') => args.remove(0),
        _ => super::queue::site_or_cwd(None)?,
    };
    if args.first().map(String::as_str) == Some("--") {
        args.remove(0);
    }
    if args.is_empty() {
        bail!("usage: paddock wp <site> [--] <wp-cli arguments>   e.g. paddock wp {site} -- plugin list");
    }
    let ctx = load(home, &site)?;
    let mut cmd = ctx.command(&args);
    // A new PHP prints the phar's deprecations on stdout, ahead of the JSON a
    // caller (the app's WordPress screen) is about to parse.
    if args.iter().any(|a| a == "--format=json") {
        let out = cmd
            .stderr(Stdio::inherit())
            .output()
            .context("running wp-cli")?;
        print!("{}", from_json(&String::from_utf8_lossy(&out.stdout)));
        std::process::exit(out.status.code().unwrap_or(1));
    }
    let st = cmd.status().context("running wp-cli")?;
    std::process::exit(st.code().unwrap_or(1));
}

/// Stdout from the first line that starts a JSON value; all of it if none does.
fn from_json(stdout: &str) -> &str {
    let mut at = 0;
    for line in stdout.split_inclusive('\n') {
        if line.starts_with(['[', '{']) {
            return &stdout[at..];
        }
        at += line.len();
    }
    stdout
}

/// `paddock wp status`: layout, multisite kind, PHP limits and which pieces `wire` has put in place.
/// Reads files only (no wp-cli, no daemon), so it is cheap and works while a service is down.
fn status(home: Option<&str>, site: &str) -> Result<()> {
    let cfg = paddock_core::config::LocalConfig::load(&paddock_core::paths::local_config(home)?)?;
    let name = site
        .trim_end_matches(&format!(".{}", cfg.primary_tld()))
        .to_lowercase();
    let resolved = paddock_core::sites::resolve_one(&cfg, &name)
        .with_context(|| format!("no site named `{name}` (see `paddock sites`)"))?;
    let layout = wordpress::detect(&resolved.path).with_context(|| {
        format!(
            "`{name}` is not a WordPress site (no wp-config.php or wp-content in {})",
            resolved.path.display()
        )
    })?;
    let config = std::fs::read_to_string(&layout.config).unwrap_or_default();
    let env = std::fs::read_to_string(resolved.path.join(".env")).unwrap_or_default();
    let v = status_json(
        &name,
        &resolved.path,
        &layout,
        &config,
        &env,
        &resolved.url(),
    );
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}

/// `KEY=value` from a dotenv text (last wins; quotes trimmed).
fn env_value(env: &str, key: &str) -> Option<String> {
    env.lines()
        .filter_map(|l| l.trim().split_once('='))
        .filter(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .next_back()
}

pub fn status_json(
    name: &str,
    project: &Path,
    layout: &Layout,
    config: &str,
    env: &str,
    url: &str,
) -> serde_json::Value {
    let kind = if layout.bedrock {
        "bedrock"
    } else if layout.docroot == project.join("wordpress") {
        "subfolder"
    } else {
        "classic"
    };
    let multisite = match layout.multisite {
        Multisite::No => "none",
        Multisite::Subdomain => "subdomains",
        Multisite::Subdirectory => "subdirectories",
    };
    // Bedrock keeps these in .env, a classic site in the managed wp-config block.
    let get = |k: &str| {
        if layout.bedrock {
            env_value(env, k)
        } else {
            wordpress::block_defines(config)
                .into_iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v)
        }
    };
    let on = |k: &str| get(k).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let url = get("WP_HOME")
        .filter(|u| u.starts_with("http"))
        .unwrap_or_else(|| url.to_string());
    let limits: Vec<_> = wordpress::PHP_VALUES
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| serde_json::json!({"name": k, "value": v}))
        .collect();
    let log = layout.debug_log();
    serde_json::json!({
        "site": name,
        "layout": kind,
        "multisite": multisite,
        "url": url,
        "admin_url": format!("{}/wp-admin/", url.trim_end_matches('/')),
        "php_limits": limits,
        "wired": {
            "config_block": if layout.bedrock { get("WP_DEBUG_LOG").is_some() } else { wordpress::has_block(config) },
            "database": get("DB_NAME").is_some(),
            "mu_plugin": layout.mu_plugin().is_file(),
            "wp_cron_disabled": on("DISABLE_WP_CRON"),
            "debug_log": on("WP_DEBUG_LOG"),
        },
        "debug_log": {"path": log, "exists": log.is_file()},
    })
}

/// The `search-replace` passes that turn a dump's URLs into this site's: the old
/// URL, the other scheme of it, the JSON-escaped form block-editor content
/// stores, and (a network) the bare host that `wp_blogs.domain` keeps.
/// `http(s)://host[:port][/path]` with no whitespace, quotes or leading dash.
pub fn valid_site_url(u: &str) -> bool {
    let rest = u
        .strip_prefix("https://")
        .or_else(|| u.strip_prefix("http://"));
    rest.is_some_and(|r| {
        !r.is_empty()
            && !r.starts_with('-')
            && !r.starts_with('/')
            && r.chars()
                .all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '`' | '\\'))
    })
}

pub fn replacements(old: &str, new: &str, network: bool) -> Vec<(String, String)> {
    let old = old.trim_end_matches('/');
    let new = new.trim_end_matches('/');
    let mut out: Vec<(String, String)> = Vec::new();
    let mut push = |a: String, b: String| {
        if a != b && !out.iter().any(|(x, _)| *x == a) {
            out.push((a, b));
        }
    };
    let other = match old.split_once("://") {
        Some(("https", rest)) => Some(format!("http://{rest}")),
        Some(("http", rest)) => Some(format!("https://{rest}")),
        _ => None,
    };
    for u in std::iter::once(old.to_string()).chain(other) {
        push(u.replace('/', "\\/"), new.replace('/', "\\/"));
        push(u, new.to_string());
    }
    if network {
        push(
            wordpress::host_of(old).to_string(),
            wordpress::host_of(new).to_string(),
        );
    }
    // Longest first, so `https://a.com/blog` goes before `https://a.com`.
    out.sort_by_key(|(a, _)| std::cmp::Reverse(a.len()));
    out
}

fn import(home: Option<&str>, args: Vec<String>) -> Result<()> {
    let mut from: Option<String> = None;
    let mut pos: Vec<String> = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--from" => from = Some(it.next().context("--from needs a URL")?),
            s if s.starts_with("--from=") => from = Some(s["--from=".len()..].to_string()),
            _ => pos.push(a),
        }
    }
    let [site, src] = &pos[..] else {
        bail!("usage: paddock wp import <site> <dump.sql | dump.sql.gz | https://...> [--from <old site URL>]");
    };
    // `load` moves into the WordPress directory: a relative dump path is the caller's.
    let src = &absolute(src);
    let ctx = load(home, site)?;
    // A fresh private directory, created atomically (fails if the name exists), never a shared guessable one.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let work =
        std::env::temp_dir().join(format!("paddock-wp-import-{}-{nanos}", std::process::id()));
    {
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&work)
            .context("creating a private work directory")?;
    }
    let dump = fetch(src, &work);
    let result = dump.and_then(|dump| import_dump(home, &ctx, &dump, from));
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// `src` made absolute against the current directory (URLs are left alone).
fn absolute(src: &str) -> String {
    if src.contains("://") || Path::new(src).is_absolute() {
        return src.to_string();
    }
    std::env::current_dir()
        .map(|d| d.join(src).to_string_lossy().into_owned())
        .unwrap_or_else(|_| src.to_string())
}

/// A local path as is (a `.gz` unpacked), or a URL downloaded with curl.
fn fetch(src: &str, work: &Path) -> Result<PathBuf> {
    let local = if src.starts_with("http://") || src.starts_with("https://") {
        let name = src
            .split(['?', '#'])
            .next()
            .unwrap_or(src)
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .unwrap_or("dump.sql");
        let dest = work.join(name);
        println!("Downloading {src}");
        let st = Command::new("curl")
            .args(["-fsSL", "-o"])
            .arg(&dest)
            .arg(src)
            .status()
            .context("running curl")?;
        if !st.success() {
            bail!("could not download {src}");
        }
        dest
    } else {
        let p = PathBuf::from(src);
        if !p.is_file() {
            bail!("{src} is not a file");
        }
        p
    };
    if local.extension().and_then(|e| e.to_str()) == Some("gz") {
        let out = work.join("dump.sql");
        let f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&out)?;
        let st = Command::new("gzip")
            .arg("-dc")
            .arg(&local)
            .stdout(f)
            .status()
            .context("running gzip")?;
        if !st.success() {
            bail!("could not unpack {}", local.display());
        }
        return Ok(out);
    }
    Ok(local)
}

fn import_dump(home: Option<&str>, ctx: &Ctx, dump: &Path, from: Option<String>) -> Result<()> {
    let dump_s = dump.to_string_lossy().into_owned();
    // The database must exist; `wp db create` is only tried when a query fails.
    if ctx.capture(&["db", "query", "SELECT 1"]).is_err() {
        ctx.run(&["db", "create"]).context("the database does not exist and could not be created: run `paddock wire <site> database --apply` and check the service is running")?;
    } else {
        // The import overwrites the live database: export it first, or stop.
        let dir = paddock_core::paths::private_backup_dir(home, "auto")?;
        let kept = dir.join(format!(
            "wp-{}-{}.sql",
            ctx.name,
            paddock_core::snapshot::now_unix()
        ));
        // Created 0600 first: the export writes into it and keeps its mode.
        paddock_core::paths::create_private(&kept)?;
        ctx.run(&["db", "export", &kept.to_string_lossy()])
            .context("backing up the database failed, so nothing was imported")?;
        println!(
            "Backup of the current database: {}\nTo get it back: paddock wp {} db import '{}'",
            kept.display(),
            ctx.name,
            kept.display()
        );
    }
    ctx.run(&["db", "import", &dump_s])?;
    // Read the imported URL straight from the table: with WP_HOME defined in
    // wp-config, `wp option get home` would answer with the new URL, not the old.
    let old = match from {
        Some(u) => u,
        None => {
            let prefix = ctx.capture(&["db", "prefix"])?;
            if prefix.is_empty()
                || !prefix
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                bail!("`wp db prefix` answered `{prefix}`, which is not a table prefix");
            }
            let q = format!(
                "SELECT option_value FROM {prefix}options WHERE option_name='home' LIMIT 1"
            );
            let v = ctx
                .capture(&["db", "query", &q, "--skip-column-names"])
                .unwrap_or_default();
            if v.is_empty() {
                bail!("imported the dump, but could not read its site URL (a different table prefix?). Re-run the search-replace with `paddock wp import <site> <dump> --from <old URL>`");
            }
            v
        }
    };
    // The old URL comes from the imported dump (or --from) and becomes a wp-cli argument: it must
    // be a plain http(s) URL, never something wp-cli could read as a flag.
    let old = old.trim().to_string();
    if !valid_site_url(&old) {
        bail!("refusing to search-replace `{}`: the old site URL must be a plain http(s) URL. Pass a good one with --from", old.chars().take(80).collect::<String>());
    }
    let network = ctx.layout.multisite != Multisite::No;
    println!("Replacing {old} with {}", ctx.url);
    for (a, b) in replacements(&old, &ctx.url, network) {
        let mut args = vec![
            "search-replace",
            a.as_str(),
            b.as_str(),
            "--all-tables",
            "--skip-columns=guid",
            "--report-changed-only",
        ];
        if network {
            args.push("--network");
        }
        ctx.run(&args)?;
    }
    ctx.run(&["cache", "flush"]).ok();
    ctx.run(&["rewrite", "flush"]).ok();
    println!("Imported into `{}`. Serialized values were rewritten by wp-cli. Logins keep the dump's passwords; `paddock wp {} user update 1 --user_pass=...` resets one.", ctx.name, ctx.name);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reports_layout_and_wiring() {
        let l = |bedrock: bool, ms: Multisite, docroot: &str| Layout {
            docroot: PathBuf::from(docroot),
            core: PathBuf::from(docroot),
            config: PathBuf::from(docroot).join("wp-config.php"),
            content: PathBuf::from("/nonexistent/wp-content"),
            bedrock,
            multisite: ms,
        };
        let cfg = "<?php\n// BEGIN Paddock\ndefine( 'WP_DEBUG_LOG', true );\ndefine( 'DISABLE_WP_CRON', true );\ndefine( 'DB_NAME', 'wp' );\n// END Paddock\n";
        let v = status_json(
            "blog",
            Path::new("/p"),
            &l(false, Multisite::No, "/p"),
            cfg,
            "",
            "http://blog.test",
        );
        assert_eq!(v["layout"], "classic");
        assert_eq!(v["multisite"], "none");
        assert_eq!(v["wired"]["config_block"], true);
        assert_eq!(v["wired"]["debug_log"], true);
        assert_eq!(v["wired"]["wp_cron_disabled"], true);
        assert_eq!(v["wired"]["mu_plugin"], false);
        assert_eq!(v["admin_url"], "http://blog.test/wp-admin/");
        assert_eq!(v["php_limits"][0]["name"], "upload_max_filesize");
        let v = status_json(
            "blog",
            Path::new("/p"),
            &l(false, Multisite::Subdomain, "/p/wordpress"),
            "<?php",
            "",
            "http://blog.test",
        );
        assert_eq!(
            (v["layout"].as_str(), v["multisite"].as_str()),
            (Some("subfolder"), Some("subdomains"))
        );
        assert_eq!(v["wired"]["config_block"], false);
        let env = "WP_HOME='https://b.test'\nWP_DEBUG_LOG=true\nDISABLE_WP_CRON=false\n";
        let v = status_json(
            "b",
            Path::new("/p"),
            &l(true, Multisite::Subdirectory, "/p/web"),
            "",
            env,
            "http://b.test",
        );
        assert_eq!(v["layout"], "bedrock");
        assert_eq!(v["admin_url"], "https://b.test/wp-admin/");
        assert_eq!(v["wired"]["config_block"], true);
        assert_eq!(v["wired"]["wp_cron_disabled"], false);
    }

    #[test]
    fn answers_skip_php_and_mysql_noise() {
        assert_eq!(answer("Deprecated: x in y on line 3\n\nwp_\n"), "wp_");
        assert_eq!(
            answer("WARNING: option --ssl-verify-server-cert is disabled\nhttps://a.test\n"),
            "https://a.test"
        );
        assert_eq!(answer("Deprecated: only noise"), "");
    }

    #[test]
    fn old_url_must_be_plain_http() {
        assert!(valid_site_url("https://old.com/blog") && valid_site_url("http://localhost:8080"));
        for bad in [
            "--skip-plugins",
            "-x",
            "ftp://x",
            "https://",
            "https:// a",
            "https://a;b'",
            "javascript:1",
            "",
        ] {
            assert!(!valid_site_url(bad), "{bad}");
        }
    }

    #[test]
    fn replacements_cover_scheme_json_escapes_and_networks() {
        let r = replacements("https://old.com/", "https://new.test", false);
        let from: Vec<&str> = r.iter().map(|(a, _)| a.as_str()).collect();
        assert!(from.contains(&"https://old.com") && from.contains(&"http://old.com"));
        assert!(from.contains(&"https:\\/\\/old.com"));
        assert!(r.iter().all(|(_, b)| b.contains("new.test")));
        assert!(!from.contains(&"old.com"));
        let n = replacements("http://old.com", "https://new.test", true);
        assert_eq!(
            n.last().unwrap(),
            &("old.com".to_string(), "new.test".to_string()),
            "bare host last"
        );
        // an unchanged URL needs no pass at all
        assert!(replacements("https://a.test", "https://a.test", false)
            .iter()
            .all(|(a, _)| a != "https://a.test"));
    }
}

#[cfg(test)]
mod json_noise {
    #[test]
    fn notices_before_the_json_are_dropped() {
        let noisy = "\nDeprecated: x in phar://wp on line 1\n[{\"name\":\"a\"}]\n";
        assert_eq!(super::from_json(noisy), "[{\"name\":\"a\"}]\n");
        assert_eq!(super::from_json("plain text"), "plain text");
    }
}
