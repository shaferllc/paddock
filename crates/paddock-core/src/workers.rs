//! Queue workers, Horizon and the scheduler: everything about them that is not
//! process supervision — the `paddock.toml` tables, what kind of worker a project
//! needs, the schedule arithmetic, the parsers for artisan's output, and the
//! small JSON state files. The daemon (`paddockd`) does the spawning; the CLI and
//! `paddock doctor` read the same types over IPC.
//!
//! Output formats here are taken from a real Laravel 13 app (`queue:failed
//! --json`, `queue:failed` without it, `schedule:list --json`); older apps lack
//! `--json`, so the text form is parsed too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

// ---- paddock.toml ----------------------------------------------------------

/// `[queue]` in `paddock.toml`. Every key is optional; absent = the default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueSpec {
    /// `"always"` (default) keeps the worker up; `"lazy"` runs it only while the
    /// site is being visited (and for `idle_minutes` after).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// `--tries` (default 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tries: Option<u32>,
    /// `--sleep` seconds when the queue is empty (default 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleep: Option<u32>,
    /// `--queue`, e.g. `["default", "emails"]` (default: the connection's default).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queues: Vec<String>,
    /// `--timeout` seconds per job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,
    /// `--max-time`: the worker exits (and is respawned) after this many
    /// seconds, which bounds a leak (default 3600; 0 = never).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_time: Option<u32>,
    /// Queue connection (the first positional argument of `queue:work`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// Restart the worker when the project's PHP sources change (default on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<bool>,
    /// Lazy mode: minutes without a request before the worker stops (default 15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_minutes: Option<u64>,
}

/// `[schedule]` in `paddock.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleSpec {
    /// Hard timeout for one `schedule:run`, in seconds (default 300).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

pub const DEFAULT_TRIES: u32 = 3;
pub const DEFAULT_SLEEP: u32 = 3;
pub const DEFAULT_MAX_TIME: u32 = 3600;
pub const DEFAULT_IDLE_MINUTES: u64 = 15;
pub const DEFAULT_SCHEDULE_TIMEOUT: u64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueMode {
    Always,
    Lazy,
}

/// A `[queue]` table with the defaults filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct QueueSettings {
    pub mode: QueueMode,
    pub tries: u32,
    pub sleep: u32,
    pub queues: Vec<String>,
    pub timeout: Option<u32>,
    pub max_time: u32,
    pub connection: Option<String>,
    pub watch: bool,
    pub idle: Duration,
}

impl QueueSettings {
    pub fn from_spec(spec: Option<&QueueSpec>) -> Result<Self, String> {
        let d = QueueSpec::default();
        let s = spec.unwrap_or(&d);
        let mode = match s.mode.as_deref().map(str::to_lowercase).as_deref() {
            None | Some("always") => QueueMode::Always,
            Some("lazy") => QueueMode::Lazy,
            Some(other) => return Err(format!("[queue] mode `{other}`: use `always` or `lazy`")),
        };
        for q in s.queues.iter().chain(s.connection.iter()) {
            if q.is_empty()
                || !q
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c))
            {
                return Err(format!("[queue] `{q}` isn't a valid queue/connection name"));
            }
        }
        Ok(QueueSettings {
            mode,
            tries: s.tries.unwrap_or(DEFAULT_TRIES),
            sleep: s.sleep.unwrap_or(DEFAULT_SLEEP),
            queues: s.queues.clone(),
            timeout: s.timeout,
            max_time: s.max_time.unwrap_or(DEFAULT_MAX_TIME),
            connection: s.connection.clone(),
            watch: s.watch.unwrap_or(true),
            idle: Duration::from_secs(60 * s.idle_minutes.unwrap_or(DEFAULT_IDLE_MINUTES)),
        })
    }

    /// The arguments after `php` for `queue:work`.
    pub fn work_args(&self) -> Vec<String> {
        let mut a = vec!["artisan".to_string(), "queue:work".to_string()];
        if let Some(c) = &self.connection {
            a.push(c.clone());
        }
        a.push(format!("--tries={}", self.tries));
        a.push(format!("--sleep={}", self.sleep));
        if !self.queues.is_empty() {
            a.push(format!("--queue={}", self.queues.join(",")));
        }
        if let Some(t) = self.timeout {
            a.push(format!("--timeout={t}"));
        }
        if self.max_time > 0 {
            a.push(format!("--max-time={}", self.max_time));
        }
        a
    }
}

