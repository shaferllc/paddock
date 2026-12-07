//! `paddock outbound` — what your local apps send to third parties (see
//! `paddockd/src/outbound.rs`; the page is `http://127.0.0.1:9912/outbound`).

use anyhow::{bail, Context, Result};
use paddock_core::ipc::{Request, Response};
use serde_json::Value;

use crate::cli::OutboundCmd;
use crate::daemon;

fn call(home: Option<&str>, action: &str, site: Option<String>) -> Result<Value> {
    match daemon::call(
        Request::Outbound {
            action: action.into(),
            site,
        },
        home,
    )? {
        Response::Message { text } => Ok(serde_json::from_str(&text)?),
        Response::Error { message } => bail!(message),
        _ => bail!("unexpected daemon response"),
    }
}

fn pj(d: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(d)?);
    Ok(())
}

pub fn run(home: Option<&str>, cmd: OutboundCmd, json: bool) -> Result<()> {
    match cmd {
        OutboundCmd::Url => {
            let d = call(home, "status", None)?;
            if json {
                return pj(&d);
            }
            println!("{}", d["url"].as_str().unwrap_or(""));
        }
        OutboundCmd::On { site } => {
            let d = call(home, "on", Some(site.to_lowercase()))?;
            if json {
                return pj(&d);
            }
            println!(
                "{site}: its outbound calls now go through {}",
                d["url"].as_str().unwrap_or("")
            );
            println!(
                "  PHP sites get PADDOCK_OUTBOUND_PROXY / HTTP(S)_PROXY on their next request."
            );
            println!("  Plain http is recorded; https shows host, bytes and timing (inspect a host on the page to see inside it).");
        }
        OutboundCmd::Off { site } => {
            let d = call(home, "off", Some(site.to_lowercase()))?;
            if json {
                return pj(&d);
            }
            println!("{site}: no longer routed through the proxy.");
        }
        OutboundCmd::Status => {
            let d = call(home, "status", None)?;
            if json {
                return pj(&d);
            }
            println!("proxy   {}", d["url"].as_str().unwrap_or(""));
            let list = |k: &str| {
                d[k].as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default()
            };
            let (sites, inspect) = (list("sites"), list("inspect"));
            println!(
                "sites   {}",
                if sites.is_empty() {
                    "(none: `paddock outbound on <site>`)"
                } else {
                    &sites
                }
            );
            println!(
                "inspect {}",
                if inspect.is_empty() {
                    "(no hosts)"
                } else {
                    &inspect
                }
            );
            println!("calls   {} captured", d["captured"]);
        }
        OutboundCmd::Open => {
            let file = paddock_core::paths::runtime_dir(home)?.join("tinker-token");
            let token = std::fs::read_to_string(&file).with_context(|| {
                format!(
                    "no access token at {} — is the daemon running?",
                    file.display()
                )
            })?;
            let port = paddock_core::env::var("PADDOCK_DUMPS_PORT")
                .and_then(|s| s.parse().ok())
                .unwrap_or(9912u16);
            std::process::Command::new("open")
                .arg(format!("http://127.0.0.1:{port}/outbound#{}", token.trim()))
                .status()
                .context("opening the browser")?;
            println!("Opened the Outbound page.");
        }
    }
    Ok(())
}
