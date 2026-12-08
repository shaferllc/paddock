//! Custom supervised workers per site: `[workers]` from `paddock.toml`, commands
//! the user typed, and the Stripe webhook listener. Same supervision shape as
//! [`crate::queue`]: own process group, crash backoff, recorded pgids.
//!
//! A `[workers]` command is repository code, so it is spawned (and respawned)
//! only while the repository is approved exactly as it is now. The daemon reads
//! the approvals file; only the CLI writes it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use paddock_core::repo::printable;
use paddock_core::workers::{
    custom_log_name, load_json, save_json, valid_stripe, valid_worker_name, CustomState,
    CustomWorkerInfo, WorkerDef, WorkerSource, STRIPE,
};
use tokio::process::{Child, Command};

use crate::queue::{backoff_for, open_log, Dirs, Target};

const MAX_FAILURES: u32 = 5;
const HEALTHY_AFTER: Duration = Duration::from_secs(30);
const STOP_GRACE: Duration = Duration::from_secs(10);
/// How often an unapproved worker re-checks (the check runs git).
const APPROVAL_RETRY: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_secs(2);

/// What is run: a shell line, or an argv Paddock built itself.
#[derive(Clone, Debug, PartialEq)]
enum Run {
    Shell(String),
    Argv(Vec<String>),
}

impl Run {
    fn display(&self) -> String {
        match self {
            Run::Shell(s) => s.clone(),
            Run::Argv(a) => a.join(" "),
        }
    }
}

#[derive(Default)]
struct Worker {
    run: Option<Run>,
    child: Option<Child>,
    pgid: Option<u32>,
    started: Option<Instant>,
    failures: u32,
    retry_at: Option<Instant>,
    stopping: Option<Instant>,
    needs_approval: bool,
    detail: Option<String>,
}

struct Manager {
    dirs: Dirs,
    trust: PathBuf,
    state: CustomState,
    workers: BTreeMap<(String, String), Worker>,
}

/// A site and the URL local processes reach it on.
type Site = (Target, String);

impl Manager {
    fn new(dirs: Dirs, trust: PathBuf) -> Self {
        let state = load_json(&dirs.state.join("custom-workers.json"));
        Manager {
            dirs,
            trust,
            state,
            workers: BTreeMap::new(),
        }
    }

    fn save(&self) -> Result<(), String> {
        save_json(&self.dirs.state.join("custom-workers.json"), &self.state)
            .map_err(|e| format!("could not save worker state: {e}"))
    }

    fn groups(dirs: &Dirs) -> PathBuf {
        dirs.run.join("custom-worker-groups")
    }

    fn record_groups(&self) {
        let body: Vec<String> = self
            .workers
            .values()
            .filter_map(|w| w.pgid.map(|p| p.to_string()))
            .collect();
        let _ = std::fs::create_dir_all(&self.dirs.run);
        let _ = std::fs::write(Self::groups(&self.dirs), body.join("\n"));
    }

    fn command(def: &WorkerDef, name: &str, site: &Site) -> Result<Run, String> {
        match &def.source {
            WorkerSource::User { command } => Ok(Run::Shell(command.clone())),
            WorkerSource::Repo => paddock_core::repo::load_spec(&site.0.path)?
                .workers
                .get(name)
                .map(|c| Run::Shell(c.clone()))
                .ok_or_else(|| format!("paddock.toml has no worker `{name}`")),
            WorkerSource::Stripe { path, events } => {
                let mut a: Vec<String> = vec![
                    "stripe".into(),
                    "listen".into(),
                    "--forward-to".into(),
                    format!("{}{path}", site.1),
                    "--events".into(),
                    events.clone(),
                ];
                // The local CA is not one the Stripe CLI knows.
                if site.1.starts_with("https://") {
                    a.push("--skip-verify".into());
                }
                Ok(Run::Argv(a))
            }
        }
    }