/// Read `[queue]`/`[schedule]` from the project's spec file. A missing file is
/// all defaults; a broken one is an error the caller reports once.
pub fn load_specs(project: &Path) -> Result<(Option<QueueSpec>, Option<ScheduleSpec>), String> {
    let Some((path, _)) = crate::spec::locate(project) else {
        return Ok((None, None));
    };
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let spec = crate::spec::SiteSpec::from_toml(&text).map_err(|e| {
        format!(
            "{}: {e}",
            path.file_name().unwrap_or_default().to_string_lossy()
        )
    })?;
    Ok((spec.queue, spec.schedule))
}

/// [`load_specs`] without re-reading the file on every poll: cached per file,
/// keyed on its mtime and size. `paddock sites` is polled constantly by the GUI.
pub fn load_specs_cached(
    project: &Path,
) -> Result<(Option<QueueSpec>, Option<ScheduleSpec>), String> {
    type Parsed = Result<(Option<QueueSpec>, Option<ScheduleSpec>), String>;
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<BTreeMap<PathBuf, (std::time::SystemTime, u64, Parsed)>>,
    > = std::sync::OnceLock::new();
    let Some((path, _)) = crate::spec::locate(project) else {
        return Ok((None, None));
    };
    let Ok(md) = std::fs::metadata(&path) else {
        return load_specs(project);
    };
    let key = (md.modified().unwrap_or(std::time::UNIX_EPOCH), md.len());
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if let Some((m, l, v)) = cache.get(&path) {
        if (*m, *l) == key {
            return v.clone();
        }
    }
    let v = load_specs(project);
    cache.insert(path, (key.0, key.1, v.clone()));
    v
}

// ---- custom per-site workers -------------------------------------------------

/// The reserved name of the Stripe webhook listener preset.
pub const STRIPE: &str = "stripe";
/// Laravel Cashier's route.
pub const STRIPE_PATH: &str = "/stripe/webhook";
/// What `php artisan cashier:webhook` subscribes to. Stripe CLI 1.55+ refuses to
/// forward without an explicit list.
pub const STRIPE_EVENTS: &str = "customer.subscription.created,customer.subscription.updated,\
customer.subscription.deleted,customer.updated,customer.deleted,\
payment_method.automatically_updated,invoice.payment_action_required,invoice.payment_succeeded";

/// Where a worker's command comes from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "from")]
pub enum WorkerSource {
    /// `[workers]` in `paddock.toml`: needs repository approval.
    Repo,
    /// Typed by the user (`paddock worker add`).
    User { command: String },
    /// `stripe listen`, built by Paddock.
    Stripe { path: String, events: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerDef {
    #[serde(flatten)]
    pub source: WorkerSource,
    #[serde(default)]
    pub on: bool,
}

/// `custom-workers.json`: site -> name -> definition.
pub type CustomState = BTreeMap<String, BTreeMap<String, WorkerDef>>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CustomWorkerInfo {
    pub name: String,
    /// `paddock.toml`, `you` or `stripe`.
    pub source: String,
    pub command: String,
    pub on: bool,
    pub running: bool,
    #[serde(default)]
    pub needs_approval: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub log: String,
}

pub fn valid_worker_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 32
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// The webhook path and event list end up in `stripe`'s argv.
pub fn valid_stripe(path: &str, events: &str) -> Result<(), String> {
    let ok = |s: &str, extra: &str| {
        s.len() <= 2000
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    if !path.starts_with('/') || !ok(path, "/-_.~%?=&") {
        return Err(format!(
            "`{path}` isn't a webhook path like /stripe/webhook"
        ));
    }
    if events.is_empty() || events.starts_with('-') || !ok(events, "._,*") {
        return Err("events are a comma-separated list like invoice.paid,customer.updated".into());
    }
    Ok(())
}

pub fn custom_log_name(site: &str, name: &str) -> String {
    format!("{site}-worker-{name}.log")
}

// ---- what kind of worker a project needs -------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerKind {
    /// `php artisan queue:work`.
    Queue,
    /// `php artisan horizon` (laravel/horizon installed).
    Horizon,
    /// Official Laravel Go/Rust: `laravel dev` already runs the worker.
    Official,
    /// No artisan: nothing to supervise.
    None,
}

impl WorkerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            WorkerKind::Queue => "queue:work",
            WorkerKind::Horizon => "horizon",
            WorkerKind::Official => "laravel dev",
            WorkerKind::None => "none",
        }
    }
}

