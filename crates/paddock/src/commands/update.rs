//! `paddock changelog` and `paddock update`.
//!
//! Nothing here downloads or runs an update: `check` reads the GitHub Releases
//! API, compares versions and prints how to upgrade. Offline, rate-limited or
//! disabled (`PADDOCK_NO_UPDATE_CHECK=1`) is a message, never an error.

use anyhow::{anyhow, Result};
use paddock_core::changelog;
use paddock_core::update::{self, Channel, ReleaseInfo};

/// The changelog, embedded at build time so it works offline.
const CHANGELOG: &str = include_str!("../../../../CHANGELOG.md");

pub fn changelog(since: Option<&str>, json: bool) -> Result<()> {
    let mut entries = changelog::parse(CHANGELOG);
    if let Some(v) = since {
        entries = changelog::since(entries, v).map_err(|e| anyhow!(e))?;
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
    } else if entries.is_empty() {
        println!("Nothing newer than {}.", since.unwrap_or(""));
    } else {
        print!("{}", changelog::render(&entries));
    }
    Ok(())
}

// ---------------------------------------------------------------- channel

pub fn channel_show(home: Option<&str>, json: bool) -> Result<()> {
    let path = paddock_core::paths::local_config(home)?;
    let cfg = paddock_core::config::LocalConfig::load(&path)?;
    let ch = Channel::from_config(cfg.update.channel.as_deref());
    if json {
        println!("{}", serde_json::json!({ "channel": ch.as_str() }));
    } else {
        println!("update channel: {}", ch.as_str());
    }
    Ok(())
}

pub fn channel_set(home: Option<&str>, value: &str, json: bool) -> Result<()> {
    let ch = Channel::parse(value)
        .ok_or_else(|| anyhow!("unknown channel `{value}` (use `stable` or `beta`)"))?;
    let path = paddock_core::paths::local_config(home)?;
    // Edit in place so comments and layout in config.toml survive.
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = raw
        .parse()
        .map_err(|e| anyhow!("{} is not valid TOML: {e}", path.display()))?;
    if !doc.contains_key("update") {
        doc["update"] = toml_edit::table();
    }
    doc["update"]["channel"] = toml_edit::value(ch.as_str());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    paddock_core::config::atomic_write(&path, doc.to_string().as_bytes())?;
    if json {
        println!("{}", serde_json::json!({ "channel": ch.as_str() }));
    } else {
        println!("update channel set to {}", ch.as_str());
    }
    Ok(())
}

// ------------------------------------------------------------------ check

/// The outcome of a check, independent of how the releases were fetched.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Disabled,
    Unavailable(String),
    NoReleases,
    UpToDate {
        current: String,
        latest: String,
    },
    Available {
        current: String,
        release: ReleaseInfo,
    },
}

/// Decide the outcome from the fetch result (`Err` = offline/HTTP failure).
pub fn evaluate(current: &str, channel: Channel, fetched: Result<String, String>) -> Outcome {
    let body = match fetched {
        Ok(b) => b,
        Err(e) => return Outcome::Unavailable(e),
    };
    let releases = match update::parse_releases(&body) {
        Ok(r) => r,
        Err(e) => return Outcome::Unavailable(e),
    };
    match update::latest(&releases, channel) {
        None => Outcome::NoReleases,
        Some(r) if update::is_newer(current, &r.tag_name) => Outcome::Available {
            current: current.to_string(),
            release: r.clone(),
        },
        Some(r) => Outcome::UpToDate {
            current: current.to_string(),
            latest: r.tag_name.clone(),
        },
    }
}

#[cfg(feature = "update-check")]
fn fetch(url: &str) -> Result<String, String> {
    use std::time::Duration;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent("paddock-update-check")
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .map_err(|e| format!("could not reach GitHub ({e})"))?;
    let status = resp.status();
    let body = resp.text().map_err(|e| e.to_string())?;
    if status.is_success() {
        Ok(body)
    } else {
        // GitHub error bodies carry a `message`; parse_releases surfaces it.
        update::parse_releases(&body)
            .err()
            .map(|m| Err(format!("GitHub answered {status}: {m}")))
            .unwrap_or_else(|| Err(format!("GitHub answered {status}")))
    }
}

#[cfg(not(feature = "update-check"))]
fn fetch(_url: &str) -> Result<String, String> {
    Err("this build has no update checker (built without the `update-check` feature)".into())
}