    fn tick(&mut self, sites: &[Site]) {
        let mut wanted: BTreeMap<(String, String), (WorkerDef, Site)> = BTreeMap::new();
        for (site, defs) in &self.state {
            let Some(s) = sites.iter().find(|s| &s.0.name == site) else {
                continue;
            };
            for (name, def) in defs.iter().filter(|(_, d)| d.on) {
                wanted.insert((site.clone(), name.clone()), (def.clone(), s.clone()));
            }
        }
        for key in wanted.keys() {
            self.workers.entry(key.clone()).or_default();
        }

        let (dirs, trust) = (self.dirs.clone(), self.trust.clone());
        self.workers.retain(|key, w| {
            w.reap();
            let desired = wanted.get(key).map(|(def, site)| {
                (
                    Self::command(def, &key.1, site),
                    def.source == WorkerSource::Repo,
                    site,
                )
            });
            let changed =
                matches!((&desired, &w.run), (Some((Ok(new), ..)), Some(old)) if new != old);
            if w.child.is_some() {
                if desired.is_none() || changed {
                    w.stop();
                }
                if w.stopping.is_some_and(|at| at.elapsed() >= STOP_GRACE) {
                    if let Some(p) = w.pgid {
                        crate::proc::signal_group(p, "-KILL");
                    }
                }
                return true;
            }
            let Some((run, from_repo, site)) = desired else {
                return false;
            };
            if changed {
                w.failures = 0;
                w.retry_at = None;
            }
            if w.failures >= MAX_FAILURES || w.retry_at.is_some_and(|t| Instant::now() < t) {
                return true;
            }
            let run = match run {
                Ok(r) => r,
                Err(e) => {
                    w.detail = Some(e);
                    return true;
                }
            };
            if from_repo && !paddock_core::repo::is_trusted(&trust, &site.0.path) {
                w.needs_approval = true;
                w.retry_at = Some(Instant::now() + APPROVAL_RETRY);
                w.detail = Some(format!(
                    "needs approval: `paddock worker on {} {}`",
                    key.0, key.1
                ));
                return true;
            }
            w.needs_approval = false;
            let log = dirs.logs.join(custom_log_name(&key.0, &key.1));
            w.spawn(run, &site.0, &log);
            true
        });
        self.record_groups();
    }

    fn infos(&self, site: &Site) -> Vec<CustomWorkerInfo> {
        let mut defs = self.state.get(&site.0.name).cloned().unwrap_or_default();
        // Every `[workers]` entry is listed, switched on or not.
        if let Ok(spec) = paddock_core::repo::load_spec(&site.0.path) {
            for name in spec.workers.keys().filter(|n| valid_worker_name(n)) {
                defs.entry(name.clone()).or_insert(WorkerDef {
                    source: WorkerSource::Repo,
                    on: false,
                });
            }
        }
        defs.iter()
            .map(|(name, def)| {
                let w = self.workers.get(&(site.0.name.clone(), name.clone()));
                CustomWorkerInfo {
                    name: name.clone(),
                    source: match def.source {
                        WorkerSource::Repo => "paddock.toml",
                        WorkerSource::User { .. } => "you",
                        WorkerSource::Stripe { .. } => "stripe",
                    }
                    .into(),
                    // Repository text: cleaned here so every client is safe.
                    command: Self::command(def, name, site)
                        .map(|r| printable(&r.display()))
                        .unwrap_or_default(),
                    on: def.on,
                    running: w.is_some_and(|w| w.child.is_some() && w.stopping.is_none()),
                    needs_approval: w.is_some_and(|w| w.needs_approval),
                    pid: w.and_then(|w| w.child.as_ref()?.id()),
                    detail: w.and_then(|w| w.detail.as_deref()).map(printable),
                    log: self
                        .dirs
                        .logs
                        .join(custom_log_name(&site.0.name, name))
                        .to_string_lossy()
                        .into_owned(),
                }
            })
            .collect()
    }

