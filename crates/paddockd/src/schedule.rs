//! The per-site Laravel scheduler: `php artisan schedule:run` once a minute for
//! every site that opted in — what the cron line from the Laravel docs does in
//! production.
//!
//! * **Aligned**: ticks fire on wall-clock minute boundaries
//!   ([`paddock_core::workers::until_next_minute`]), not "60s after the last
//!   one", so `everyMinute()` tasks run at :00 like they would under cron.
//! * **No overlap**: a tick that finds the previous `schedule:run` still going
//!   skips (and counts the skip) instead of stacking another.
//! * **Hard timeout**: a run is killed (whole process group) after the
//!   configured limit (`[schedule] timeout_secs`, default 300).
//! * **Recorded**: last start, exit code, duration, status and an output tail are
//!   persisted to `~/.paddock/state/schedule.json`, so `paddock schedule status`
//!   and `paddock doctor` can answer "did it run?" after a daemon restart.
//!
//! `schedule:list` is run on demand for `status`; it is never cached.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use paddock_core::workers::{
    decide, load_json, load_specs_cached, minute_of, parse_schedule_list, save_json, tail_of,
    tick_due, until_next_minute, Decision, RunRecord, ScheduleInfo, ScheduleState,
    DEFAULT_SCHEDULE_TIMEOUT,
};
use tokio::process::Command;

use crate::queue::{Dirs, Target};

/// Extra time past the timeout before a tick force-kills a run its own task
/// failed to stop (a safety net, not the normal path).
const KILL_SLACK: Duration = Duration::from_secs(10);

struct Running {
    started: Instant,
    pgid: Option<u32>,
}

pub struct Manager {
    dirs: Dirs,
    state: ScheduleState,
    running: BTreeMap<String, Running>,
}

fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Manager {
    pub fn new(dirs: Dirs) -> Self {
        let state = load_json(&dirs.state.join("schedule.json"));
        Manager {
            dirs,
            state,
            running: BTreeMap::new(),
        }
    }

    fn save(&self) {
        if let Err(e) = save_json(&self.dirs.state.join("schedule.json"), &self.state) {
            tracing::warn!(error = %e, "could not save scheduler state");
        }
    }

    pub fn set_enabled(&mut self, site: &str, on: bool) {
        let s = self.state.sites.entry(site.to_string()).or_default();
        if s.enabled != on {
            s.enabled = on;
            self.save();
        }
    }

    pub fn enabled_sites(&self) -> Vec<String> {
        self.state
            .sites
            .iter()
            .filter(|(_, s)| s.enabled)
            .map(|(n, _)| n.clone())
            .collect()
    }

    pub fn info(&self, t: &Target) -> Option<ScheduleInfo> {
        if paddock_core::workers::official_name(t.runtime.as_deref()).is_some() {
            return None;
        }
        // Laravel's artisan, or WordPress's cron.
        if !t.path.join("artisan").is_file() && paddock_core::wordpress::detect(&t.path).is_none() {
            return None;
        }
        let s = self.state.sites.get(&t.name);
        let enabled = s.map(|s| s.enabled).unwrap_or(false);
        let (timeout, detail) = timeout_for(&t.path);
        Some(ScheduleInfo {
            site: t.name.clone(),
            enabled,
            running: self.running.contains_key(&t.name),
            timeout_secs: timeout.as_secs(),
            runs: s.map(|s| s.runs).unwrap_or(0),
            skipped: s.map(|s| s.skipped).unwrap_or(0),
            last: s.and_then(|s| s.last.clone()),
            next_run: enabled.then(|| (minute_of(chrono::Utc::now()) + 1) * 60),
            detail,
        })
    }

    /// One tick for `t`: start a run, skip, or kill-then-skip a stuck one.
    /// Returns the command to run when a run should start.
    fn begin(
        &mut self,
        t: &Target,
        manual: bool,
    ) -> Result<Option<(Duration, PathBuf, PathBuf)>, String> {
        let (timeout, _) = timeout_for(&t.path);
        let running_for = self.running.get(&t.name).map(|r| r.started.elapsed());
        let d = decide(running_for, timeout + KILL_SLACK);
        if d != Decision::Start {
            if d == Decision::Kill {
                if let Some(pgid) = self.running.get(&t.name).and_then(|r| r.pgid) {
                    tracing::warn!(site = %t.name, "schedule run outlived its timeout — killing");
                    crate::proc::signal_group(pgid, "-KILL");
                }
            }
            if manual {
                return Err(format!("`{}`'s scheduler is already running.", t.name));
            }
            let s = self.state.sites.entry(t.name.clone()).or_default();
            s.skipped += 1;
            self.save();
            return Ok(None);
        }
        self.running.insert(
            t.name.clone(),
            Running {
                started: Instant::now(),
                pgid: None,
            },
        );
        Ok(Some((timeout, t.php_bin.clone(), t.path.clone())))
    }

    fn finish(&mut self, site: &str, rec: RunRecord) {
        self.running.remove(site);
        let s = self.state.sites.entry(site.to_string()).or_default();
        s.runs += 1;
        s.last = Some(rec);
        self.save();
    }
}

