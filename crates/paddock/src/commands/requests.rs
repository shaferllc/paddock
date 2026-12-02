//! `paddock requests` — capture, inspect and replay a site's proxied requests.

use anyhow::{bail, Result};
use paddock_core::ipc::{Request, Response};
use serde_json::Value;

use crate::cli::RequestsCmd;
use crate::daemon;

#[allow(clippy::too_many_arguments)]
fn call(
    home: Option<&str>,
    action: &str,
    site: Option<String>,
    id: Option<u64>,
    limit: Option<usize>,
    raw: bool,
    persist: bool,
) -> Result<Value> {
    match daemon::call(
        Request::Requests {
            action: action.into(),
            site,
            id,
            limit,
            raw,
            persist,
        },
        home,
    )? {
        Response::Message { text } => Ok(serde_json::from_str(&text)?),
        Response::Error { message } => bail!(message),
        _ => bail!("unexpected daemon response"),
    }
}

fn site(s: Option<String>) -> Result<Option<String>> {
    Ok(Some(match s {
        Some(s) => s.to_lowercase(),
        None => super::local::resolve_name(None)?,
    }))
}

fn pj(v: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

pub fn run(home: Option<&str>, cmd: RequestsCmd, json: bool) -> Result<()> {
    match cmd {
        RequestsCmd::Status => {
            let d = call(home, "status", None, None, None, false, false)?;
            if json {
                return pj(&d);
            }
            match d["sites"].as_array() {
                Some(s) if !s.is_empty() => {
                    for s in s {
                        println!(
                            "{:<20} {} captured{}",
                            s["site"].as_str().unwrap_or(""),
                            s["captured"],
                            if s["persist"] == true {
                                "  (persisting, redacted)"
                            } else {
                                ""
                            }
                        );
                    }
                }
                _ => println!(
                    "Capture is off for every site. `paddock requests on <site>` starts it."
                ),
            }
            Ok(())
        }
        RequestsCmd::On { site: s, persist } => {
            let d = call(home, "on", site(s)?, None, None, false, persist)?;
            if json {
                return pj(&d);
            }
            println!(
                "Capturing requests for {} (last 100, bodies up to 64 KiB, kept in memory).",
                d["site"].as_str().unwrap_or("")
            );
            println!("Secrets (Authorization, cookies, tokens, passwords) are redacted in output; use --raw to see them.");
            if persist {
                println!("Persisting redacted entries to ~/.paddock/requests/.");
            }
            Ok(())
        }
        RequestsCmd::Off { site: s } => {
            let d = call(home, "off", site(s)?, None, None, false, false)?;
            if json {
                return pj(&d);
            }
            println!(
                "Capture off for {}; buffer discarded.",
                d["site"].as_str().unwrap_or("")
            );
            Ok(())
        }
        RequestsCmd::Clear { site: s } => {
            let d = call(home, "clear", site(s)?, None, None, false, false)?;
            if json {
                return pj(&d);
            }
            println!("Cleared.");
            Ok(())
        }
        RequestsCmd::List {
            site: s,
            limit,
            raw,
        } => {
            let d = call(home, "list", site(s)?, None, Some(limit), raw, false)?;
            if json {
                return pj(&d);
            }
            let rows = d["requests"].as_array().cloned().unwrap_or_default();
            if rows.is_empty() {
                if d["capture"] == true {
                    println!("Nothing captured yet.");
                } else {
                    println!(
                        "Capture is off. `paddock requests on {}` starts it.",
                        d["site"].as_str().unwrap_or("<site>")
                    );
                }
                return Ok(());
            }
            println!(
                "{:>5}  {:<7} {:>6}  {:>7}  TARGET",
                "ID", "METHOD", "STATUS", "TIME"
            );
            for r in rows {
                println!(
                    "{:>5}  {:<7} {:>6}  {:>5}ms  {}{}",
                    r["id"],
                    r["method"].as_str().unwrap_or(""),
                    r["status"],
                    r["duration_ms"],
                    r["target"].as_str().unwrap_or(""),
                    if r["replay"] == true {
                        "  [replay]"
                    } else {
                        ""
                    }
                );
            }
            Ok(())
        }
        RequestsCmd::Show { site: s, id, raw } => {
            let d = call(home, "show", site(s)?, id, None, raw, false)?;
            if json {
                return pj(&d);
            }
            print_request(&d["request"]);
            Ok(())
        }
        RequestsCmd::Replay { site: s, id, raw } => {
            let d = call(home, "replay", site(s)?, id, None, raw, false)?;
            if json {
                return pj(&d);
            }
            let o = &d["original"];
            println!(
                "Replayed #{} {} {}",
                o["id"],
                o["method"].as_str().unwrap_or(""),
                o["target"].as_str().unwrap_or("")
            );
            let df = &d["diff"];
            println!(
                "Status: {} -> {}{}",
                df["original_status"],
                df["replay_status"],
                if df["status_changed"] == true {
                    "  (CHANGED)"
                } else {
                    ""
                }
            );
            println!(
                "Time:   {} ms -> {} ms ({:+} ms)",
                df["original_ms"],
                df["replay_ms"],
                df["delta_ms"].as_i64().unwrap_or(0)
            );
            let r = &d["replay"];
            println!("\nResponse headers:");
            for h in r["headers"].as_array().into_iter().flatten() {
                println!(
                    "  {}: {}",
                    h[0].as_str().unwrap_or(""),
                    h[1].as_str().unwrap_or("")
                );
            }
            println!(
                "\nBody ({} bytes{}):\n{}",
                r["body_bytes"],
                if r["body_truncated"] == true {
                    ", preview truncated"
                } else {
                    ""
                },
                r["body_preview"].as_str().unwrap_or("")
            );
            Ok(())
        }
    }
}

fn print_request(r: &Value) {
    println!(
        "#{}  {} {}://{}{}",
        r["id"],
        r["method"].as_str().unwrap_or(""),
        if r["https"] == true { "https" } else { "http" },
        r["host"].as_str().unwrap_or(""),
        r["target"].as_str().unwrap_or("")
    );
    println!(
        "Status {}  ({} ms){}",
        r["status"],
        r["duration_ms"],
        if r["redacted"] == true {
            "  [secrets redacted; --raw to show]"
        } else {
            ""
        }
    );
    println!("\nRequest headers:");
    for h in r["request_headers"].as_array().into_iter().flatten() {
        println!(
            "  {}: {}",
            h[0].as_str().unwrap_or(""),
            h[1].as_str().unwrap_or("")
        );
    }
    if r["body_bytes"].as_u64().unwrap_or(0) > 0 {
        println!(
            "\nBody ({} bytes):\n{}",
            r["body_bytes"],
            r["request_body"].as_str().unwrap_or("")
        );
    } else if r["body_complete"] == false {
        println!("\n(body not captured: too large or streamed)");
    }
    println!("\nResponse headers:");
    for h in r["response_headers"].as_array().into_iter().flatten() {
        println!(
            "  {}: {}",
            h[0].as_str().unwrap_or(""),
            h[1].as_str().unwrap_or("")
        );
    }
}
