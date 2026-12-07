//! `paddock loadtest` — starts a capped run in the daemon and follows it (see
//! `paddockd/src/loadtest.rs`; the page is `http://127.0.0.1:9912/loadtest`).

use std::io::Write;
use std::time::Duration;

use anyhow::{bail, Result};
use paddock_core::ipc::{Request, Response};
use serde_json::Value;

use crate::daemon;

#[derive(Default)]
struct Remote {
    url: Option<String>,
    confirm: bool,
    rps: Option<u64>,
}

fn call(
    home: Option<&str>,
    action: &str,
    site: Option<String>,
    path: Option<String>,
    secs: Option<u64>,
    conc: Option<u64>,
    r: &Remote,
) -> Result<Value> {
    let req = Request::Loadtest {
        action: action.into(),
        site,
        path,
        secs,
        conc,
        url: r.url.clone(),
        confirm: r.confirm,
        rps: r.rps,
    };
    match daemon::call(req, home)? {
        Response::Message { text } => Ok(serde_json::from_str(&text)?),
        Response::Error { message } => bail!(message),
        _ => bail!("unexpected daemon response"),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    home: Option<&str>,
    site: Option<String>,
    path: String,
    url: Option<String>,
    i_own_this: bool,
    rps: Option<u64>,
    duration: u64,
    concurrency: u64,
    json: bool,
) -> Result<()> {
    if site.is_none() && url.is_none() {
        bail!("give a site (see `paddock sites`) or --url https://...");
    }
    let remote = Remote {
        url,
        confirm: i_own_this,
        rps,
    };
    let started = call(
        home,
        "start",
        site.map(|s| s.to_lowercase()),
        Some(path),
        Some(duration),
        Some(concurrency),
        &remote,
    )?;
    if let Some(w) = started["warning"].as_str() {
        eprintln!("{w}");
    }
    let id = started["id"].as_u64().unwrap_or(0);
    let result = loop {
        std::thread::sleep(Duration::from_millis(500));
        let s = call(home, "status", None, None, None, None, &Remote::default())?;
        if let Some(r) = s["runs"]
            .as_array()
            .and_then(|r| r.iter().find(|r| r["id"].as_u64() == Some(id)))
        {
            break r.clone();
        }
        match s["running"]
            .as_object()
            .filter(|r| r["id"].as_u64() == Some(id))
        {
            Some(r) if !json => {
                eprint!(
                    "\r{:>5.1}s  {} requests  {:.0} rps  p95 {:.1} ms   ",
                    r["elapsed_ms"].as_f64().unwrap_or(0.0) / 1000.0,
                    r["requests"],
                    r["rps"].as_f64().unwrap_or(0.0),
                    r["p95"].as_f64().unwrap_or(0.0)
                );
                let _ = std::io::stderr().flush();
            }
            Some(_) => {}
            None => bail!("the run vanished (daemon restarted?)"),
        }
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    eprintln!();
    let f = |k: &str| result[k].as_f64().unwrap_or(0.0);
    println!(
        "{}{}{}  {}s x {} connections",
        result["host"].as_str().unwrap_or(""),
        result["path"].as_str().unwrap_or(""),
        if result["tls"].as_bool() == Some(true) {
            " (https)"
        } else {
            ""
        },
        result["duration"],
        result["concurrency"]
    );
    println!("requests  {}  ({:.1} rps)", result["requests"], f("rps"));
    println!(
        "latency   p50 {:.1} ms   p95 {:.1} ms   p99 {:.1} ms   max {:.1} ms",
        f("p50"),
        f("p95"),
        f("p99"),
        f("max")
    );
    println!(
        "errors    {} ({} transport)",
        result["errors"], result["transport_errors"]
    );
    if let Some(m) = result["status"].as_object() {
        let hist: Vec<String> = m.iter().map(|(k, v)| format!("{k}: {v}")).collect();
        println!("status    {}", hist.join("  "));
    }
    Ok(())
}
