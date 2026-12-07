//! `paddock webhooks` — the CLI side of the webhook inbox (see
//! `paddockd/src/webhooks.rs`).
//!
//! `share` runs a tunnel agent in the foreground against the capture port and
//! nothing else. It deliberately takes no port argument: the target is always
//! the capture listener, and it refuses to run if that were ever configured to
//! be the dumps/viewer port.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::cli::WebhooksCmd;

const DEFAULT_HOOKS: u16 = 9913;
const DEFAULT_DUMPS: u16 = 9912;
const DEFAULT_NAME: &str = "inbox";

fn port_of(var: &str, default: u16) -> u16 {
    paddock_core::env::var(var)
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

fn hooks_port() -> u16 {
    port_of("PADDOCK_HOOKS_PORT", DEFAULT_HOOKS)
}

/// Same rule as the daemon: 1..=64 of `[A-Za-z0-9_-]`.
fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn name_or_default(name: Option<String>) -> Result<String> {
    let n = name.unwrap_or_else(|| DEFAULT_NAME.to_string());
    if !valid_name(&n) {
        anyhow::bail!("hook names are 1-64 characters of letters, digits, `_` and `-`")
    }
    Ok(n)
}

pub fn run(home: Option<&str>, cmd: Option<WebhooksCmd>, json: bool) -> Result<()> {
    match cmd {
        None | Some(WebhooksCmd::List) => list(json),
        Some(WebhooksCmd::Url { name }) => {
            let n = name_or_default(name)?;
            println!("http://127.0.0.1:{}/h/{n}", hooks_port());
            Ok(())
        }
        Some(WebhooksCmd::Open) => open(home),
        Some(WebhooksCmd::Trigger {
            site,
            provider,
            event,
            secret,
            path,
        }) => trigger(
            home,
            &site,
            &provider,
            &event,
            secret.as_deref().unwrap_or(""),
            &path,
            json,
        ),
        Some(WebhooksCmd::Replay {
            id,
            site,
            env,
            url,
            path,
            confirm_host,
            keep_signatures,
            preview,
        }) => replay(
            home,
            id,
            site,
            env,
            url,
            path,
            confirm_host,
            keep_signatures,
            preview,
            json,
        ),
        Some(WebhooksCmd::Share { name, label }) => share(name, label),
    }
}

/// GET from the daemon's viewer listener with a throwaway HTTP/1.0 request.
pub(crate) fn get_json(path: &str) -> Result<serde_json::Value> {
    let port = port_of("PADDOCK_DUMPS_PORT", DEFAULT_DUMPS);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .context("can't reach the daemon's viewer port — is paddockd running?")?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(s, "GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n")?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").context("malformed response")?;
    if !head.starts_with("HTTP/1.0 200") && !head.starts_with("HTTP/1.1 200") {
        anyhow::bail!(
            "the daemon refused the request ({})",
            head.lines().next().unwrap_or("")
        )
    }
    Ok(serde_json::from_str(body)?)
}

/// POST a JSON body to the viewer listener with the access token.
pub(crate) fn post_json(
    home: Option<&str>,
    path: &str,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let file = paddock_core::paths::runtime_dir(home)?.join("tinker-token");
    let token = std::fs::read_to_string(&file).with_context(|| {
        format!(
            "no access token at {} — is the daemon running?",
            file.display()
        )
    })?;
    let port = port_of("PADDOCK_DUMPS_PORT", DEFAULT_DUMPS);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .context("can't reach the daemon's viewer port — is paddockd running?")?;
    s.set_read_timeout(Some(Duration::from_secs(90)))?;
    let body = body.to_string();
    write!(
        s,
        "POST {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nx-paddock-tinker: {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        token.trim(),
        body.len()
    )?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let (head, rest) = text.split_once("\r\n\r\n").context("malformed response")?;
    if !head.starts_with("HTTP/1.0 200") && !head.starts_with("HTTP/1.1 200") {
        anyhow::bail!(
            "the daemon refused the request ({}) — is it recent enough?",
            head.lines().next().unwrap_or("")
        )
    }
    Ok(serde_json::from_str(rest)?)
}

fn trigger(
    home: Option<&str>,
    site: &str,
    provider: &str,
    event: &str,
    secret: &str,
    path: &str,
    json: bool,
) -> Result<()> {
    let v = post_json(
        home,
        "/webhooks/trigger",
        &serde_json::json!({"site": site, "provider": provider, "event": event, "secret": secret, "path": path}),
    )?;
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else if v["ok"] == true {
        println!(
            "Sent {provider} {event} ({}) to {} -> HTTP {}",
            if v["signed"] == true {
                "signed"
            } else {
                "unsigned: pass --secret to sign it"
            },
            v["to"].as_str().unwrap_or(""),
            v["status"]
        );
        let body = v["body"].as_str().unwrap_or("").trim();
        if !body.is_empty() {
            println!("{}", body.chars().take(500).collect::<String>());
        }
    } else {
        anyhow::bail!("{}", v["error"].as_str().unwrap_or("the trigger failed"))
    }
    Ok(())
}

/// `paddock webhooks replay`: local by default; `--env`/`--url` aim it at a real site, which the
/// daemon only sends after the typed host matches (`--confirm-host`).
#[allow(clippy::too_many_arguments)]
fn replay(
    home: Option<&str>,
    id: u64,
    site: Option<String>,
    env: Option<String>,
    url: Option<String>,
    path: Option<String>,
    confirm_host: Option<String>,
    keep_signatures: bool,
    preview: bool,
    json: bool,
) -> Result<()> {
    let real = url.is_some()
        || env
            .as_deref()
            .is_some_and(|e| !e.is_empty() && e != "local");
    if url.is_some() && env.is_none() {
        anyhow::bail!(
            "--url needs --env to say which environment it is (staging, production, ...)"
        );
    }
    if !real && (confirm_host.is_some() || keep_signatures || preview) {
        anyhow::bail!("--confirm-host, --keep-signatures and --preview are for a real site: add --env staging|production (or --url)");
    }
    let body = serde_json::json!({
        "id": id, "site": site.unwrap_or_default().to_lowercase(), "path": path, "env": env, "url": url,
        "confirm_host": confirm_host, "keep_signatures": keep_signatures, "preview": preview,
    });
    let v = post_json(home, "/webhooks/replay", &body)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
        return if v["ok"] == true {
            Ok(())
        } else {
            anyhow::bail!("{}", v["error"].as_str().unwrap_or("the replay failed"))
        };
    }
    if v["ok"] != true {
        anyhow::bail!("{}", v["error"].as_str().unwrap_or("the replay failed"));
    }
    if let Some(p) = v.get("preview") {
        println!(
            "{} {}   [{}]",
            p["method"].as_str().unwrap_or(""),
            p["url"].as_str().unwrap_or(""),
            p["env"].as_str().unwrap_or("")
        );
        for h in p["headers"].as_array().into_iter().flatten() {
            println!(
                "{}: {}",
                h[0].as_str().unwrap_or(""),
                h[1].as_str().unwrap_or("")
            );
        }
        let dropped: Vec<&str> = p["dropped"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        println!(
            "\n{}",
            if p["binary"] == true {
                format!("[binary body, {} bytes]", p["body_len"])
            } else {
                p["body"].as_str().unwrap_or("").to_string()
            }
        );
        println!(
            "\nDropped headers: {}",
            if dropped.is_empty() {
                "none".to_string()
            } else {
                dropped.join(", ")
            }
        );
        println!(
            "Nothing was sent. To send it for real, add --confirm-host {}",
            p["host"].as_str().unwrap_or("")
        );
        return Ok(());
    }
    println!(
        "HTTP {} from {}{}",
        v["status"],
        v["to"].as_str().unwrap_or(""),
        if v["resigned"].is_string() {
            " (re-signed)"
        } else {
            ""
        }
    );
    let body = v["body"].as_str().unwrap_or("").trim();
    if !body.is_empty() {
        println!("{}", body.chars().take(500).collect::<String>());
    }
    Ok(())
}

fn list(json: bool) -> Result<()> {
    let v = get_json("/webhooks.json")?;
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    let rows = v.as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        println!("No webhooks captured yet. Send one to: paddock webhooks url");
        return Ok(());
    }
    println!(
        "{:<6} {:<7} {:<16} {:>8}  PATH",
        "ID", "METHOD", "HOOK", "BYTES"
    );
    for r in rows.iter().take(50) {
        println!(
            "{:<6} {:<7} {:<16} {:>8}  {}{}{}",
            r["id"],
            r["method"].as_str().unwrap_or(""),
            r["hook"].as_str().unwrap_or(""),
            r["body_len"],
            r["path"].as_str().unwrap_or(""),
            if r["query"].as_str().is_some_and(|q| !q.is_empty()) {
                "?"
            } else {
                ""
            },
            r["query"].as_str().unwrap_or(""),
        );
    }
    if rows.len() > 50 {
        println!(
            "... {} more (newest first); `paddock webhooks open` shows them all",
            rows.len() - 50
        );
    }
    Ok(())
}

