//! The scheduled-snapshot job: once a day, if `paddock snapshot schedule daily`
//! is set, snapshot every site that has a database, then prune to the retention
//! settings. Off by default. Settings live in `~/.paddock/snapshots/settings.toml`
//! (see `paddock_core::snapshot`); the last-run time is recorded there too so a
//! daemon restart doesn't re-run it.

use std::path::Path;
use std::time::Duration;

use paddock_core::snapshot::{self, DbOps, DbTarget, Res, Settings};

const TICK: Duration = Duration::from_secs(30 * 60);

/// Dumps via the service layer directly. Refuses a dump bigger than the
/// configured per-database cap (the whole site is skipped, nothing is stored).
struct DaemonOps {
    max_dump_bytes: u64,
}

impl DbOps for DaemonOps {
    fn dump(&self, t: &DbTarget, out: &Path) -> Res<()> {
        crate::services::dump_database(&t.engine, t.port, &t.name, &out.to_string_lossy())
            .map_err(|e| format!("{e:#}"))?;
        let size = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
        if self.max_dump_bytes > 0 && size > self.max_dump_bytes {
            return Err(format!(
                "dump is {} MB, over the {} MB scheduled-backup cap",
                size / 1_048_576,
                self.max_dump_bytes / 1_048_576
            ));
        }
        Ok(())
    }

    fn restore(&self, t: &DbTarget, dump: &Path) -> Res<String> {
        crate::services::restore_database(&t.engine, t.port, &t.name, &dump.to_string_lossy())
            .map_err(|e| format!("{e:#}"))
    }
}

pub async fn watch() {
    // Give the daemon a quiet start before the first check.
    tokio::time::sleep(Duration::from_secs(300)).await;
    loop {
        let _ = tokio::task::spawn_blocking(tick).await;
        tokio::time::sleep(TICK).await;
    }
}

fn tick() {
    let Ok(root) = paddock_core::paths::snapshots_dir(None) else {
        return;
    };
    let mut settings = Settings::load(&root);
    let now = chrono::Utc::now().timestamp();
    if !settings.scheduled() || !snapshot::schedule_due(settings.last_run_unix, now) {
        return;
    }
    // Record first: a crash mid-run must not loop every tick.
    settings.last_run_unix = now;
    if let Err(e) = settings.save(&root) {
        tracing::warn!("snapshot schedule: cannot save settings: {e}");
        return;
    }
    let Ok(cfg_path) = paddock_core::paths::local_config(None) else {
        return;
    };
    let Ok(config) = paddock_core::config::LocalConfig::load(&cfg_path) else {
        return;
    };
    let ops = DaemonOps {
        max_dump_bytes: settings.max_dump_mb * 1024 * 1024,
    };
    for site in paddock_core::sites::resolve(&config) {
        let link = config.links.get(&site.name);
        let Some(db) = snapshot::detect_db(
            &site.path,
            link.and_then(|l| l.database.as_deref()),
            link.and_then(|l| l.db_port),
        ) else {
            continue;
        };
        let s = snapshot::Site {
            name: &site.name,
            project: &site.path,
            db: Some(db),
        };
        let opts = snapshot::CreateOpts {
            label: Some("scheduled"),
            include_storage: false,
            include_env: true,
            include_files: false,
            max_bytes: 0,
            now_unix: now,
        };
        match snapshot::create(&root, &s, &opts, &ops) {
            Ok(m) => {
                tracing::info!(site = %site.name, id = %m.id, "scheduled snapshot");
                let _ = snapshot::prune_site(
                    &root,
                    &site.name,
                    settings.keep,
                    settings.max_total_bytes(),
                    &[m.id.as_str()],
                );
            }
            Err(e) => tracing::warn!(site = %site.name, "scheduled snapshot skipped: {e}"),
        }
    }
}

// ---- viewer (served on the dumps listener) ----------------------------------------
//
// `/snapshots` lists every snapshot read-only. Create / restore / delete need the
// access token (x-paddock-tinker); restore and delete also need `confirm: true`.
// Clone stays in the CLI (it links a new site). Nothing here ever returns file
// contents, `.env` values or a connection string.

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::{Method, Request, Response, StatusCode};
use serde_json::json;

use crate::dumps::DumpsBody;

pub const PAGE: &str = include_str!("snapshots.html");

pub fn handles(path: &str) -> bool {
    matches!(path, "/snapshots" | "/snapshots.json" | "/snapshots/act")
}

const MAX_ROWS: usize = 500;

fn list_json() -> serde_json::Value {
    let Ok(root) = paddock_core::paths::snapshots_dir(None) else {
        return json!({"rows": [], "total": 0});
    };
    let mut all: Vec<snapshot::Manifest> = snapshot::sites_with_snapshots(&root)
        .iter()
        .flat_map(|s| snapshot::list_site(&root, s))
        .collect();
    all.sort_by_key(|m| std::cmp::Reverse(m.created_unix));
    let total = all.len();
    let rows: Vec<_> = all
        .into_iter()
        .take(MAX_ROWS)
        .map(|m| {
            json!({"site": m.site, "id": m.id, "label": m.label, "created": m.created,
                "branch": m.branch, "head": m.head.as_deref().map(|h| h.chars().take(10).collect::<String>()),
                "size": m.total_size(), "compression": m.compression, "notes": m.notes,
                "entries": m.entries.iter().map(|e| json!({"kind": e.kind, "size": e.size,
                    "raw_size": e.raw_size, "sha256": e.sha256, "engine": e.engine})).collect::<Vec<_>>()})
        })
        .collect();
    json!({"rows": rows, "total": total})
}

