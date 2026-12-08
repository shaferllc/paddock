//! Supervised Laravel queue workers (`php artisan queue:work`) and Horizon
//! (`php artisan horizon`), one per opted-in site, run with the site's own PHP.
//!
//! Same shape as [`crate::appserver`]: own process group, crash backoff that
//! gives up after [`MAX_FAILURES`], a recorded-pgid file so a SIGKILLed daemon's
//! workers are reaped by the next one, and a source fingerprint (shared with the
//! Octane watcher) that restarts the worker when code changes — a worker holds
//! the application in memory exactly like an Octane worker does.
//!
//! Differences that matter:
//! * A restart is *graceful*: SIGTERM lets `queue:work` finish its current job
//!   (Horizon gets `horizon:terminate`), and the process is only SIGKILLed after
//!   [`STOP_GRACE`]. Killing a worker mid-job loses the job's progress.
//! * The new process starts only once the old one has exited, so two workers
//!   never briefly run the same job.
//! * "Lazy" mode runs the worker only while the site is being visited, judged by
//!   the mtime of its per-site access log (appended on every request), so the
//!   proxy needs no hook.
//!
//! State lives in this module (not the registry): the registry lock is taken
//! only to read the site list, never across spawning or waiting.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use paddock_core::workers::{
    detect_kind, load_json, load_specs_cached, save_json, FailedJob, QueueInfo, QueueMode,
    QueueSettings, QueueState, WorkerKind,
};
use tokio::process::{Child, Command};

use crate::appserver::{classify, fingerprint, Tick};

const BACKOFF: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];
const MAX_FAILURES: u32 = 5;
/// A run this long counts as healthy and clears the failure count.
const HEALTHY_AFTER: Duration = Duration::from_secs(30);
/// How long a worker told to stop gets to finish its job before SIGKILL.
const STOP_GRACE: Duration = Duration::from_secs(60);
/// How long a site's detected kind is trusted (a `composer require` of Horizon
/// shows up within this).
const KIND_TTL: Duration = Duration::from_secs(10);
/// How often the watcher runs.
const TICK: Duration = Duration::from_secs(2);

/// A site as the supervisors see it: name, project root, PHP, runtime.
#[derive(Clone, Debug)]
pub struct Target {
    pub name: String,
    pub path: PathBuf,
    pub php_bin: PathBuf,
    pub runtime: Option<String>,
}

