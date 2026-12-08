//! `paddock share` — give a site a public URL through a tunnel.
//!
//! Sharing is per-site and opt-in. A tunnel is a long-lived agent holding a
//! connection to an edge, so turning it on for a whole fleet would mean a fleet
//! of connections; you name the sites that need one.
//!
//! Two providers share one set of verbs:
//!
//! * **Jetty** — the label is a subdomain your team has reserved
//!   (`jetty domains` lists them). Reusing it across restarts is what keeps
//!   `https://<label>.tunnels.usejetty.online` pointing at the same site.
//! * **Cloudflare** — a quick tunnel (random URL, changes on restart) or a named
//!   tunnel (a hostname you mapped in Cloudflare, plus a connector token).
//!
//! Secrets (the Cloudflare token, a basic-auth password) are only ever read
//! from stdin and never appear in an argument, so they stay out of shell
//! history and `ps`.

use std::io::{IsTerminal, Read};

use anyhow::{Context, Result};
use paddock_core::ipc::{
    Request, Response, Secret, ShareAuthRequest, ShareProviderInfo, ShareStatusInfo,
};

use crate::cli::ShareTokenCmd;
use crate::daemon;

/// `paddock share` / `paddock share status` — one row per shared site.
pub fn status(home: Option<&str>, json: bool) -> Result<()> {
    let shares = list(home)?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "shares": shares }))?
        );
        return Ok(());
    }

    if shares.is_empty() {
        println!("No sites are shared.");
        println!("Share one with:  paddock share on <site> <label>            (Jetty)");
        println!("                 paddock share on <site> --provider cloudflare");
        println!("Your Jetty labels:  jetty domains      Providers:  paddock share providers");
        return Ok(());
    }

    println!(
        "{:<20} {:<11} {:<13} {:<13} URL",
        "SITE", "PROVIDER", "MODE", "STATE"
    );
    for s in &shares {
        let url = s.url.clone().unwrap_or_else(|| "—".to_string());
        println!(
            "{:<20} {:<11} {:<13} {:<13} {}",
            s.site, s.provider, s.mode, s.state, url
        );
        let pad = " ".repeat(20 + 11 + 13 + 13 + 4);
        if s.url_changes {
            println!("{pad}(quick tunnel: this URL changes whenever it restarts)");
        }
        if s.auth {
            println!(
                "{pad}password required (user {})",
                s.auth_user.as_deref().unwrap_or("?")
            );
        }
        if let Some(at) = s.expires_at {
            println!("{pad}stops sharing {}", human_until(at));
        }
        if let Some(d) = &s.detail {
            println!("{pad}{d}");
        }
    }
    Ok(())
}

fn human_until(at: i64) -> String {
    let left = at - chrono::Utc::now().timestamp();
    if left <= 0 {
        return "now".into();
    }
    match left {
        s if s < 90 => format!("in {s}s"),
        s if s < 5400 => format!("in {} min", (s + 30) / 60),
        s => format!("in {:.1} h", s as f64 / 3600.0),
    }
}

/// Every supervised tunnel.
pub fn list(home: Option<&str>) -> Result<Vec<ShareStatusInfo>> {
    match daemon::call(Request::ShareStatus, home)? {
        Response::Shares { shares } => Ok(shares),
        Response::Error { message, .. } => anyhow::bail!(message),
        _ => anyhow::bail!("unexpected response from the daemon"),
    }
}

/// The arguments of `paddock share on`.
pub struct OnArgs {
    pub site: String,
    pub provider: Option<String>,
    pub label: Option<String>,
    pub hostname: Option<String>,
    pub token_stdin: bool,
    pub auth: Option<String>,
    pub password_stdin: bool,
    pub expires: Option<String>,
}

