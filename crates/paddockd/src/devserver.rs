//! Supervises per-site Node dev servers — `npm run dev` and its pnpm/yarn/bun
//! equivalents — so a Vite or Next dev process is something the daemon owns
//! rather than something you keep a terminal tab open for.
//!
//! This is deliberately *not* a runtime the way Octane is. A Laravel site's dev
//! server doesn't serve the site: PHP still does, and the page it renders pulls
//! its assets from Vite on Vite's own port. Routing the site at the dev server
//! would break exactly the setup that's most common here. So the daemon supervises
//! the process and reports where it's listening; pointing a `.test` host at a port
//! remains `paddock proxy`'s job.
//!
//! Supervision means: start on demand, restart when it dies, back off when it
//! dies *repeatedly* (a broken script must not become a spin loop), and stop
//! cleanly — including the process tree, since `npm run dev` is a launcher that
//! forks the real server and killing only the launcher strands it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use paddock_core::adapter::{Progress, Ready};
use tokio::process::{Child, Command};

/// How long to wait after each successive failed start. A dev server that dies
/// instantly is almost always a broken script or a missing dependency, and
/// hammering it helps nobody; after [`MAX_FAILURES`] we stop until the user
/// intervenes, so the daemon never spins on a project that can't run.
const BACKOFF: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];
const MAX_FAILURES: u32 = 5;

/// A start that survives this long is treated as a success, resetting the
/// backoff — a dev server that ran for a minute and then crashed is a different
/// animal from one that never came up.
const HEALTHY_AFTER: Duration = Duration::from_secs(30);

/// A dev server that is an arbitrary shell command rather than a package.json
/// script — what a runtime adapter or `paddock proxy --command` describes. It rides
/// the same supervision (backoff, process groups, log, port scraping) as the
/// Node scripts; only how the process is launched, and when, differs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    /// Shown in place of the script name, e.g. `Laravel for Rust`.
    pub label: String,
    /// Run through `/bin/sh -lc`.
    pub command: String,
    pub env: BTreeMap<String, String>,
    /// The loopback port the app serves on. Assigned by the caller (and stable
    /// across restarts, because the routing table holds it).
    pub port: u16,
    pub ready: Ready,
    pub progress: Progress,
    /// Stop after this long without a request. `None` = never.
    pub idle: Option<Duration>,
    /// Start only on the first visit rather than at reconcile.
    pub lazy: bool,
}

/// Where a site's process is, as the interim page needs to know it.
#[derive(Clone, Debug)]
pub enum Phase {
    Ready,
    /// Up (or about to be) but not yet taking traffic — typically compiling.
    Starting {
        output: String,
    },
    /// Not running, with the reason and what it last said.
    Failed {
        detail: String,
        output: String,
    },
}

struct Dev {
    /// Set for command-based servers; `None` for package.json scripts.
    cmd: Option<CommandSpec>,
    /// Whether this server should be running. Node scripts always want to be;
    /// a lazy command server wants to be only after a visit, and stops wanting
    /// once it idles out.
    wanted: bool,
    /// Last request, for idle timeout.
    last_hit: Instant,
    /// Readiness reached for this run.
    ready: bool,
    /// Where this run's output begins in the (append-only) log.
    log_from: u64,
    /// package.json script being run, e.g. `dev`.
    script: String,
    /// The package manager it was started with — a change forces a restart.
    agent: String,
    project: PathBuf,
    child: Option<Child>,
    /// The child's process *group*, so the whole tree can be signalled.
    pgid: Option<u32>,
    started: Instant,
    /// Successful spawns over the server's life.
    starts: u32,
    /// Consecutive failed starts. Reset once a run stays up.
    failures: u32,
    /// Earliest time we may try again after a failure.
    retry_at: Option<Instant>,
    /// Port scraped from the server's own output, once it announces one.
    port: Option<u16>,
    /// Why it isn't running, when it isn't.
    detail: Option<String>,
    log: PathBuf,
    restart_cmd: &'static str,
}