pub fn check(home: Option<&str>, json: bool) -> Result<()> {
    let path = paddock_core::paths::local_config(home)?;
    let cfg = paddock_core::config::LocalConfig::load(&path).unwrap_or_default();
    let channel = Channel::from_config(cfg.update.channel.as_deref());
    let current = env!("CARGO_PKG_VERSION");

    let outcome = if update::check_disabled() {
        Outcome::Disabled
    } else {
        evaluate(current, channel, fetch(&update::releases_api_url()))
    };
    print_outcome(&outcome, current, channel, json)
}

fn print_outcome(o: &Outcome, current: &str, channel: Channel, json: bool) -> Result<()> {
    let os = std::env::consts::OS;
    if json {
        let v = match o {
            Outcome::Disabled => {
                serde_json::json!({"status":"disabled","current":current,"channel":channel.as_str()})
            }
            Outcome::Unavailable(e) => {
                serde_json::json!({"status":"unavailable","error":e,"current":current,"channel":channel.as_str()})
            }
            Outcome::NoReleases => {
                serde_json::json!({"status":"no_releases","current":current,"channel":channel.as_str()})
            }
            Outcome::UpToDate { latest, .. } => {
                serde_json::json!({"status":"up_to_date","current":current,"latest":latest,"channel":channel.as_str()})
            }
            Outcome::Available { release, .. } => serde_json::json!({
                "status":"update_available","current":current,"channel":channel.as_str(),
                "latest": release.tag_name, "url": release.html_url,
                "published_at": release.published_at, "notes": release.body,
                "install": update::install_hints(os, &release.tag_name).iter().map(|h| serde_json::json!({"platform":h.platform,"command":h.command,"planned":h.planned})).collect::<Vec<_>>(),
            }),
        };
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    match o {
        Outcome::Disabled => println!(
            "Update checks are disabled (PADDOCK_NO_UPDATE_CHECK is set). Nothing was contacted."
        ),
        Outcome::Unavailable(e) => {
            println!("Could not check for updates: {e}");
            println!(
                "You are on paddock {current} ({} channel). Releases: {}",
                channel.as_str(),
                update::releases_page_url()
            );
        }
        Outcome::NoReleases => println!(
            "No {} releases published yet. You are on paddock {current}.",
            channel.as_str()
        ),
        Outcome::UpToDate { latest, .. } => println!(
            "paddock {current} is up to date ({} channel, latest {latest}).",
            channel.as_str()
        ),
        Outcome::Available { release, .. } => {
            println!(
                "paddock {} is available (you have {current}; {} channel).",
                release.tag_name,
                channel.as_str()
            );
            if let Some(body) = release
                .body
                .as_deref()
                .map(str::trim)
                .filter(|b| !b.is_empty())
            {
                println!("\nWhat's new:");
                for l in body.lines().take(25) {
                    println!("  {l}");
                }
                if body.lines().count() > 25 {
                    println!("  ... full notes: {}", release.html_url);
                }
            }
            println!("\nTo update (paddock never downloads or installs anything itself):");
            for h in update::install_hints(os, &release.tag_name) {
                let tag = if h.planned {
                    "  [planned, not published yet]"
                } else {
                    ""
                };
                println!("  {}: {}{tag}", h.platform, h.command);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"[{"tag_name":"v0.6.0","name":"0.6.0","body":"- wire","html_url":"https://github.com/x/y/releases/tag/v0.6.0","prerelease":false,"draft":false}]"#;

    #[test]
    fn newer_release_is_reported() {
        let o = evaluate("0.5.3", Channel::Stable, Ok(FIXTURE.into()));
        assert!(
            matches!(o, Outcome::Available { ref release, .. } if release.tag_name == "v0.6.0")
        );
    }

    #[test]
    fn same_or_older_is_up_to_date() {
        let o = evaluate("0.6.0", Channel::Stable, Ok(FIXTURE.into()));
        assert!(matches!(o, Outcome::UpToDate { .. }));
    }

    #[test]
    fn failures_are_graceful() {
        assert!(matches!(
            evaluate("0.5.3", Channel::Stable, Err("offline".into())),
            Outcome::Unavailable(_)
        ));
        assert!(matches!(
            evaluate("0.5.3", Channel::Stable, Ok("<html>".into())),
            Outcome::Unavailable(_)
        ));
        assert!(matches!(
            evaluate("0.5.3", Channel::Stable, Ok("[]".into())),
            Outcome::NoReleases
        ));
        let o = evaluate(
            "0.5.3",
            Channel::Stable,
            Ok(r#"{"message":"Not Found"}"#.into()),
        );
        assert_eq!(o, Outcome::Unavailable("Not Found".into()));
    }

    #[test]
    fn embedded_changelog_is_present() {
        assert!(CHANGELOG.contains("## [Unreleased]"));
    }
}