/// The project path and detected database of a configured site.
fn site_target(name: &str) -> Result<(std::path::PathBuf, Option<DbTarget>), String> {
    let cfg_path = paddock_core::paths::local_config(None).map_err(|e| e.to_string())?;
    let config = paddock_core::config::LocalConfig::load(&cfg_path).map_err(|e| e.to_string())?;
    let site = paddock_core::sites::resolve(&config)
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| format!("no site named `{name}`"))?;
    let link = config.links.get(&site.name);
    let db = snapshot::detect_db(
        &site.path,
        link.and_then(|l| l.database.as_deref()),
        link.and_then(|l| l.db_port),
    );
    Ok((site.path, db))
}

fn act(v: &serde_json::Value) -> Result<serde_json::Value, String> {
    let confirmed = v["confirm"].as_bool() == Some(true);
    let action = v["action"].as_str().unwrap_or("");
    // Refuse before touching anything.
    if matches!(action, "restore" | "delete") && !confirmed {
        return Err(format!("{action} needs confirm: true"));
    }
    let root = paddock_core::paths::snapshots_dir(None).map_err(|e| e.to_string())?;
    let site = v["site"].as_str().unwrap_or("").to_lowercase();
    let want = v["id"].as_str().unwrap_or("");
    let files = v["files"].as_bool() == Some(true);
    let settings = Settings::load(&root);
    let ops = DaemonOps {
        max_dump_bytes: settings.max_dump_mb * 1024 * 1024,
    };
    let now = snapshot::now_unix();
    match action {
        "create" => {
            let (path, db) = site_target(&site)?;
            let s = snapshot::Site {
                name: &site,
                project: &path,
                db,
            };
            let opts = snapshot::CreateOpts {
                label: None,
                include_storage: false,
                include_env: true,
                include_files: files,
                max_bytes: ops.max_dump_bytes,
                now_unix: now,
            };
            let m = snapshot::create(&root, &s, &opts, &ops)?;
            Ok(json!({"ok": true, "id": m.id, "size": m.total_size()}))
        }
        "restore" => {
            let (path, db) = site_target(&site)?;
            let id = snapshot::resolve_id(&root, &site, want)?;
            let s = snapshot::Site {
                name: &site,
                project: &path,
                db,
            };
            let o = snapshot::RestoreOpts {
                restore_db: true,
                restore_env: true,
                restore_files: files,
                force: false,
                now_unix: now,
            };
            let r = snapshot::restore(&root, &s, &id, &o, &ops)?;
            Ok(json!({"ok": true, "id": id, "pre_restore": r.pre_restore, "messages": r.messages}))
        }
        "delete" => {
            let id = snapshot::resolve_id(&root, &site, want)?;
            snapshot::delete(&root, &site, &id)?;
            Ok(json!({"ok": true, "id": id}))
        }
        other => Err(format!("unknown action `{other}`")),
    }
}

pub async fn handle(req: Request<hyper::body::Incoming>) -> Response<DumpsBody> {
    let hdr = |n: &str| {
        req.headers()
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let plain = |s: StatusCode, m: &'static str| crate::tinker::reply(s, "text/plain", m);
    if !crate::tinker::same_origin(
        hdr("host").as_deref(),
        hdr("origin").as_deref(),
        crate::dumps::port(),
    ) {
        return plain(StatusCode::FORBIDDEN, "forbidden");
    }
    let token = crate::tinker::token_ok(hdr("x-paddock-tinker").as_deref());
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    match (&method, path.as_str()) {
        (&Method::GET, "/snapshots") => {
            crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE)
        }
        (&Method::GET, "/snapshots.json") => {
            let v = tokio::task::spawn_blocking(list_json)
                .await
                .unwrap_or_default();
            crate::tinker::reply(StatusCode::OK, "application/json", &v.to_string())
        }
        (&Method::POST, "/snapshots/act") => {
            if !token {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let Ok(raw) = http_body_util::Limited::new(req.into_body(), 4096)
                .collect()
                .await
                .map(|c| c.to_bytes())
            else {
                return plain(StatusCode::BAD_REQUEST, "bad body");
            };
            let v: serde_json::Value = serde_json::from_slice(&raw).unwrap_or_default();
            let out = tokio::task::spawn_blocking(move || act(&v))
                .await
                .unwrap_or_else(|_| Err("snapshot task failed".into()));
            let body = match out {
                Ok(v) => v,
                Err(e) => json!({"ok": false, "error": e}),
            };
            crate::tinker::reply(StatusCode::OK, "application/json", &body.to_string())
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_and_confirm_guard() {
        assert!(handles("/snapshots") && handles("/snapshots.json") && handles("/snapshots/act"));
        assert!(!handles("/snapshots/x"));
        // Destructive actions are refused before touching any site without confirm.
        for a in ["restore", "delete"] {
            let e = act(&json!({"action": a, "site": "x", "id": "latest"})).unwrap_err();
            assert!(e.contains("confirm"), "{a}: {e}");
        }
        assert!(act(&json!({"action": "nope"})).is_err());
    }
}