/// What `paddock dev` and the GUI display for one site.
#[derive(Clone, Debug)]
pub struct DevInfo {
    pub site: String,
    pub script: String,
    pub agent: String,
    pub running: bool,
    /// The supervised process group. Everything the dev server spawned shares
    /// it, so a `ps` scan can tell "this vite is paddock's" from "this vite is one
    /// you started yourself" — the difference between a row you can stop from
    /// the app and a row you can only look at.
    pub pgid: Option<u32>,
    pub port: Option<u16>,
    /// Human explanation when it isn't running (exit status, backoff, gave up).
    pub detail: Option<String>,
    pub log: String,
    #[allow(dead_code)]
    pub project: String,
    /// Seconds the current process has been up.
    pub uptime_secs: Option<u64>,
    /// Starts after the first (crash restarts and manual ones).
    pub restarts: u32,
}

pub struct DevServers {
    servers: BTreeMap<String, Dev>,
    /// Log file suffix (`<site>-<suffix>.log`) — lets a second supervisor (Reverb)
    /// share this machinery without sharing a log with the site's dev server.
    suffix: &'static str,
    /// The command named in the "gave up" message.
    restart_cmd: &'static str,
}

impl DevServers {
    pub fn new() -> Self {
        DevServers {
            servers: BTreeMap::new(),
            suffix: "dev",
            restart_cmd: "paddock dev restart",
        }
    }

    /// A supervisor for a different kind of side-car process.
    pub fn with_flavor(suffix: &'static str, restart_cmd: &'static str) -> Self {
        DevServers {
            servers: BTreeMap::new(),
            suffix,
            restart_cmd,
        }
    }

    /// Stop and forget one site's process, if it has one.
    pub fn remove(&mut self, site: &str) {
        if let Some(mut dev) = self.servers.remove(site) {
            dev.stop();
        }
    }

    /// Ensure a dev server is configured for `site` and start it if it isn't
    /// running. Idempotent: called on every reconcile and on every supervise
    /// tick, so it must be cheap and must not restart a healthy server.
    pub fn ensure(&mut self, site: &str, script: &str, project: &Path) {
        let agent = paddock_core::node::detect_agent(project)
            .agent
            .as_str()
            .to_string();

        if let Some(dev) = self.servers.get_mut(site) {
            let same = dev.cmd.is_none()
                && dev.script == script
                && dev.agent == agent
                && dev.project == project;
            if same {
                if dev.is_alive() {
                    return;
                }
            } else {
                // Reconfigured — tear the old one down and start clean.
                dev.stop();
                self.servers.remove(site);
            }
        }

        let entry = self.servers.entry(site.to_string()).or_insert_with(|| Dev {
            cmd: None,
            wanted: true,
            last_hit: Instant::now(),
            ready: false,
            log_from: 0,
            script: script.to_string(),
            agent: agent.clone(),
            project: project.to_path_buf(),
            child: None,
            pgid: None,
            started: Instant::now(),
            starts: 0,
            failures: 0,
            retry_at: None,
            port: None,
            detail: None,
            log: log_path_for(site, self.suffix),
            restart_cmd: self.restart_cmd,
        });
        entry.script = script.to_string();
        entry.agent = agent;
        entry.project = project.to_path_buf();

        if entry.failures >= MAX_FAILURES {
            return;
        }
        if entry.retry_at.map(|t| Instant::now() < t).unwrap_or(false) {
            return;
        }
        entry.start(site);
    }

    /// Stop and forget dev servers for sites that no longer want one.
    pub fn retain(&mut self, keep: &BTreeSet<String>) {
        let stale: Vec<String> = self
            .servers
            .keys()
            .filter(|k| !keep.contains(*k))
            .cloned()
            .collect();
        for site in stale {
            if let Some(mut dev) = self.servers.remove(&site) {
                dev.stop();
                tracing::info!(site, "dev server stopped");
            }
        }
    }