/// Read one secret from stdin. On a terminal, prompt on stderr and switch echo
/// off so it doesn't land in scrollback.
fn read_secret(what: &str) -> Result<String> {
    let stdin = std::io::stdin();
    let tty = stdin.is_terminal();
    if tty {
        eprint!("{what}: ");
        let _ = std::process::Command::new("stty").arg("-echo").status();
    }
    let mut buf = String::new();
    let res = stdin.lock().read_to_string(&mut buf);
    if tty {
        let _ = std::process::Command::new("stty").arg("echo").status();
        eprintln!();
    }
    res.context("reading stdin")?;
    let v = buf.lines().next().unwrap_or("").trim().to_string();
    if v.is_empty() {
        anyhow::bail!("nothing on stdin — pipe the {what} in, e.g. `pbpaste | paddock share …`")
    }
    Ok(v)
}

/// `paddock share on <site> …` — start sharing.
pub fn on(home: Option<&str>, json: bool, a: OnArgs) -> Result<()> {
    if a.token_stdin && a.password_stdin {
        anyhow::bail!("only one of --token-stdin and --password-stdin can read stdin")
    }
    // A hostname or a token only mean something to Cloudflare, so naming one
    // chooses it; an explicit contradictory provider is an error.
    // ngrok also takes --hostname; the daemon checks what each one accepts.
    let wants_cf =
        a.token_stdin || a.hostname.is_some() && !matches!(a.provider.as_deref(), Some("ngrok"));
    let provider = match (a.provider.as_deref(), wants_cf) {
        (Some(p), true) if p != "cloudflare" => {
            anyhow::bail!("--hostname and --token-stdin are Cloudflare options, not {p} ones")
        }
        (Some(p), _) => p.to_string(),
        (None, true) => "cloudflare".to_string(),
        (None, false) => "jetty".to_string(),
    };
    if provider == "cloudflare" && a.label.is_some() {
        anyhow::bail!(
            "--label is a Jetty option; Cloudflare uses --hostname (or none, for a quick tunnel)"
        )
    }
    let expires_secs = a
        .expires
        .as_deref()
        .map(paddock_core::share::parse_duration)
        .transpose()
        .map_err(anyhow::Error::msg)?;

    if a.token_stdin {
        let token = read_secret("Cloudflare tunnel token")?;
        paddock_core::share::set_token(&token).map_err(anyhow::Error::msg)?;
    }
    let auth = match &a.auth {
        Some(user) => Some(ShareAuthRequest {
            user: user.clone(),
            password: if a.password_stdin {
                Some(Secret(read_secret("basic-auth password")?))
            } else {
                None
            },
        }),
        None if a.password_stdin => anyhow::bail!("--password-stdin needs --auth <user>"),
        None => None,
    };

    show_result(
        daemon::call(
            Request::ShareOn {
                site: a.site,
                provider,
                label: a.label,
                hostname: a.hostname,
                auth,
                expires_secs,
            },
            home,
        )?,
        json,
    )
}

fn show_result(resp: Response, json: bool) -> Result<()> {
    match resp {
        Response::ShareResult {
            message,
            password,
            url,
        } => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "message": message,
                        "url": url,
                        "password": password.as_ref().map(|p| &p.0),
                    }))?
                );
            } else {
                println!("{message}");
                if let Some(p) = password {
                    println!("Password (shown once, not stored): {}", p.0);
                }
            }
            Ok(())
        }
        Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        Response::Error { message, .. } => anyhow::bail!(message),
        _ => anyhow::bail!("unexpected response from the daemon"),
    }
}

/// `paddock share off <site>` — stop sharing. A Jetty label stays reserved, so
/// turning it back on later gets the same URL.
pub fn off(home: Option<&str>, site: &str) -> Result<()> {
    say(daemon::call(
        Request::SetShare {
            site: site.to_string(),
            label: None,
        },
        home,
    )?)
}

/// `paddock share restart <site>` — reconnect, clearing any give-up state.
pub fn restart(home: Option<&str>, site: &str) -> Result<()> {
    say(daemon::call(
        Request::RestartShare {
            site: site.to_string(),
        },
        home,
    )?)
}