impl From<(String, PathBuf, PathBuf, Option<String>)> for Target {
    fn from((name, path, php_bin, runtime): (String, PathBuf, PathBuf, Option<String>)) -> Self {
        Target {
            name,
            path,
            php_bin,
            runtime,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Dirs {
    pub state: PathBuf,
    pub logs: PathBuf,
    pub run: PathBuf,
}

impl Dirs {
    pub fn from_home() -> Self {
        let p = |r: paddock_core::error::Result<PathBuf>| {
            r.unwrap_or_else(|_| PathBuf::from("/dev/null"))
        };
        Dirs {
            state: p(paddock_core::paths::state_dir(None)),
            logs: p(paddock_core::paths::logs_dir(None)),
            run: p(paddock_core::paths::runtime_dir(None)),
        }
    }
    fn state_file(&self) -> PathBuf {
        self.state.join("queue.json")
    }
    fn groups_file(&self) -> PathBuf {
        self.run.join("queue-groups")
    }
    pub fn log(&self, site: &str) -> PathBuf {
        self.logs.join(format!("{site}-queue.log"))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Then {
    /// Start again once it has exited (a restart).
    Respawn,
    /// Forget it once it has exited (off, idle, or the site went away).
    Remove,
}

struct Worker {
    kind: WorkerKind,
    settings: QueueSettings,
    php_bin: PathBuf,
    project: PathBuf,
    child: Option<Child>,
    pgid: Option<u32>,
    started: Instant,
    started_unix: Option<i64>,
    failures: u32,
    retry_at: Option<Instant>,
    detail: Option<String>,
    restarts: u32,
    fingerprint: Option<u64>,
    dirty: bool,
    gave_up: bool,
    stop: Option<(Instant, Then)>,
    killed: bool,
}

pub struct Manager {
    dirs: Dirs,
    enabled: BTreeSet<String>,
    workers: BTreeMap<String, Worker>,
    kinds: BTreeMap<String, (Instant, WorkerKind)>,
    /// Sites stopped for want of traffic, for status.
    idle: BTreeSet<String>,
    recorded: Vec<u32>,
}

fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Manager {
    pub fn new(dirs: Dirs) -> Self {
        let st: QueueState = load_json(&dirs.state_file());
        Manager {
            dirs,
            enabled: st.enabled.into_iter().collect(),
            workers: BTreeMap::new(),
            kinds: BTreeMap::new(),
            idle: BTreeSet::new(),
            recorded: Vec::new(),
        }
    }

    /// Reap workers recorded by a previous (SIGKILLed) daemon.
    pub fn kill_orphans(dirs: &Dirs) {
        let path = dirs.groups_file();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        for pgid in text.lines().filter_map(|l| l.trim().parse::<u32>().ok()) {
            tracing::info!(pgid, "killing orphaned queue worker from a previous daemon");
            crate::proc::signal_group(pgid, "-KILL");
        }
        let _ = std::fs::remove_file(&path);
    }

    fn save(&self) {
        let st = QueueState {
            enabled: self.enabled.iter().cloned().collect(),
        };
        if let Err(e) = save_json(&self.dirs.state_file(), &st) {
            tracing::warn!(error = %e, "could not save queue state");
        }
    }

    fn record_groups(&mut self) {
        let live: Vec<u32> = self.workers.values().filter_map(|w| w.pgid).collect();
        if live == self.recorded {
            return;
        }
        let path = self.dirs.groups_file();
        let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new("/tmp")));
        let body = live
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let _ = std::fs::write(path, body);
        self.recorded = live;
    }

    pub fn is_enabled(&self, site: &str) -> bool {
        self.enabled.contains(site)
    }

    pub fn set_enabled(&mut self, site: &str, on: bool) {
        let changed = if on {
            self.enabled.insert(site.to_string())
        } else {
            self.enabled.remove(site)
        };
        if changed {
            self.save();
        }
        // `on` again clears an earlier give-up, but never bounces a healthy worker.
        if on && self.workers.get(site).is_some_and(|w| w.gave_up) {
            self.restart(site);
        }
    }

    /// Daemon exit: ask every worker to finish and stop. Their groups stay in
    /// the groups file, so a worker that ignores TERM is reaped on next start.
    pub fn shutdown(&mut self) {
        for w in self.workers.values_mut() {
            if w.child.is_some() && w.stop.is_none() {
                if let Some(pgid) = w.pgid {
                    crate::proc::signal_group(pgid, "-TERM");
                }
            }
        }
    }

    /// `paddock queue restart`: graceful restart, clearing any give-up state.
    pub fn restart(&mut self, site: &str) -> bool {
        match self.workers.get_mut(site) {
            Some(w) => {
                w.failures = 0;
                w.gave_up = false;
                w.retry_at = None;
                if w.child.is_some() {
                    w.begin_stop(Then::Respawn);
                } else {
                    w.detail = Some("restarting…".into());
                }
                true
            }
            None => false,
        }
    }

    fn kind_of(&mut self, t: &Target) -> WorkerKind {
        if let Some((at, k)) = self.kinds.get(&t.name) {
            if at.elapsed() < KIND_TTL {
                return *k;
            }
        }
        let k = detect_kind(&t.path, t.runtime.as_deref());
        self.kinds.insert(t.name.clone(), (Instant::now(), k));
        k
    }

    /// Sites to fingerprint this tick (running, watching), with project root.
    pub fn watch_targets(&self) -> Vec<(String, PathBuf)> {
        self.workers
            .iter()
            .filter(|(_, w)| w.settings.watch && w.child.is_some() && w.stop.is_none())
            .map(|(s, w)| (s.clone(), w.project.clone()))
            .collect()
    }

    /// One supervision pass.
    pub fn tick(&mut self, targets: &[Target], scans: &[(String, u64)]) {
        let by_name: BTreeMap<&str, &Target> =
            targets.iter().map(|t| (t.name.as_str(), t)).collect();

        // Workers whose site is off, gone, or no longer a worker-capable project.
        let stale: Vec<String> = self
            .workers
            .keys()
            .filter(|s| !self.enabled.contains(*s) || !by_name.contains_key(s.as_str()))
            .cloned()
            .collect();
        for s in stale {
            if let Some(w) = self.workers.get_mut(&s) {
                if w.stop.is_none() {
                    w.begin_stop(Then::Remove);
                }
            }
        }

        for s in self.enabled.clone() {
            let Some(t) = by_name.get(s.as_str()).map(|t| (*t).clone()) else {
                continue;
            };
            let kind = self.kind_of(&t);
            if matches!(kind, WorkerKind::None | WorkerKind::Official) {
                continue;
            }
            let (settings, cfg_err) = settings_for(&t.path);
            let wanted = match settings.mode {
                QueueMode::Always => true,
                QueueMode::Lazy => visited_within(&self.dirs.log_of_access(&s), settings.idle),
            };
            match self.workers.get_mut(&s) {
                None if wanted => {
                    self.idle.remove(&s);
                    let mut w = Worker::new(kind, settings, &t);
                    w.detail = cfg_err;
                    w.spawn(&s, &self.dirs);
                    self.workers.insert(s.clone(), w);
                }
                None => {
                    self.idle.insert(s.clone());
                }
                Some(w) => {
                    if !wanted && w.stop.is_none() && w.child.is_some() {
                        self.idle.insert(s.clone());
                        w.begin_stop(Then::Remove);
                    } else if w.stop.is_none()
                        && (w.php_bin != t.php_bin || w.project != t.path || w.kind != kind)
                    {
                        w.php_bin = t.php_bin.clone();
                        w.project = t.path.clone();
                        w.kind = kind;
                        w.begin_stop(Then::Respawn);
                    } else if w.stop.is_none() {
                        w.settings = settings;
                    }
                }
            }
        }

        let sites: Vec<String> = self.workers.keys().cloned().collect();
        for s in sites {
            let dirs = self.dirs.clone();
            let remove = {
                let w = self.workers.get_mut(&s).expect("listed");
                w.supervise(&s, &dirs, scans)
            };
            if remove {
                self.workers.remove(&s);
            }
        }
        self.record_groups();
    }

    /// Status for one target, whether or not a worker exists.
    pub fn info(&mut self, t: &Target) -> Option<QueueInfo> {
        let kind = self.kind_of(t);
        if kind == WorkerKind::None {
            return None;
        }
        let enabled = self.enabled.contains(&t.name);
        let (settings, _) = settings_for(&t.path);
        let mut info = QueueInfo {
            site: t.name.clone(),
            enabled,
            kind: kind.as_str().into(),
            mode: match settings.mode {
                QueueMode::Always => "always",
                QueueMode::Lazy => "lazy",
            }
            .into(),
            watch: settings.watch,
            command: format!("php {}", settings.work_args().join(" ")),
            log: self.dirs.log(&t.name).to_string_lossy().into_owned(),
            ..Default::default()
        };
        if kind == WorkerKind::Official {
            let rt = t.runtime.as_deref().unwrap_or("");
            info.managed_by = Some(paddock_core::workers::official_hint(rt).into());
            info.mode = "managed".into();
            info.command = "laravel dev".into();
            return Some(info);
        }
        if kind == WorkerKind::Horizon {
            info.command = "php artisan horizon".into();
        }
        if let Some(w) = self.workers.get_mut(&t.name) {
            info.running = w.child.is_some() && w.stop.is_none();
            info.pid = w.child.as_ref().and_then(|c| c.id());
            info.gave_up = w.gave_up;
            info.failures = w.failures;
            info.restarts = w.restarts;
            info.started = w.started_unix.filter(|_| w.child.is_some());
            info.detail = w.detail.clone();
        } else if enabled && self.idle.contains(&t.name) {
            info.idle = true;
            info.detail = Some("lazy: stopped until the site is visited".into());
        }
        Some(info)
    }
}

impl Dirs {
    /// The per-site access log the proxy appends to on every request.
    fn log_of_access(&self, site: &str) -> PathBuf {
        self.logs.join(format!("{site}.log"))
    }
}

fn visited_within(access_log: &Path, window: Duration) -> bool {
    std::fs::metadata(access_log)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map(|age| age <= window)
        .unwrap_or(false)
}

fn settings_for(project: &Path) -> (QueueSettings, Option<String>) {
    match load_specs_cached(project).and_then(|(q, _)| QueueSettings::from_spec(q.as_ref())) {
        Ok(s) => (s, None),
        Err(e) => (
            QueueSettings::from_spec(None).expect("defaults are valid"),
            Some(format!("{e} (using defaults)")),
        ),
    }
}

pub(crate) fn backoff_for(failures: u32) -> Duration {
    BACKOFF[(failures.max(1) as usize - 1).min(BACKOFF.len() - 1)]
}

impl Worker {
    fn new(kind: WorkerKind, settings: QueueSettings, t: &Target) -> Self {
        Worker {
            kind,
            settings,
            php_bin: t.php_bin.clone(),
            project: t.path.clone(),
            child: None,
            pgid: None,
            started: Instant::now(),
            started_unix: None,
            failures: 0,
            retry_at: None,
            detail: None,
            restarts: 0,
            fingerprint: None,
            dirty: false,
            gave_up: false,
            stop: None,
            killed: false,
        }
    }

    fn args(&self) -> Vec<String> {
        match self.kind {
            WorkerKind::Horizon => vec!["artisan".into(), "horizon".into()],
            _ => self.settings.work_args(),
        }
    }

    fn spawn(&mut self, site: &str, dirs: &Dirs) {
        let log = open_log(&dirs.log(site));
        let mut cmd = Command::new(&self.php_bin);
        cmd.args(self.args())
            .current_dir(&self.project)
            .env("DUMPS_HOST", "127.0.0.1")
            .env("DUMPS_PORT", crate::dumps::port().to_string())
            .env("DUMPS_ENABLED", "1")
            .stdin(std::process::Stdio::null())
            .stdout(
                log.try_clone()
                    .map(std::process::Stdio::from)
                    .unwrap_or_else(|_| std::process::Stdio::null()),
            )
            .stderr(std::process::Stdio::from(log))
            .kill_on_drop(true);
        crate::proc::own_group(&mut cmd);
        match cmd.spawn() {
            Ok(child) => {
                self.pgid = child.id();
                self.child = Some(child);
                self.started = Instant::now();
                self.started_unix = Some(now_unix());
                self.retry_at = None;
                self.killed = false;
                tracing::info!(site, kind = self.kind.as_str(), "queue worker started");
            }
            Err(e) => {
                self.record_failure(format!("could not start: {e}"));
                tracing::warn!(site, error = %e, "queue worker failed to start");
            }
        }
    }

    fn record_failure(&mut self, why: String) {
        self.failures += 1;
        if self.failures >= MAX_FAILURES {
            self.gave_up = true;
            self.detail = Some(format!(
                "{why} — failed {} times, giving up. Fix it, then `paddock queue restart`.",
                self.failures
            ));
        } else {
            self.detail = Some(format!("{why} — restarting"));
            self.retry_at = Some(Instant::now() + backoff_for(self.failures));
        }
    }

    /// Ask the worker to finish up and exit: SIGTERM the group for `queue:work`;
    /// Horizon is asked through its own `horizon:terminate`.
    fn begin_stop(&mut self, then: Then) {
        self.stop = Some((Instant::now(), then));
        self.dirty = false;
        self.fingerprint = None;
        self.detail = Some(if then == Then::Respawn {
            "restarting…".into()
        } else {
            "stopping…".into()
        });
        if self.child.is_none() {
            return;
        }
        if self.kind == WorkerKind::Horizon {
            let (php, project) = (self.php_bin.clone(), self.project.clone());
            std::thread::spawn(move || {
                let _ = std::process::Command::new(php)
                    .args(["artisan", "horizon:terminate"])
                    .current_dir(project)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            });
        } else if let Some(pgid) = self.pgid {
            crate::proc::signal_group(pgid, "-TERM");
        }
    }

    /// Returns true when this worker should be forgotten.
    fn supervise(&mut self, site: &str, dirs: &Dirs, scans: &[(String, u64)]) -> bool {
        // Reap.
        let mut exited = None;
        if let Some(c) = self.child.as_mut() {
            match c.try_wait() {
                Ok(None) => {}
                Ok(Some(st)) => exited = Some(st.to_string()),
                Err(e) => exited = Some(format!("unwaitable: {e}")),
            }
        }
        if let Some(status) = exited {
            let ran = self.started.elapsed();
            self.child = None;
            self.pgid = None;
            if self.stop.is_none() {
                if ran >= HEALTHY_AFTER {
                    // Normal `--max-time` recycle or a late crash: not a backoff case.
                    self.failures = 0;
                    self.detail = Some(format!("exited ({status}) — restarting"));
                    self.retry_at = None;
                } else {
                    self.record_failure(format!("exited ({status})"));
                }
            }
        }

        match self.stop {
            Some((at, then)) => {
                if self.child.is_none() {
                    self.stop = None;
                    return match then {
                        Then::Remove => true,
                        Then::Respawn => {
                            self.restarts += 1;
                            self.failures = 0;
                            self.spawn(site, dirs);
                            false
                        }
                    };
                }
                if at.elapsed() >= STOP_GRACE && !self.killed {
                    self.killed = true;
                    if let Some(pgid) = self.pgid {
                        tracing::warn!(site, "queue worker ignored SIGTERM — killing");
                        crate::proc::signal_group(pgid, "-KILL");
                    }
                }
                return false;
            }
            None => {}
        }

        if self.child.is_none() {
            if self.gave_up || self.retry_at.map(|t| Instant::now() < t).unwrap_or(false) {
                return false;
            }
            self.spawn(site, dirs);
            return false;
        }
        if self.failures > 0 && self.started.elapsed() >= HEALTHY_AFTER {
            self.failures = 0;
            self.detail = None;
        }

        if self.settings.watch {
            if let Some((_, fp)) = scans.iter().find(|(n, _)| n == site) {
                match classify(self.fingerprint, *fp, self.dirty, false) {
                    Tick::Baseline => self.fingerprint = Some(*fp),
                    Tick::Changed => {
                        self.fingerprint = Some(*fp);
                        self.dirty = true;
                    }
                    Tick::Settled => {
                        tracing::info!(site, "code changed — restarting queue worker");
                        self.begin_stop(Then::Respawn);
                    }
                    Tick::Idle => {}
                }
            }
        }
        false
    }
}

pub(crate) fn open_log(path: &Path) -> std::fs::File {
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new("/tmp")));
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap_or_else(|_| {
            std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/null")
                .expect("null")
        })
}

// ---- global instance + daemon glue --------------------------------------------------

static MGR: OnceLock<Mutex<Manager>> = OnceLock::new();

fn mgr() -> std::sync::MutexGuard<'static, Manager> {
    MGR.get_or_init(|| Mutex::new(Manager::new(Dirs::from_home())))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// Call once at daemon startup, before anything spawns.
pub fn kill_orphans() {
    Manager::kill_orphans(&Dirs::from_home());
}

/// Stop every worker as the daemon exits. Without this they would outlive it:
/// each runs in its own process group and statics are never dropped.
pub fn shutdown() {
    mgr().shutdown();
}

async fn targets(state: &crate::server::DaemonState) -> Vec<Target> {
    state
        .registry
        .lock()
        .await
        .worker_targets()
        .into_iter()
        .map(Target::from)
        .collect()
}

async fn supervised(state: &crate::server::DaemonState) -> Vec<Target> {
    state
        .registry
        .lock()
        .await
        .supervised_targets()
        .into_iter()
        .map(Target::from)
        .collect()
}

pub fn is_enabled(site: &str) -> bool {
    mgr().is_enabled(site)
}

/// Switch without the artisan check `ctl` does; a non-Laravel site is skipped by the tick.
pub fn set_enabled(site: &str, on: bool) {
    mgr().set_enabled(site, on);
}

/// Statuses for every PHP site that could have a worker.
pub fn infos(targets: &[Target]) -> Vec<QueueInfo> {
    let mut m = mgr();
    targets.iter().filter_map(|t| m.info(t)).collect()
}

/// The daemon's supervision loop.
pub async fn watch(state: crate::server::DaemonState) {
    loop {
        tokio::time::sleep(TICK).await;
        let targets = supervised(&state).await;
        let watch = mgr().watch_targets();
        let scans = if watch.is_empty() {
            Vec::new()
        } else {
            tokio::task::spawn_blocking(move || {
                watch
                    .into_iter()
                    .map(|(s, p)| (s, fingerprint(&p)))
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default()
        };
        mgr().tick(&targets, &scans);
    }
}

fn find<'a>(targets: &'a [Target], site: &str) -> anyhow::Result<&'a Target> {
    targets
        .iter()
        .find(|t| t.name == site)
        .ok_or_else(|| anyhow::anyhow!("no site named `{site}`."))
}

/// `Request::QueueCtl`.
pub async fn ctl(
    state: &crate::server::DaemonState,
    site: &str,
    action: &str,
    args: &[String],
) -> paddock_core::ipc::Response {
    use paddock_core::ipc::Response;
    let site = site.to_lowercase();
    let res: anyhow::Result<String> = async {
        let t = find(&targets(state).await, &site)?.clone();
        let ts = supervised(state).await;
        let kind = detect_kind(&t.path, t.runtime.as_deref());
        match kind {
            WorkerKind::None => {
                anyhow::bail!("`{site}` has no `artisan` — queue workers are for Laravel projects.")
            }
            WorkerKind::Official => anyhow::bail!(
                "`{site}` is an official Laravel framework site: {} Paddock only reports it.",
                paddock_core::workers::official_hint(t.runtime.as_deref().unwrap_or(""))
            ),
            _ => {}
        }
        match action {
            "on" => {
                let mut m = mgr();
                m.set_enabled(&site, true);
                m.tick(&ts, &[]);
                Ok(format!("Queue worker on for `{site}` ({}).", kind.as_str()))
            }
            "off" => {
                let mut m = mgr();
                m.set_enabled(&site, false);
                m.tick(&ts, &[]);
                Ok(format!(
                    "Queue worker off for `{site}`; it finishes its current job first."
                ))
            }
            "restart" => {
                let mut m = mgr();
                if !m.is_enabled(&site) {
                    anyhow::bail!(
                        "`{site}` has no queue worker — `paddock queue on {site}` first."
                    );
                }
                if !m.restart(&site) {
                    m.tick(&ts, &[]);
                }
                Ok(format!(
                    "Queue worker for `{site}` restarting after its current job."
                ))
            }
            "retry" | "flush" => artisan_failed_op(&t, action, args).await,
            other => anyhow::bail!("unknown queue action `{other}`"),
        }
    }
    .await;
    match res {
        Ok(text) => Response::Message { text },
        Err(e) => Response::Error {
            message: format!("{e:#}"),
        },
    }
}

/// `Request::QueueFailed`.
pub async fn failed(state: &crate::server::DaemonState, site: &str) -> paddock_core::ipc::Response {
    use paddock_core::ipc::Response;
    let site = site.to_lowercase();
    let res: anyhow::Result<Vec<FailedJob>> = async {
        let ts = targets(state).await;
        let t = find(&ts, &site)?;
        need_artisan(t)?;
        list_failed(t).await
    }
    .await;
    match res {
        Ok(jobs) => Response::FailedJobs { jobs },
        Err(e) => Response::Error {
            message: format!("{e:#}"),
        },
    }
}

fn need_artisan(t: &Target) -> anyhow::Result<()> {
    match detect_kind(&t.path, t.runtime.as_deref()) {
        WorkerKind::None => anyhow::bail!("`{}` has no `artisan`.", t.name),
        WorkerKind::Official => anyhow::bail!(
            "`{}` is an official Laravel framework site; failed-job commands go through its own binary, which Paddock doesn't drive.",
            t.name
        ),
        _ => Ok(()),
    }
}

/// `queue:failed --json` (Laravel 12+), falling back to the text listing.
pub async fn list_failed(t: &Target) -> anyhow::Result<Vec<FailedJob>> {
    let (code, out) = artisan(
        &t.php_bin,
        &t.path,
        &["queue:failed", "--json", "--no-ansi"],
        Duration::from_secs(60),
    )
    .await?;
    if code == 0 && out.trim_start().starts_with('[') {
        return Ok(paddock_core::workers::parse_failed(&out));
    }
    let (code, out) = artisan(
        &t.php_bin,
        &t.path,
        &["queue:failed", "--no-ansi"],
        Duration::from_secs(60),
    )
    .await?;
    if code != 0 {
        anyhow::bail!("`queue:failed` exited {code}: {}", last_line(&out));
    }
    Ok(paddock_core::workers::parse_failed(&out))
}

async fn artisan_failed_op(t: &Target, action: &str, args: &[String]) -> anyhow::Result<String> {
    need_artisan(t)?;
    let mut a: Vec<String> = vec![if action == "retry" {
        "queue:retry"
    } else {
        "queue:flush"
    }
    .into()];
    if action == "retry" {
        let ids: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
        if ids.is_empty() && args.iter().any(|a| a.starts_with("--queue=")) {
            // `--queue` alone is "every failed job on that queue".
        } else if ids.is_empty() {
            a.push("all".into());
        } else {
            a.extend(ids.into_iter().cloned());
        }
    }
    a.extend(
        args.iter()
            .filter(|a| a.starts_with("--queue=") || a.starts_with("--hours="))
            .cloned(),
    );
    a.push("--no-ansi".into());
    let refs: Vec<&str> = a.iter().map(String::as_str).collect();
    let (code, out) = artisan(&t.php_bin, &t.path, &refs, Duration::from_secs(120)).await?;
    if code != 0 {
        anyhow::bail!("`artisan {}` exited {code}: {}", a[0], last_line(&out));
    }
    let msg = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Ok(if msg.is_empty() {
        format!("`{}` done.", a[0])
    } else {
        msg
    })
}

fn last_line(s: &str) -> String {
    s.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

/// Run `php artisan <args>` in `project`, capturing stdout+stderr, killed on
/// timeout. Never called with a lock held.
pub async fn artisan(
    php: &Path,
    project: &Path,
    args: &[&str],
    timeout: Duration,
) -> anyhow::Result<(i32, String)> {
    let mut cmd = Command::new(php);
    cmd.arg("artisan")
        .args(args)
        .current_dir(project)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "`artisan {}` timed out after {}s",
                args.first().unwrap_or(&""),
                timeout.as_secs()
            )
        })??;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.code().unwrap_or(-1), text))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Env {
        root: PathBuf,
        dirs: Dirs,
        target: Target,
    }

    fn env(name: &str, php_script: &str) -> Env {
        let root =
            std::env::temp_dir().join(format!("paddock-queue-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let project = root.join("proj");
        std::fs::create_dir_all(project.join("app")).unwrap();
        std::fs::write(project.join("artisan"), "").unwrap();
        let php = root.join("php");
        std::fs::write(&php, php_script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&php, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let dirs = Dirs {
            state: root.join("state"),
            logs: root.join("logs"),
            run: root.join("run"),
        };
        Env {
            target: Target {
                name: "app".into(),
                path: project,
                php_bin: php,
                runtime: None,
            },
            dirs,
            root,
        }
    }

    // A stand-in `php`: records its argv and idles like a worker would.
    const WORKER: &str = "#!/bin/sh\necho \"$@\" >> \"$(dirname \"$0\")/argv.log\"\ncase \"$2\" in horizon:terminate) exit 0;; esac\nexec sleep 300\n";

    async fn settle(m: &mut Manager, t: &Target, n: usize) {
        for _ in 0..n {
            m.tick(std::slice::from_ref(t), &[]);
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    fn argv(e: &Env) -> Vec<String> {
        std::fs::read_to_string(e.root.join("argv.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[tokio::test]
    async fn on_spawns_with_defaults_and_off_removes() {
        let e = env("on", WORKER);
        let mut m = Manager::new(e.dirs.clone());
        settle(&mut m, &e.target, 8).await;
        assert!(m.workers.is_empty(), "not enabled: nothing runs");
        m.set_enabled("app", true);
        settle(&mut m, &e.target, 8).await;
        let i = m.info(&e.target).unwrap();
        assert!(i.running && i.enabled);
        assert_eq!(i.kind, "queue:work");
        assert_eq!(
            argv(&e),
            ["artisan queue:work --tries=3 --sleep=3 --max-time=3600"]
        );
        // Persisted.
        assert!(Manager::new(e.dirs.clone()).is_enabled("app"));
        m.set_enabled("app", false);
        settle(&mut m, &e.target, 30).await;
        assert!(m.workers.is_empty());
        assert!(!m.info(&e.target).unwrap().running);
        let _ = std::fs::remove_dir_all(&e.root);
    }

    #[tokio::test]
    async fn shutdown_stops_workers_and_on_twice_does_not_bounce() {
        let e = env("shutdown", WORKER);
        let mut m = Manager::new(e.dirs.clone());
        m.set_enabled("app", true);
        settle(&mut m, &e.target, 8).await;
        let pid = m.info(&e.target).unwrap().pid.unwrap();
        m.set_enabled("app", true);
        settle(&mut m, &e.target, 8).await;
        assert_eq!(
            m.info(&e.target).unwrap().pid,
            Some(pid),
            "healthy worker untouched"
        );
        m.shutdown();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let w = m.workers.get_mut("app").unwrap();
        assert!(
            w.child.as_mut().unwrap().try_wait().unwrap().is_some(),
            "worker exited"
        );
        let _ = std::fs::remove_dir_all(&e.root);
    }

    #[tokio::test]
    async fn crash_backs_off_then_gives_up_and_restart_clears_it() {
        let e = env("crash", "#!/bin/sh\nexit 3\n");
        let mut m = Manager::new(e.dirs.clone());
        m.set_enabled("app", true);
        m.tick(std::slice::from_ref(&e.target), &[]);
        tokio::time::sleep(Duration::from_millis(300)).await;
        m.tick(std::slice::from_ref(&e.target), &[]);
        let i = m.info(&e.target).unwrap();
        assert!(!i.running);
        assert_eq!(i.failures, 1);
        assert!(i.detail.unwrap().contains("restarting"));
        // Not respawned before the backoff elapses.
        m.tick(std::slice::from_ref(&e.target), &[]);
        assert_eq!(m.info(&e.target).unwrap().failures, 1);
        // Force it to the brink.
        let w = m.workers.get_mut("app").unwrap();
        w.failures = MAX_FAILURES - 1;
        w.retry_at = None;
        m.tick(std::slice::from_ref(&e.target), &[]);
        tokio::time::sleep(Duration::from_millis(300)).await;
        m.tick(std::slice::from_ref(&e.target), &[]);
        let i = m.info(&e.target).unwrap();
        assert!(i.gave_up, "{i:?}");
        // Gave up: no more spawns.
        m.tick(std::slice::from_ref(&e.target), &[]);
        assert!(m.info(&e.target).unwrap().gave_up);
        assert!(m.restart("app"));
        let i = m.info(&e.target).unwrap();
        assert!(!i.gave_up);
        let _ = std::fs::remove_dir_all(&e.root);
    }

    #[tokio::test]
    async fn code_change_restarts_gracefully_after_the_old_one_exits() {
        let e = env("watch", WORKER);
        let mut m = Manager::new(e.dirs.clone());
        m.set_enabled("app", true);
        settle(&mut m, &e.target, 8).await;
        let pid1 = m.info(&e.target).unwrap().pid.unwrap();
        // baseline, change, settle.
        let scan = |n: u64| vec![("app".to_string(), n)];
        m.tick(std::slice::from_ref(&e.target), &scan(1));
        m.tick(std::slice::from_ref(&e.target), &scan(2));
        m.tick(std::slice::from_ref(&e.target), &scan(2));
        assert!(m.workers["app"].stop.is_some(), "restart requested");
        settle(&mut m, &e.target, 30).await;
        let i = m.info(&e.target).unwrap();
        assert!(i.running);
        assert_ne!(i.pid.unwrap(), pid1);
        assert_eq!(i.restarts, 1);
        assert_eq!(argv(&e).len(), 2);
        m.set_enabled("app", false);
        settle(&mut m, &e.target, 30).await;
        let _ = std::fs::remove_dir_all(&e.root);
    }

    #[tokio::test]
    async fn horizon_is_run_and_terminated_through_artisan() {
        let e = env("horizon", WORKER);
        std::fs::write(
            e.target.path.join("composer.json"),
            r#"{"require":{"laravel/horizon":"^5"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(e.target.path.join("vendor/laravel/horizon")).unwrap();
        let mut m = Manager::new(e.dirs.clone());
        m.set_enabled("app", true);
        settle(&mut m, &e.target, 8).await;
        assert_eq!(m.info(&e.target).unwrap().kind, "horizon");
        assert_eq!(argv(&e), ["artisan horizon"]);
        assert!(m.restart("app"));
        tokio::time::sleep(Duration::from_millis(500)).await;
        // horizon:terminate was invoked (our stub exits 0 without stopping the
        // "master"; a real master exits by itself). The grace timer, not SIGTERM,
        // is the fallback.
        assert!(argv(&e).contains(&"artisan horizon:terminate".to_string()));
        m.set_enabled("app", false);
        for w in m.workers.values() {
            if let Some(p) = w.pgid {
                crate::proc::signal_group(p, "-KILL");
            }
        }
        settle(&mut m, &e.target, 12).await;
        let _ = std::fs::remove_dir_all(&e.root);
    }

    #[tokio::test]
    async fn lazy_mode_follows_the_access_log() {
        let e = env("lazy", WORKER);
        std::fs::write(
            e.target.path.join("paddock.toml"),
            "[queue]\nmode = \"lazy\"\nidle_minutes = 1\n",
        )
        .unwrap();
        let mut m = Manager::new(e.dirs.clone());
        m.set_enabled("app", true);
        settle(&mut m, &e.target, 8).await;
        let i = m.info(&e.target).unwrap();
        assert!(!i.running && i.idle, "no traffic yet");
        std::fs::create_dir_all(&e.dirs.logs).unwrap();
        std::fs::write(e.dirs.logs.join("app.log"), "GET /").unwrap();
        settle(&mut m, &e.target, 8).await;
        assert!(m.info(&e.target).unwrap().running);
        // Traffic stops: age the log past the window.
        let old = SystemTime::now() - Duration::from_secs(600);
        std::fs::File::options()
            .write(true)
            .open(e.dirs.logs.join("app.log"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        settle(&mut m, &e.target, 30).await;
        assert!(m.info(&e.target).unwrap().idle);
        let _ = std::fs::remove_dir_all(&e.root);
    }

    #[test]
    fn official_frameworks_are_reported_not_supervised() {
        let e = env("official", WORKER);
        let mut t = e.target.clone();
        t.runtime = Some("adapter:laravel-go".into());
        let mut m = Manager::new(e.dirs.clone());
        let i = m.info(&t).unwrap();
        assert_eq!(i.kind, "laravel dev");
        assert!(i.managed_by.unwrap().contains("queue:restart"));
        let mut t = e.target.clone();
        t.runtime = Some("adapter:laravel-rust".into());
        m.kinds.clear();
        let hint = m.info(&t).unwrap().managed_by.unwrap();
        assert!(
            !hint.contains("queue:restart"),
            "the Rust docs don't document it"
        );
        let _ = std::fs::remove_dir_all(&e.root);
    }

    #[tokio::test]
    async fn artisan_helper_times_out_and_captures() {
        let e = env(
            "art",
            "#!/bin/sh\nif [ \"$2\" = slow ]; then sleep 5; fi\necho out; echo err >&2; exit 4\n",
        );
        let (code, out) = artisan(
            &e.target.php_bin,
            &e.target.path,
            &["x"],
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(code, 4);
        assert!(out.contains("out") && out.contains("err"));
        assert!(artisan(
            &e.target.php_bin,
            &e.target.path,
            &["slow"],
            Duration::from_millis(200)
        )
        .await
        .is_err());
        let _ = std::fs::remove_dir_all(&e.root);
    }

    /// Against a real Laravel app: `PADDOCK_STUB_APP=/path/to/app PADDOCK_STUB_PHP=/path/to/php
    /// cargo test -p paddockd real_laravel -- --ignored`. The app needs the jobs/failed_jobs
    /// tables and at least one failed job.
    #[tokio::test]
    #[ignore]
    async fn real_laravel_stub_app() {
        let (Ok(app), Ok(php)) = (
            std::env::var("PADDOCK_STUB_APP"),
            std::env::var("PADDOCK_STUB_PHP"),
        ) else {
            panic!("set PADDOCK_STUB_APP and PADDOCK_STUB_PHP");
        };
        let root = std::env::temp_dir().join(format!("paddock-real-{}", std::process::id()));
        let dirs = Dirs {
            state: root.join("state"),
            logs: root.join("logs"),
            run: root.join("run"),
        };
        let t = Target {
            name: "stub".into(),
            path: app.into(),
            php_bin: php.into(),
            runtime: None,
        };
        // Failed jobs through the real artisan.
        let jobs = list_failed(&t).await.unwrap();
        assert!(!jobs.is_empty(), "stub app should have failed jobs");
        let msg = artisan_failed_op(&t, "retry", &["--queue=emails".into()])
            .await
            .unwrap();
        eprintln!("retry: {msg}");
        // A real worker: spawn, then restart on a code change.
        let mut m = Manager::new(dirs.clone());
        m.set_enabled("stub", true);
        settle(&mut m, &t, 3).await;
        let i = m.info(&t).unwrap();
        assert!(i.running, "{i:?}");
        let pid = i.pid.unwrap();
        m.tick(std::slice::from_ref(&t), &[("stub".into(), 1)]);
        m.tick(std::slice::from_ref(&t), &[("stub".into(), 2)]);
        m.tick(std::slice::from_ref(&t), &[("stub".into(), 2)]);
        settle(&mut m, &t, 40).await;
        let i = m.info(&t).unwrap();
        assert!(
            i.running && i.pid.unwrap() != pid && i.restarts == 1,
            "{i:?}"
        );
        m.set_enabled("stub", false);
        settle(&mut m, &t, 40).await;
        assert!(m.workers.is_empty());
        eprintln!(
            "{}",
            std::fs::read_to_string(dirs.log("stub")).unwrap_or_default()
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