fn open(home: Option<&str>) -> Result<()> {
    let file = paddock_core::paths::runtime_dir(home)?.join("tinker-token");
    let token = std::fs::read_to_string(&file).with_context(|| {
        format!(
            "no access token at {} — is the daemon running?",
            file.display()
        )
    })?;
    let port = port_of("PADDOCK_DUMPS_PORT", DEFAULT_DUMPS);
    let url = format!("http://127.0.0.1:{port}/webhooks#{}", token.trim());
    std::process::Command::new("open")
        .arg(&url)
        .status()
        .context("opening the browser")?;
    println!("Opened the webhook inbox.");
    Ok(())
}

// ---- share ------------------------------------------------------------------------

/// The tunnel command line for `port`. The only caller passes the capture
/// port; the test below pins that nothing else can be produced.
fn tunnel_args(port: u16, label: Option<&str>) -> Vec<String> {
    match label {
        Some(l) => vec![
            "share".into(),
            port.to_string(),
            format!("--subdomain={l}"),
            "--delete-on-exit".into(),
            "--no-health-check".into(),
        ],
        None => vec![
            "tunnel".into(),
            "--no-autoupdate".into(),
            "--url".into(),
            format!("http://127.0.0.1:{port}"),
        ],
    }
}

fn first_file(c: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    c.into_iter().find(|p| p.is_file())
}

