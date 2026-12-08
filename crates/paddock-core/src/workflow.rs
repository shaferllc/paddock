//! Durable Workflow (`durable-workflow/workflow`, formerly
//! `laravel-workflow/laravel-workflow`) detection and planning.
//!
//! Everything here is a pure function over a project directory or text: no
//! daemon, no network, no PHP. The CLI layers (`paddock workflow`, `doctor`)
//! add the live facts (is Redis running, is a worker process alive).
//!
//! Facts this module relies on, from the package README and source
//! (`src/config/workflows.php`, `src/migrations`):
//!
//! - Composer name `durable-workflow/workflow`; the pre-rename name was
//!   `laravel-workflow/laravel-workflow`.
//! - The published config file is `config/workflows.php` (plural).
//! - Routing env: `DW_V2_CONNECTION` and `DW_V2_QUEUE` (both optional). With
//!   neither set, workflow tasks use the app's default connection and that
//!   connection's `queue` (usually `default`).
//! - Workers are ordinary Laravel workers: `php artisan queue:work`. The README
//!   example is `queue:work redis --queue=default --timeout=300`, with the
//!   connection's `retry_after` above the timeout (330).
//! - Waterline: composer `durable-workflow/waterline`, installed with
//!   `php artisan waterline:install`, served at `/waterline`, local-only by
//!   default.

use std::path::Path;

use serde::Serialize;

pub const PACKAGE: &str = "durable-workflow/workflow";
pub const LEGACY_PACKAGE: &str = "laravel-workflow/laravel-workflow";
pub const WATERLINE_PACKAGE: &str = "durable-workflow/waterline";
pub const LEGACY_WATERLINE_PACKAGE: &str = "laravel-workflow/waterline";
/// Worker timeout from the README example; `retry_after` must exceed it.
pub const WORKER_TIMEOUT_SECS: u32 = 300;
pub const WATERLINE_PATH: &str = "/waterline";

/// What a project's files say about Durable Workflow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorkflowInfo {
    /// The workflow package is required (composer.json or composer.lock).
    pub installed: bool,
    /// Which package name matched (`durable-workflow/workflow` or the legacy one).
    pub package: Option<String>,
    /// Locked version, if composer.lock lists it.
    pub version: Option<String>,
    /// `config/workflows.php` (or a stray `config/workflow.php`) exists.
    pub config_published: bool,
    pub waterline_installed: bool,
    pub waterline_version: Option<String>,
    /// `app/Providers/WaterlineServiceProvider.php` or `config/waterline.php`
    /// exists, i.e. `waterline:install` has been run.
    pub waterline_published: bool,
    /// `laravel/horizon` is required (a worker supervisor the README allows).
    pub horizon: bool,
    /// `QUEUE_CONNECTION` from `.env` (None when unset).
    pub queue_connection: Option<String>,
    /// `DW_V2_CONNECTION` (or legacy `WORKFLOW_V2_CONNECTION`) from `.env`.
    pub dw_connection: Option<String>,
    /// `DW_V2_QUEUE` (or legacy `WORKFLOW_V2_QUEUE`) from `.env`.
    pub dw_queue: Option<String>,
    /// Migration files for the package are visible: published into
    /// `database/migrations`, or present in `vendor/` (loaded by the provider).
    pub migrations_available: bool,
    /// `.env` exists at all.
    pub has_env: bool,
}

/// Parse a dotenv file into ordered `(key, value)` pairs. Handles `export `,
/// quotes and trailing ` # comments`; later duplicates win on lookup.
pub fn parse_env(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        out.push((k.trim().to_string(), unquote(v.trim())));
    }
    out
}

fn unquote(v: &str) -> String {
    for q in ['"', '\''] {
        if let Some(rest) = v.strip_prefix(q) {
            return match rest.find(q) {
                Some(end) => rest[..end].to_string(),
                None => rest.to_string(),
            };
        }
    }
    match v.find(" #") {
        Some(i) => v[..i].trim_end().to_string(),
        None => v.to_string(),
    }
}

fn env_get<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

/// The `name` and `version` of every locked package matching one of `names`.
fn lock_version(lock: &serde_json::Value, names: &[&str]) -> Option<(String, String)> {
    for section in ["packages", "packages-dev"] {
        for p in lock.get(section)?.as_array()? {
            let name = p.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if names.contains(&name) {
                let v = p.get("version").and_then(|v| v.as_str()).unwrap_or("");
                return Some((name.to_string(), v.to_string()));
            }
        }
    }
    None
}

