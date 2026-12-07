//! `paddock debug on|off|status|open` — the CLI side of the browser step debugger
//! (`paddockd/src/debugger.rs`, page `/debugger`). PHP only.
//!
//! The daemon opens and closes its Xdebug listener on request; this just asks, over the viewer
//! port with the access token from the user's 0600 runtime file.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::cli::DebugCmd;

fn dumps_port() -> u16 {
    paddock_core::env::var("PADDOCK_DUMPS_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(9912)
}

fn token(home: Option<&str>) -> Result<String> {
    let file = paddock_core::paths::runtime_dir(home)?.join("tinker-token");
    let t = std::fs::read_to_string(&file).with_context(|| {
        format!(
            "no access token at {} — is the daemon running?",
            file.display()
        )
    })?;
    Ok(t.trim().to_string())
}

/// One loopback HTTP/1.0 exchange; the body must be JSON.
fn call(method: &str, path: &str, token: Option<&str>, body: Option<&Value>) -> Result<Value> {
    let port = dumps_port();
    let mut s = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(2),
    )
    .context("can't reach the daemon's viewer port — is paddockd running?")?;
    s.set_read_timeout(Some(Duration::from_secs(15)))?;
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let auth = token
        .map(|t| format!("x-paddock-tinker: {t}\r\n"))
        .unwrap_or_default();
    write!(s, "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n{auth}content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}", body.len())?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let (head, rest) = text.split_once("\r\n\r\n").context("malformed response")?;
    if !head.starts_with("HTTP/1.0 200") && !head.starts_with("HTTP/1.1 200") {
        bail!(
            "the daemon refused the request ({}). Is it recent enough to have the debugger?",
            head.lines().next().unwrap_or("")
        )
    }
    Ok(serde_json::from_str(rest)?)
}

pub fn run(home: Option<&str>, cmd: DebugCmd, json_out: bool) -> Result<()> {
    match cmd {
        DebugCmd::On { port } => {
            let port = match port {
                Some(p) => p,
                None => super::xdebug::load_settings(home)
                    .map(|s| s.client_port)
                    .unwrap_or(9003),
            };
            let v = call(
                "POST",
                "/debugger/listen",
                Some(&token(home)?),
                Some(&json!({"on": true, "port": port})),
            )?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
            }
            if v["ok"] != true {
                let mut msg = v["error"]
                    .as_str()
                    .unwrap_or("the daemon could not listen")
                    .to_string();
                if let Some(p) = v["suggested"].as_u64() {
                    msg.push_str(&format!(
                        ".\nTry: paddock debug on --port {p}   (then: paddock xdebug port {p})"
                    ));
                }
                bail!("{msg}");
            }
            if !json_out {
                println!("Listening for Xdebug on 127.0.0.1:{port}. Open the page with `paddock debug open`.");
                println!("A site needs step debugging on: `paddock xdebug on <site>`. `paddock debug off` gives the port back to your IDE.");
            }
        }
        DebugCmd::Off => {
            let v = call(
                "POST",
                "/debugger/listen",
                Some(&token(home)?),
                Some(&json!({"on": false})),
            )?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                println!("Stopped listening; the Xdebug port is free.");
            }
        }
        DebugCmd::Status => {
            let v = call("GET", "/debugger.json", None, None)?;
            if json_out {
                let s = &v["session"];
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"listening": v["listening"], "port": v["port"], "queued": v["queue"],
                    "state": s["state"], "file": s["file"], "line": s["line"], "breakpoints": v["breakpoints"].as_array().map_or(0, |a| a.len())})
                    )?
                );
            } else if v["listening"] == true {
                let s = &v["session"];
                println!("Listening on 127.0.0.1:{}", v["port"]);
                match s["state"].as_str() {
                    Some(st) => println!(
                        "Session: {st} at {}:{}  ({} queued)",
                        s["file"].as_str().unwrap_or("?"),
                        s["line"],
                        v["queue"]
                    ),
                    None => {
                        println!("No session yet; run a request on a site with step debugging on.")
                    }
                }
            } else {
                println!("Off. `paddock debug on` starts listening for Xdebug.");
            }
        }
        DebugCmd::Open => {
            let url = format!(
                "http://127.0.0.1:{}/debugger#{}",
                dumps_port(),
                token(home)?
            );
            std::process::Command::new("open")
                .arg(&url)
                .status()
                .context("opening the browser")?;
            println!("Opened the debugger page.");
        }
    }
    Ok(())
}