    /// One supervision pass: reap the dead, restart what should be running, and
    /// pick up any port the server has announced since we last looked.
    pub fn supervise(&mut self) {
        let names: Vec<String> = self.servers.keys().cloned().collect();
        for site in names {
            let Some(dev) = self.servers.get_mut(&site) else {
                continue;
            };
            if dev.is_alive() {
                if dev.port.is_none() {
                    dev.port = scrape_port(&dev.log);
                }
                if dev.idled_out() {
                    tracing::info!(site = %site, "dev server idle — stopping");
                    dev.stop();
                    dev.wanted = false;
                    dev.detail =
                        Some("stopped after idling; starts again on the next visit".into());
                    continue;
                }
                // A run that has stayed up has earned a clean slate.
                if dev.failures > 0 && dev.started.elapsed() >= HEALTHY_AFTER {
                    dev.failures = 0;
                    dev.detail = None;
                }
                continue;
            }
            if !dev.wanted || dev.failures >= MAX_FAILURES {
                continue;
            }
            if dev.retry_at.map(|t| Instant::now() < t).unwrap_or(false) {
                continue;
            }
            tracing::info!(site = %site, "dev server restarting");
            crate::events::record("backend.restart", Some(&site), "dev server restarting");
            dev.start(&site);
        }
    }

    /// Forget a site's failure history and start it again — `paddock dev restart`.
    /// The reset is the point: a server that gave up must be recoverable without
    /// toggling the feature off and on.
    pub fn restart(&mut self, site: &str) -> bool {
        let Some(dev) = self.servers.get_mut(site) else {
            return false;
        };
        dev.stop();
        dev.wanted = true;
        dev.last_hit = Instant::now();
        dev.failures = 0;
        dev.retry_at = None;
        dev.detail = None;
        dev.port = None;
        dev.start(site);
        true
    }

    /// Register a command-based server for `site` and return its port. A lazy
    /// one is only *registered*: nothing runs until [`DevServers::touch`].
    /// Idempotent, and a changed spec restarts the server cleanly.
    pub fn ensure_command(&mut self, site: &str, spec: CommandSpec, project: &Path) -> u16 {
        let port = spec.port;
        if let Some(dev) = self.servers.get_mut(site) {
            if dev.cmd.as_ref() == Some(&spec) && dev.project == project {
                if !spec.lazy && !dev.is_alive() {
                    dev.wanted = true;
                    self.supervise_one(site);
                }
                return port;
            }
            dev.stop();
            self.servers.remove(site);
        }
        let lazy = spec.lazy;
        self.servers.insert(
            site.to_string(),
            Dev {
                script: spec.label.clone(),
                agent: "command".into(),
                cmd: Some(spec),
                wanted: !lazy,
                last_hit: Instant::now(),
                ready: false,
                log_from: 0,
                project: project.to_path_buf(),
                child: None,
                pgid: None,
                started: Instant::now(),
                starts: 0,
                failures: 0,
                retry_at: None,
                port: None,
                detail: lazy.then(|| "starts on the first visit".to_string()),
                log: log_path_for(site, self.suffix),
                restart_cmd: self.restart_cmd,
            },
        );
        if !lazy {
            if let Some(dev) = self.servers.get_mut(site) {
                dev.start(site);
            }
        }
        port
    }

    fn supervise_one(&mut self, site: &str) {
        if let Some(dev) = self.servers.get_mut(site) {
            if dev.failures < MAX_FAILURES
                && !dev.retry_at.map(|t| Instant::now() < t).unwrap_or(false)
            {
                dev.start(site);
            }
        }
    }

    /// The port registered for a command-based server, so a re-reconcile
    /// keeps the one the routing table already points at.
    pub fn command_port(&self, site: &str) -> Option<u16> {
        self.servers.get(site)?.cmd.as_ref().map(|c| c.port)
    }

    /// Whether `site` is a command-based server.
    pub fn is_command(&self, site: &str) -> bool {
        self.servers
            .get(site)
            .map(|d| d.cmd.is_some())
            .unwrap_or(false)
    }

