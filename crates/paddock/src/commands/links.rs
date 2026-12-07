//! `paddock links` — production, staging, repo, CI… per site.
//!
//! The daemon validates and stores; this command only edits one field at a time
//! (read-modify-write over `SetLinks`) and opens or pings what is stored.

use anyhow::Result;
use paddock_core::ipc::Request;
use paddock_core::organize::{canonical_key, validate_url, SiteLinks};

use super::tags::{find, send, taggable_sites};
use crate::cli::LinksCmd;

pub fn run(home: Option<&str>, cmd: Option<LinksCmd>, json: bool) -> Result<()> {
    match cmd.unwrap_or(LinksCmd::List { site: None }) {
        LinksCmd::List { site } => list(home, site, json),
        LinksCmd::Set { site, key, value } => edit(home, site, |l| l.set(&key, &value)),
        LinksCmd::Add { site, label, url } => edit(home, site, |l| l.add_custom(&label, &url)),
        LinksCmd::Unset { site, key } => {
            let info = find(home, &site)?;
            let mut links = info.links.clone();
            if !links.unset(&key) {
                anyhow::bail!(
                    "`{}` has no link `{key}`. See `paddock links {}`.",
                    info.name,
                    info.name
                );
            }
            send(
                home,
                Request::SetLinks {
                    site: info.name,
                    links,
                },
            )
        }
        LinksCmd::Open { site, key } => open(home, site, key),
        LinksCmd::Check { site } => check(home, site, json),
    }
}

fn edit(
    home: Option<&str>,
    site: String,
    f: impl FnOnce(&mut SiteLinks) -> Result<(), String>,
) -> Result<()> {
    let info = find(home, &site)?;
    let mut links = info.links.clone();
    f(&mut links).map_err(anyhow::Error::msg)?;
    send(
        home,
        Request::SetLinks {
            site: info.name,
            links,
        },
    )
}

fn list(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let sites = match &site {
        Some(s) => vec![find(home, s)?],
        None => taggable_sites(home)?
            .into_iter()
            .filter(|s| !s.links.is_empty())
            .collect(),
    };
    if json {
        let rows: Vec<_> = sites
            .iter()
            .map(|s| serde_json::json!({ "site": s.name, "project": s.project, "group": s.group, "links": s.links }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "sites": rows }))?
        );
        return Ok(());
    }
    if sites.is_empty() {
        println!("No links yet. Add one with `paddock links set <site> production https://…`.");
        return Ok(());
    }
    for s in &sites {
        println!("{}", s.name);
        if s.links.is_empty() {
            println!(
                "  (no links — `paddock links set {} production https://…`)",
                s.name
            );
        }
        for (k, u) in s.links.urls() {
            println!("  {k:<12} {u}");
        }
        for (k, v) in [("owner", &s.links.owner), ("notes", &s.links.notes)] {
            if let Some(v) = v {
                println!("  {k:<12} {}", v.replace('\n', " / "));
            }
        }
    }
    Ok(())
}

fn open(home: Option<&str>, site: String, key: Option<String>) -> Result<()> {
    let info = find(home, &site)?;
    let key = key.unwrap_or_else(|| "production".into());
    let canon = canonical_key(&key);
    let url = info
        .links
        .url(&canon)
        .map(str::to_string)
        .or_else(|| {
            info.links
                .custom
                .iter()
                .find(|c| c.label.eq_ignore_ascii_case(key.trim()))
                .map(|c| c.url.clone())
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "`{}` has no `{key}` link. See `paddock links {}`.",
                info.name,
                info.name
            )
        })?;
    // Re-checked even though the daemon already vetted it: this is what reaches `open`.
    let url = validate_url(&url).map_err(anyhow::Error::msg)?;
    println!("Opening {url}");
    super::local::open_in_browser(&url)
}

fn check(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let sites = match &site {
        Some(s) => vec![find(home, s)?],
        None => taggable_sites(home)?,
    };
    // No redirects followed (a 3xx counts as "answering"), no proxy, short timeout.
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .user_agent("paddock-links-check")
        .build()?;
    let mut rows = Vec::new();
    for s in &sites {
        let Some(url) = s.links.health.as_deref().or(s.links.production.as_deref()) else {
            continue;
        };
        let t = std::time::Instant::now();
        let res = client.get(url).send();
        let ms = t.elapsed().as_millis();
        let (status, ok) = match &res {
            Ok(r) => (
                r.status().as_u16().to_string(),
                !r.status().is_server_error() && r.status().as_u16() != 404,
            ),
            Err(e) => (
                if e.is_timeout() {
                    "timeout".into()
                } else {
                    "unreachable".into()
                },
                false,
            ),
        };
        rows.push((s.name.clone(), url.to_string(), status, ms, ok));
    }
    if json {
        let v: Vec<_> = rows
            .iter()
            .map(|(n, u, st, ms, ok)| serde_json::json!({ "site": n, "url": u, "status": st, "ms": ms, "ok": ok }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "checks": v }))?
        );
    } else if rows.is_empty() {
        println!("No health or production URLs to check. Set one with `paddock links set <site> health https://…`.");
    } else {
        for (n, u, st, ms, ok) in &rows {
            println!(
                "{} {n:<16} {st:<12} {ms:>5} ms  {u}",
                if *ok { "✓" } else { "✗" }
            );
        }
    }
    if rows.iter().any(|r| !r.4) {
        std::process::exit(1);
    }
    Ok(())
}
