//! `paddock redis` — inspect keys, TTLs and hit rate of the local Redis/Valkey
//! instances. The instances come from the daemon's services; only those ports
//! are ever contacted.

use anyhow::{bail, Context, Result};
use paddock_core::ipc::{Request, Response};
use paddock_core::redis::{self, Client, Instance, KeyView, Stats};
use serde_json::json;

use crate::cli::RedisCmd;
use crate::daemon;

fn known(home: Option<&str>) -> Result<Vec<Instance>> {
    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    match daemon::call(req, home)? {
        Response::ServiceList { services } => Ok(redis::instances(&services)),
        other => bail!("unexpected daemon response: {other:?}"),
    }
}

/// `--port` (must be a running instance), else the one this project's `.env`
/// points at, else the first running one.
fn pick(home: Option<&str>, port: Option<u16>, site: Option<&str>) -> Result<Instance> {
    let known = known(home)?;
    if known.is_empty() {
        bail!("no running Redis or Valkey instance. See `paddock services`.");
    }
    if let Some(p) = port {
        return known
            .iter()
            .find(|i| i.port == p)
            .cloned()
            .with_context(|| {
                let ports: Vec<String> = known.iter().map(|i| i.port.to_string()).collect();
                format!(
                    "port {p} isn't a running Redis/Valkey instance (have: {})",
                    ports.join(", ")
                )
            });
    }
    let env = paddock_core::tinker::locate(home, site)
        .ok()
        .and_then(|t| std::fs::read_to_string(t.dir.join(".env")).ok());
    Ok(redis::default_instance(&known, env.as_deref())
        .cloned()
        .expect("known is non-empty"))
}

pub fn run(home: Option<&str>, cmd: RedisCmd, json: bool) -> Result<()> {
    match cmd {
        RedisCmd::Instances => {
            let k = known(home)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&k)?);
            } else if k.is_empty() {
                println!("No running Redis or Valkey instance.");
            }
            if !json {
                for i in k {
                    println!("{:<20} {:<8} 127.0.0.1:{}", i.name, i.engine, i.port);
                }
            }
        }
        RedisCmd::Keys {
            port,
            site,
            r#match,
            limit,
        } => {
            let i = pick(home, port, site.as_deref())?;
            let mut c = Client::connect(i.port)?;
            let (mut cursor, mut keys) = ("0".to_string(), Vec::new());
            // SCAN pages are approximate; keep going until `limit` or the cursor wraps.
            loop {
                let (next, page) = c.scan(&cursor, r#match.as_deref(), redis::MAX_ITEMS)?;
                keys.extend(page);
                cursor = next;
                if cursor == "0" || keys.len() >= limit {
                    break;
                }
            }
            let more = keys.len() > limit || cursor != "0";
            keys.truncate(limit);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"port": i.port, "keys": keys, "more": more})
                    )?
                );
            } else {
                keys.iter().for_each(|k| println!("{k}"));
                if more {
                    eprintln!("(more keys exist; raise --limit or narrow --match)");
                }
            }
        }
        RedisCmd::Get { key, port, site } => {
            let i = pick(home, port, site.as_deref())?;
            let v = Client::connect(i.port)?.key(&key)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                print!("{}", render_key(&v));
            }
        }
        RedisCmd::Stats { port, site } => {
            let i = pick(home, port, site.as_deref())?;
            let s = Client::connect(i.port)?.stats()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else {
                print!("{}", render_stats(&i, &s));
            }
        }
        RedisCmd::Del {
            key,
            port,
            site,
            yes,
        } => {
            let i = pick(home, port, site.as_deref())?;
            if !yes {
                bail!("deleting `{key}` from {} (:{}) needs --yes", i.name, i.port);
            }
            let n = Client::connect(i.port)?.del(&key)?;
            println!(
                "{}",
                if n > 0 {
                    format!("Deleted {key}.")
                } else {
                    format!("No key named {key}.")
                }
            );
        }
        RedisCmd::Open => open(home)?,
    }
    Ok(())
}

fn render_key(v: &KeyView) -> String {
    if v.ty == "none" {
        return format!("{}: no such key\n", v.key);
    }
    let ttl = v.ttl_ms.map_or("no expiry".to_string(), |ms| {
        format!("expires in {}s", ms / 1000)
    });
    let mut out = format!(
        "{} ({}, {}, {})\n",
        v.key,
        v.ty,
        if v.ty == "string" {
            format!("{} bytes", v.size)
        } else {
            format!("{} items", v.size)
        },
        ttl
    );
    if matches!(v.ty.as_str(), "hash" | "zset") {
        for p in v.value.chunks(2) {
            out += &format!("  {} => {}\n", p[0], p.get(1).map_or("", String::as_str));
        }
    } else {
        for x in &v.value {
            out += &format!("{x}\n");
        }
    }
    if v.truncated {
        out += "(truncated)\n";
    }
    out
}

fn render_stats(i: &Instance, s: &Stats) -> String {
    let rate = s
        .hit_rate
        .map_or("n/a".to_string(), |r| format!("{:.1}%", r * 100.0));
    let mut out = format!(
        "{} ({} {}, :{})\n  hit rate  {rate} ({} hits, {} misses)\n  memory    {}\n  clients   {}\n",
        i.name, i.engine, s.version, i.port, s.hits, s.misses, s.used_memory_human, s.connected_clients
    );
    for (db, keys, exp) in &s.databases {
        out += &format!("  {db:<9} {keys} keys, {exp} with a TTL\n");
    }
    out
}

/// Open the browser at `/redis` with the daemon's access token in the URL
/// fragment (never sent to the server); the page needs it only to delete.
fn open(home: Option<&str>) -> Result<()> {
    let file = paddock_core::paths::runtime_dir(home)?.join("tinker-token");
    let token = std::fs::read_to_string(&file).with_context(|| {
        format!(
            "no access token at {} — is the daemon running?",
            file.display()
        )
    })?;
    let port = std::env::var("PADDOCK_DUMPS_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(9912u16);
    let url = format!("http://127.0.0.1:{port}/redis#{}", token.trim());
    std::process::Command::new("open")
        .arg(&url)
        .status()
        .context("opening the browser")?;
    println!("Opened the cache browser.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_hash_pairs_and_truncation() {
        let v = KeyView {
            key: "h".into(),
            ty: "hash".into(),
            ttl_ms: Some(5000),
            size: 300,
            value: vec!["f".into(), "v".into()],
            truncated: true,
        };
        let s = render_key(&v);
        assert!(
            s.contains("expires in 5s") && s.contains("f => v") && s.contains("(truncated)"),
            "{s}"
        );
    }
}