fn share(name: Option<String>, label: Option<String>) -> Result<()> {
    let n = name_or_default(name)?;
    let port = hooks_port();
    if port == port_of("PADDOCK_DUMPS_PORT", DEFAULT_DUMPS) {
        anyhow::bail!("refusing to tunnel port {port}: it is the dumps/viewer port, not the webhook capture port")
    }
    TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(1),
    )
    .with_context(|| {
        format!(
            "nothing is listening on 127.0.0.1:{port} — is the daemon running (and recent enough)?"
        )
    })?;

    let home = paddock_core::paths::home(None).ok();
    let under = |rel: &str| home.as_ref().map(|h| h.join(rel));
    let (bin, mut args) = match &label {
        Some(l) => {
            if !l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') || l.is_empty() {
                anyhow::bail!("a Jetty label is letters, digits and `-`")
            }
            let direct = std::env::var_os("JETTY_BIN")
                .map(PathBuf::from)
                .into_iter()
                .chain(under(".local/bin/jetty"))
                .chain(paddock_core::tools::which("jetty"))
                .chain(under(".composer/vendor/bin/jetty"))
                .chain(under(".config/composer/vendor/bin/jetty"));
            match first_file(direct) {
                Some(b) => (b, vec![]),
                None => {
                    let cpx = first_file(
                        paddock_core::tools::which("cpx")
                            .into_iter()
                            .chain(under(".composer/vendor/bin/cpx"))
                            .chain(under(".config/composer/vendor/bin/cpx")),
                    )
                    .context("neither `jetty` nor `cpx` is installed (`composer global require cpx/cpx`)")?;
                    (cpx, vec!["jetty/client".to_string(), "-n".to_string()])
                }
            }
        }
        None => {
            let cands = std::env::var_os("CLOUDFLARED_BIN")
                .map(PathBuf::from)
                .into_iter()
                .chain(paddock_core::tools::which("cloudflared"))
                .chain([
                    PathBuf::from("/opt/homebrew/bin/cloudflared"),
                    PathBuf::from("/usr/local/bin/cloudflared"),
                ]);
            let b = first_file(cands)
                .context("cloudflared isn't installed (`brew install cloudflared`); or pass --label to use Jetty")?;
            (b, vec![])
        }
    };
    args.extend(tunnel_args(port, label.as_deref()));

    println!("Exposing ONLY the webhook capture port ({port}) — nothing else on this machine.");
    println!("Anyone who learns the URL can post to it, so keep the hook name hard to guess.");
    println!("Your public capture URL is the tunnel URL printed below plus /h/{n}");
    println!("Running in the foreground; Ctrl-C stops sharing.\n");
    let status = std::process::Command::new(&bin)
        .args(&args)
        .status()
        .with_context(|| format!("running {}", bin.display()))?;
    if !status.success() {
        anyhow::bail!("the tunnel agent exited with {status}")
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_daemon_rule() {
        assert!(valid_name("stripe-live_1"));
        assert!(!valid_name(""));
        assert!(!valid_name("a/b"));
        assert!(!valid_name(&"a".repeat(65)));
        assert_eq!(name_or_default(None).unwrap(), "inbox");
    }

    #[test]
    fn tunnel_args_only_ever_name_the_given_port() {
        for label in [None, Some("my-hooks")] {
            let a = tunnel_args(9913, label).join(" ");
            assert!(a.contains("9913") && !a.contains("9912"), "{a}");
        }
        assert!(tunnel_args(9913, None).contains(&"http://127.0.0.1:9913".to_string()));
    }
}