/// Whether a composer.json `require`/`require-dev` names `package`.
pub fn composer_requires(composer_json: &str, package: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(composer_json) else {
        return false;
    };
    ["require", "require-dev"]
        .iter()
        .any(|k| v.get(k).and_then(|r| r.get(package)).is_some())
}

/// Horizon needs the package declared *and* installed, or `php artisan horizon`
/// is "command not defined".
pub fn horizon_installed(project: &Path) -> bool {
    std::fs::read_to_string(project.join("composer.json"))
        .map(|t| composer_requires(&t, "laravel/horizon"))
        .unwrap_or(false)
        && project.join("vendor/laravel/horizon").is_dir()
}

/// `runtime` is the site's runtime/adapter name (`laravel-go`, `laravel-rust`,
/// an Octane server, `fpm`...).
pub fn detect_kind(project: &Path, runtime: Option<&str>) -> WorkerKind {
    if official_name(runtime).is_some() {
        return WorkerKind::Official;
    }
    if !project.join("artisan").is_file() {
        return WorkerKind::None;
    }
    if horizon_installed(project) {
        WorkerKind::Horizon
    } else {
        WorkerKind::Queue
    }
}

/// `laravel-go` / `laravel-rust` when the site's runtime is one of those
/// adapters. A site's runtime is stored as `adapter:<name>`; the bare name is
/// accepted too.
pub fn official_name(runtime: Option<&str>) -> Option<&str> {
    let r = runtime?;
    let n = r.strip_prefix(crate::adapter::RUNTIME_PREFIX).unwrap_or(r);
    matches!(n, "laravel-go" | "laravel-rust").then_some(n)
}

/// What the official frameworks' docs say about restarting workers, for status
/// output. Verified against laravel.com/go/docs/deployment (documents both
/// `./app queue:work` and `./app queue:restart`) and /rust/docs/deployment
/// (documents `queue:work` only, "restart your workers on every deploy").
pub fn official_hint(runtime: &str) -> &'static str {
    match official_name(Some(runtime)).unwrap_or("") {
        "laravel-go" => "`laravel dev` runs the worker; in production `./app queue:work`, then `./app queue:restart` after a deploy",
        _ => "`laravel dev` runs the worker; in production `./<binary> queue:work`, restarted on every deploy",
    }
}

// ---- failed jobs -------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FailedJob {
    pub id: String,
    pub connection: String,
    pub queue: String,
    pub class: String,
    pub failed_at: String,
}

/// Parse `queue:failed` output: `--json` when present, else the text forms —
/// the one-line-per-job format (`<date> <time> <id> <connection>@<queue>
/// <class>`) and the older box table (`| id | connection | queue | class | date |`).
pub fn parse_failed(out: &str) -> Vec<FailedJob> {
    let t = out.trim();
    if t.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Vec<FailedJob>>(t) {
            return v;
        }
    }
    let mut jobs = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        if line.starts_with('|') {
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            if cells.len() >= 5 && cells[0] != "ID" && !cells[0].is_empty() {
                jobs.push(FailedJob {
                    id: cells[0].into(),
                    connection: cells[1].into(),
                    queue: cells[2].into(),
                    class: cells[3].into(),
                    failed_at: cells[4].into(),
                });
            }
            continue;
        }
        let f: Vec<&str> = line.split_whitespace().collect();
        // date time id connection@queue class...
        if f.len() >= 5 && f[0].len() == 10 && f[0].as_bytes()[4] == b'-' && f[3].contains('@') {
            let (conn, queue) = f[3].split_once('@').unwrap_or((f[3], ""));
            jobs.push(FailedJob {
                id: f[2].into(),
                connection: conn.into(),
                queue: queue.into(),
                class: f[4..].join(" "),
                failed_at: format!("{} {}", f[0], f[1]),
            });
        }
    }
    jobs
}

