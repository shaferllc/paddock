//! `paddock domains` — extra host names for a site (aliases, wildcards).
//!
//! The validation and routing rules live in `paddock_core::domains`; the daemon
//! applies the change and reconciles, so this only builds the request.

use anyhow::Result;
use paddock_core::ipc::{Request, Response};

use crate::cli::{DomainsCmd, OnOff};
use crate::daemon;

/// The IPC request a subcommand maps to (`None` list = every site).
pub fn request(cmd: Option<DomainsCmd>) -> Request {
    let (action, site, name) = match cmd {
        None => ("list", None, None),
        Some(DomainsCmd::List { site }) => ("list", site, None),
        Some(DomainsCmd::Add { site, name }) => ("add", Some(site), Some(name)),
        Some(DomainsCmd::Rm { site, name }) => ("remove", Some(site), Some(name)),
        Some(DomainsCmd::Wildcard { site, state }) => {
            let v = if state == OnOff::On { "on" } else { "off" };
            ("wildcard", Some(site), Some(v.to_string()))
        }
    };
    Request::Domains {
        action: action.into(),
        site,
        name,
    }
}

/// Render `site<TAB>host host…` lines as an aligned table.
pub fn render(lines: &[String]) -> String {
    if lines.is_empty() {
        return "No extra domains. Add one with `paddock domains add <site> <name>`.".into();
    }
    let rows: Vec<(&str, &str)> = lines
        .iter()
        .map(|l| l.split_once('\t').unwrap_or((l, "")))
        .collect();
    let w = rows.iter().map(|r| r.0.len()).max().unwrap_or(4).max(4);
    let mut out = format!("{:<w$}  DOMAINS", "SITE");
    for (site, hosts) in rows {
        out.push_str(&format!("\n{site:<w$}  {hosts}"));
    }
    out
}

pub fn run(home: Option<&str>, cmd: Option<DomainsCmd>, json: bool) -> Result<()> {
    match daemon::call(request(cmd), home)? {
        Response::Lines { lines } if json => {
            let rows: Vec<serde_json::Value> = lines
                .iter()
                .map(|l| {
                    let (site, hosts) = l.split_once('\t').unwrap_or((l, ""));
                    let hosts: Vec<&str> = hosts.split_whitespace().collect();
                    serde_json::json!({ "site": site, "hosts": hosts })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({ "domains": rows }))?
            );
        }
        Response::Lines { lines } => println!("{}", render(&lines)),
        Response::Message { text } => println!("✓ {text}"),
        Response::Ok => println!("✓ Done."),
        Response::Error { message } => anyhow::bail!("{message}"),
        other => return crate::commands::unexpected(other),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use clap::Parser;

    fn parse(args: &[&str]) -> Request {
        let cli = Cli::try_parse_from(std::iter::once("paddock").chain(args.iter().copied()))
            .expect("parses");
        match cli.command {
            crate::cli::Command::Domains { command } => request(command),
            _ => panic!("not a domains command"),
        }
    }

    #[test]
    fn parses_each_subcommand() {
        let want = |a: &str, s: Option<&str>, n: Option<&str>| Request::Domains {
            action: a.into(),
            site: s.map(Into::into),
            name: n.map(Into::into),
        };
        assert_eq!(
            format!("{:?}", parse(&["domains"])),
            format!("{:?}", want("list", None, None))
        );
        assert_eq!(
            format!("{:?}", parse(&["domains", "list", "blog"])),
            format!("{:?}", want("list", Some("blog"), None))
        );
        assert_eq!(
            format!("{:?}", parse(&["domains", "add", "blog", "*.shop"])),
            format!("{:?}", want("add", Some("blog"), Some("*.shop")))
        );
        assert_eq!(
            format!("{:?}", parse(&["domains", "rm", "blog", "shop"])),
            format!("{:?}", want("remove", Some("blog"), Some("shop")))
        );
        assert_eq!(
            format!("{:?}", parse(&["domains", "wildcard", "blog", "off"])),
            format!("{:?}", want("wildcard", Some("blog"), Some("off")))
        );
    }

    #[test]
    fn rejects_bad_usage() {
        for bad in [
            &["domains", "add", "blog"][..],
            &["domains", "wildcard", "blog", "maybe"],
            &["domains", "rm"],
        ] {
            assert!(
                Cli::try_parse_from(std::iter::once("paddock").chain(bad.iter().copied())).is_err()
            );
        }
    }

    #[test]
    fn renders_a_table_or_a_hint() {
        assert!(render(&[]).starts_with("No extra domains"));
        let t = render(&["blog\tshop.test *.blog.test".into(), "a\tx.test".into()]);
        assert!(t.contains("SITE  DOMAINS"));
        assert!(t.contains("blog  shop.test *.blog.test"));
        assert!(t.contains("a     x.test"));
    }
}
