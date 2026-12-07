//! `paddock flags` — local feature flags per site and git branch.
//!
//! The file (`~/.paddock/flags.json`) is the interface: the daemon re-reads it
//! when it changes, so no IPC is needed and the next PHP request sees the change.

use anyhow::{bail, Result};
use paddock_core::flags::{self, Flags};
use serde_json::Value;

use crate::cli::FlagsCmd;

pub fn run(home: Option<&str>, cmd: FlagsCmd, json: bool) -> Result<()> {
    let path = flags::path(home)?;
    let mut all = Flags::load(&path);
    let (site, branch, name, value) = match cmd {
        FlagsCmd::List { site, branch } => {
            // `list` with no site and outside a site shows everything.
            let site = site.or_else(|| super::reverb::resolve_site(home, None).ok());
            return list(&all, site.as_deref(), branch.as_deref(), json);
        }
        FlagsCmd::Set {
            name,
            value,
            site,
            branch,
        } => (
            site,
            branch,
            name,
            Some(flags::parse_value(&value).map_err(anyhow::Error::msg)?),
        ),
        FlagsCmd::On { name, site, branch } => (site, branch, name, Some(Value::Bool(true))),
        FlagsCmd::Off { name, site, branch } => (site, branch, name, Some(Value::Bool(false))),
        FlagsCmd::Unset { name, site, branch } => (site, branch, name, None),
    };
    let site = super::reverb::resolve_site(home, site)?;
    let name = flags::normalize_name(&name).map_err(anyhow::Error::msg)?;
    let scope = branch
        .as_deref()
        .map(|b| format!(" on branch `{b}`"))
        .unwrap_or_default();
    let shown = value.as_ref().map(flags::render);
    if all
        .apply(&site, branch.as_deref(), &name, value)
        .map_err(anyhow::Error::msg)?
    {
        all.save(&path)?;
    } else if shown.is_none() {
        bail!("{site}: no flag {name}{scope}");
    }
    match shown {
        Some(v) => println!(
            "✓ {site}{scope}: {}{name}={v} (live on the next request)",
            flags::PREFIX
        ),
        None => println!("✓ {site}{scope}: removed {name}"),
    }
    Ok(())
}

/// Flat rows: (site, branch, name, value).
fn rows(
    all: &Flags,
    site: Option<&str>,
    branch: Option<&str>,
) -> Vec<(String, String, String, Value)> {
    let site = site.map(str::to_lowercase);
    let mut out = Vec::new();
    for (s, scopes) in &all.0 {
        for (b, m) in scopes {
            if site.as_deref().is_some_and(|w| w != s) || branch.is_some_and(|w| w != b) {
                continue;
            }
            out.extend(
                m.iter()
                    .map(|(n, v)| (s.clone(), b.clone(), n.clone(), v.clone())),
            );
        }
    }
    out
}

fn list(all: &Flags, site: Option<&str>, branch: Option<&str>, json: bool) -> Result<()> {
    let r = rows(all, site, branch);
    if json {
        let v: Vec<Value> = r
            .iter()
            .map(|(s, b, n, v)| serde_json::json!({"site": s, "branch": (!b.is_empty()).then_some(b), "name": n, "env": format!("{}{n}", flags::PREFIX), "value": v}))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "flags": v }))?
        );
    } else if r.is_empty() {
        println!("No flags. Set one with `paddock flags on NAME [site] [--branch B]`.");
    } else {
        println!("{:<16} {:<20} FLAG", "SITE", "BRANCH");
        for (s, b, n, v) in r {
            println!(
                "{s:<16} {:<20} {}{n}={}",
                if b.is_empty() { "(all)" } else { &b },
                flags::PREFIX,
                flags::render(&v)
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_filter_by_site_and_branch() {
        let mut f = Flags::default();
        f.apply("a", None, "X", Some(Value::Bool(true))).unwrap();
        f.apply("a", Some("b1"), "Y", Some("v".into())).unwrap();
        f.apply("c", None, "Z", Some(Value::Bool(false))).unwrap();
        assert_eq!(rows(&f, None, None).len(), 3);
        assert_eq!(rows(&f, Some("A"), None).len(), 2);
        assert_eq!(rows(&f, Some("a"), Some("b1")).len(), 1);
        assert_eq!(rows(&f, Some("a"), Some("")).len(), 1);
    }
}