fn json_file(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn requires(manifest: &serde_json::Value, names: &[&str]) -> Option<String> {
    for section in ["require", "require-dev"] {
        if let Some(map) = manifest.get(section).and_then(|r| r.as_object()) {
            for n in names {
                if map.contains_key(*n) {
                    return Some((*n).to_string());
                }
            }
        }
    }
    None
}

/// Inspect a project directory. Missing or unreadable files read as "absent".
pub fn detect(dir: &Path) -> WorkflowInfo {
    let manifest = json_file(&dir.join("composer.json")).unwrap_or(serde_json::Value::Null);
    let lock = json_file(&dir.join("composer.lock")).unwrap_or(serde_json::Value::Null);
    let wf_names = [PACKAGE, LEGACY_PACKAGE];
    let wl_names = [WATERLINE_PACKAGE, LEGACY_WATERLINE_PACKAGE];

    let locked = lock_version(&lock, &wf_names);
    let package = requires(&manifest, &wf_names).or_else(|| locked.as_ref().map(|l| l.0.clone()));
    let wl_locked = lock_version(&lock, &wl_names);
    let wl_pkg = requires(&manifest, &wl_names).or_else(|| wl_locked.as_ref().map(|l| l.0.clone()));

    let env_path = dir.join(".env");
    let env_text = std::fs::read_to_string(&env_path).ok();
    let env = env_text.as_deref().map(parse_env).unwrap_or_default();
    let first = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| env_get(&env, k))
            .map(str::to_string)
    };

    let mig_dir = dir.join("database/migrations");
    let published_migrations = std::fs::read_dir(&mig_dir)
        .map(|rd| {
            rd.flatten().any(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.contains("create_workflow_instances_table")
                    || n.contains("create_workflows_table")
                    || n.contains("create_workflow_runs_table")
            })
        })
        .unwrap_or(false);
    let vendor_migrations = [
        "vendor/durable-workflow/workflow/src/migrations",
        "vendor/laravel-workflow/laravel-workflow/src/migrations",
    ]
    .iter()
    .any(|p| dir.join(p).is_dir());

    WorkflowInfo {
        installed: package.is_some(),
        package,
        version: locked.map(|l| l.1).filter(|v| !v.is_empty()),
        config_published: dir.join("config/workflows.php").is_file()
            || dir.join("config/workflow.php").is_file(),
        waterline_installed: wl_pkg.is_some(),
        waterline_version: wl_locked.map(|l| l.1).filter(|v| !v.is_empty()),
        waterline_published: dir.join("config/waterline.php").is_file()
            || dir
                .join("app/Providers/WaterlineServiceProvider.php")
                .is_file(),
        horizon: requires(&manifest, &["laravel/horizon"]).is_some(),
        queue_connection: first(&["QUEUE_CONNECTION"]),
        dw_connection: first(&["DW_V2_CONNECTION", "WORKFLOW_V2_CONNECTION"]),
        dw_queue: first(&["DW_V2_QUEUE", "WORKFLOW_V2_QUEUE"]),
        migrations_available: published_migrations || vendor_migrations,
        has_env: env_text.is_some(),
    }
}

impl WorkflowInfo {
    /// The queue connection workflow tasks run on: `DW_V2_CONNECTION`, else the
    /// app default (`QUEUE_CONNECTION`), else Laravel's stock default.
    pub fn effective_connection(&self) -> String {
        self.dw_connection
            .clone()
            .or_else(|| self.queue_connection.clone())
            .unwrap_or_else(|| "database".into())
    }

    /// The queue name: `DW_V2_QUEUE`, else `default` (the connection's own
    /// `queue` setting is in `config/queue.php`, which we do not execute).
    pub fn effective_queue(&self) -> String {
        self.dw_queue.clone().unwrap_or_else(|| "default".into())
    }

    /// `sync` runs jobs inline in the web request, so nothing is durable.
    pub fn is_sync(&self) -> bool {
        self.effective_connection() == "sync"
    }

    pub fn waterline_url(&self, site_url: &str) -> Option<String> {
        self.waterline_installed
            .then(|| format!("{}{WATERLINE_PATH}", site_url.trim_end_matches('/')))
    }
}

// ---- worker plan ------------------------------------------------------------

/// The command a queue worker for this project should run. Pure data: the
/// caller decides whether to print it, spawn it, or hand it to a supervisor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerPlan {
    /// Run from the project root.
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub connection: String,
    pub queue: String,
    pub timeout_secs: u32,
    /// Minimum `retry_after` for the connection in `config/queue.php`.
    pub min_retry_after: u32,
    /// `horizon` when the project uses Horizon (then `php artisan horizon`).
    pub supervisor: String,
    pub notes: Vec<String>,
}