fn timeout_for(project: &Path) -> (Duration, Option<String>) {
    match load_specs_cached(project) {
        Ok((_, sched)) => (
            Duration::from_secs(
                sched
                    .and_then(|s| s.timeout_secs)
                    .filter(|t| *t > 0)
                    .unwrap_or(DEFAULT_SCHEDULE_TIMEOUT),
            ),
            None,
        ),
        Err(e) => (
            Duration::from_secs(DEFAULT_SCHEDULE_TIMEOUT),
            Some(format!("{e} (using defaults)")),
        ),
    }
}

/// The process one tick runs: `php artisan schedule:run`, or for WordPress
/// (no `artisan`) wp-cli's `cron event run --due-now` / `php wp-cron.php`.
fn tick_command(php: &Path, project: &Path) -> Command {
    let wp = if project.join("artisan").is_file() {
        None
    } else {
        paddock_core::wordpress::detect(project)
    };
    let Some(layout) = wp else {
        let mut cmd = Command::new(php);
        cmd.args(["artisan", "schedule:run", "--no-ansi"])
            .current_dir(project);
        return cmd;
    };
    let wp_cli = paddock_core::tools::which("wp");
    let (program, args, cwd) =
        paddock_core::workers::wp_tick_command(&layout, php, wp_cli.as_deref());
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(cwd);
    put_php_first(&mut cmd, php);
    cmd
}

/// wp-cli is a phar with `#!/usr/bin/env php`: the site's PHP must be the first on PATH.
fn put_php_first(cmd: &mut Command, php: &Path) {
    if let Some(dir) = php.parent().filter(|d| !d.as_os_str().is_empty()) {
        let mut paths = vec![dir.to_path_buf()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
    }
}

/// Run one `schedule:run`, recording the result. Owns the child; the
/// manager lock is held only to read/write bookkeeping.
async fn run_once(
    m: &'static Mutex<Manager>,
    site: String,
    php: PathBuf,
    project: PathBuf,
    timeout: Duration,
    dirs: Dirs,
    manual: bool,
) {
    let at = now_unix();
    let started = Instant::now();
    let out_path = dirs.state.join(format!("schedule-{site}.out"));
    let _ = std::fs::create_dir_all(&dirs.state);
    let out = std::fs::File::create(&out_path);
    let mut rec = RunRecord {
        at,
        ..Default::default()
    };
    let spawned = out.and_then(|f| {
        let f2 = f.try_clone()?;
        let mut cmd = tick_command(&php, &project);
        cmd.env("DUMPS_HOST", "127.0.0.1")
            .env("DUMPS_PORT", crate::dumps::port().to_string())
            .env("DUMPS_ENABLED", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(f))
            .stderr(std::process::Stdio::from(f2))
            .kill_on_drop(true);
        crate::proc::own_group(&mut cmd);
        cmd.spawn()
    });
    match spawned {
        Err(e) => {
            rec.status = "error".into();
            rec.tail = vec![format!("could not start: {e}")];
        }
        Ok(mut child) => {
            let pgid = child.id();
            if let Some(r) = lock(m).running.get_mut(&site) {
                r.pgid = pgid;
            }
            match tokio::time::timeout(timeout, child.wait()).await {
                Ok(Ok(st)) => {
                    rec.exit = st.code();
                    rec.status = if st.success() { "ok" } else { "failed" }.into();
                }
                Ok(Err(e)) => {
                    rec.status = "error".into();
                    rec.tail = vec![format!("wait failed: {e}")];
                }
                Err(_) => {
                    if let Some(p) = pgid {
                        crate::proc::signal_group(p, "-KILL");
                    }
                    let _ = child.kill().await;
                    rec.status = "timeout".into();
                }
            }
        }
    }
    rec.duration_ms = started.elapsed().as_millis() as u64;
    let text = std::fs::read_to_string(&out_path).unwrap_or_default();
    let mut tail = tail_of(&text);
    // wp-cli's own phar prints PHP deprecations on every run under a new PHP; they bury the real output.
    tail.retain(|l| !(l.contains("Deprecated:") && l.contains("phar://")));
    if rec.status == "timeout" {
        tail.push(format!(
            "killed: still running after {}s",
            timeout.as_secs()
        ));
    }
    if !tail.is_empty() {
        rec.tail = tail;
    }
    // Keep a plain log too, for `tail -f`.
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dirs.logs.join(format!("{site}-schedule.log")))
    {
        use std::io::Write;
        let _ = writeln!(
            f,
            "[{}] {} exit={:?} {}ms",
            chrono::Local::now().format("%F %T"),
            rec.status,
            rec.exit,
            rec.duration_ms
        );
        for l in &rec.tail {
            let _ = writeln!(f, "  {l}");
        }
    }
    let _ = std::fs::remove_file(&out_path);
    crate::cron::record_scheduler(&site, &rec, manual);
    lock(m).finish(&site, rec);
}