    /// Record a visit: resets the idle clock and starts the server if it isn't
    /// up. Cheap when it already is.
    pub fn touch(&mut self, site: &str) {
        let Some(dev) = self.servers.get_mut(site) else {
            return;
        };
        dev.last_hit = Instant::now();
        if dev.is_alive() {
            return;
        }
        // A visit is also an explicit "try again" for something that was
        // idled out, but not for something that gave up on a broken start.
        dev.wanted = true;
        if dev.failures >= MAX_FAILURES {
            return;
        }
        if dev.retry_at.map(|t| Instant::now() < t).unwrap_or(false) {
            return;
        }
        dev.start(site);
    }

    /// Where `site`'s process is, for deciding between forwarding the request
    /// and showing the interim page. `None` for a site with no command server.
    pub fn phase(&mut self, site: &str) -> Option<Phase> {
        let dev = self.servers.get_mut(site)?;
        dev.cmd.as_ref()?;
        let alive = dev.is_alive();
        let output = dev.output();
        if alive {
            return Some(if dev.check_ready() {
                Phase::Ready
            } else {
                Phase::Starting { output }
            });
        }
        if dev.failures > 0 {
            let detail = dev.detail.clone().unwrap_or_else(|| "not running".into());
            return Some(Phase::Failed { detail, output });
        }
        Some(Phase::Starting { output })
    }

    /// The label and progress parser for a command-based server.
    pub fn display(&self, site: &str) -> Option<(String, Progress)> {
        self.servers
            .get(site)?
            .cmd
            .as_ref()
            .map(|c| (c.label.clone(), c.progress))
    }

    pub fn statuses(&self) -> Vec<DevInfo> {
        self.servers
            .iter()
            .map(|(site, dev)| DevInfo {
                site: site.clone(),
                script: dev.script.clone(),
                agent: dev.agent.clone(),
                running: dev.child.is_some(),
                pgid: dev.pgid,
                port: dev.port,
                detail: dev.detail.clone(),
                log: dev.log.to_string_lossy().into_owned(),
                project: dev.project.to_string_lossy().into_owned(),
                uptime_secs: dev.child.is_some().then(|| dev.started.elapsed().as_secs()),
                restarts: dev.starts.saturating_sub(1),
            })
            .collect()
    }

    /// The port a site's dev server is listening on, if it has announced one.
    pub fn port(&self, site: &str) -> Option<u16> {
        self.servers.get(site).and_then(|d| d.port)
    }

    pub fn is_running(&self, site: &str) -> bool {
        self.servers
            .get(site)
            .map(|d| d.child.is_some())
            .unwrap_or(false)
    }
}

