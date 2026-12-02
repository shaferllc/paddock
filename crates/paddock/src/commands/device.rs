//! `paddock device` — front for the daemon's opt-in LAN helper (phone testing).

use anyhow::{bail, Result};
use paddock_core::device::qr_text;
use paddock_core::ipc::{Request, Response};
use serde_json::Value;

use crate::daemon;

/// Send a device op and return the daemon's JSON document.
pub(crate) fn call(
    home: Option<&str>,
    action: &str,
    site: Option<String>,
    allow_insecure: bool,
) -> Result<Value> {
    match daemon::call(
        Request::Device {
            action: action.into(),
            site,
            allow_insecure,
        },
        home,
    )? {
        Response::Message { text } => Ok(serde_json::from_str(&text)?),
        Response::Error { message } => bail!(message),
        _ => bail!("unexpected daemon response"),
    }
}

fn site_arg(site: Option<String>) -> Option<String> {
    site.map(|s| s.to_lowercase())
}

pub fn status(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let doc = call(home, "status", site_arg(site), false)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }
    print_status(&doc);
    Ok(())
}

pub fn on(
    home: Option<&str>,
    site: Option<String>,
    allow_insecure: bool,
    json: bool,
) -> Result<()> {
    let doc = call(home, "on", site_arg(site), allow_insecure)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }
    print_status(&doc);
    Ok(())
}

pub fn off(home: Option<&str>, json: bool) -> Result<()> {
    let doc = call(home, "off", None, false)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&doc)?);
    } else {
        println!("Device helper is off.");
    }
    Ok(())
}

pub fn url(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let site = match site {
        Some(s) => s.to_lowercase(),
        None => super::local::resolve_name(None)?,
    };
    let doc = call(home, "url", Some(site), false)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&doc)?);
    } else if let Some(u) = doc["url"].as_str() {
        println!("{u}");
    }
    Ok(())
}

fn print_status(doc: &Value) {
    let ip = doc["lan_ip"].as_str().unwrap_or("(none found)");
    if doc["enabled"].as_bool() != Some(true) {
        println!("Device helper: OFF (default)");
        println!("LAN address:   {ip}");
        if let Some(h) = doc["hint"].as_str() {
            println!("\n{h}");
        }
        println!("\nWARNING: {}", doc["warning"].as_str().unwrap_or(""));
        return;
    }
    let url = doc["url"].as_str().unwrap_or("");
    println!(
        "Device helper: ON  ({} s until auto-off)",
        doc["expires_in_secs"]
    );
    println!("LAN address:   {ip}");
    println!("Open on phone: {url}\n");
    if let Some(qr) = qr_text(url) {
        println!("{qr}");
    }
    println!("WARNING: {}\n", doc["warning"].as_str().unwrap_or(""));
    println!("On the phone: scan the QR code, then follow the page to install the CA");
    println!("(iOS profile / Android ca.crt). *.test does not resolve on phones; use a");
    println!("per-site LAN URL instead:");
    match doc["sites"].as_array() {
        Some(s) if !s.is_empty() => {
            for s in s {
                println!(
                    "  {:<16} {}",
                    s["site"].as_str().unwrap_or(""),
                    s["url"].as_str().unwrap_or("")
                );
            }
        }
        _ => {
            println!("  (none yet: `paddock device on <site>` exposes one site, whole, to the LAN)")
        }
    }
    if let Some(a) = doc["recent_access"].as_array() {
        if !a.is_empty() {
            println!("\nRecent access:");
            for l in a.iter().rev().take(5).rev() {
                println!("  {}", l.as_str().unwrap_or(""));
            }
        }
    }
    println!("\nStop now: `paddock device off`.");
}
