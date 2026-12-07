//! `paddock mock` — manage the mock servers the daemon runs. Definitions are
//! plain files in `~/.paddock/mocks`; after a change the daemon is told to
//! re-read them (`Request::ReloadMocks`), which starts, updates or stops servers.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;

use anyhow::{bail, Context, Result};
use paddock_core::ipc::{Request, Response};
use paddock_core::mock::{self, Body, Mock, Route};

use crate::cli::MockCmd;
use crate::daemon;

pub fn run(home: Option<&str>, cmd: MockCmd, json: bool) -> Result<()> {
    let dir = mock::mocks_dir(home)?;
    match cmd {
        MockCmd::List => list(home, &dir, json),
        MockCmd::Add {
            name,
            method,
            path,
            status,
            body,
            headers,
            delay_ms,
            delay_max_ms,
            fail_pct,
            fail_mode,
            fail_status,
            template,
        } => {
            if !mock::valid_name(&name) {
                bail!("`{name}` is not a valid mock name (a-z, 0-9, `-`)");
            }
            let file = dir.join(format!("{name}.toml"));
            let mut m = match std::fs::read_to_string(&file) {
                Ok(t) => Mock::parse(&name, &t).map_err(anyhow::Error::msg)?,
                Err(_) => Mock {
                    name: name.clone(),
                    ..Default::default()
                },
            };
            let mut route = Route {
                method: method.to_uppercase(),
                path,
                status,
                body: body.map(Body::Text),
                template,
                ..Default::default()
            };
            for h in headers {
                let (k, v) = h.split_once(':').context("--header wants `Name: value`")?;
                route
                    .headers
                    .insert(k.trim().to_string(), v.trim().to_string());
            }
            // Same method+path replaces the old route rather than shadowing it.
            m.routes.retain(|r| {
                !(r.method == route.method && r.path == route.path && r.when == route.when)
            });
            m.routes.push(route);
            // Mock-wide settings change only when given.
            if delay_ms.is_some() {
                m.delay_ms = delay_ms;
            }
            if delay_max_ms.is_some() {
                m.delay_max_ms = delay_max_ms;
            }
            if fail_pct.is_some() {
                m.fail_pct = fail_pct;
            }
            if fail_mode.is_some() {
                m.fail_mode = fail_mode;
            }
            if fail_status.is_some() {
                m.fail_status = fail_status;
            }
            save(home, &dir, &m)
        }
        MockCmd::Import { file, name } => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            let name = name.unwrap_or_else(|| {
                slug(file.file_stem().and_then(|s| s.to_str()).unwrap_or("mock"))
            });
            let m = mock::import_openapi(&name, &text).map_err(anyhow::Error::msg)?;
            save(home, &dir, &m)
        }
        MockCmd::Rm { name } => {
            if !mock::valid_name(&name) {
                bail!("`{name}` is not a valid mock name");
            }
            let file = dir.join(format!("{name}.toml"));
            std::fs::remove_file(&file).with_context(|| format!("no mock named `{name}`"))?;
            println!("Removed mock `{name}`.");
            reload(home);
            Ok(())
        }
        MockCmd::Log { name } => log(&name, json),
        MockCmd::Open => {
            // The token rides in the URL fragment, which the browser never sends anywhere.
            let file = paddock_core::paths::runtime_dir(home)?.join("tinker-token");
            let token = std::fs::read_to_string(&file).with_context(|| {
                format!(
                    "no access token at {} — is the daemon running?",
                    file.display()
                )
            })?;
            let port: u16 = paddock_core::env::var("PADDOCK_DUMPS_PORT")
                .and_then(|s| s.parse().ok())
                .unwrap_or(9912);
            let url = format!("http://127.0.0.1:{port}/mocks#{}", token.trim());
            std::process::Command::new("open")
                .arg(&url)
                .status()
                .context("opening the browser")?;
            println!("Opened the mocks page.");
            Ok(())
        }
    }
}

/// `Pet Store API.json` -> `pet-store-api`
fn slug(s: &str) -> String {
    let s: String = s
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    s.trim_matches('-').to_string()
}

fn save(home: Option<&str>, dir: &Path, m: &Mock) -> Result<()> {
    m.validate().map_err(anyhow::Error::msg)?;
    std::fs::create_dir_all(dir)?;
    std::fs::write(
        dir.join(format!("{}.toml", m.name)),
        m.to_toml().map_err(anyhow::Error::msg)?,
    )?;
    println!("Saved mock `{}` ({} route(s)).", m.name, m.routes.len());
    reload(home);
    Ok(())
}

/// Ask the daemon to pick the files up. Not running is fine: it reads them on start.
fn reload(home: Option<&str>) {
    match daemon::call(Request::ReloadMocks, home) {
        Ok(Response::Message { text }) => println!("{text}"),
        Ok(_) => {}
        Err(_) => println!("(daemon not running — the mock will be served when it starts)"),
    }
}

fn list(home: Option<&str>, dir: &Path, json: bool) -> Result<()> {
    let found = mock::load_dir(dir);
    if json {
        let rows: Vec<_> = found
            .iter()
            .map(|r| match r {
                Ok(m) => serde_json::json!({ "name": m.name, "routes": m.routes }),
                Err(e) => serde_json::json!({ "error": e }),
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    if found.is_empty() {
        println!("No mocks. Add one: `paddock mock add stripe GET /v1/charges --body '{{}}'`.");
    }
    let tld = paddock_core::paths::local_config(home)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        .map(|c| c.primary_tld())
        .unwrap_or_else(|| "test".into());
    for r in found {
        match r {
            Ok(m) => {
                println!("{}.mock.{tld}  ({} route(s))", m.name, m.routes.len());
                for r in &m.routes {
                    println!("  {:<7} {}  -> {}", r.method, r.path, r.status);
                }
            }
            Err(e) => println!("! {e}"),
        }
    }
    Ok(())
}

/// Read `/mocks.json` from the daemon's viewer (loopback, plain HTTP).
fn log(name: &str, json: bool) -> Result<()> {
    let port: u16 = paddock_core::env::var("PADDOCK_DUMPS_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(9912);
    let mut s = TcpStream::connect(("127.0.0.1", port))
        .context("the daemon's viewer isn't reachable — is paddockd running?")?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    write!(
        s,
        "GET /mocks.json HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    let mut raw = String::new();
    s.read_to_string(&mut raw)?;
    let body = raw.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("");
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(body).context("unexpected reply from the daemon")?;
    let Some(row) = rows.iter().find(|r| r["name"] == name) else {
        bail!("`{name}` isn't running. See `paddock mock list`.");
    };
    // The daemon sends newest first; print oldest first like a log.
    let entries: Vec<&serde_json::Value> = row["log"]
        .as_array()
        .map(|a| a.iter().rev().collect())
        .unwrap_or_default();
    if json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
        return Ok(());
    }
    if entries.is_empty() {
        println!("No requests yet. Point your app at http://{name}.mock.test");
    }
    for e in entries {
        let miss = if e["matched"].is_null() {
            "  (no route matched)"
        } else {
            ""
        };
        println!(
            "{:<7} {}  {}  {} ms{miss}",
            e["method"].as_str().unwrap_or("?"),
            e["path"].as_str().unwrap_or("?"),
            e["status"],
            e["ms"]
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::slug;

    #[test]
    fn slugs_become_valid_names() {
        assert_eq!(slug("Pet Store API"), "pet-store-api");
        assert!(paddock_core::mock::valid_name(&slug("Stripe_v2.json")));
    }
}