/// `paddock share providers` — what is installed and ready.
pub fn providers(home: Option<&str>, json: bool) -> Result<()> {
    let providers: Vec<ShareProviderInfo> = match daemon::call(Request::ShareProviders, home)? {
        Response::ShareProviders { providers } => providers,
        Response::Error { message, .. } => anyhow::bail!(message),
        _ => anyhow::bail!("unexpected response from the daemon"),
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "providers": providers }))?
        );
        return Ok(());
    }
    for p in &providers {
        let state = match (p.installed, p.configured) {
            (false, _) => "not installed",
            (true, true) => "ready",
            (true, false) => "needs setup",
        };
        let version = p.version.as_deref().unwrap_or("");
        println!("{:<11} {:<14} {}", p.name, state, version);
        if p.id == "cloudflare" {
            println!(
                "{:<11} named-tunnel token: {}",
                "",
                if p.token { "stored" } else { "not set" }
            );
        }
        if let Some(h) = &p.hint {
            println!("{:<11} {h}", "");
        }
    }
    Ok(())
}

/// `paddock share token set|clear cloudflare`.
pub fn token(cmd: ShareTokenCmd) -> Result<()> {
    match cmd {
        ShareTokenCmd::Set { .. } => {
            let t = read_secret("Cloudflare tunnel token")?;
            paddock_core::share::set_token(&t).map_err(anyhow::Error::msg)?;
            println!("Cloudflare tunnel token stored.");
        }
        ShareTokenCmd::Clear { .. } => {
            paddock_core::share::clear_token().map_err(anyhow::Error::msg)?;
            println!("Cloudflare tunnel token removed.");
        }
    }
    Ok(())
}

/// `paddock share auth <site> [--user U] [--password-stdin] | --off`.
pub fn auth(
    home: Option<&str>,
    json: bool,
    site: &str,
    user: Option<String>,
    password_stdin: bool,
    off: bool,
) -> Result<()> {
    let auth = if off {
        None
    } else {
        Some(ShareAuthRequest {
            user: user.unwrap_or_else(|| "paddock".to_string()),
            password: if password_stdin {
                Some(Secret(read_secret("basic-auth password")?))
            } else {
                None
            },
        })
    };
    show_result(
        daemon::call(
            Request::ShareAuth {
                site: site.to_string(),
                auth,
            },
            home,
        )?,
        json,
    )
}

/// `paddock share expires <site> 2h|off`.
pub fn expires(home: Option<&str>, site: &str, duration: &str) -> Result<()> {
    let secs = if matches!(duration, "off" | "none" | "never") {
        None
    } else {
        Some(paddock_core::share::parse_duration(duration).map_err(anyhow::Error::msg)?)
    };
    say(daemon::call(
        Request::ShareExpiry {
            site: site.to_string(),
            secs,
        },
        home,
    )?)
}

/// `paddock share qr <site>` — the public URL as a terminal QR code.
pub fn qr(home: Option<&str>, site: &str) -> Result<()> {
    let shares = list(home)?;
    let Some(s) = shares.iter().find(|s| s.site == site) else {
        anyhow::bail!("`{site}` isn't shared — `paddock share on {site}` first")
    };
    let Some(url) = &s.url else {
        anyhow::bail!("`{site}` has no public URL yet — see `paddock share`")
    };
    let code = paddock_core::device::qr_text(url).context("couldn't render a QR code")?;
    println!("{code}\n{url}");
    Ok(())
}

/// `paddock share logs <site>` — the tunnel agent's own output.
pub fn logs(home: Option<&str>, site: &str, lines: usize, follow: bool) -> Result<()> {
    let shares = list(home)?;
    let Some(s) = shares.iter().find(|s| s.site == site) else {
        anyhow::bail!("`{site}` isn't shared — `paddock share on {site}` first")
    };
    let path = std::path::Path::new(&s.log);
    if !path.exists() {
        println!("No log yet for `{site}` — the tunnel hasn't started.");
        return Ok(());
    }
    crate::commands::tail_log(path, lines, follow, &format!("{site} tunnel"))
}

fn say(resp: Response) -> Result<()> {
    match resp {
        Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        Response::Error { message, .. } => anyhow::bail!(message),
        _ => anyhow::bail!("unexpected response from the daemon"),
    }
}