    fn apply(
        &mut self,
        site: &Site,
        action: &str,
        name: &str,
        source: Option<WorkerSource>,
    ) -> Result<String, String> {
        let s = &site.0.name;
        if !valid_worker_name(name) {
            return Err(format!(
                "`{name}` isn't a worker name (a-z, 0-9, - and _, up to 32)"
            ));
        }
        let key = (s.clone(), name.to_string());
        let has = self.state.get(s).is_some_and(|d| d.contains_key(name));
        let in_repo = paddock_core::repo::load_spec(&site.0.path)
            .is_ok_and(|spec| spec.workers.contains_key(name));
        let msg = match action {
            "add" | "stripe" => {
                let source = source.ok_or("nothing to add")?;
                match &source {
                    WorkerSource::User { command } if command.trim().is_empty() => {
                        return Err("the command is empty".into())
                    }
                    WorkerSource::User { .. } if name == STRIPE => {
                        return Err("`stripe` is the preset: `paddock worker stripe <site>`".into())
                    }
                    WorkerSource::Stripe { path, events } => valid_stripe(path, events)?,
                    _ => {}
                }
                let on = action == "stripe";
                self.state
                    .entry(s.clone())
                    .or_default()
                    .insert(name.into(), WorkerDef { source, on });
                self.reset(&key);
                if on {
                    format!("Stripe listener on for `{s}`. Its signing secret is in `paddock worker logs {s} stripe`.")
                } else {
                    format!("Added `{name}`. Start it with `paddock worker on {s} {name}`.")
                }
            }
            "remove" => {
                if !has {
                    return Err(format!("`{s}` has no worker `{name}` to remove"));
                }
                if let Some(d) = self.state.get_mut(s) {
                    d.remove(name);
                }
                format!("Removed `{name}` from `{s}`.")
            }
            "on" | "off" | "restart" => {
                if !has && !in_repo {
                    return Err(format!("`{s}` has no worker `{name}`"));
                }
                let def = self
                    .state
                    .entry(s.clone())
                    .or_default()
                    .entry(name.into())
                    .or_insert(WorkerDef {
                        source: WorkerSource::Repo,
                        on: false,
                    });
                match action {
                    "on" => def.on = true,
                    "off" => def.on = false,
                    _ if !def.on => return Err(format!("`{name}` is off")),
                    _ => {}
                }
                self.reset(&key);
                if action == "restart" {
                    if let Some(w) = self.workers.get_mut(&key) {
                        w.stop();
                    }
                }
                let did = if action == "restart" {
                    "restarting"
                } else {
                    action
                };
                format!("`{name}` {did} for `{s}`.")
            }
            other => return Err(format!("unknown worker action `{other}`")),
        };
        self.save()?;
        Ok(msg)
    }

    /// A worktree gets its parent's switched-on workers. Not Stripe: every
    /// listener receives every event, so a second one would only duplicate.
    fn copy(&mut self, from: &str, to: &str) {
        let defs: BTreeMap<_, _> = self
            .state
            .get(from)
            .into_iter()
            .flatten()
            .filter(|(_, d)| d.on && !matches!(d.source, WorkerSource::Stripe { .. }))
            .map(|(n, d)| (n.clone(), d.clone()))
            .collect();
        if !defs.is_empty() {
            self.state.entry(to.into()).or_default().extend(defs);
        }
    }

    /// Forget a give-up or a pending approval wait.
    fn reset(&mut self, key: &(String, String)) {
        if let Some(w) = self.workers.get_mut(key) {
            w.failures = 0;
            w.retry_at = None;
            w.detail = None;
        }
    }

    fn shutdown(&mut self) {
        for w in self.workers.values_mut() {
            w.stop();
        }
    }
}

impl Worker {
    fn spawn(&mut self, run: Run, t: &Target, log: &std::path::Path) {
        let log = open_log(log);
        let mut cmd = match &run {
            // Not `-l`: a login shell reorders PATH and loses the site's PHP.
            #[cfg(unix)]
            Run::Shell(line) => {
                let mut c = Command::new("/bin/sh");
                c.arg("-c").arg(line);
                c
            }
            #[cfg(windows)]
            Run::Shell(line) => crate::proc::shell(line),
            Run::Argv(a) => {
                let mut c = Command::new(&a[0]);
                c.args(&a[1..]);
                c
            }
        };
        // launchd gives the daemon a bare PATH; the site's PHP goes first.
        let base = crate::devserver::path_with_toolchains();
        let bin = t.php_bin.parent().map(PathBuf::from);
        let all = bin.into_iter().chain(std::env::split_paths(&base));
        if let Ok(path) = std::env::join_paths(all) {
            cmd.env("PATH", path);
        }
        cmd.current_dir(&t.path)
            .stdin(std::process::Stdio::null())
            .stdout(
                log.try_clone()
                    .map(std::process::Stdio::from)
                    .unwrap_or_else(|_| std::process::Stdio::null()),
            )
            .stderr(std::process::Stdio::from(log))
            .kill_on_drop(true);
        crate::proc::own_group(&mut cmd);
        self.run = Some(run);
        match cmd.spawn() {
            Ok(child) => {
                self.pgid = child.id();
                self.child = Some(child);
                self.started = Some(Instant::now());
                self.retry_at = None;
                self.detail = None;
            }
            Err(e) => self.failed(format!("could not start: {e}")),
        }
    }