impl Dev {
    /// Whether the child is still up, reaping it (and recording why it went) if
    /// it has exited since the last check.
    fn is_alive(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                let long_enough = self.started.elapsed() >= HEALTHY_AFTER;
                self.child = None;
                self.pgid = None;
                self.port = None;
                if long_enough {
                    self.failures = 1;
                } else {
                    self.failures += 1;
                }
                self.detail = Some(if self.failures >= MAX_FAILURES {
                    format!(
                        "exited ({status}) {} times — giving up. Fix it, then `{}`.",
                        self.failures, self.restart_cmd
                    )
                } else {
                    format!("exited ({status}) — restarting")
                });
                self.retry_at = Some(Instant::now() + backoff_for(self.failures));
                false
            }
            // The handle is unusable; treat it as gone rather than assume health.
            Err(_) => {
                self.child = None;
                self.pgid = None;
                false
            }
        }
    }

    fn idled_out(&self) -> bool {
        match self.cmd.as_ref().and_then(|c| c.idle) {
            Some(idle) => self.last_hit.elapsed() >= idle,
            None => false,
        }
    }

    /// This run's output so far (bounded).
    fn output(&self) -> String {
        read_from(&self.log, self.log_from, 64 * 1024).unwrap_or_default()
    }

    /// Probe readiness, remembering success for the rest of the run.
    fn check_ready(&mut self) -> bool {
        if self.ready {
            return true;
        }
        let Some(cmd) = self.cmd.as_ref() else {
            return false;
        };
        let ok = match &cmd.ready {
            Ready::Tcp => probe_tcp(cmd.port),
            Ready::Http(path) => probe_http(cmd.port, path),
            Ready::Log(text) => self.output().contains(text.as_str()),
        };
        self.ready = ok;
        ok
    }

    fn start(&mut self, site: &str) {
        if self.cmd.is_some() {
            return self.start_command(site);
        }
        let pin = paddock_core::node::read_pin(&self.project);
        let agent =
            paddock_core::node::Agent::parse(&self.agent).unwrap_or(paddock_core::node::Agent::Npm);
        let args = paddock_core::node::run_args(&self.script, &[]);
        // The same invocation `paddock node run` builds, so a dev server starts on
        // the site's pinned Node version rather than whatever the daemon
        // inherited from launchd.
        let rt = site_runtimes(&self.project);
        let mut inv = paddock_core::node::pinned_invocation(
            paddock_core::node::detect_manager(),
            paddock_core::node::nvm_script().as_deref(),
            pin.as_ref(),
            agent.as_str(),
            &args,
        );
        // A Node that Paddock installed itself and that satisfies the pin wins
        // over the user's fnm/nvm: its `bin` leads PATH, so run the agent as is.
        if rt
            .chosen
            .iter()
            .any(|c| c.lang == paddock_core::runtimes::Lang::Node)
        {
            inv.program = agent.as_str().to_string();
            inv.args = args.clone();
        }

        let mut cmd = Command::new(&inv.program);
        // launchd's PATH has no Homebrew, so `npm`/`node`/`php` (and the shebangs
        // of anything they run) vanish — the "No such file or directory" loop.
        // The site's managed runtimes (Go, Ruby, Python, Java...) lead it.
        cmd.args(&inv.args)
            .envs(rt.set.iter().map(|(k, v)| (k, v)))
            .env("PATH", rt.path.clone().unwrap_or_else(path_with_toolchains))
            .current_dir(&self.project)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(open_log(&self.log)))
            .stderr(std::process::Stdio::from(open_log(&self.log)))
            .kill_on_drop(true);
        // Its own process group, so stopping it can signal the whole tree —
        // `npm run dev` forks the actual server and exits-by-proxy, so
        // killing just the child we hold would strand the real process.
        for k in &rt.remove {
            cmd.env_remove(k);
        }
        crate::proc::own_group(&mut cmd);

        match cmd.spawn() {
            Ok(child) => {
                self.pgid = child.id();
                self.child = Some(child);
                self.started = Instant::now();
                self.starts += 1;
                self.port = None;
                self.detail = None;
                tracing::info!(site, script = %self.script, agent = %self.agent, "dev server started");
                crate::events::record(
                    "backend.start",
                    Some(site),
                    format!("dev server `{}` started", self.script),
                );
            }
            Err(e) => {
                self.failures += 1;
                self.detail = Some(format!("could not start {}: {e}", inv.program));
                self.retry_at = Some(Instant::now() + backoff_for(self.failures));
                tracing::warn!(site, error = %e, "dev server failed to start");
                crate::events::record(
                    "backend.fail",
                    Some(site),
                    format!("dev server failed to start: {e}"),
                );
            }
        }
    }

    /// Launch a command-based server through the user's shell, so pipes,
    /// `&&` and a login PATH (rustup, nvm, pyenv) all behave as they do in a
    /// terminal. `~/.cargo/bin` is prepended because launchd's PATH never has it.
    fn start_command(&mut self, site: &str) {
        let Some(spec) = self.cmd.clone() else { return };
        let rt = site_runtimes(&self.project);
        // A login shell's own profile (macOS path_helper, rvm) reorders PATH, so
        // the managed PATH is re-applied inside the shell, after the profile ran.
        let line = if rt.path.is_some() && cfg!(unix) {
            format!("PATH=\"$PADDOCK_SITE_PATH\"; export PATH; {}", spec.command)
        } else {
            spec.command.clone()
        };
        let mut cmd = crate::proc::shell(&line);
        cmd.env(
            "PADDOCK_SITE_PATH",
            rt.path.clone().unwrap_or_else(path_with_toolchains),
        );
        cmd.current_dir(&self.project)
            .envs(rt.set.iter().map(|(k, v)| (k, v)))
            .envs(&spec.env)
            .env("PATH", rt.path.clone().unwrap_or_else(path_with_toolchains))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(open_log(&self.log)))
            .stderr(std::process::Stdio::from(open_log(&self.log)))
            .kill_on_drop(true);
        for k in &rt.remove {
            cmd.env_remove(k);
        }
        crate::proc::own_group(&mut cmd);
        self.log_from = std::fs::metadata(&self.log).map(|m| m.len()).unwrap_or(0);

        match cmd.spawn() {
            Ok(child) => {
                self.pgid = child.id();
                self.child = Some(child);
                self.started = Instant::now();
                self.starts += 1;
                // The port is ours to give, not the server's to announce.
                self.port = Some(spec.port);
                self.ready = false;
                self.detail = None;
                tracing::info!(site, command = %spec.command, port = spec.port, "site process started");
            }
            Err(e) => {
                self.failures += 1;
                self.detail = Some(format!("could not start `{}`: {e}", spec.command));
                self.retry_at = Some(Instant::now() + backoff_for(self.failures));
                tracing::warn!(site, error = %e, "site process failed to start");
            }
        }
    }

    /// Stop the server and everything it spawned.
    fn stop(&mut self) {
        self.ready = false;
        if let Some(pgid) = self.pgid.take() {
            // A negative pid means "the process group" to kill(1) — the whole
            // npm → node tree, not just the launcher we happen to hold.
            crate::proc::signal_group(pgid, "-TERM");
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
        self.port = None;
    }
}