/// Build the worker plan from the README's documented flags.
pub fn worker_plan(info: &WorkflowInfo) -> WorkerPlan {
    let connection = info.effective_connection();
    let queue = info.effective_queue();
    let mut notes = Vec::new();
    let (argv, supervisor): (Vec<String>, &str) = if info.horizon {
        notes.push(
            "laravel/horizon is installed: it supervises workers per config/horizon.php, \
             so make sure that file lists the queue above."
                .into(),
        );
        (
            ["php", "artisan", "horizon"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            "horizon",
        )
    } else {
        (
            vec![
                "php".into(),
                "artisan".into(),
                "queue:work".into(),
                connection.clone(),
                format!("--queue={queue}"),
                format!("--timeout={WORKER_TIMEOUT_SECS}"),
            ],
            "queue:work",
        )
    };
    notes.push(format!(
        "retry_after for the `{connection}` connection in config/queue.php must exceed \
         {WORKER_TIMEOUT_SECS}s (the README uses 330)."
    ));
    if connection == "sync" {
        notes.push("QUEUE_CONNECTION=sync runs jobs inline; a worker has nothing to do.".into());
    }
    WorkerPlan {
        argv,
        env: Vec::new(),
        connection,
        queue,
        timeout_secs: WORKER_TIMEOUT_SECS,
        min_retry_after: WORKER_TIMEOUT_SECS + 30,
        supervisor: supervisor.into(),
        notes,
    }
}

/// Does this `ps` line look like a worker for a Laravel app?
pub fn is_worker_command(cmd: &str) -> bool {
    cmd.contains("artisan queue:work")
        || cmd.contains("artisan queue:listen")
        || (cmd.contains("artisan horizon") && !cmd.contains("horizon:"))
}

/// Pids of worker-looking processes from `ps -axo pid=,command=` output.
pub fn worker_pids(ps_output: &str) -> Vec<u32> {
    ps_output
        .lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let (pid, cmd) = l.split_once(char::is_whitespace)?;
            is_worker_command(cmd).then(|| pid.parse().ok())?
        })
        .collect()
}

// ---- .env plan --------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvChange {
    pub key: String,
    pub old: Option<String>,
    pub new: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvPlan {
    pub changes: Vec<EnvChange>,
    /// The `.env` text after applying `changes`; every other line untouched.
    #[serde(skip)]
    pub new_text: String,
    /// `-old` / `+new` lines for display.
    pub diff: String,
    pub notes: Vec<String>,
}

/// Plan `.env` edits. Only ever touches `QUEUE_CONNECTION`, and only when it is
/// unset or `sync` (workflows cannot be durable on `sync`). A project already on
/// `database`, `redis`, `sqs`, ... is left alone. No `WORKFLOW_*` keys are
/// written: none is required, and `DW_V2_*` routing is opt-in.
pub fn plan_env(env_text: &str, redis_running: bool) -> EnvPlan {
    let env = parse_env(env_text);
    let current = env_get(&env, "QUEUE_CONNECTION").map(str::to_string);
    let mut notes = Vec::new();
    let mut changes = Vec::new();
    let sync_like = matches!(current.as_deref(), None | Some("sync") | Some("null"));
    if sync_like {
        let (new, reason) = if redis_running {
            (
                "redis",
                "a local Redis is running; the README recommends Redis",
            )
        } else {
            (
                "database",
                "no local Redis is running; the database driver is the stock Laravel default",
            )
        };
        changes.push(EnvChange {
            key: "QUEUE_CONNECTION".into(),
            old: current.clone(),
            new: new.into(),
            reason: reason.into(),
        });
        if new == "database" {
            notes.push(
                "the database queue needs the jobs table (`php artisan migrate`; \
                 `php artisan make:queue-table` on older apps)."
                    .into(),
            );
        } else {
            notes.push(
                "redis needs a PHP client: phpredis or `composer require predis/predis` \
                 with REDIS_CLIENT=predis."
                    .into(),
            );
        }
    } else if current.as_deref() == Some("database") && redis_running {
        notes.push(
            "Redis is running; switch with QUEUE_CONNECTION=redis if you want it (not changed)."
                .into(),
        );
    }
    let new_text = set_keys(
        env_text,
        &changes
            .iter()
            .map(|c| (c.key.as_str(), c.new.as_str()))
            .collect::<Vec<_>>(),
    );
    let diff = changes
        .iter()
        .map(|c| {
            let mut s = String::new();
            if let Some(o) = &c.old {
                s.push_str(&format!("- {}={}\n", c.key, o));
            }
            s.push_str(&format!("+ {}={}", c.key, c.new));
            s
        })
        .collect::<Vec<_>>()
        .join("\n");
    EnvPlan {
        changes,
        new_text,
        diff,
        notes,
    }
}