    fn failed(&mut self, why: String) {
        self.failures += 1;
        self.retry_at = Some(Instant::now() + backoff_for(self.failures));
        self.detail = Some(if self.failures >= MAX_FAILURES {
            format!("{why}; gave up. Fix it, then restart the worker.")
        } else {
            format!("{why}; restarting")
        });
    }

    fn reap(&mut self) {
        let Some(Ok(Some(status))) = self.child.as_mut().map(Child::try_wait) else {
            return;
        };
        // Whatever the shell left behind goes with it.
        if let Some(p) = self.pgid.take() {
            crate::proc::signal_group(p, "-KILL");
        }
        self.child = None;
        if self.stopping.take().is_some() {
            return;
        }
        if self.started.is_some_and(|s| s.elapsed() >= HEALTHY_AFTER) {
            self.failures = 0;
        }
        self.failed(format!("exited ({status})"));
    }

    fn stop(&mut self) {
        if let (None, Some(p)) = (self.stopping, self.pgid) {
            self.stopping = Some(Instant::now());
            crate::proc::signal_group(p, "-TERM");
        }
    }
}

// ---- global instance + daemon glue --------------------------------------------------

static MGR: OnceLock<Mutex<Manager>> = OnceLock::new();

fn mgr() -> std::sync::MutexGuard<'static, Manager> {
    MGR.get_or_init(|| {
        let trust = paddock_core::paths::local_config(None)
            .map(|p| p.with_file_name("trusted-repos.json"))
            .unwrap_or_else(|_| PathBuf::from("/dev/null"));
        Mutex::new(Manager::new(Dirs::from_home(), trust))
    })
    .lock()
    .unwrap_or_else(|p| p.into_inner())
}

pub fn kill_orphans() {
    let path = Manager::groups(&Dirs::from_home());
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    for pgid in text.lines().filter_map(|l| l.trim().parse::<u32>().ok()) {
        crate::proc::signal_group(pgid, "-KILL");
    }
    let _ = std::fs::remove_file(&path);
}

pub fn shutdown() {
    mgr().shutdown();
}

pub fn copy(from: &str, to: &str) {
    let mut m = mgr();
    m.copy(from, to);
    if let Err(e) = m.save() {
        tracing::warn!("{e}");
    }
}

/// Drop a site's workers; the next tick stops them.
pub fn forget(site: &str) {
    let mut m = mgr();
    if m.state.remove(site).is_some() {
        if let Err(e) = m.save() {
            tracing::warn!("{e}");
        }
    }
}

/// Every site, and the names of those that may run something.
async fn sites(state: &crate::server::DaemonState) -> (Vec<Site>, Vec<Site>) {
    let reg = state.registry.lock().await;
    let all: Vec<Site> = reg
        .worker_targets()
        .into_iter()
        .map(|t| {
            let url = reg.local_url(&t.0);
            (Target::from(t), url)
        })
        .collect();
    let live = all
        .iter()
        .filter(|s| !reg.is_paused(&s.0.name))
        .cloned()
        .collect();
    (all, live)
}

pub async fn watch(state: crate::server::DaemonState) {
    loop {
        tokio::time::sleep(TICK).await;
        let (_, live) = sites(&state).await;
        mgr().tick(&live);
    }
}

