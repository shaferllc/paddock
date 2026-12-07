//! `paddock audit [site]` — a security and config check of one project, in the
//! same report format as `doctor` (`--json` for the GUI).
//!
//! It looks only at files in the project: it never contacts the site or the
//! daemon, so it's safe to run on anything, anywhere. The probes cover the
//! mistakes that actually leak things from a local site once it's shared or
//! deployed: a committed `.env`, debug mode on in production, a blank app key,
//! secrets served from the web root.

use std::path::Path;

use anyhow::Result;

use crate::checks::{Checks, Report, Status};

const CAT: &str = "Security";
/// Files that must never be reachable from the web root.
const EXPOSED: [&str; 6] = [
    ".env",
    ".git",
    "phpinfo.php",
    "info.php",
    "composer.json",
    "auth.json",
];

pub fn run(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let target = paddock_core::tinker::locate(home, site.as_deref())?;
    let mut c = Checks::default();
    scan(&target.dir, &mut c);
    let title = format!("paddock audit {}", target.site.as_deref().unwrap_or("."));
    let report = Report::new(&title, Some(target.dir.display().to_string()), &[CAT], c.0);
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        report.render();
    }
    if !report.ok {
        std::process::exit(1);
    }
    Ok(())
}

/// The value of `KEY=value` in dotenv text (first match; quotes stripped).
fn env_value(text: &str, key: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .find_map(|l| {
            let v = l.strip_prefix(key)?.trim_start().strip_prefix('=')?.trim();
            let v = v.split(" #").next().unwrap_or(v).trim();
            Some(v.trim_matches(['"', '\'']).to_string())
        })
}

fn ignored(gitignore: &str, name: &str) -> bool {
    gitignore.lines().map(str::trim).any(|l| {
        let l = l.trim_start_matches('/');
        l == name || l == format!("{name}*") || l == ".env*" || l == "*.env"
    })
}

pub fn scan(dir: &Path, c: &mut Checks) {
    let env_path = dir.join(".env");
    let env = std::fs::read_to_string(&env_path).ok();

    match &env {
        None => c.add(
            "audit.env",
            CAT,
            ".env",
            Status::Info,
            "no .env file in this project",
        ),
        Some(text) => {
            // Is it kept out of git?
            let in_git = dir.join(".git").exists();
            let gi = std::fs::read_to_string(dir.join(".gitignore")).unwrap_or_default();
            if in_git && !ignored(&gi, ".env") {
                c.add(
                    "audit.env_ignored",
                    CAT,
                    ".env is git-ignored",
                    Status::Fail,
                    "`.env` is not in .gitignore, so secrets can be committed",
                );
                c.fix("Ignore it", "echo .env >> .gitignore");
            } else {
                c.add(
                    "audit.env_ignored",
                    CAT,
                    ".env is git-ignored",
                    Status::Pass,
                    "kept out of version control",
                );
            }

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&env_path)
                    .map(|m| m.permissions().mode())
                    .unwrap_or(0);
                if mode & 0o004 != 0 {
                    c.add(
                        "audit.env_perms",
                        CAT,
                        ".env permissions",
                        Status::Warn,
                        format!(
                            "mode {:o}: readable by every user on this machine",
                            mode & 0o777
                        ),
                    );
                    c.fix("Restrict it", "chmod 600 .env");
                } else {
                    c.add(
                        "audit.env_perms",
                        CAT,
                        ".env permissions",
                        Status::Pass,
                        format!("mode {:o}", mode & 0o777),
                    );
                }
            }

            let is_laravel = dir.join("artisan").is_file();
            if is_laravel {
                if env_value(text, "APP_KEY").unwrap_or_default().is_empty() {
                    c.add(
                        "audit.app_key",
                        CAT,
                        "APP_KEY",
                        Status::Fail,
                        "APP_KEY is empty: sessions and encrypted data are not protected",
                    );
                    c.fix("Generate one", "php artisan key:generate");
                } else {
                    c.add("audit.app_key", CAT, "APP_KEY", Status::Pass, "set");
                }
            }
            let debug = matches!(
                env_value(text, "APP_DEBUG").as_deref(),
                Some("true") | Some("1")
            );
            let production = matches!(
                env_value(text, "APP_ENV").as_deref(),
                Some("production") | Some("prod")
            );
            match (debug, production) {
                (true, true) => {
                    c.add(
                        "audit.debug",
                        CAT,
                        "Debug mode",
                        Status::Fail,
                        "APP_DEBUG=true with APP_ENV=production: errors expose config and secrets",
                    );
                    c.fix(
                        "Turn it off",
                        "sed -i '' 's/^APP_DEBUG=.*/APP_DEBUG=false/' .env",
                    );
                }
                (true, false) => c.add(
                    "audit.debug",
                    CAT,
                    "Debug mode",
                    Status::Info,
                    "APP_DEBUG=true (fine locally; don't share the site or deploy this .env)",
                ),
                _ => c.add("audit.debug", CAT, "Debug mode", Status::Pass, "off"),
            }
        }
    }

    // Anything sensitive sitting in the web root.
    let public = ["public", "public_html", "web", "www"]
        .iter()
        .map(|d| dir.join(d))
        .find(|d| d.is_dir());
    if let Some(public) = public {
        let found: Vec<&str> = EXPOSED
            .iter()
            .copied()
            .filter(|f| public.join(f).exists())
            .collect();
        if found.is_empty() {
            c.add(
                "audit.public",
                CAT,
                "Web root",
                Status::Pass,
                "no secrets or debug files served from it",
            );
        } else {
            c.add(
                "audit.public",
                CAT,
                "Web root",
                Status::Fail,
                format!(
                    "served publicly from {}: {}",
                    public
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("public"),
                    found.join(", ")
                ),
            );
            c.hint("Anyone who can reach the site can download these files.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("paddock-audit-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("public")).unwrap();
        std::fs::write(d.join("artisan"), "").unwrap();
        d
    }

    fn status_of(c: &Checks, id: &str) -> Status {
        c.0.iter().find(|k| k.id == id).map(|k| k.status).unwrap()
    }

    #[test]
    fn flags_the_classic_mistakes() {
        let d = project("bad");
        std::fs::create_dir_all(d.join(".git")).unwrap();
        std::fs::write(
            d.join(".env"),
            "APP_ENV=production\nAPP_DEBUG=true\nAPP_KEY=\n",
        )
        .unwrap();
        std::fs::write(d.join("public/.env"), "x").unwrap();
        let mut c = Checks::default();
        scan(&d, &mut c);
        for id in [
            "audit.env_ignored",
            "audit.app_key",
            "audit.debug",
            "audit.public",
        ] {
            assert_eq!(status_of(&c, id), Status::Fail, "{id}");
        }
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_healthy_project_passes() {
        let d = project("good");
        std::fs::create_dir_all(d.join(".git")).unwrap();
        std::fs::write(d.join(".gitignore"), "/vendor\n.env\n").unwrap();
        std::fs::write(
            d.join(".env"),
            "APP_ENV=local\nAPP_DEBUG=false\nAPP_KEY=base64:abc\n",
        )
        .unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(
            d.join(".env"),
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();
        let mut c = Checks::default();
        scan(&d, &mut c);
        assert!(
            c.0.iter().all(|k| k.status == Status::Pass),
            "{:?}",
            c.0.iter().map(|k| (&k.id, k.status)).collect::<Vec<_>>()
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn env_values_handle_quotes_and_comments() {
        assert_eq!(env_value("A=\"x y\" # c\n", "A").as_deref(), Some("x y"));
        assert_eq!(env_value("# A=1\nB=2", "A"), None);
    }
}