/// Set `KEY=value` lines, replacing an existing assignment in place or
/// appending; every other line (comments, ordering, other keys) is preserved
/// byte for byte.
pub fn set_keys(text: &str, pairs: &[(&str, &str)]) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    for (key, value) in pairs {
        let pos = lines.iter().rposition(|l| {
            let t = l.trim_start();
            let t = t.strip_prefix("export ").unwrap_or(t);
            t.split_once('=').is_some_and(|(k, _)| k.trim() == *key)
        });
        let line = format!("{key}={value}");
        match pos {
            Some(i) => lines[i] = line,
            None => lines.push(line),
        }
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

// ---- migrations ---------------------------------------------------------------

/// From `php artisan migrate:status --json` output: names of pending
/// migrations that belong to the workflow package. `None` if unparseable.
pub fn pending_workflow_migrations(json: &str) -> Option<Vec<String>> {
    // artisan may print warnings before the JSON array.
    let start = json.find('[')?;
    let v: serde_json::Value = serde_json::from_str(json[start..].trim()).ok()?;
    let mut pending = Vec::new();
    for m in v.as_array()? {
        let name = m.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let ran = m.get("ran").and_then(|r| r.as_bool()).unwrap_or(true);
        if !ran && is_workflow_migration(name) {
            pending.push(name.to_string());
        }
    }
    Some(pending)
}

fn is_workflow_migration(name: &str) -> bool {
    name.contains("_workflow_") || name.contains("_workflows_") || name.contains("activity_")
}

// ---- Waterline / standalone server ---------------------------------------------

pub const WATERLINE_INSTALL_STEPS: [&str; 2] = [
    "composer require durable-workflow/waterline",
    "php artisan waterline:install",
];

/// Docker-only (verified): the standalone server ships as the
/// `durableworkflow/server` image / compose files, not as a native binary.
pub const SERVER_COMPOSE_URL: &str =
    "https://raw.githubusercontent.com/durable-workflow/server/main/docker-compose.published.yml";
pub const SERVER_DEFAULT_PORT: u16 = 8080;

/// Shell steps to start the standalone server (from its README).
pub fn server_steps(port: u16, engine: &str) -> Vec<String> {
    let mut v = vec![
        format!("curl -fsSLO {SERVER_COMPOSE_URL}"),
        "export DW_AUTH_TOKEN=dev-token   # development only; use a strong token otherwise".into(),
        format!("{engine} compose -f docker-compose.published.yml up -d --wait"),
        format!("curl http://localhost:{port}/api/health"),
    ];
    if engine == "podman" {
        v.insert(
            2,
            "# `podman compose` needs a compose provider installed (docker-compose)".into(),
        );
    }
    if port != SERVER_DEFAULT_PORT {
        v.insert(
            2,
            format!("# the published compose file serves on {SERVER_DEFAULT_PORT}; adjust its port mapping for {port}"),
        );
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("paddock-wf-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn detects_nothing_in_empty_dir() {
        let d = tmp("empty");
        assert_eq!(detect(&d), WorkflowInfo::default());
    }

    #[test]
    fn detects_package_lock_waterline_env() {
        let d = tmp("full");
        std::fs::write(
            d.join("composer.json"),
            r#"{"require":{"php":"^8.3","durable-workflow/workflow":"^2.0","laravel/horizon":"^5"}}"#,
        )
        .unwrap();
        std::fs::write(
            d.join("composer.lock"),
            r#"{"packages":[{"name":"durable-workflow/workflow","version":"v2.34.0"},
               {"name":"durable-workflow/waterline","version":"v2.0.1"}],"packages-dev":[]}"#,
        )
        .unwrap();
        std::fs::write(
            d.join(".env"),
            "APP_NAME=x\nQUEUE_CONNECTION=redis # comment\nDW_V2_QUEUE=\"workflows\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(d.join("config")).unwrap();
        std::fs::write(d.join("config/workflows.php"), "<?php").unwrap();
        std::fs::create_dir_all(d.join("vendor/durable-workflow/workflow/src/migrations")).unwrap();
        let i = detect(&d);
        assert!(i.installed && i.horizon && i.config_published && i.migrations_available);
        assert_eq!(i.package.as_deref(), Some(PACKAGE));
        assert_eq!(i.version.as_deref(), Some("v2.34.0"));
        assert!(i.waterline_installed && !i.waterline_published);
        assert_eq!(i.waterline_version.as_deref(), Some("v2.0.1"));
        assert_eq!(i.queue_connection.as_deref(), Some("redis"));
        assert_eq!(i.effective_queue(), "workflows");
        assert_eq!(
            i.waterline_url("http://app.test/").as_deref(),
            Some("http://app.test/waterline")
        );
    }

    #[test]
    fn detects_legacy_package_from_lock_only() {
        let d = tmp("legacy");
        std::fs::write(
            d.join("composer.lock"),
            r#"{"packages":[{"name":"laravel-workflow/laravel-workflow","version":"1.0.5"}]}"#,
        )
        .unwrap();
        let i = detect(&d);
        assert!(i.installed);
        assert_eq!(i.package.as_deref(), Some(LEGACY_PACKAGE));
    }

    #[test]
    fn env_parsing_and_overrides() {
        let e = parse_env("export A=1\n# B=2\nB='x y'\nA=3 # c\n\nBAD\n");
        assert_eq!(env_get(&e, "A"), Some("3"));
        assert_eq!(env_get(&e, "B"), Some("x y"));
    }

    #[test]
    fn worker_plan_uses_documented_flags() {
        let i = WorkflowInfo {
            installed: true,
            queue_connection: Some("redis".into()),
            dw_queue: Some("workflows".into()),
            ..Default::default()
        };
        let p = worker_plan(&i);
        assert_eq!(
            p.argv,
            [
                "php",
                "artisan",
                "queue:work",
                "redis",
                "--queue=workflows",
                "--timeout=300"
            ]
        );
        assert_eq!(p.min_retry_after, 330);
    }

    #[test]
    fn worker_plan_prefers_dw_connection_and_horizon() {
        let i = WorkflowInfo {
            installed: true,
            queue_connection: Some("sync".into()),
            dw_connection: Some("redis".into()),
            horizon: true,
            ..Default::default()
        };
        let p = worker_plan(&i);
        assert_eq!(p.connection, "redis");
        assert_eq!(p.argv, ["php", "artisan", "horizon"]);
        assert!(!i.is_sync());
    }

    #[test]
    fn env_plan_sync_to_redis_never_clobbers() {
        let text = "# keep me\nAPP_KEY=base64:abc\nQUEUE_CONNECTION=sync\nREDIS_HOST=127.0.0.1\n";
        let p = plan_env(text, true);
        assert_eq!(p.changes.len(), 1);
        assert_eq!(
            p.new_text,
            "# keep me\nAPP_KEY=base64:abc\nQUEUE_CONNECTION=redis\nREDIS_HOST=127.0.0.1\n"
        );
        assert_eq!(p.diff, "- QUEUE_CONNECTION=sync\n+ QUEUE_CONNECTION=redis");
    }

    #[test]
    fn env_plan_unset_appends_and_database_fallback() {
        let p = plan_env("APP_NAME=x\n", false);
        assert_eq!(p.new_text, "APP_NAME=x\nQUEUE_CONNECTION=database\n");
        assert_eq!(p.diff, "+ QUEUE_CONNECTION=database");
        assert!(!p.notes.is_empty());
    }

    #[test]
    fn env_plan_leaves_existing_choice_alone() {
        let text = "QUEUE_CONNECTION=database\n";
        let p = plan_env(text, true);
        assert!(p.changes.is_empty());
        assert_eq!(p.new_text, text);
        assert_eq!(p.notes.len(), 1);
        assert!(plan_env("QUEUE_CONNECTION=redis\n", true)
            .changes
            .is_empty());
    }

    #[test]
    fn worker_process_scan() {
        let ps = "  101 /usr/bin/php artisan queue:work redis --queue=default\n  102 vim artisan\n 103 php artisan horizon\n 104 php artisan horizon:terminate\n";
        assert_eq!(worker_pids(ps), vec![101, 103]);
    }

    #[test]
    fn pending_migrations_filtered_to_workflow() {
        let out = "WARN x\n[{\"name\":\"2026_04_05_000100_create_workflow_instances_table\",\"batch\":null,\"ran\":false},{\"name\":\"2019_users\",\"ran\":false},{\"name\":\"2026_04_05_000101_create_workflow_runs_table\",\"ran\":true}]";
        assert_eq!(
            pending_workflow_migrations(out).unwrap(),
            vec!["2026_04_05_000100_create_workflow_instances_table"]
        );
        assert!(pending_workflow_migrations("garbage").is_none());
    }

    #[test]
    fn server_steps_mention_health() {
        assert!(server_steps(8080, "docker")
            .iter()
            .any(|s| s.contains("/api/health")));
    }
}