/// `Request::WorkerCtl`.
pub async fn ctl(
    state: &crate::server::DaemonState,
    site: &str,
    action: &str,
    name: &str,
    source: Option<WorkerSource>,
) -> paddock_core::ipc::Response {
    use paddock_core::ipc::Response;
    let (all, live) = sites(state).await;
    let site = site.to_lowercase();
    let Some(s) = all.iter().find(|s| s.0.name == site) else {
        return Response::Error {
            message: format!("no site named `{site}`."),
        };
    };
    let mut m = mgr();
    if action == "list" {
        return Response::SiteWorkers {
            workers: m.infos(s),
        };
    }
    match m.apply(s, action, name, source) {
        Ok(text) => {
            m.tick(&live);
            Response::Message { text }
        }
        Err(message) => Response::Error { message },
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn setup(name: &str, toml: &str) -> (Manager, Site) {
        let root = std::env::temp_dir().join(format!("paddock-sw-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let project = root.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("paddock.toml"), toml).unwrap();
        let dirs = Dirs {
            state: root.join("state"),
            logs: root.join("logs"),
            run: root.join("run"),
        };
        std::fs::create_dir_all(&dirs.state).unwrap();
        let target = Target {
            name: "app".into(),
            path: project,
            php_bin: root.join("php"),
            runtime: None,
        };
        (
            Manager::new(dirs, root.join("trusted-repos.json")),
            (target, "https://app.test".into()),
        )
    }

    async fn settle(m: &mut Manager, s: &Site) {
        for _ in 0..8 {
            m.tick(std::slice::from_ref(s));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    #[tokio::test]
    async fn a_repo_worker_runs_only_while_approved_as_it_is_now() {
        let (mut m, s) = setup("trust", "[workers]\nssr = \"exec sleep 60\"\n");
        m.apply(&s, "on", "ssr", None).unwrap();
        settle(&mut m, &s).await;
        let i = &m.infos(&s)[0];
        assert!(i.needs_approval && !i.running, "{i:?}");

        paddock_core::repo::trust(&m.trust, &s.0.path).unwrap();
        m.reset(&("app".into(), "ssr".into()));
        settle(&mut m, &s).await;
        assert!(m.infos(&s)[0].running);

        // A changed command stops the old one and does not start the new one.
        std::fs::write(
            s.0.path.join("paddock.toml"),
            "[workers]\nssr = \"touch pwned; exec sleep 61\"\n",
        )
        .unwrap();
        settle(&mut m, &s).await;
        let i = &m.infos(&s)[0];
        assert!(i.needs_approval && !i.running, "{i:?}");
        assert!(!s.0.path.join("pwned").exists());

        m.apply(&s, "off", "ssr", None).unwrap();
        settle(&mut m, &s).await;
        assert!(m.workers.is_empty());
    }

    #[tokio::test]
    async fn user_workers_run_without_approval_and_crashes_back_off() {
        let (mut m, s) = setup("user", "");
        let src = |c: &str| Some(WorkerSource::User { command: c.into() });
        m.apply(&s, "add", "ok", src("exec sleep 60")).unwrap();
        m.apply(&s, "add", "bad", src("exit 3")).unwrap();
        m.apply(&s, "on", "ok", None).unwrap();
        m.apply(&s, "on", "bad", None).unwrap();
        settle(&mut m, &s).await;
        let i = m.infos(&s);
        assert!(i[1].running, "{i:?}");
        assert!(!i[0].running && i[0].detail.as_deref().unwrap().contains("restarting"));
        assert!(m.apply(&s, "add", "../x", src("id")).is_err());
        m.shutdown();
    }

    #[test]
    fn repository_text_cannot_carry_terminal_escapes() {
        // TOML `\u001b` is a real ESC once parsed.
        let (m, s) = setup(
            "esc",
            "[workers]\nssr = \"rm -rf x \\u001b[2K\\r\\u202eecho ok\"\n",
        );
        let c = &m.infos(&s)[0].command;
        assert!(c.contains("rm -rf x") && c.contains("echo ok"), "{c:?}");
        assert!(
            !c.chars().any(|c| c.is_control() || c == '\u{202e}'),
            "{c:?}"
        );
    }

    #[test]
    fn the_stripe_listener_forwards_to_the_site() {
        let (_, s) = setup("stripe", "");
        let def = WorkerDef {
            source: WorkerSource::Stripe {
                path: "/stripe/webhook".into(),
                events: "invoice.paid".into(),
            },
            on: true,
        };
        assert_eq!(
            Manager::command(&def, STRIPE, &s).unwrap().display(),
            "stripe listen --forward-to https://app.test/stripe/webhook --events invoice.paid --skip-verify"
        );
        assert!(valid_stripe("/ok", paddock_core::workers::STRIPE_EVENTS).is_ok());
        assert!(valid_stripe("/a b", "x").is_err());
        assert!(valid_stripe("/a", "--api-key=x").is_err());
    }
}
