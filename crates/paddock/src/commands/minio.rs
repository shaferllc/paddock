//! `paddock minio bucket create|list`: bucket helpers for the local MinIO service.
//! The service comes from the daemon's list; only its loopback port is contacted.

use anyhow::{bail, Context, Result};
use paddock_core::catalog::{self, Conn};
use paddock_core::ipc::{Request, Response, ServiceInfo};
use paddock_core::s3::Client;

use crate::cli::{BucketCmd, MinioCmd};
use crate::daemon;

/// The running S3 service to talk to: `--service` (MinIO or RustFS), else the only running MinIO.
fn pick(home: Option<&str>, service: Option<&str>) -> Result<(ServiceInfo, Client)> {
    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    let Response::ServiceList { services } = daemon::call(req, home)? else {
        bail!("unexpected daemon response")
    };
    let s3 = |s: &&ServiceInfo| {
        s.running && catalog::find(&s.engine).is_some_and(|d| d.conn == Conn::S3)
    };
    let found: Vec<&ServiceInfo> = services
        .iter()
        .filter(s3)
        .filter(|s| service.map_or(s.engine == "minio", |n| s.name == n))
        .collect();
    let s = match found.as_slice() {
        [one] => *one,
        [] => bail!(
            "no running MinIO{}. Create one: `paddock service create files --engine minio`",
            service.map(|n| format!(" named `{n}`")).unwrap_or_default()
        ),
        many => bail!(
            "several services match ({}); pick one with --service",
            many.iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let def = catalog::find(&s.engine).context("unknown engine")?;
    Ok((s.clone(), Client::for_engine(def, s.port)))
}

pub fn run(home: Option<&str>, cmd: MinioCmd, json: bool) -> Result<()> {
    let MinioCmd::Bucket { cmd } = cmd;
    match cmd {
        BucketCmd::Create { name, service } => {
            let (s, c) = pick(home, service.as_deref())?;
            // MinIO answers 409 BucketAlreadyOwnedByYou when it exists; that is success here.
            let existed = match c.create_bucket(&name) {
                Ok(()) => false,
                Err(e) if e.to_string().contains("BucketAlreadyOwnedByYou") => true,
                Err(e) => return Err(e),
            };
            if json {
                println!(
                    "{}",
                    serde_json::json!({"service": s.name, "bucket": name, "created": !existed})
                );
            } else {
                println!(
                    "{} bucket `{name}` on {} (127.0.0.1:{}).",
                    if existed { "Already have" } else { "Created" },
                    s.name,
                    s.port
                );
                println!(
                    "Use it with AWS_BUCKET={name} (see `paddock service connection {}`).",
                    s.name
                );
            }
        }
        BucketCmd::List { service } => {
            let (_, c) = pick(home, service.as_deref())?;
            let b = c.list_buckets()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&b)?);
            } else if b.is_empty() {
                println!("No buckets. Create one: paddock minio bucket create local");
            } else {
                b.iter()
                    .for_each(|b| println!("{:<32} {}", b.name, b.created));
            }
        }
    }
    Ok(())
}
