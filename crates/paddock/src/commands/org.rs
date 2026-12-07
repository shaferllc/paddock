//! `paddock project` / `paddock group` — organise sites into client/product
//! projects and folders. See `paddock_core::organize` for the model.

use anyhow::Result;
use paddock_core::ipc::{Request, SiteInfo};

use super::tags::{find, send, taggable_sites};
use crate::cli::OrgCmd;

fn of<'a>(kind: &str, s: &'a SiteInfo) -> Option<&'a str> {
    if kind == "project" {
        s.project.as_deref()
    } else {
        s.group.as_deref()
    }
}

pub fn run(home: Option<&str>, kind: &'static str, cmd: Option<OrgCmd>, json: bool) -> Result<()> {
    match cmd.unwrap_or(OrgCmd::List) {
        OrgCmd::List => list(home, kind, json, None),
        OrgCmd::Show { name } => list(home, kind, json, Some(name)),
        OrgCmd::Add { name, sites } => {
            for site in sites {
                let site = find(home, &site)?.name;
                send(
                    home,
                    Request::SetOrg {
                        kind: kind.into(),
                        site,
                        name: Some(name.clone()),
                    },
                )?;
            }
            Ok(())
        }
        OrgCmd::Remove { sites } => {
            for site in sites {
                let site = find(home, &site)?.name;
                send(
                    home,
                    Request::SetOrg {
                        kind: kind.into(),
                        site,
                        name: None,
                    },
                )?;
            }
            Ok(())
        }
        OrgCmd::Rename { from, to } => send(
            home,
            Request::RenameOrg {
                kind: kind.into(),
                from,
                to,
            },
        ),
        OrgCmd::Delete { name } => send(
            home,
            Request::DeleteOrg {
                kind: kind.into(),
                name,
            },
        ),
    }
}

fn list(home: Option<&str>, kind: &str, json: bool, only: Option<String>) -> Result<()> {
    let sites = taggable_sites(home)?;
    let only = only.map(|n| paddock_core::organize::normalize_name(&n).unwrap_or(n));
    let mut by: std::collections::BTreeMap<String, Vec<&SiteInfo>> = Default::default();
    for s in &sites {
        if let Some(n) = of(kind, s) {
            by.entry(n.to_string()).or_default().push(s);
        }
    }
    if let Some(n) = &only {
        if !by.contains_key(n) {
            anyhow::bail!("no site is in {kind} `{n}`. See `paddock {kind}`.");
        }
        by.retain(|k, _| k == n);
    }
    let other = if kind == "project" {
        "group"
    } else {
        "project"
    };
    let unassigned: Vec<&str> = sites
        .iter()
        .filter(|s| of(kind, s).is_none())
        .map(|s| s.name.as_str())
        .collect();

    if json {
        let rows: Vec<serde_json::Value> = by
            .iter()
            .map(|(name, ss)| {
                let mut sub: Vec<&str> = ss.iter().filter_map(|s| of(other, s)).collect();
                sub.sort();
                sub.dedup();
                serde_json::json!({
                    "name": name, "count": ss.len(),
                    "sites": ss.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
                    other: sub,
                    "production": ss.iter().filter(|s| s.links.production.is_some()).count(),
                })
            })
            .collect();
        let key = format!("{kind}s");
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({ key: rows, "unassigned": unassigned })
            )?
        );
        return Ok(());
    }
    if by.is_empty() {
        println!("No {kind}s yet. Create one with `paddock {kind} add <name> <site>…`.");
        return Ok(());
    }
    for (name, ss) in &by {
        println!("{name}  ({})", ss.len());
        for s in ss {
            let extra = of(other, s)
                .map(|o| format!("  [{other}: {o}]"))
                .unwrap_or_default();
            let prod = s
                .links
                .production
                .as_deref()
                .map(|u| format!("  {u}"))
                .unwrap_or_default();
            println!("  {}{extra}{prod}", s.name);
        }
    }
    if only.is_none() && !unassigned.is_empty() {
        println!(
            "\n{} site(s) in no {kind}: {}",
            unassigned.len(),
            unassigned.join(", ")
        );
    }
    Ok(())
}
