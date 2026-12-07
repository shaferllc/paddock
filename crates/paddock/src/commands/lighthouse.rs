//! `paddock lighthouse` — a page-speed audit through the daemon (see `paddockd/src/lighthouse.rs`;
//! the page is `http://127.0.0.1:9912/lighthouse`). A real staging or production site is refused by
//! the daemon unless `--i-own-this` is given, whatever this command does.

use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use serde_json::json;

use super::webhooks::{get_json, post_json};

#[allow(clippy::too_many_arguments)]
pub fn run(
    home: Option<&str>,
    site: Option<String>,
    path: String,
    env: Option<String>,
    url: Option<String>,
    i_own_this: bool,
    full: bool,
    json: bool,
) -> Result<()> {
    let env = env.map(|e| e.to_lowercase());
    if url.is_some() && env.is_none() {
        bail!("--url needs --env to say which environment it is (staging, production, ...)");
    }
    let remote = url.is_some()
        || env
            .as_deref()
            .is_some_and(|e| !e.is_empty() && e != "local");
    if site.is_none() {
        bail!("give a site (see `paddock sites`); results are filed under it, with --env for a real site");
    }
    let site = site.map(|s| s.to_lowercase()).unwrap_or_default();
    if remote && !json {
        eprintln!(
            "Auditing a REAL {} site: about 40 requests to that server, public addresses only, no cookies or credentials. Only audit sites you own or may test.",
            env.as_deref().unwrap_or("")
        );
    }
    let body = json!({"site": site, "path": path, "env": env, "url": url, "confirm": i_own_this});
    let v = post_json(
        home,
        if full {
            "/lighthouse/full"
        } else {
            "/lighthouse/run"
        },
        &body,
    )?;
    if v["ok"] != true {
        bail!("{}", v["error"].as_str().unwrap_or("the audit failed"));
    }
    if full {
        return follow_full(&site, env.as_deref(), json);
    }
    let run = &v["run"];
    if json {
        println!("{}", serde_json::to_string_pretty(run)?);
        return Ok(());
    }
    let env_tag = run["environment"]
        .as_str()
        .filter(|e| *e != "local")
        .map(|e| format!(" [{e}]"))
        .unwrap_or_default();
    println!(
        "{}{}{}  score {} / 100  HTTP {}  TTFB {:.0} ms  {} requests",
        run["target"]
            .as_str()
            .unwrap_or(run["site"].as_str().unwrap_or("")),
        run["path"].as_str().unwrap_or(""),
        env_tag,
        run["score"],
        run["status"],
        run["ttfb_ms"].as_f64().unwrap_or(0.0),
        run["requests"]
    );
    for f in run["findings"].as_array().into_iter().flatten() {
        println!(
            "  -{:<3} {}  ({})",
            f["points"],
            f["title"].as_str().unwrap_or(""),
            f["detail"].as_str().unwrap_or("")
        );
    }
    Ok(())
}

/// The full Lighthouse run is asynchronous in the daemon: wait for its record (up to ~100 s).
fn follow_full(site: &str, env: Option<&str>, json: bool) -> Result<()> {
    let key = match env.filter(|e| !e.is_empty() && *e != "local") {
        Some(e) => format!("{site}@{e}"),
        None => site.to_string(),
    };
    let t0 = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let v = get_json("/lighthouse.json")?;
        if v["full_running"].as_str() == Some(key.as_str())
            && t0.elapsed() < Duration::from_secs(100)
        {
            continue;
        }
        let rec = &v["full"][&key];
        if json {
            println!("{}", serde_json::to_string_pretty(rec)?);
            return Ok(());
        }
        if rec["ok"] != true {
            bail!("{}", rec["error"].as_str().unwrap_or("no result"));
        }
        println!("{}", rec["url"].as_str().unwrap_or(""));
        for (k, s) in rec["scores"].as_object().into_iter().flatten() {
            println!("  {:<16} {}", s["title"].as_str().unwrap_or(k), s["score"]);
        }
        return Ok(());
    }
}
