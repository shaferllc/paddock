//! `paddock ingest` — the opt-in switch for remote (staging/production) event ingest.
//!
//! This only edits `~/.paddock/state/ingest.json` (mode 0600); the daemon notices the file and
//! starts (or stops honouring) its token-gated loopback listener within a couple of seconds.
//! Nothing here exposes anything: the user runs the tunnel (see docs/environments.md).

use anyhow::Result;
use paddock_core::ingest::{self, Config, Token};
use serde_json::json;

use crate::cli::IngestCmd;

use paddock_core::ingest::port;

fn mask(t: &str) -> String {
    format!("{}…", t.chars().take(8).collect::<String>())
}

fn print_recipe(t: &Token, tunnel: Option<&str>) {
    let base = tunnel
        .map(|t| t.trim_end_matches('/').to_string())
        .unwrap_or_else(|| "https://<your-tunnel-host>".into());
    println!(
        "environment  {}{}",
        t.env,
        t.site
            .as_deref()
            .map(|s| format!("  (site label: {s})"))
            .unwrap_or_default()
    );
    println!("token        {}", t.token);
    println!();
    println!("Point the app at it (the token decides the environment, whatever the app claims):");
    println!(
        "  Sentry SDK     SENTRY_DSN={}",
        ingest::dsn(&t.token, &format!("{base}/ingest"))
    );
    println!(
        "  Paddock kits   PADDOCK_ENV={} PADDOCK_INGEST_URL={base}/ingest PADDOCK_INGEST_TOKEN={}",
        t.env, t.token
    );
    println!(
        "  OpenTelemetry  OTEL_EXPORTER_OTLP_TRACES_ENDPOINT={base}/ingest/v1/traces OTEL_EXPORTER_OTLP_HEADERS=x-paddock-token={}",
        t.token
    );
    println!();
    println!(
        "Paddock listens on 127.0.0.1:{} only. Reach it with a tunnel you run, for example:",
        port()
    );
    println!("  cloudflared tunnel --url http://127.0.0.1:{}", port());
    println!("  ssh -R 127.0.0.1:{0}:127.0.0.1:{0} you@your-server   (then proxy a TLS hostname to that port)", port());
    println!(
        "Treat the token like a password. `paddock ingest rotate --env {}` replaces it.",
        t.env
    );
}

pub fn run(home: Option<&str>, cmd: IngestCmd, json: bool) -> Result<()> {
    let path = ingest::path(home)?;
    let mut cfg = Config::load(&path);
    match cmd {
        IngestCmd::Enable { env, site, tunnel } => {
            let t = cfg.enable(&env, site)?.clone();
            cfg.save(&path)?;
            out(&t, tunnel.as_deref(), json)
        }
        IngestCmd::Rotate { env, tunnel } => {
            let t = cfg.rotate(&env)?.clone();
            cfg.save(&path)?;
            out(&t, tunnel.as_deref(), json)
        }
        IngestCmd::Disable { env, all } => {
            anyhow::ensure!(
                all || env.is_some(),
                "say which: --env production, or --all"
            );
            let n = cfg.disable(if all { None } else { env.as_deref() });
            cfg.save(&path)?;
            if json {
                println!("{}", json!({"removed": n, "enabled": cfg.enabled()}));
            } else {
                println!(
                    "removed {n} token(s); remote ingest is {}",
                    if cfg.enabled() {
                        "still on for other environments"
                    } else {
                        "off"
                    }
                );
            }
            Ok(())
        }
        IngestCmd::Status {
            show_tokens,
            tunnel,
        } => {
            if json {
                let rows: Vec<_> = cfg
                    .tokens
                    .iter()
                    .map(|t| json!({"environment": t.env, "site": t.site, "created": t.created, "token": if show_tokens { t.token.clone() } else { mask(&t.token) }}))
                    .collect();
                println!(
                    "{}",
                    json!({"enabled": cfg.enabled(), "port": port(), "tokens": rows})
                );
            } else if !cfg.enabled() {
                println!("remote ingest is off. `paddock ingest enable --env production` turns it on for one environment.");
            } else {
                println!("remote ingest is on (listening on 127.0.0.1:{} once the daemon runs; expose it only through your own tunnel)", port());
                for t in &cfg.tokens {
                    if show_tokens {
                        println!();
                        print_recipe(t, tunnel.as_deref());
                    } else {
                        println!("  {:<12} {}", t.env, mask(&t.token));
                    }
                }
            }
            Ok(())
        }
    }
}

fn out(t: &Token, tunnel: Option<&str>, json: bool) -> Result<()> {
    if json {
        let base = tunnel.unwrap_or("https://<your-tunnel-host>");
        println!(
            "{}",
            json!({"environment": t.env, "token": t.token, "port": port(), "dsn": ingest::dsn(&t.token, &format!("{}/ingest", base.trim_end_matches('/'))),
                "ingest_url": format!("{}/ingest", base.trim_end_matches('/'))})
        );
    } else {
        print_recipe(t, tunnel);
    }
    Ok(())
}