fn backoff_for(failures: u32) -> Duration {
    let idx = (failures.max(1) as usize - 1).min(BACKOFF.len() - 1);
    BACKOFF[idx]
}

/// Find the port a dev server announced in its own output.
///
/// Every tool in this space prints a "Local: http://localhost:5173/" banner, so
/// reading it back is far more reliable than guessing a port and forcing it on a
/// CLI whose flag differs per tool. Only the tail is read — these logs are
/// append-only and long-lived.
fn scrape_port(log: &Path) -> Option<u16> {
    let text = tail(log, 16_384)?;
    // Later lines win: a server that had to fall back to another port prints
    // the one it actually got after the one it wanted.
    let mut found = None;
    for marker in ["localhost:", "127.0.0.1:", "0.0.0.0:"] {
        let mut from = 0;
        while let Some(at) = text[from..].find(marker) {
            let start = from + at + marker.len();
            let digits: String = text[start..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(port) = digits.parse::<u16>() {
                if port > 0 {
                    found = Some((start, port));
                }
            }
            from = start.max(from + at + 1);
        }
    }
    found.map(|(_, port)| port)
}

/// PATH for command-based servers: the daemon's own, plus the places language
/// toolchains install to that launchd's minimal PATH leaves out.
/// The runtimes `project` resolves to (its pins, else Paddock's defaults),
/// as the environment its processes get. Two sites pinned to different Go,
/// Node, Ruby, Python or Java versions each get their own, side by side.
pub(crate) fn site_runtimes(project: &std::path::Path) -> paddock_core::runtimes::SiteEnv {
    let base = path_with_toolchains();
    let rt = paddock_core::runtimes::site_env(
        None,
        project,
        Some(project),
        Some(std::ffi::OsStr::new(&base)),
    );
    for w in &rt.warnings {
        tracing::warn!(project = %project.display(), "{w}");
    }
    rt
}

pub(crate) fn path_with_toolchains() -> String {
    let mut parts: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let home = PathBuf::from(home);
        // `~/.laravel/bin` first: Herd and the old Composer installer also put
        // a `laravel` on PATH, and the Laravel Go/Rust CLI must win.
        for rel in [
            ".laravel/bin",
            ".cargo/bin",
            ".bun/bin",
            "go/bin",
            ".local/bin",
        ] {
            parts.push(home.join(rel));
        }
    }
    #[cfg(unix)]
    parts.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
    if let Some(path) = std::env::var_os("PATH") {
        parts.extend(std::env::split_paths(&path));
    } else {
        #[cfg(unix)]
        parts.extend(["/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(PathBuf::from));
    }
    std::env::join_paths(parts)
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn probe_tcp(port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok()
}

/// `GET path` and accept any HTTP status line — the app answering at all is
/// the signal, a 404 on `/` included.
fn probe_http(port: u16, path: &str) -> bool {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(150)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(300)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(300)));
    let req = format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 5];
    s.read_exact(&mut buf).is_ok() && &buf == b"HTTP/"
}