// ---- scheduler ------------------------------------------------------------------

/// Time from `now` to the next minute boundary (a full minute when `now` is
/// exactly on one — the boundary you are standing on has already been taken).
pub fn until_next_minute(now: DateTime<Utc>) -> Duration {
    let into = Duration::new(
        now.timestamp().rem_euclid(60) as u64,
        now.timestamp_subsec_nanos().min(999_999_999),
    );
    Duration::from_secs(60) - into
}

/// The minute index (`unix / 60`) of `now`.
pub fn minute_of(now: DateTime<Utc>) -> i64 {
    now.timestamp().div_euclid(60)
}

/// A tick is due when `now` is in a later minute than the last one handled —
/// robust to a timer that fires a few ms early (same minute: not due) or a
/// laptop that slept (several minutes later: due once, never a catch-up burst).
pub fn tick_due(now: DateTime<Utc>, last_minute: Option<i64>) -> bool {
    last_minute.is_none_or(|m| minute_of(now) > m)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Start,
    /// A run is still going: skip this minute (no overlap).
    SkipOverlap,
    /// The running one outlived the hard timeout: kill it (the next tick starts).
    Kill,
}

/// What a tick does given how long the current run (if any) has been going.
pub fn decide(running_for: Option<Duration>, timeout: Duration) -> Decision {
    match running_for {
        None => Decision::Start,
        Some(d) if d >= timeout => Decision::Kill,
        Some(_) => Decision::SkipOverlap,
    }
}

pub const TAIL_LINES: usize = 40;
pub const TAIL_BYTES: usize = 8 * 1024;

