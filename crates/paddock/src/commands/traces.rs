//! `paddock traces url|open` — where to send OTLP traces and Sentry events
//! (the receiver lives in `paddockd/src/traces.rs`; the page is `/traces`).

use anyhow::{Context, Result};

use crate::cli::TracesCmd;

fn port_of(var: &str, default: u16) -> u16 {
    paddock_core::env::var(var)
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

pub fn run(home: Option<&str>, cmd: TracesCmd, json: bool) -> Result<()> {
    let p = port_of("PADDOCK_TRACES_PORT", 4318);
    let (otlp, dsn) = (
        format!("http://127.0.0.1:{p}/v1/traces"),
        format!("http://paddock@127.0.0.1:{p}/1"),
    );
    match cmd {
        TracesCmd::Url if json => {
            println!("{}", serde_json::json!({"otlp": otlp, "sentry_dsn": dsn}))
        }
        TracesCmd::Url => {
            println!("OTLP/HTTP (JSON only): {otlp}");
            println!(
                "  OTEL_EXPORTER_OTLP_PROTOCOL=http/json OTEL_EXPORTER_OTLP_TRACES_ENDPOINT={otlp}"
            );
            println!("Sentry DSN:            {dsn}");
        }
        TracesCmd::Open => {
            let file = paddock_core::paths::runtime_dir(home)?.join("tinker-token");
            let token = std::fs::read_to_string(&file).with_context(|| {
                format!(
                    "no access token at {} — is the daemon running?",
                    file.display()
                )
            })?;
            let dumps = port_of("PADDOCK_DUMPS_PORT", 9912);
            let url = format!("http://127.0.0.1:{dumps}/traces#{}", token.trim());
            std::process::Command::new("open")
                .arg(&url)
                .status()
                .context("opening the browser")?;
            println!("Opened the traces page.");
        }
    }
    Ok(())
}