/// Up to `limit` bytes of a file starting at `from` (the tail when longer).
fn read_from(path: &Path, from: u64, limit: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len <= from {
        return Some(String::new());
    }
    let start = from.max(len.saturating_sub(limit));
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// The last `limit` bytes of a file, as lossy UTF-8.
pub(crate) fn tail(path: &Path, limit: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let from = len.saturating_sub(limit);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// `~/.paddock/logs/<site>-dev.log`.
#[cfg(test)]
pub fn log_path(site: &str) -> PathBuf {
    log_path_for(site, "dev")
}

pub fn log_path_for(site: &str, suffix: &str) -> PathBuf {
    paddock_core::paths::logs_dir(None)
        .map(|d| d.join(format!("{site}-{suffix}.log")))
        .unwrap_or_else(|_| PathBuf::from("/dev/null"))
}

fn open_log(path: &Path) -> std::fs::File {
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

/// How often the daemon checks on its dev servers. Frequent enough that a crash
/// is noticed while you're still looking at the browser, cheap enough to ignore:
/// a `try_wait` per server plus a log tail for the ones without a known port.
const SUPERVISE_EVERY: Duration = Duration::from_secs(3);

/// Watch supervised dev servers, restarting any that die. Runs for the daemon's
/// lifetime; a dev server exiting is not a mutation, so nothing else would
/// notice it.
pub async fn watch(state: crate::server::DaemonState) {
    loop {
        tokio::time::sleep(SUPERVISE_EVERY).await;
        let mut reg = state.registry.lock().await;
        reg.supervise_dev();
        for site in crate::frontend::take_restarts() {
            let _ = reg.restart_dev(&site);
        }
        crate::frontend::publish(reg.dev_statuses());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(command: &str, lazy: bool, idle: Option<Duration>) -> CommandSpec {
        CommandSpec {
            label: "t".into(),
            command: command.into(),
            env: BTreeMap::new(),
            port: 1,
            ready: Ready::Log("ready!".into()),
            progress: Progress::None,
            idle,
            lazy,
        }
    }

    #[tokio::test]
    async fn lazy_command_starts_on_first_visit_and_idles_out() {
        let site = format!("paddock-lazy-{}", std::process::id());
        let mut d = DevServers::new();
        let dir = std::env::temp_dir();
        d.ensure_command(
            &site,
            spec(
                "echo ready!; sleep 30",
                true,
                Some(Duration::from_millis(600)),
            ),
            &dir,
        );
        // Registered, not running.
        assert!(d.is_command(&site));
        assert!(!d.is_running(&site));

        d.touch(&site);
        assert!(d.is_running(&site));
        // Output is read back through the log marker, so "ready!" shows up.
        let mut ready = false;
        for _ in 0..40 {
            if matches!(d.phase(&site), Some(Phase::Ready)) {
                ready = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(ready, "log readiness never reported");

        std::thread::sleep(Duration::from_millis(700));
        d.supervise();
        assert!(!d.is_running(&site), "idle server should have been stopped");
        // And a later visit brings it back.
        d.touch(&site);
        assert!(d.is_running(&site));
        d.retain(&BTreeSet::new());
        let _ = std::fs::remove_file(log_path(&site));
    }

    #[tokio::test]
    async fn eager_command_starts_immediately_and_changed_spec_restarts() {
        let site = format!("paddock-eager-{}", std::process::id());
        let mut d = DevServers::new();
        let dir = std::env::temp_dir();
        d.ensure_command(&site, spec("sleep 30", false, None), &dir);
        assert!(d.is_running(&site));
        let first = d.statuses()[0].pgid;
        d.ensure_command(&site, spec("sleep 30", false, None), &dir);
        assert_eq!(d.statuses()[0].pgid, first, "same spec must not restart");
        d.ensure_command(&site, spec("sleep 31", false, None), &dir);
        assert_ne!(d.statuses()[0].pgid, first);
        d.retain(&BTreeSet::new());
        let _ = std::fs::remove_file(log_path(&site));
    }

    #[tokio::test]
    async fn a_flavored_supervisor_keeps_its_own_log_and_restart_hint() {
        let site = format!("paddock-flavor-{}", std::process::id());
        let mut d = DevServers::with_flavor("reverb", "paddock reverb restart");
        let dir = std::env::temp_dir();
        d.ensure_command(&site, spec("echo hi; exit 3", false, None), &dir);
        assert!(d.statuses()[0].log.ends_with(&format!("{site}-reverb.log")));
        // Exits at once, repeatedly: after enough failures it names *its* command.
        // Wait for the child to actually exit rather than guessing how long a
        // spawn takes: on a loaded machine a fixed sleep saw it still running.
        let reap = |d: &mut DevServers| {
            let dev = d.servers.get_mut(&site).unwrap();
            for _ in 0..200 {
                if !dev.is_alive() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        };
        for _ in 0..MAX_FAILURES {
            reap(&mut d);
            let dev = d.servers.get_mut(&site).unwrap();
            dev.retry_at = None;
            if dev.failures < MAX_FAILURES {
                dev.start(&site);
            }
        }
        reap(&mut d);
        let detail = d.statuses()[0].detail.clone().unwrap_or_default();
        assert!(detail.contains("paddock reverb restart"), "{detail}");
        d.remove(&site);
        assert!(d.statuses().is_empty());
        let _ = std::fs::remove_file(log_path_for(&site, "reverb"));
    }

    #[test]
    fn read_from_skips_earlier_runs() {
        let dir = std::env::temp_dir().join(format!("paddock-readfrom-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let log = dir.join("x.log");
        std::fs::write(&log, "old run\nnew run\n").unwrap();
        assert_eq!(read_from(&log, 8, 1024).unwrap(), "new run\n");
        assert_eq!(read_from(&log, 999, 1024).unwrap(), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backoff_grows_then_caps() {
        assert_eq!(backoff_for(1), Duration::from_secs(2));
        assert_eq!(backoff_for(2), Duration::from_secs(10));
        assert_eq!(backoff_for(4), Duration::from_secs(60));
        assert_eq!(backoff_for(99), Duration::from_secs(60));
    }

    #[test]
    fn reads_the_port_a_dev_server_announces() {
        let dir = std::env::temp_dir().join(format!("paddock-dev-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let log = dir.join("vite.log");

        std::fs::write(
            &log,
            "  VITE v5.0.0  ready in 300 ms\n\n  ➜  Local:   http://localhost:5173/\n",
        )
        .unwrap();
        assert_eq!(scrape_port(&log), Some(5173));

        // Port already taken → the tool retries and prints the one it got. The
        // later announcement is the true one.
        std::fs::write(
            &log,
            "Port 5173 is in use, trying another one...\n  ➜  Local: http://localhost:5174/\n",
        )
        .unwrap();
        assert_eq!(scrape_port(&log), Some(5174));

        std::fs::write(
            &log,
            "- ready started server on 0.0.0.0:3000, url: http://localhost:3000\n",
        )
        .unwrap();
        assert_eq!(scrape_port(&log), Some(3000));

        std::fs::write(&log, "no address here\n").unwrap();
        assert_eq!(scrape_port(&log), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