/// The last [`TAIL_LINES`] lines / [`TAIL_BYTES`] of `text`, ANSI stripped —
/// the ring buffer persisted with the run record.
pub fn tail_of(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text
        .lines()
        .map(strip_ansi)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.len() > TAIL_LINES {
        lines.drain(..lines.len() - TAIL_LINES);
    }
    let mut total = 0usize;
    let mut keep = 0usize;
    for l in lines.iter().rev() {
        total += l.len() + 1;
        if total > TAIL_BYTES {
            break;
        }
        keep += 1;
    }
    let skip = lines.len() - keep;
    let mut out: Vec<String> = lines.split_off(skip);
    for l in out.iter_mut() {
        if l.len() > 500 {
            let mut cut = 500;
            while !l.is_char_boundary(cut) {
                cut -= 1;
            }
            l.truncate(cut);
        }
    }
    out
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' && it.peek() == Some(&'[') {
            for n in it.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleTask {
    pub expression: String,
    pub command: String,
    #[serde(default)]
    pub next_due: Option<String>,
}

/// Parse `schedule:list --json`; falls back to the text table
/// (`  * * * * *  php artisan inspire .... Next Due: 54 seconds from now`).
pub fn parse_schedule_list(out: &str) -> Vec<ScheduleTask> {
    let t = out.trim();
    if t.starts_with('[') {
        if let Ok(serde_json::Value::Array(items)) = serde_json::from_str(t) {
            return items
                .iter()
                .map(|i| {
                    let s = |k: &str| i.get(k).and_then(|v| v.as_str()).map(str::to_string);
                    ScheduleTask {
                        expression: s("expression").unwrap_or_default(),
                        command: s("command").unwrap_or_default(),
                        next_due: s("next_due_date_human").or_else(|| s("next_due_date")),
                    }
                })
                .collect();
        }
    }
    let mut tasks = Vec::new();
    for line in out.lines() {
        let line = strip_ansi(line);
        let line = line.trim();
        let Some((left, right)) = line.split_once("Next Due:") else {
            continue;
        };
        // Five cron fields (or `1s`-style sub-minute), then the command, then dots.
        let f: Vec<&str> = left.split_whitespace().collect();
        if f.len() < 6 {
            continue;
        }
        let command = f[5..]
            .iter()
            .take_while(|w| !w.chars().all(|c| c == '.'))
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        tasks.push(ScheduleTask {
            expression: f[..5].join(" "),
            command,
            next_due: Some(right.trim().to_string()),
        });
    }
    tasks
}

// ---- IPC-facing status -----------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueueInfo {
    pub site: String,
    pub enabled: bool,
    /// `queue:work` | `horizon` | `laravel dev` | `none`.
    pub kind: String,
    /// `always` | `lazy`.
    pub mode: String,
    pub running: bool,
    #[serde(default)]
    pub pid: Option<u32>,
    /// Lazy mode, stopped for want of traffic (not a fault).
    #[serde(default)]
    pub idle: bool,
    /// Crashed too many times in a row; waiting for `paddock queue restart`.
    #[serde(default)]
    pub gave_up: bool,
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub restarts: u32,
    #[serde(default)]
    pub watch: bool,
    /// Unix seconds the current process started.
    #[serde(default)]
    pub started: Option<i64>,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub detail: Option<String>,
    /// For Laravel Go/Rust: who runs the worker, and how to restart it.
    #[serde(default)]
    pub managed_by: Option<String>,
    pub log: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    /// Unix seconds when the run started.
    pub at: i64,
    pub exit: Option<i32>,
    pub duration_ms: u64,
    /// `ok` | `failed` | `timeout` | `error` (could not start).
    pub status: String,
    #[serde(default)]
    pub tail: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduleInfo {
    pub site: String,
    pub enabled: bool,
    pub running: bool,
    pub timeout_secs: u64,
    #[serde(default)]
    pub runs: u64,
    /// Minutes skipped because the previous run was still going.
    #[serde(default)]
    pub skipped: u64,
    #[serde(default)]
    pub last: Option<RunRecord>,
    /// Unix seconds of the next tick.
    #[serde(default)]
    pub next_run: Option<i64>,
    #[serde(default)]
    pub detail: Option<String>,
}

// ---- persisted state ----------------------------------------------------------------

/// `state/queue.json`: which sites have a supervised worker.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueueState {
    #[serde(default)]
    pub enabled: Vec<String>,
}

/// `state/schedule.json`: per-site enabled flag and last run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduleState {
    #[serde(default)]
    pub sites: BTreeMap<String, ScheduleSiteState>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduleSiteState {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub runs: u64,
    #[serde(default)]
    pub skipped: u64,
    #[serde(default)]
    pub last: Option<RunRecord>,
}

pub fn load_json<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> T {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Atomic write (temp + rename), 0600.
pub fn save_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp: PathBuf = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(value).unwrap_or_default())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path)
}

// ---- WordPress cron ----------------------------------------------------------

/// `wp cron event list --format=json` as scheduler tasks (hook, recurrence,
/// relative due time). PHP deprecation notices can precede the JSON on stdout,
/// so the first line that starts a JSON array is the one parsed.
pub fn parse_wp_cron_events(out: &str) -> Vec<ScheduleTask> {
    let Some(line) = out.lines().map(str::trim).find(|l| l.starts_with('[')) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str(line) else {
        return Vec::new();
    };
    items
        .iter()
        .map(|i| {
            let s = |k: &str| i.get(k).and_then(|v| v.as_str()).map(str::to_string);
            ScheduleTask {
                expression: s("recurrence").unwrap_or_default(),
                command: s("hook").unwrap_or_default(),
                next_due: s("next_run_relative").or_else(|| s("next_run_gmt")),
            }
        })
        .collect()
}

/// What the per-minute tick runs for a WordPress site: `wp cron event run
/// --due-now` when wp-cli is installed, else `php wp-cron.php` (the file WP's
/// own pseudo-cron requests). `(program, args, cwd)`; the caller puts the site's
/// PHP first on `PATH` for the wp-cli case.
pub fn wp_tick_command(
    layout: &crate::wordpress::Layout,
    php: &Path,
    wp_cli: Option<&Path>,
) -> (PathBuf, Vec<String>, PathBuf) {
    match wp_cli {
        Some(wp) => (
            wp.to_path_buf(),
            vec![
                "cron".into(),
                "event".into(),
                "run".into(),
                "--due-now".into(),
                format!("--path={}", layout.core.display()),
            ],
            layout.core.clone(),
        ),
        None => (
            php.to_path_buf(),
            vec!["wp-cron.php".into()],
            layout.core.clone(),
        ),
    }
}

