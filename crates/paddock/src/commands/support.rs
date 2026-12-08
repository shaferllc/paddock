//! `paddock bug-report` and `paddock cleanup`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use paddock_core::config::{LocalConfig, ServicesConfig};
use paddock_core::{paths, scrub, snapshot};

// ------------------------------------------------------------- bug report

fn tail(path: &Path, lines: usize) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return "(none)".into();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(64 * 1024)));
    let mut bytes = Vec::new();
    let _ = f.read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Only what is listed here goes in. Never `.env` files, config files, database
/// or service logs (they quote queries and data), site names or request logs.
fn report_text(home: Option<&str>) -> Result<String> {
    let cfg = LocalConfig::load(&paths::local_config(home)?).unwrap_or_default();
    let sites = paddock_core::sites::resolve(&cfg);
    let mut out = format!(
        "Paddock bug report\nversion {} on {} {}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    out.push_str("\n== Health check ==\n");
    for c in &crate::commands::doctor::build(home).checks {
        // Site checks name the user's projects.
        if c.category != "Sites" {
            out.push_str(&format!(
                "{} {}: {}\n",
                serde_json::to_string(&c.status)?.trim_matches('"'),
                c.id,
                c.detail
            ));
        }
    }
    out.push_str(&format!(
        "\n== Setup ==\nsites {} (parked folders {}, proxies {})\ndefault php {}\n",
        sites.len(),
        cfg.parked.len(),
        cfg.proxies.len(),
        cfg.default_php.as_deref().unwrap_or("(PATH)")
    ));
    let services = ServicesConfig::load(&paths::services_config(home)?).unwrap_or_default();
    for s in &services.instances {
        out.push_str(&format!(
            "service {} {} port {}\n",
            s.engine, s.version, s.port
        ));
    }
    let paths_of: Vec<PathBuf> = sites.iter().map(|s| s.path.clone()).collect();
    let secrets = scrub::secret_words(home, &paths_of)
        .map_err(|e| anyhow::anyhow!("no report written: can't check for credentials: {e}"))?;
    if secrets.incomplete {
        out.push_str("\n== Logs ==\n(left out: some Paddock state files were too large or unreadable to check for credentials)\n");
    }
    for log in ["paddockd.out.log", "paddockd.err.log"]
        .into_iter()
        .filter(|_| !secrets.incomplete)
    {
        out.push_str(&format!(
            "\n== {log} (last lines) ==\n{}\n",
            tail(&paths::logs_dir(home)?.join(log), 150)
        ));
    }

    let mut known = secrets.words;
    // Site names can be client names; hide them too.
    known.extend(sites.iter().map(|s| s.name.clone()));
    let user_home = paths::home(home)?;
    Ok(scrub::scrub(&out, &known, &user_home.to_string_lossy()))
}

pub fn bug_report(home: Option<&str>, file: Option<PathBuf>) -> Result<()> {
    let text = report_text(home)?;
    let file = match file {
        Some(f) => f,
        None => {
            let dir = paths::paddock_dir(home)?.join("reports");
            std::fs::create_dir_all(&dir)?;
            dir.join(format!("bug-report-{}.txt", snapshot::now_unix()))
        }
    };
    use std::io::Write;
    paths::create_private(&file)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .with_context(|| format!("writing {}", file.display()))?;
    println!(
        "Wrote {}\nRead it before you share it. Redaction is automatic and cautious, not a guarantee.",
        file.display()
    );
    Ok(())
}

// ---------------------------------------------------------------- cleanup

const LOG_LIMIT: u64 = 20 * 1024 * 1024;

enum Action {
    Delete,
    Empty,
}

/// The unix time in a backup's name (`shop-1790000000.sql`, `pg-1790000000-2`).
/// Its mtime is no use: a moved data folder keeps the old one.
fn stamp(name: &str) -> Option<i64> {
    name.trim_end_matches(".sql")
        .rsplit('-')
        .find(|p| p.len() >= 9 && p.bytes().all(|b| b.is_ascii_digit()))?
        .parse()
        .ok()
}

fn size_of(p: &Path) -> u64 {
    if p.is_dir() {
        paddock_core::dbtools::dir_size(p)
    } else {
        p.metadata().map(|m| m.len()).unwrap_or(0)
    }
}

/// What cleanup would remove. Only old automatic backups, old bug reports and
/// oversized logs: never live data, snapshots or backups you made yourself.
fn plan(home: Option<&str>, older_than_days: u32, now: i64) -> Result<Vec<(Action, PathBuf, u64)>> {
    let root = paths::paddock_dir(home)?;
    let cutoff = now - i64::from(older_than_days) * 86_400;
    let entries = |d: PathBuf| std::fs::read_dir(d).into_iter().flatten().flatten();
    let mut out = Vec::new();
    for dir in [
        "backups/auto",
        "backups/purged",
        "backups/upgrades",
        "reports",
    ] {
        for e in entries(root.join(dir)) {
            let old = stamp(&e.file_name().to_string_lossy()).is_some_and(|t| t <= cutoff);
            // A symlink is not something we made; leave it.
            if old && !e.file_type().is_ok_and(|t| t.is_symlink()) {
                out.push((Action::Delete, e.path(), size_of(&e.path())));
            }
        }
    }
    for e in entries(root.join("logs")) {
        let is_log = e.path().extension().is_some_and(|x| x == "log");
        let is_file = e.file_type().is_ok_and(|t| t.is_file());
        if is_log && is_file && size_of(&e.path()) > LOG_LIMIT {
            out.push((Action::Empty, e.path(), size_of(&e.path())));
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(out)
}

pub fn cleanup(home: Option<&str>, apply: bool, older_than: u32, json: bool) -> Result<()> {
    let items = plan(home, older_than, snapshot::now_unix())?;
    let total: u64 = items.iter().map(|i| i.2).sum();
    let mut failed = Vec::new();
    if apply {
        for (action, path, _) in &items {
            let done = match action {
                Action::Empty => std::fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(path)
                    .map(drop),
                Action::Delete if path.is_dir() => std::fs::remove_dir_all(path),
                Action::Delete => std::fs::remove_file(path),
            };
            if let Err(e) = done {
                failed.push(format!("{}: {e}", path.display()));
            }
        }
    }
    let verb = |a: &Action| match a {
        Action::Delete => "delete",
        Action::Empty => "empty",
    };
    if json {
        let rows: Vec<_> = items
            .iter()
            .map(|(a, p, n)| serde_json::json!({"action": verb(a), "path": p, "bytes": n}))
            .collect();
        println!(
            "{}",
            serde_json::json!({"applied": apply, "bytes": total, "items": rows, "failed": failed})
        );
    } else {
        for (a, p, n) in &items {
            println!("{:<6} {:>8} KB  {}", verb(a), n / 1024, p.display());
        }
        let mb = total as f64 / 1_048_576.0;
        if items.is_empty() {
            println!("Nothing to clean up (backups younger than {older_than} days are kept).");
        } else if apply {
            println!("Freed {mb:.1} MB.");
        } else {
            println!("Dry run: {mb:.1} MB can be freed. Run `paddock cleanup --apply` to do it.");
        }
    }
    if !failed.is_empty() {
        anyhow::bail!("some items could not be removed: {}", failed.join("; "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(label: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdk-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn cleanup_is_a_dry_run_unless_applied_and_spares_recent_and_live_data() {
        let home = dir("cleanup");
        let h = home.to_str().unwrap();
        let root = paths::paddock_dir(Some(h)).unwrap();
        let put = |p: &str| {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, "x").unwrap();
            f
        };
        let old = put("backups/auto/postgres-5432-shop-1000000000.sql");
        let old_dir = put("backups/purged/pg-1000000000/data/PG_VERSION");
        let keep = [
            put(&format!(
                "backups/auto/postgres-5432-shop-{}.sql",
                snapshot::now_unix()
            )),
            put("backups/postgres-shop.sql"),
            put("services/pg/data/PG_VERSION"),
            put("logs/paddockd.err.log"),
        ];
        let big = root.join("logs/service-pg.log");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(LOG_LIMIT + 1)
            .unwrap();

        cleanup(Some(h), false, 30, true).unwrap();
        assert!(old.exists() && old_dir.exists() && big.metadata().unwrap().len() > 0);

        cleanup(Some(h), true, 30, true).unwrap();
        assert!(!old.exists() && !old_dir.exists());
        assert_eq!(big.metadata().unwrap().len(), 0);
        for k in keep {
            assert!(k.exists(), "{}", k.display());
        }
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    fn a_bug_report_carries_no_env_values_tokens_or_names() {
        let home = dir("report");
        let h = home.to_str().unwrap();
        let root = paths::paddock_dir(Some(h)).unwrap();
        let site = home.join("acmeclient");
        let put = |f: PathBuf, text: &str| {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        };
        put(
            site.join(".env"),
            "STRIPE_SECRET=canaryEnvStripe\nMAIL_HOST=canary-mail.internal\n",
        );
        put(root.join("api-token"), "canaryApiToken123");
        put(
            paths::runtime_dir(Some(h)).unwrap().join("tinker-token"),
            "canaryTinkerToken",
        );
        put(root.join("services/pg/secret"), "password=canaryDbSecret\n");
        put(
            paths::dply_config(Some(h)).unwrap(),
            r#"{"token":"canaryDplyToken"}"#,
        );
        // One canary per store in the list, so adding a store without covering
        // it fails here.
        let mut seeded = Vec::new();
        let stores = scrub::SECRET_STORES
            .iter()
            .chain(scrub::MIXED_STORES.iter());
        for (i, store) in stores.enumerate() {
            if ["api-token", "config.toml", "services.toml"].contains(store) {
                continue;
            }
            let canary = format!("canaryStore{i:02}");
            let isdir = !store.contains('.');
            let file = if isdir {
                root.join(store).join("nested/item.json")
            } else {
                root.join(store)
            };
            put(file, &format!(r#"{{"v":"{canary}"}}"#));
            seeded.push(canary);
        }
        put(
            site.join(".git/config"),
            "[remote \"origin\"]\n url = https://bob:canaryGitPw9@github.com/a/b\n",
        );
        seeded.push("canaryGitPw9".into());
        // An all-lowercase secret in a secrets-only file is still masked.
        put(root.join("secrets/smtp"), "canaryplainword");
        seeded.push("canaryplainword".into());
        put(root.join("logs/paddockd.out.log"), &seeded.join("\nsaw "));
        let mut cfg = LocalConfig::default();
        cfg.parked.push(home.clone());
        cfg.save(&paths::local_config(Some(h)).unwrap()).unwrap();
        // Everything above ends up in the daemon log, which the report quotes.
        put(
            root.join("logs/paddockd.err.log"),
            "ok line\nused canaryEnvStripe and canary-mail.internal\n\
             got canaryApiToken123 canaryTinkerToken canaryDbSecret canaryDplyToken\n\
             GET https://u:canaryUrlPw@host/x?k=canaryQuery site acmeclient\n\
             Authorization: Bearer canaryBearer\n",
        );
        let out = home.join("report.txt");
        bug_report(Some(h), Some(out.clone())).unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(text.contains("ok line"), "{text}");
        for leak in ["canary", "acmeclient", h] {
            assert!(!text.contains(leak), "{leak} leaked:\n{text}");
        }
        std::fs::remove_dir_all(home).ok();
    }
}
