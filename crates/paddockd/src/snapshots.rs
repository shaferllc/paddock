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

    fn restore(&self, _t: &DbTarget, _dump: &Path) -> Res<String> {
        Err("the scheduled job never restores".into())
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