/// `wp cron event list` arguments for the Cron monitor's task list.
pub fn wp_list_args(layout: &crate::wordpress::Layout) -> Vec<String> {
    vec![
        "cron".into(),
        "event".into(),
        "list".into(),
        "--fields=hook,recurrence,next_run_relative".into(),
        "--format=json".into(),
        format!("--path={}", layout.core.display()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    const FAILED_JSON: &str = r#"[{"id":"c2d80d0a-8687-4028-b9a9-1640277043b3","connection":"database","queue":"emails","class":"App\\Jobs\\Boom","failed_at":"2026-12-02 23:13:00"},{"id":"8f3c62fa-509a-487a-8af7-b617626bade9","connection":"database","queue":"default","class":"App\\Jobs\\Boom","failed_at":"2026-12-02 23:13:00"}]"#;
    // Verbatim `php artisan queue:failed --no-ansi` from Laravel 13.45 (leading blank line).
    const FAILED_TEXT: &str = "\n 2026-12-02 23:13:00 c2d80d0a-8687-4028-b9a9-1640277043b3 database@emails App\\Jobs\\Boom \n 2026-12-02 23:13:00 8f3c62fa-509a-487a-8af7-b617626bade9 database@default App\\Jobs\\Boom \n\n";
    const SCHED_JSON: &str = r#"[{"expression":"* * * * *","command":"php artisan inspire","description":null,"next_due_date":"2026-12-02 23:14:00 +00:00","next_due_date_human":"28 seconds from now","timezone":"UTC","has_mutex":false,"repeat_seconds":null,"environments":[],"on_one_server":false}]"#;

    fn at(h: u32, m: u32, s: u32, ms: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 2, h, m, s).unwrap()
            + chrono::Duration::milliseconds(ms as i64)
    }

    #[test]
    fn minute_alignment() {
        assert_eq!(until_next_minute(at(10, 0, 0, 0)), Duration::from_secs(60));
        assert_eq!(until_next_minute(at(10, 0, 59, 0)), Duration::from_secs(1));
        assert_eq!(
            until_next_minute(at(10, 0, 30, 250)),
            Duration::from_millis(29_750)
        );
        assert_eq!(
            until_next_minute(at(10, 59, 59, 999)),
            Duration::from_millis(1)
        );
    }

    #[test]
    fn ticks_fire_once_per_minute_even_if_the_timer_is_early_or_slept() {
        let m = minute_of(at(10, 0, 0, 0));
        assert!(tick_due(at(10, 0, 0, 5), None));
        assert!(!tick_due(at(10, 0, 59, 990), Some(m)), "same minute");
        assert!(tick_due(at(10, 1, 0, 1), Some(m)));
        assert!(
            tick_due(at(10, 40, 0, 0), Some(m)),
            "after sleep: due, once"
        );
        assert!(!tick_due(
            at(10, 40, 1, 0),
            Some(minute_of(at(10, 40, 0, 0)))
        ));
    }

    #[test]
    fn overlap_and_timeout_decisions() {
        let t = Duration::from_secs(300);
        assert_eq!(decide(None, t), Decision::Start);
        assert_eq!(
            decide(Some(Duration::from_secs(61)), t),
            Decision::SkipOverlap
        );
        assert_eq!(
            decide(Some(Duration::from_secs(299)), t),
            Decision::SkipOverlap
        );
        assert_eq!(decide(Some(t), t), Decision::Kill);
        assert_eq!(decide(Some(Duration::from_secs(900)), t), Decision::Kill);
    }

    #[test]
    fn config_defaults_and_args() {
        let s = QueueSettings::from_spec(None).unwrap();
        assert_eq!(s.mode, QueueMode::Always);
        assert_eq!(
            s.work_args(),
            [
                "artisan",
                "queue:work",
                "--tries=3",
                "--sleep=3",
                "--max-time=3600"
            ]
        );
        let spec: crate::spec::SiteSpec = toml::from_str(
            "[queue]\nmode = \"lazy\"\ntries = 5\nsleep = 1\nqueues = [\"default\", \"emails\"]\ntimeout = 90\nmax_time = 0\nconnection = \"redis\"\nwatch = false\nidle_minutes = 2\n[schedule]\ntimeout_secs = 120\n",
        )
        .unwrap();
        let s = QueueSettings::from_spec(spec.queue.as_ref()).unwrap();
        assert_eq!(s.mode, QueueMode::Lazy);
        assert!(!s.watch);
        assert_eq!(s.idle, Duration::from_secs(120));
        assert_eq!(
            s.work_args(),
            [
                "artisan",
                "queue:work",
                "redis",
                "--tries=5",
                "--sleep=1",
                "--queue=default,emails",
                "--timeout=90"
            ]
        );
        assert_eq!(spec.schedule.unwrap().timeout_secs, Some(120));
    }

    #[test]
    fn bad_config_is_an_error_not_a_default() {
        let bad = QueueSpec {
            mode: Some("sometimes".into()),
            ..Default::default()
        };
        assert!(QueueSettings::from_spec(Some(&bad)).is_err());
        let bad = QueueSpec {
            queues: vec!["a b; rm -rf".into()],
            ..Default::default()
        };
        assert!(QueueSettings::from_spec(Some(&bad)).is_err());
        assert!(toml::from_str::<crate::spec::SiteSpec>("[queue]\nbogus = 1\n").is_err());
    }

    #[test]
    fn failed_jobs_parse_from_json_and_text() {
        let j = parse_failed(FAILED_JSON);
        assert_eq!(j.len(), 2);
        assert_eq!(j[0].queue, "emails");
        assert_eq!(j[1].class, "App\\Jobs\\Boom");
        let t = parse_failed(FAILED_TEXT);
        assert_eq!(t, j);
        assert!(parse_failed("\n  INFO  No failed jobs found.  \n").is_empty());
        let table = "+------+------------+-------+-----------------+---------------------+\n| ID   | Connection | Queue | Class           | Failed At           |\n+------+------------+-------+-----------------+---------------------+\n| 7    | redis      | mail  | App\\Jobs\\Send   | 2020-01-01 00:00:00 |\n+------+------------+-------+-----------------+---------------------+\n";
        let p = parse_failed(table);
        assert_eq!(p.len(), 1);
        assert_eq!(
            (
                p[0].id.as_str(),
                p[0].connection.as_str(),
                p[0].queue.as_str()
            ),
            ("7", "redis", "mail")
        );
    }

    #[test]
    fn schedule_list_parses_json_and_text() {
        let j = parse_schedule_list(SCHED_JSON);
        assert_eq!(j[0].expression, "* * * * *");
        assert_eq!(j[0].command, "php artisan inspire");
        assert_eq!(j[0].next_due.as_deref(), Some("28 seconds from now"));
        let t = parse_schedule_list("\n  * * * * *  php artisan inspire ........ Next Due: 54 seconds from now\n  0 3 * * *  php artisan backup:run .... Next Due: 5 hours from now\n");
        assert_eq!(t.len(), 2);
        assert_eq!(t[1].command, "php artisan backup:run");
        assert_eq!(t[0].next_due.as_deref(), Some("54 seconds from now"));
    }

    #[test]
    fn tail_is_bounded_and_clean() {
        let text: String = (0..100)
            .map(|i| format!("\u{1b}[32mline {i}\u{1b}[0m\r\n"))
            .collect();
        let t = tail_of(&text);
        assert_eq!(t.len(), TAIL_LINES);
        assert_eq!(t.last().unwrap(), "line 99");
        let big = "x".repeat(2000);
        let t = tail_of(&format!("{big}\n{big}\n"));
        assert!(t.iter().all(|l| l.len() <= 500));
    }

    #[test]
    fn kind_detection() {
        let d = std::env::temp_dir().join(format!("paddock-kind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(detect_kind(&d, None), WorkerKind::None);
        std::fs::write(d.join("artisan"), "").unwrap();
        assert_eq!(detect_kind(&d, None), WorkerKind::Queue);
        std::fs::write(
            d.join("composer.json"),
            r#"{"require":{"laravel/horizon":"^5"}}"#,
        )
        .unwrap();
        assert_eq!(
            detect_kind(&d, None),
            WorkerKind::Queue,
            "declared but not installed"
        );
        std::fs::create_dir_all(d.join("vendor/laravel/horizon")).unwrap();
        assert_eq!(detect_kind(&d, Some("fpm")), WorkerKind::Horizon);
        assert_eq!(detect_kind(&d, Some("laravel-go")), WorkerKind::Official);
        assert_eq!(
            detect_kind(&d, Some("adapter:laravel-rust")),
            WorkerKind::Official
        );
        assert_eq!(
            detect_kind(&d, Some("adapter:goravel")),
            WorkerKind::Horizon
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn spec_cache_notices_edits() {
        let d = std::env::temp_dir().join(format!("paddock-speccache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("paddock.toml"), "[queue]\ntries = 2\n").unwrap();
        assert_eq!(load_specs_cached(&d).unwrap().0.unwrap().tries, Some(2));
        std::fs::write(d.join("paddock.toml"), "[queue]\ntries = 77\n").unwrap();
        assert_eq!(load_specs_cached(&d).unwrap().0.unwrap().tries, Some(77));
        std::fs::write(d.join("paddock.toml"), "[queue\n").unwrap();
        assert!(load_specs_cached(&d).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn state_round_trips() {
        let d = std::env::temp_dir().join(format!("paddock-wstate-{}", std::process::id()));
        let p = d.join("schedule.json");
        let mut s = ScheduleState::default();
        s.sites.insert(
            "a".into(),
            ScheduleSiteState {
                enabled: true,
                runs: 2,
                skipped: 1,
                last: Some(RunRecord {
                    at: 5,
                    exit: Some(0),
                    duration_ms: 9,
                    status: "ok".into(),
                    tail: vec!["hi".into()],
                }),
            },
        );
        save_json(&p, &s).unwrap();
        let back: ScheduleState = load_json(&p);
        assert_eq!(back.sites["a"].last.as_ref().unwrap().tail, ["hi"]);
        assert_eq!(
            load_json::<ScheduleState>(&d.join("nope.json")).sites.len(),
            0
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn wp_cron_events_parse_past_php_notices() {
        let out = "Deprecated: noise in x.php on line 9\n[{\"hook\":\"wp_version_check\",\"recurrence\":\"12 hours\",\"next_run_relative\":\"3 hours 2 mins\"},{\"hook\":\"my_job\",\"recurrence\":\"Non-repeating\",\"next_run_relative\":\"now\"}]\n";
        let t = parse_wp_cron_events(out);
        assert_eq!(t.len(), 2);
        assert_eq!(
            (
                t[0].command.as_str(),
                t[0].expression.as_str(),
                t[0].next_due.as_deref()
            ),
            ("wp_version_check", "12 hours", Some("3 hours 2 mins"))
        );
        assert!(parse_wp_cron_events("Error: nope").is_empty());
    }

    #[test]
    fn wp_tick_uses_wp_cli_when_present_else_wp_cron_php() {
        let d = std::env::temp_dir().join(format!("pdk-wpt-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("wp-config.php"), "<?php").unwrap();
        let l = crate::wordpress::detect(&d).unwrap();
        let (prog, args, cwd) = wp_tick_command(&l, Path::new("/php"), Some(Path::new("/bin/wp")));
        assert_eq!(
            (prog, args[..4].join(" "), cwd),
            (
                PathBuf::from("/bin/wp"),
                "cron event run --due-now".to_string(),
                d.clone()
            )
        );
        let (prog, args, _) = wp_tick_command(&l, Path::new("/php"), None);
        assert_eq!(
            (prog, args),
            (PathBuf::from("/php"), vec!["wp-cron.php".to_string()])
        );
    }
}