static MGR: OnceLock<Mutex<Manager>> = OnceLock::new();

fn global() -> &'static Mutex<Manager> {
    MGR.get_or_init(|| Mutex::new(Manager::new(Dirs::from_home())))
}

fn lock(m: &'static Mutex<Manager>) -> std::sync::MutexGuard<'static, Manager> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Start a run for `t` now (tick or `run-now`), spawning its task.
fn launch(m: &'static Mutex<Manager>, t: &Target, manual: bool) -> Result<bool, String> {
    let (begin, dirs) = {
        let mut g = lock(m);
        (g.begin(t, manual)?, g.dirs.clone())
    };
    let Some((timeout, php, project)) = begin else {
        return Ok(false);
    };
    tokio::spawn(run_once(
        m,
        t.name.clone(),
        php,
        project,
        timeout,
        dirs,
        manual,
    ));
    Ok(true)
}

/// Daemon exit: a `schedule:run` in flight is killed (it is short-lived and the
/// next daemon's ticks start fresh), so it can't outlive us.
pub fn shutdown() {
    let g = lock(global());
    for r in g.running.values() {
        if let Some(pgid) = r.pgid {
            crate::proc::signal_group(pgid, "-KILL");
        }
    }
}

pub fn is_enabled(site: &str) -> bool {
    lock(global()).enabled_sites().iter().any(|s| s == site)
}

pub fn set_enabled(site: &str, on: bool) {
    lock(global()).set_enabled(site, on);
}

pub fn infos(targets: &[Target]) -> Vec<ScheduleInfo> {
    let g = lock(global());
    targets.iter().filter_map(|t| g.info(t)).collect()
}

/// The daemon's loop: tick on each wall-clock minute.
pub async fn watch(state: crate::server::DaemonState) {
    tokio::spawn(feed(state.clone()));
    // Start "already ticked" for the current minute: a daemon started at :30
    // waits for :00 rather than running immediately.
    let mut last = Some(minute_of(chrono::Utc::now()));
    loop {
        tokio::time::sleep(until_next_minute(chrono::Utc::now())).await;
        let now = chrono::Utc::now();
        if !tick_due(now, last) {
            // Timer fired a hair early; the next sleep is the remaining sliver.
            tokio::time::sleep(Duration::from_millis(5)).await;
            continue;
        }
        last = Some(minute_of(now));
        let enabled = lock(global()).enabled_sites();
        if enabled.is_empty() {
            continue;
        }
        let targets: Vec<Target> = state
            .registry
            .lock()
            .await
            .supervised_targets()
            .into_iter()
            .map(Target::from)
            .collect();
        for t in targets.iter().filter(|t| enabled.contains(&t.name)) {
            if let Err(e) = launch(global(), t, false) {
                tracing::warn!(site = %t.name, "schedule tick: {e}");
            }
        }
    }
}

/// `Request::ScheduleCtl`.
pub async fn ctl(
    state: &crate::server::DaemonState,
    site: &str,
    action: &str,
) -> paddock_core::ipc::Response {
    use paddock_core::ipc::Response;
    let site = site.to_lowercase();
    let res: anyhow::Result<String> = async {
        let t = target(state, &site).await?;
        if lock(global()).info(&t).is_none() {
            anyhow::bail!(
                "`{site}` has no `artisan` scheduler or WordPress cron Paddock can run (official Laravel Go/Rust sites aren't driven; their docs use a cron entry for `schedule:run`)."
            );
        }
        match action {
            "on" => {
                lock(global()).set_enabled(&site, true);
                Ok(format!("Scheduler on for `{site}`: `schedule:run` every minute, on the minute."))
            }
            "off" => {
                lock(global()).set_enabled(&site, false);
                Ok(format!("Scheduler off for `{site}`."))
            }
            "run-now" => {
                launch(global(), &t, true).map_err(|e| anyhow::anyhow!(e))?;
                Ok(format!("`schedule:run` started for `{site}`."))
            }
            other => anyhow::bail!("unknown schedule action `{other}`"),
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

async fn target(state: &crate::server::DaemonState, site: &str) -> anyhow::Result<Target> {
    state
        .registry
        .lock()
        .await
        .worker_targets()
        .into_iter()
        .map(Target::from)
        .find(|t| t.name == site)
        .ok_or_else(|| anyhow::anyhow!("no site named `{site}`."))
}

/// A fresh `schedule:list` for `t`: its tasks, or why they could not be listed.
async fn list_tasks(t: &Target) -> (Vec<paddock_core::workers::ScheduleTask>, Option<String>) {
    let timeout = Duration::from_secs(30);
    if !t.path.join("artisan").is_file() {
        if let Some(layout) = paddock_core::wordpress::detect(&t.path) {
            return list_wp_tasks(t, &layout, timeout).await;
        }
    }
    let mut list = crate::queue::artisan(
        &t.php_bin,
        &t.path,
        &["schedule:list", "--json", "--no-ansi"],
        timeout,
    )
    .await;
    if !matches!(&list, Ok((0, out)) if out.trim_start().starts_with('[')) {
        list = crate::queue::artisan(
            &t.php_bin,
            &t.path,
            &["schedule:list", "--no-ansi"],
            timeout,
        )
        .await;
    }
    match list {
        Ok((0, out)) => (parse_schedule_list(&out), None),
        Ok((code, out)) => (
            Vec::new(),
            Some(format!(
                "schedule:list exited {code}: {}",
                out.lines()
                    .rev()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("")
            )),
        ),
        Err(e) => (Vec::new(), Some(format!("{e:#}"))),
    }
}

/// A WordPress site's scheduled events, from `wp cron event list`.
async fn list_wp_tasks(
    t: &Target,
    layout: &paddock_core::wordpress::Layout,
    timeout: Duration,
) -> (Vec<paddock_core::workers::ScheduleTask>, Option<String>) {
    let Some(wp) = paddock_core::tools::which("wp") else {
        return (Vec::new(), Some("wp-cli is not installed, so WordPress's event list is unavailable (cron itself still runs through wp-cron.php)".into()));
    };
    let mut cmd = Command::new(wp);
    cmd.args(paddock_core::workers::wp_list_args(layout))
        .current_dir(&layout.core)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    put_php_first(&mut cmd, &t.php_bin);
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => (
            paddock_core::workers::parse_wp_cron_events(&String::from_utf8_lossy(&out.stdout)),
            None,
        ),
        Ok(Ok(out)) => (
            Vec::new(),
            Some(format!(
                "wp cron event list exited {}: {}",
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stderr)
                    .lines()
                    .rev()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("")
            )),
        ),
        Ok(Err(e)) => (Vec::new(), Some(format!("{e}"))),
        Err(_) => (Vec::new(), Some("wp cron event list timed out".into())),
    }
}

/// Feeds the cron monitor (`/cron`): publishes every site's scheduler state, does
/// the page's token-gated run-now / refresh-tasks requests, and keeps each enabled
/// site's `schedule:list` fresh (on first sight, then every ten minutes).
async fn feed(state: crate::server::DaemonState) {
    let mut listed: BTreeMap<String, Instant> = BTreeMap::new();
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let targets: Vec<Target> = state
            .registry
            .lock()
            .await
            .worker_targets()
            .into_iter()
            .map(Target::from)
            .collect();
        let infos = infos(&targets);
        crate::cron::publish(infos.clone());
        let mut refresh: Vec<String> = Vec::new();
        for (site, run) in crate::cron::take_requests() {
            let Some(t) = targets.iter().find(|t| t.name == site) else {
                continue;
            };
            if run {
                match launch(global(), t, true) {
                    Ok(_) => crate::cron::note(&site, "run started".into()),
                    Err(e) => crate::cron::note(&site, e),
                }
            }
            refresh.push(site);
        }
        // One slow `schedule:list` per pass, so a big site list never stalls the feed.
        let stale = |site: &str| {
            listed
                .get(site)
                .is_none_or(|at| at.elapsed() > Duration::from_secs(600))
        };
        let due = refresh.into_iter().next().or_else(|| {
            infos
                .iter()
                .find(|i| i.enabled && stale(&i.site))
                .map(|i| i.site.clone())
        });
        if let Some(t) = due.and_then(|s| targets.iter().find(|t| t.name == s)) {
            listed.insert(t.name.clone(), Instant::now());
            let (tasks, err) = list_tasks(t).await;
            crate::cron::publish_tasks(&t.name, tasks, err);
        }
    }
}

/// `Request::ScheduleDetail`: the record plus a fresh `schedule:list`.
pub async fn detail(state: &crate::server::DaemonState, site: &str) -> paddock_core::ipc::Response {
    use paddock_core::ipc::Response;
    let site = site.to_lowercase();
    let t = match target(state, &site).await {
        Ok(t) => t,
        Err(e) => {
            return Response::Error {
                message: format!("{e:#}"),
            }
        }
    };
    let Some(info) = lock(global()).info(&t) else {
        return Response::Error {
            message: format!("`{site}` has no `artisan` or WordPress cron Paddock can run."),
        };
    };
    let (tasks, list_error) = list_tasks(&t).await;
    Response::ScheduleDetail {
        info,
        tasks,
        list_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str, php: &str, toml: Option<&str>) -> (PathBuf, Dirs, Target) {
        let root =
            std::env::temp_dir().join(format!("paddock-sched-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let project = root.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("artisan"), "").unwrap();
        if let Some(t) = toml {
            std::fs::write(project.join("paddock.toml"), t).unwrap();
        }
        let phpbin = root.join("php");
        std::fs::write(&phpbin, php).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&phpbin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let dirs = Dirs {
            state: root.join("state"),
            logs: root.join("logs"),
            run: root.join("run"),
        };
        let t = Target {
            name: "app".into(),
            path: project,
            php_bin: phpbin,
            runtime: None,
        };
        (root, dirs, t)
    }

    fn leak(dirs: &Dirs) -> &'static Mutex<Manager> {
        Box::leak(Box::new(Mutex::new(Manager::new(dirs.clone()))))
    }

    async fn wait_idle(m: &'static Mutex<Manager>) {
        for _ in 0..100 {
            if lock(m).running.is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("run never finished");
    }

    #[tokio::test]
    async fn records_exit_duration_and_output_tail() {
        let (root, dirs, t) = setup(
            "ok",
            "#!/bin/sh\necho \"Running [inspire]\"\necho oops >&2\nexit 2\n",
            None,
        );
        let m = leak(&dirs);
        assert!(launch(m, &t, true).unwrap());
        wait_idle(m).await;
        let info = lock(m).info(&t).unwrap();
        let last = info.last.unwrap();
        assert_eq!(last.exit, Some(2));
        assert_eq!(last.status, "failed");
        assert!(
            last.tail.iter().any(|l| l.contains("Running [inspire]"))
                && last.tail.iter().any(|l| l == "oops")
        );
        assert_eq!(info.runs, 1);
        // Persisted across a "restart".
        let again = Manager::new(dirs.clone());
        assert_eq!(again.info(&t).unwrap().last.unwrap().exit, Some(2));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn overlapping_ticks_skip_and_timeouts_kill() {
        let (root, dirs, t) = setup(
            "slow",
            "#!/bin/sh\necho started\nexec sleep 60\n",
            Some("[schedule]\ntimeout_secs = 1\n"),
        );
        let m = leak(&dirs);
        assert!(launch(m, &t, false).unwrap());
        // The next tick lands while it is running: skipped, not stacked.
        assert!(!launch(m, &t, false).unwrap());
        assert!(
            launch(m, &t, true).is_err(),
            "manual run refuses to overlap too"
        );
        assert_eq!(lock(m).info(&t).unwrap().skipped, 1);
        assert!(lock(m).info(&t).unwrap().running);
        wait_idle(m).await;
        let info = lock(m).info(&t).unwrap();
        let last = info.last.unwrap();
        assert_eq!(last.status, "timeout");
        assert!(
            last.duration_ms >= 900 && last.duration_ms < 10_000,
            "{}",
            last.duration_ms
        );
        assert!(last.tail.last().unwrap().contains("killed"));
        assert_eq!(info.timeout_secs, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn enabling_is_persisted_and_unsupported_sites_have_no_info() {
        let (root, dirs, mut t) = setup("en", "#!/bin/sh\nexit 0\n", None);
        let mut m = Manager::new(dirs.clone());
        assert!(!m.info(&t).unwrap().enabled);
        m.set_enabled("app", true);
        assert!(m.info(&t).unwrap().next_run.is_some());
        assert_eq!(Manager::new(dirs).enabled_sites(), ["app"]);
        t.runtime = Some("adapter:laravel-go".into());
        assert!(m.info(&t).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
