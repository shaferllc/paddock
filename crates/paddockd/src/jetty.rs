//! Supervises public tunnels (Jetty and Cloudflare), so an opted-in site has a
//! public URL that stays live.
//!
//! A tunnel is an agent process holding a connection to an edge: public
//! requests arrive there and are forwarded back down to us. Because the agent
//! is a long-lived process that can drop, die, or be killed, it needs the same
//! supervision a dev server gets — start, restart, back off when it fails
//! repeatedly, and stop the whole process tree rather than the launcher.
//!
//! Three kinds of tunnel share that supervisor ([`Kind`]):
//!
//! * **Jetty** — `jetty share`, on a label your crew has reserved. The URL is
//!   permanent. (The file keeps its name from when this was the only kind.)
//! * **Cloudflare quick** — `cloudflared tunnel --url`. No account; the URL is
//!   a random `*.trycloudflare.com` that is *different after every restart*.
//! * **Cloudflare named** — `cloudflared tunnel run` with a connector token.
//!   The hostname is whatever the user mapped in Cloudflare.
//!
//! Two details make this work rather than merely run:
//!
//! **The tunnel points at the site's own hostname, not at an IP.** paddock serves
//! every site from one port and routes on the `Host` header, so what the agent
//! puts there decides which site a public request reaches. Jetty's `--host` and
//! cloudflared's `--http-host-header` both rewrite it, so pointing them at
//! `<site>.<tld>` makes tunnel traffic arrive looking exactly like local traffic
//! and take exactly the same route.
//!
//! Getting this wrong is quiet rather than loud: with `--host=127.0.0.1` the
//! tunnel connects, the agent forwards, paddock answers — with the site-index page,
//! because `127.0.0.1` matches no site. A working tunnel serving the wrong page.
//!
//! As a fallback the registry also treats a tunnel's public hostname as an
//! alias for its site (`Registry::site_for_host`). That is the only way a
//! *named* Cloudflare tunnel can route, since its origin settings live in the
//! Cloudflare dashboard rather than on our command line.
//!
//! **The Cloudflare token never touches argv.** It is passed as `TUNNEL_TOKEN`
//! in the child's environment, and anything the agent prints that echoes it is
//! scrubbed before it can reach `status` output or an error message.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::process::{Child, Command};

/// How long to wait after each successive failed start. A tunnel that dies
/// instantly is usually a bad token, a label the team doesn't hold, or no
/// network; retrying hard fixes none of those and rate-limits the API.
const BACKOFF: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];
const MAX_FAILURES: u32 = 5;

/// A tunnel that stays up this long counts as healthy, clearing the backoff.
const HEALTHY_AFTER: Duration = Duration::from_secs(30);

/// Where Jetty publishes tunnels. Only used to recognise our own hostnames and
/// to predict the URL before the agent has printed one.
const TUNNEL_SUFFIX: &str = "tunnels.usejetty.online";

/// Cloudflare quick-tunnel hostnames end in this.
const QUICK_SUFFIX: &str = "trycloudflare.com";

/// Which provider carries a tunnel, and the identity that provider needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A label reserved on Jetty.
    Jetty { label: String },
    /// `cloudflared tunnel --url`: random, throwaway URL.
    CfQuick,
    /// `cloudflared tunnel run` with a connector token; `hostname` is the
    /// public name the user mapped to the tunnel in Cloudflare.
    CfNamed { hostname: String },
    /// ngrok, Expose or Pinggy. `name` is the ngrok hostname or Expose
    /// subdomain asked for; empty for a random one.
    Agent { tool: &'static str, name: String },
}

impl Kind {
    /// Build a kind from what config stores: the provider, plus the site's
    /// `share` value (Jetty label / Cloudflare hostname / `quick`).
    pub fn from_config(provider: &str, share: &str) -> Kind {
        if let Some(tool) = paddock_core::share::AGENTS
            .into_iter()
            .find(|a| *a == provider)
        {
            let name = if share == paddock_core::share::QUICK_MARKER {
                String::new()
            } else {
                share.to_lowercase()
            };
            return Kind::Agent { tool, name };
        }
        if provider == paddock_core::share::PROVIDER_CLOUDFLARE {
            if share == paddock_core::share::QUICK_MARKER || !share.contains('.') {
                Kind::CfQuick
            } else {
                Kind::CfNamed {
                    hostname: share.to_lowercase(),
                }
            }
        } else {
            Kind::Jetty {
                label: share.to_string(),
            }
        }
    }

    pub fn provider(&self) -> &'static str {
        match self {
            Kind::Jetty { .. } => paddock_core::share::PROVIDER_JETTY,
            Kind::CfQuick | Kind::CfNamed { .. } => paddock_core::share::PROVIDER_CLOUDFLARE,
            Kind::Agent { tool, .. } => tool,
        }
    }

    pub fn mode(&self) -> &'static str {
        match self {
            Kind::Jetty { .. } => "reserved",
            Kind::CfQuick => "quick",
            Kind::CfNamed { .. } => "named",
            Kind::Agent { name, .. } if name.is_empty() => "quick",
            Kind::Agent { .. } => "reserved",
        }
    }

    /// Every agent but Jetty's: recorded by process group, URL re-read.
    fn recorded_agent(&self) -> bool {
        !matches!(self, Kind::Jetty { .. })
    }

    /// The identity shown as `LABEL` in status.
    fn display(&self) -> String {
        match self {
            Kind::Jetty { label } => label.clone(),
            Kind::CfQuick => "quick".into(),
            Kind::CfNamed { hostname } => hostname.clone(),
            Kind::Agent { name, .. } if name.is_empty() => "quick".into(),
            Kind::Agent { name, .. } => name.clone(),
        }
    }

    /// A URL we can state before the agent has printed one.
    fn predicted_url(&self) -> Option<String> {
        match self {
            Kind::Jetty { label } => Some(format!("https://{label}.{TUNNEL_SUFFIX}")),
            Kind::CfQuick => None,
            Kind::CfNamed { hostname } => Some(format!("https://{hostname}")),
            Kind::Agent { .. } => None,
        }
    }

    /// Pull this provider's public URL out of agent output.
    fn scrape(&self, text: &str) -> Option<String> {
        match self {
            Kind::Jetty { .. } => scrape_jetty_url(text),
            Kind::CfQuick => parse_quick_url(text),
            Kind::Agent { tool, name } => scrape_agent_url(tool, name, text),
            Kind::CfNamed { hostname } => {
                // A named tunnel's hostname is configured, not announced; the
                // agent only tells us it registered a connection.
                text.contains("Registered tunnel connection")
                    .then(|| format!("https://{hostname}"))
            }
        }
    }
}

struct Tunnel {
    kind: Kind,
    /// The site's canonical local hostname, e.g. `placeholder.test`. This is
    /// what the agent sends as `Host`, and therefore what paddock routes on.
    host: String,
    /// paddock's http port, which the agent forwards to.
    port: u16,
    child: Option<Child>,
    /// The agent's process group, so stopping it takes the whole tree.
    pgid: Option<u32>,
    started: Instant,
    failures: u32,
    retry_at: Option<Instant>,
    /// The public URL, once the agent has announced it.
    url: Option<String>,
    detail: Option<String>,
    /// Machine-readable reason for `detail`.
    problem: Option<&'static str>,
    log: PathBuf,
    /// Where this run's output starts in the (append-only) log. URLs and errors
    /// are only read from here on: a quick tunnel gets a *new* URL on every
    /// restart, and reading the whole file would report the last run's dead one.
    log_offset: u64,
    /// The token handed to this run, kept only to scrub it from anything the
    /// agent echoes. Never logged, never in `ShareInfo`.
    secret: Option<String>,
}

/// What `paddock share` and the GUI display for one site.
#[derive(Clone, Debug)]
pub struct ShareInfo {
    pub site: String,
    pub kind: Kind,
    pub label: String,
    pub running: bool,
    pub pgid: Option<u32>,
    pub url: Option<String>,
    pub detail: Option<String>,
    pub problem: Option<String>,
    pub state: &'static str,
    pub log: String,
}

pub struct Tunnels {
    tunnels: BTreeMap<String, Tunnel>,
    /// The groups last written to the orphan file, to skip redundant writes.
    recorded: Vec<u32>,
}

impl Default for Tunnels {
    fn default() -> Self {
        Self::new()
    }
}

impl Tunnels {
    pub fn new() -> Self {
        Tunnels {
            tunnels: BTreeMap::new(),
            recorded: Vec::new(),
        }
    }

    /// Ensure `site` has a tunnel of `kind`, starting one if it isn't running.
    /// Idempotent — called from every reconcile and every supervise tick.
    pub fn ensure(&mut self, site: &str, kind: &Kind, host: &str, port: u16) {
        if let Some(t) = self.tunnels.get_mut(site) {
            if &t.kind == kind && t.port == port && t.host == host {
                if t.is_alive() {
                    return;
                }
            } else {
                // A new label, provider or hostname is a new URL, so the old
                // agent is serving the wrong name and has to go.
                t.stop();
                self.tunnels.remove(site);
            }
        }

        let entry = self
            .tunnels
            .entry(site.to_string())
            .or_insert_with(|| Tunnel {
                kind: kind.clone(),
                host: host.to_string(),
                port,
                child: None,
                pgid: None,
                started: Instant::now(),
                failures: 0,
                retry_at: None,
                url: None,
                detail: None,
                problem: None,
                log: log_path(site),
                log_offset: 0,
                secret: None,
            });
        entry.host = host.to_string();
        entry.port = port;

        if entry.failures >= MAX_FAILURES {
            return;
        }
        if entry.retry_at.map(|t| Instant::now() < t).unwrap_or(false) {
            return;
        }
        entry.start(site);
        self.record_groups();
    }

    /// Kill tunnel agents left behind by a previous daemon.
    ///
    /// `kill_on_drop` doesn't fire when launchd SIGKILLs us, so agents outlive
    /// the daemon that started them. That is worse than an idle stray process:
    /// the agent still holds its reserved label, and Jetty refuses to create a
    /// second tunnel on a label already in use — so the *new* daemon's agent
    /// fails with "that label is already in use" and the site has no public URL
    /// until someone finds the stray by hand. Worse still, the orphan is running
    /// the arguments it was started with, so a settings change appears to have
    /// no effect while an old tunnel quietly keeps serving.
    ///
    /// **Jetty:** a parent of init is the discriminator, exactly as for orphaned
    /// php-fpm workers: an agent paddock started has paddockd for a parent, and a
    /// `jetty share` you ran yourself in a terminal has your shell.
    ///
    /// **Cloudflare:** that heuristic would be wrong. A named tunnel's argv is
    /// just `cloudflared tunnel run` (the token is in the environment), which is
    /// indistinguishable from the user's own `cloudflared service install` /
    /// `brew services` connector — also parented to init. So cloudflared agents
    /// are reaped only by the process groups this daemon recorded when it
    /// started them, and only if the leader still looks like cloudflared (a
    /// recycled pid must not be signalled).
    pub fn kill_orphans() {
        // Windows has no init to reparent to; paddockd's kill-on-close job object
        // (see `winsys`) already guarantees no agent outlives it.
        #[cfg(windows)]
        return;
        #[cfg(unix)]
        Self::kill_orphans_unix();
    }

    #[cfg(unix)]
    fn kill_orphans_unix() {
        // Machine-wide: an isolated daemon (integration tests) must leave other
        // agents alone.
        if crate::proc::isolated() {
            return;
        }
        Self::kill_recorded_cloudflared();
        let Ok(out) = std::process::Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,command="])
            .output()
        else {
            return;
        };
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if !line.contains("jetty") || !line.contains(" share ") {
                continue;
            }
            let mut fields = line.split_whitespace();
            let (Some(pid), Some("1")) = (fields.next(), fields.next()) else {
                continue;
            };
            let Ok(pid) = pid.parse::<u32>() else {
                continue;
            };
            if pid <= 1 {
                continue;
            }
            crate::proc::signal_pid(pid, "-TERM");
            tracing::info!(pid, "reaped orphaned jetty tunnel agent");
        }
    }

    #[cfg(unix)]
    fn kill_recorded_cloudflared() {
        let Some(path) = groups_file() else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        for pgid in text.lines().filter_map(|l| l.trim().parse::<u32>().ok()) {
            if pgid <= 1 {
                continue;
            }
            let leader = std::process::Command::new("ps")
                .args(["-o", "command=", "-p", &pgid.to_string()])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            if ["cloudflared", "ngrok", "expose", "pinggy"]
                .iter()
                .any(|a| leader.contains(a))
            {
                crate::proc::signal_group(pgid, "-TERM");
                tracing::info!(pgid, "reaped orphaned tunnel agent");
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Persist the live cloudflared process groups for [`Self::kill_orphans`].
    fn record_groups(&mut self) {
        let mut live: Vec<u32> = self
            .tunnels
            .values()
            .filter(|t| t.kind.recorded_agent())
            .filter_map(|t| t.pgid)
            .collect();
        live.sort_unstable();
        if live == self.recorded {
            return;
        }
        if let Some(path) = groups_file() {
            if live.is_empty() {
                let _ = std::fs::remove_file(&path);
            } else {
                let text: String = live.iter().map(|p| format!("{p}\n")).collect();
                let _ = std::fs::write(&path, text);
            }
        }
        self.recorded = live;
    }

    /// Stop tunnels for sites that no longer want one.
    pub fn retain(&mut self, keep: &BTreeSet<String>) {
        let stale: Vec<String> = self
            .tunnels
            .keys()
            .filter(|k| !keep.contains(*k))
            .cloned()
            .collect();
        for site in stale {
            if let Some(mut t) = self.tunnels.remove(&site) {
                t.stop();
                tracing::info!(site, "tunnel stopped");
            }
        }
        self.record_groups();
    }

    /// One supervision pass: reap the dead, restart what should be up, and pick
    /// up a URL the agent has announced since we last looked.
    pub fn supervise(&mut self) {
        let names: Vec<String> = self.tunnels.keys().cloned().collect();
        for site in names {
            let Some(t) = self.tunnels.get_mut(&site) else {
                continue;
            };
            if t.is_alive() {
                if t.url.is_none() || t.kind.recorded_agent() {
                    t.refresh_url();
                }
                if t.failures > 0 && t.started.elapsed() >= HEALTHY_AFTER {
                    t.failures = 0;
                    t.detail = None;
                    t.problem = None;
                }
                continue;
            }
            if t.failures >= MAX_FAILURES {
                continue;
            }
            if t.retry_at.map(|x| Instant::now() < x).unwrap_or(false) {
                continue;
            }
            tracing::info!(site = %site, "tunnel restarting");
            t.start(&site);
        }
        self.record_groups();
    }

    /// Clear a site's failure history and start it again — `paddock share restart`.
    /// The reset matters: a tunnel that gave up (an expired token, say) must be
    /// recoverable without toggling sharing off and on.
    pub fn restart(&mut self, site: &str) -> bool {
        let Some(t) = self.tunnels.get_mut(site) else {
            return false;
        };
        t.stop();
        t.failures = 0;
        t.retry_at = None;
        t.detail = None;
        t.problem = None;
        t.url = None;
        t.start(site);
        self.record_groups();
        true
    }

    pub fn statuses(&self) -> Vec<ShareInfo> {
        self.tunnels
            .iter()
            .map(|(site, t)| ShareInfo {
                site: site.clone(),
                kind: t.kind.clone(),
                label: t.kind.display(),
                running: t.child.is_some(),
                pgid: t.pgid,
                url: t.url.clone(),
                detail: t.detail.clone(),
                problem: t.problem.map(str::to_string),
                state: state_of(t.child.is_some(), t.url.is_some(), t.failures),
                log: t.log.to_string_lossy().into_owned(),
            })
            .collect()
    }

    /// Map a public tunnel hostname back to the site it belongs to.
    ///
    /// This is what lets a request arriving from the edge — whose `Host` is the
    /// tunnel name, not a `.test` name — reach the right site. Matched against
    /// configured identities rather than only running tunnels, so a request
    /// landing while the agent is mid-restart still routes instead of falling
    /// through to the index page.
    ///
    /// Hostnames match *exactly* (never by suffix): another user's
    /// `foo.example.com` must not be claimed because ours is `example.com`.
    /// A quick tunnel's current `*.trycloudflare.com` URL also counts.
    pub fn site_for_tunnel_host(&self, host: &str) -> Option<String> {
        let bare = host.split(':').next().unwrap_or(host).to_lowercase();
        self.tunnels
            .iter()
            .find(|(_, t)| match &t.kind {
                Kind::Jetty { label } => bare
                    .strip_suffix(&format!(".{TUNNEL_SUFFIX}"))
                    .is_some_and(|l| l == label.to_lowercase()),
                Kind::CfNamed { hostname } => bare == *hostname,
                Kind::Agent { .. } => t
                    .url
                    .as_deref()
                    .and_then(|u| u.strip_prefix("https://"))
                    .is_some_and(|h| h == bare),
                Kind::CfQuick => t
                    .url
                    .as_deref()
                    .and_then(|u| u.strip_prefix("https://"))
                    .is_some_and(|h| h.eq_ignore_ascii_case(&bare)),
            })
            .map(|(site, _)| site.clone())
    }
}

/// `live`, `connecting`, `reconnecting` (down, retrying) or `failed` (gave up).
fn state_of(running: bool, has_url: bool, failures: u32) -> &'static str {
    match (running, has_url) {
        (true, true) => "live",
        (true, false) => "connecting",
        (false, _) if failures >= MAX_FAILURES => "failed",
        (false, _) => "reconnecting",
    }
}

/// The failure count after an exit. An agent that ran long enough was healthy,
/// so its death is a fresh first failure rather than the next rung of the ladder.
fn failures_after_exit(failures: u32, ran: Duration) -> u32 {
    if ran >= HEALTHY_AFTER {
        1
    } else {
        failures + 1
    }
}

/// Why the agent's output says it died, when it says so plainly.
struct Diagnosis {
    problem: &'static str,
    message: String,
    /// Retrying can't fix it (wrong token, unreserved label): give up at once
    /// instead of climbing the backoff ladder and rate-limiting the API.
    permanent: bool,
}

fn diagnose(kind: &Kind, line: &str) -> Option<Diagnosis> {
    let lower = line.to_lowercase();
    match kind {
        Kind::Agent { tool: "ngrok", .. } if lower.contains("err_ngrok_4018") => Some(Diagnosis {
            problem: "token_missing",
            message: "ngrok isn't signed in. Run `ngrok config add-authtoken <token>`, then \
                      `paddock share restart`."
                .into(),
            permanent: true,
        }),
        Kind::Jetty { label } if lower.contains("not reserved") => Some(Diagnosis {
            problem: "label_not_reserved",
            message: format!(
                "{} Reserve `{label}` first (Domains in the Jetty dashboard, or \
                 `jetty domains`), or pick a label your crew holds and run \
                 `paddock share on <site> --label <label>`.",
                line.trim()
            ),
            permanent: true,
        }),
        Kind::CfNamed { .. } | Kind::CfQuick
            if lower.contains("unauthorized")
                || lower.contains("invalid tunnel secret")
                || lower.contains("token is not valid")
                || lower.contains("invalid token") =>
        {
            Some(Diagnosis {
                problem: "token_invalid",
                message: "Cloudflare rejected the connector token. Copy a fresh one from \
                          Zero Trust > Networks > Tunnels, then `paddock share token set \
                          cloudflare` and `paddock share restart <site>`."
                    .into(),
                permanent: true,
            })
        }
        _ => None,
    }
}

impl Tunnel {
    fn is_alive(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                let ran = self.started.elapsed();
                self.child = None;
                self.pgid = None;
                self.url = None;
                self.failures = failures_after_exit(self.failures, ran);
                let last = self.last_error_line();
                let diag = last.as_deref().and_then(|l| diagnose(&self.kind, l));
                if let Some(d) = &diag {
                    if d.permanent {
                        self.failures = MAX_FAILURES;
                    }
                    self.problem = Some(d.problem);
                }
                self.detail = Some(match diag {
                    Some(d) => d.message,
                    None => {
                        let tail = last.map(|l| format!(": {l}")).unwrap_or_default();
                        if self.failures >= MAX_FAILURES {
                            format!(
                                "exited ({status}) {} times — giving up{tail}. {} then \
                                 `paddock share restart`.",
                                self.failures,
                                self.doctor_hint()
                            )
                        } else {
                            format!("exited ({status}) — reconnecting{tail}")
                        }
                    }
                });
                self.retry_at = Some(Instant::now() + backoff_for(self.failures));
                false
            }
            Err(_) => {
                self.child = None;
                self.pgid = None;
                false
            }
        }
    }

    fn doctor_hint(&self) -> &'static str {
        match self.kind {
            Kind::Jetty { .. } => "Check `jetty doctor`,",
            _ => "Check `paddock share logs`,",
        }
    }

    /// This run's output, with the token (if any) scrubbed out.
    fn run_output(&self) -> String {
        let text = read_from(&self.log, self.log_offset);
        scrub(&text, self.secret.as_deref())
    }

    fn refresh_url(&mut self) {
        // An agent announces once; nothing it logs later may move the URL.
        if matches!(self.kind, Kind::Agent { .. }) && self.url.is_some() {
            return;
        }
        let text = self.run_output();
        if let Some(u) = self.kind.scrape(&text) {
            self.url = Some(u);
        } else if self.url.is_none() {
            self.url = match &self.kind {
                // Jetty reuses its label, so the predicted name is right even
                // before the agent has said so.
                Kind::Jetty { .. } => self.kind.predicted_url(),
                _ => None,
            };
        }
    }

    /// The newest plausible error in this run's output, ANSI-stripped, scrubbed
    /// and bounded.
    fn last_error_line(&self) -> Option<String> {
        last_error_line(&self.run_output())
    }

    /// Record why a start attempt failed and when to try again.
    fn fail(&mut self, site: &str, problem: &'static str, detail: String, permanent: bool) {
        self.failures = if permanent {
            MAX_FAILURES
        } else {
            self.failures + 1
        };
        self.problem = Some(problem);
        self.detail = Some(detail);
        self.retry_at = Some(Instant::now() + backoff_for(self.failures));
        tracing::warn!(site, problem, "tunnel could not start");
    }

    fn start(&mut self, site: &str) {
        self.log_offset = std::fs::metadata(&self.log).map(|m| m.len()).unwrap_or(0);
        self.problem = None;
        self.secret = None;
        let spawned = match self.kind.clone() {
            Kind::Jetty { label } => self.start_jetty(site, &label),
            Kind::CfQuick => self.start_cloudflared(site, false),
            Kind::CfNamed { .. } => self.start_cloudflared(site, true),
            Kind::Agent { tool, name } => self.start_agent(site, tool, &name),
        };
        if let Some((mut cmd, bin)) = spawned {
            cmd.stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::from(open_log(&self.log)))
                .stderr(std::process::Stdio::from(open_log(&self.log)))
                .kill_on_drop(true);
            crate::proc::own_group(&mut cmd);
            match cmd.spawn() {
                Ok(child) => {
                    self.pgid = child.id();
                    self.child = Some(child);
                    self.started = Instant::now();
                    self.url = None;
                    self.detail = None;
                    tracing::info!(site, provider = self.kind.provider(), "tunnel started");
                }
                Err(e) => {
                    self.secret = None;
                    self.failures += 1;
                    self.detail = Some(format!("could not start {}: {e}", bin.display()));
                    self.retry_at = Some(Instant::now() + backoff_for(self.failures));
                    tracing::warn!(site, error = %e, "tunnel failed to start");
                }
            }
        }
    }

    fn start_jetty(&mut self, site: &str, label: &str) -> Option<(Command, PathBuf)> {
        // `--host` is the site's own `.test` name rather than 127.0.0.1, because
        // the agent copies it into the `Host` header of everything it forwards
        // and that header is how paddock picks the site. An IP here connects fine
        // and then serves the wrong page — see the module docs.
        let args = [
            "share".to_string(),
            self.port.to_string(),
            format!("--host={}", self.host),
            format!("--subdomain={label}"),
            // Deliberately *not* --no-delete-on-exit. Permanence comes from the
            // reserved label, which the team owns and which resolves to the
            // same URL every time; the tunnel record is per-run. Leaving the
            // record registered instead means a stopped agent still holds the
            // label, and the next start is refused it ("that label is already
            // in use by an active tunnel") — the site loses the very URL the
            // flag was meant to preserve.
            "--delete-on-exit".to_string(),
            // Health-probing the proxy would only prove the proxy is up, which
            // we already know — and a site that is briefly 502ing must not stop
            // its tunnel from existing.
            "--no-health-check".to_string(),
        ];

        let Some((bin, prefix)) = jetty_launcher() else {
            self.fail(
                site,
                "jetty_missing",
                "can't find the `jetty` CLI, or `cpx` to run it with. The daemon runs under \
                 launchd's minimal PATH, so a Composer-global install isn't visible to it — \
                 install cpx (`composer global require cpx/cpx`) or set JETTY_BIN, then \
                 `paddock share restart`."
                    .to_string(),
                false,
            );
            return None;
        };

        let mut cmd = Command::new(&bin);
        // The jetty/cpx launcher is a `#!/usr/bin/env php` script; launchd's
        // PATH has no Homebrew, so it died with "env: php: No such file".
        cmd.args(&prefix)
            .args(&args)
            .env("PATH", crate::devserver::path_with_toolchains());
        Some((cmd, bin))
    }

    fn start_cloudflared(&mut self, site: &str, named: bool) -> Option<(Command, PathBuf)> {
        let Some(bin) = cloudflared_bin() else {
            self.fail(
                site,
                "cloudflared_missing",
                "cloudflared isn't installed. Install it with `brew install cloudflared` \
                 (paddock never installs it for you), then `paddock share restart`."
                    .to_string(),
                false,
            );
            return None;
        };
        let mut cmd = Command::new(&bin);
        cmd.env("PATH", crate::devserver::path_with_toolchains())
            // Whatever the daemon inherited, a stray token must not leak in.
            .env_remove("TUNNEL_TOKEN")
            .env_remove("TUNNEL_TOKEN_FILE");
        if named {
            let Some(token) = paddock_core::share::get_token() else {
                self.fail(
                    site,
                    "token_missing",
                    "no Cloudflare tunnel token is stored. Run `paddock share token set \
                     cloudflare` (reads stdin), then `paddock share restart`."
                        .to_string(),
                    true,
                );
                return None;
            };
            // The token goes in the environment, not argv: `ps` shows argv to
            // every process on the machine, and crash reports quote it.
            cmd.args(["tunnel", "--no-autoupdate", "run"])
                .env("TUNNEL_TOKEN", &token);
            self.secret = Some(token);
        } else {
            cmd.args([
                "tunnel",
                "--no-autoupdate",
                "--url",
                &format!("http://127.0.0.1:{}", self.port),
                // cloudflared rewrites Host to this, so the request routes to
                // the site exactly as `<site>.test` does locally.
                "--http-host-header",
                &self.host,
            ]);
        }
        Some((cmd, bin))
    }

    fn start_agent(&mut self, site: &str, tool: &str, name: &str) -> Option<(Command, PathBuf)> {
        let Some(bin) = agent_bin(tool) else {
            self.fail(
                site,
                "agent_missing",
                format!("{} Then `paddock share restart`.", install_hint(tool)),
                false,
            );
            return None;
        };
        let mut cmd = Command::new(&bin);
        cmd.args(agent_args(tool, name, &self.host, self.port))
            .env("PATH", crate::devserver::path_with_toolchains());
        Some((cmd, bin))
    }

    fn stop(&mut self) {
        if let Some(pgid) = self.pgid.take() {
            crate::proc::signal_group(pgid, "-TERM");
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
        self.url = None;
        self.secret = None;
    }
}

// ---- ngrok, Expose, Pinggy --------------------------------------------------------

/// Each one forwards to paddock's http port with the site's own name as `Host`,
/// which is how the proxy picks the site.
fn agent_args(tool: &str, name: &str, host: &str, port: u16) -> Vec<String> {
    let owned = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match tool {
        paddock_core::share::PROVIDER_NGROK => {
            let mut a = owned(&["http", &format!("127.0.0.1:{port}")]);
            a.push(format!("--host-header={host}"));
            a.extend(owned(&["--log=stdout", "--log-format=logfmt"]));
            if !name.is_empty() {
                a.push(format!("--url=https://{name}"));
            }
            a
        }
        paddock_core::share::PROVIDER_EXPOSE => {
            // No Host option: Expose sends the shared target as `Host`.
            let mut a = owned(&["share", &format!("http://{host}:{port}")]);
            if !name.is_empty() {
                a.push(format!("--subdomain={name}"));
            }
            a
        }
        // Pinggy is a third party: it gets no key, agent or X11 from the
        // user, and the user's ssh config is not read.
        _ => owned(&[
            "-F",
            "/dev/null",
            "-a",
            "-x",
            "-o",
            "IdentityAgent=none",
            "-o",
            "IdentityFile=none",
            "-o",
            "PubkeyAuthentication=no",
            "-o",
            "ForwardX11=no",
            "-o",
            &format!("UserKnownHostsFile=\"{}\"", known_hosts().display()),
            "-o",
            "GlobalKnownHostsFile=/dev/null",
            "-p",
            "443",
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ExitOnForwardFailure=yes",
            &format!("-R0:127.0.0.1:{port}"),
            "free.pinggy.io",
            &format!("u:Host:{host}"),
        ]),
    }
}

/// Paddock's own, so the user's `known_hosts` is neither read nor written.
fn known_hosts() -> PathBuf {
    let dir = paddock_core::paths::paddock_dir(None).unwrap_or_else(|_| PathBuf::from("/tmp"));
    std::fs::create_dir_all(&dir).ok();
    dir.join("pinggy_known_hosts")
}

/// The public URL from the first startup announcement. Later log lines carry
/// visitors' request paths, so only the announcement's own shape counts, on the
/// provider's domains or the hostname the user asked for.
fn scrape_agent_url(tool: &str, name: &str, text: &str) -> Option<String> {
    let domains: &[&str] = match tool {
        paddock_core::share::PROVIDER_NGROK => &[
            ".ngrok-free.app",
            ".ngrok-free.dev",
            ".ngrok.app",
            ".ngrok.dev",
            ".ngrok.io",
        ],
        paddock_core::share::PROVIDER_EXPOSE => &[".sharedwithexpose.com", ".expose.dev"],
        _ => &[".pinggy.link", ".pinggy.online", ".pinggy-free.link"],
    };
    strip_ansi(text).lines().find_map(|line| {
        let url = match tool {
            paddock_core::share::PROVIDER_NGROK => {
                line.split_once(" msg=\"started tunnel\" obj=tunnels")?
                    .1
                    .rsplit_once(" url=")?
                    .1
            }
            paddock_core::share::PROVIDER_EXPOSE => {
                line.trim().strip_prefix("Public URL")?.trim_start()
            }
            _ => line.trim(),
        };
        let host = url
            .trim_end()
            .strip_prefix("https://")?
            .trim_end_matches('/')
            .to_lowercase();
        let plain = !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
        let ours = domains.iter().any(|d| host.ends_with(d))
            || (tool == paddock_core::share::PROVIDER_NGROK && host == name);
        (plain && ours).then(|| format!("https://{host}"))
    })
}

/// `NGROK_BIN`, `EXPOSE_BIN`, `PINGGY_SSH_BIN` win. An isolated daemon (tests)
/// uses nothing else, so a test can never open a real tunnel.
pub fn agent_bin(tool: &str) -> Option<PathBuf> {
    let (var, name) = match tool {
        paddock_core::share::PROVIDER_NGROK => ("NGROK_BIN", "ngrok"),
        paddock_core::share::PROVIDER_EXPOSE => ("EXPOSE_BIN", "expose"),
        _ => ("PINGGY_SSH_BIN", "ssh"),
    };
    if let Some(explicit) = std::env::var_os(var) {
        let p = PathBuf::from(explicit);
        return p.is_file().then_some(p);
    }
    if crate::proc::isolated() {
        return None;
    }
    std::env::split_paths(&crate::devserver::path_with_toolchains())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

pub fn install_hint(tool: &str) -> &'static str {
    match tool {
        paddock_core::share::PROVIDER_NGROK => {
            "Install ngrok (`brew install ngrok`) and sign in with `ngrok config add-authtoken`."
        }
        paddock_core::share::PROVIDER_EXPOSE => {
            "Install Expose (`composer global require beyondcode/expose`) and sign in with `expose token`."
        }
        _ => "Pinggy only needs the OpenSSH client.",
    }
}

// ---- provider discovery ---------------------------------------------------------------

/// Find `cloudflared`. `CLOUDFLARED_BIN` wins (and lets tests point at a shim
/// rather than whatever Homebrew has installed); then the daemon's toolchain
/// PATH, which includes Homebrew's directories that launchd's PATH omits.
pub fn cloudflared_bin() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("CLOUDFLARED_BIN") {
        let p = PathBuf::from(explicit);
        return p.is_file().then_some(p);
    }
    std::env::split_paths(&crate::devserver::path_with_toolchains())
        .map(|d| d.join("cloudflared"))
        .find(|p| p.is_file())
}

fn run_version(bin: &std::path::Path, prefix: &[String]) -> Option<String> {
    let mut child = std::process::Command::new(bin)
        .args(prefix)
        .arg("--version")
        .env("PATH", crate::devserver::path_with_toolchains())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
}

/// Readiness of each provider, for `paddock share providers` and the GUI.
/// Spawns processes, so never call it under the registry lock.
pub fn providers() -> Vec<paddock_core::ipc::ShareProviderInfo> {
    use paddock_core::ipc::ShareProviderInfo;
    let jetty = jetty_launcher();
    let jetty_info = ShareProviderInfo {
        id: "jetty".into(),
        name: "Jetty".into(),
        installed: jetty.is_some(),
        version: jetty
            .as_ref()
            .filter(|(_, prefix)| prefix.is_empty())
            .and_then(|(bin, _)| run_version(bin, &[])),
        path: jetty.as_ref().map(|(b, _)| b.display().to_string()),
        configured: jetty.is_some(),
        token: false,
        hint: jetty.is_none().then(|| {
            "Install cpx (`composer global require cpx/cpx`) or the jetty CLI, then \
             reserve a label (`jetty domains`)."
                .to_string()
        }),
    };
    let cf = cloudflared_bin();
    let token = paddock_core::share::has_token();
    let cf_info = ShareProviderInfo {
        id: "cloudflare".into(),
        name: "Cloudflare".into(),
        installed: cf.is_some(),
        version: cf.as_ref().and_then(|b| run_version(b, &[])),
        path: cf.as_ref().map(|b| b.display().to_string()),
        // Quick tunnels need only the binary; the token is for named mode.
        configured: cf.is_some(),
        token,
        hint: if cf.is_none() {
            Some("Install cloudflared with `brew install cloudflared`.".to_string())
        } else if !token {
            Some(
                "Quick tunnels are ready. For a named tunnel, store a connector token: \
                 `paddock share token set cloudflare`."
                    .to_string(),
            )
        } else {
            None
        },
    };
    let agents = paddock_core::share::AGENTS.map(|tool| {
        let bin = agent_bin(tool);
        let name = match tool {
            paddock_core::share::PROVIDER_NGROK => "ngrok",
            paddock_core::share::PROVIDER_EXPOSE => "Expose",
            _ => "Pinggy",
        };
        ShareProviderInfo {
            id: tool.into(),
            name: name.into(),
            installed: bin.is_some(),
            version: None,
            path: bin.as_ref().map(|b| b.display().to_string()),
            configured: bin.is_some(),
            token: false,
            hint: bin.is_none().then(|| install_hint(tool).to_string()),
        }
    });
    let mut all = vec![jetty_info, cf_info];
    all.extend(agents);
    all
}

/// Find the `jetty` binary.
///
/// `PATH` alone is not enough here. The daemon is started by launchd with a
/// deliberately minimal environment — the plist lists the Homebrew and system
/// bin directories and nothing else — while `jetty` installs by default into
/// Composer's global bin dir, which is in *your* shell's PATH and not in the
/// daemon's. Relying on `PATH` therefore works when you run things by hand and
/// fails once launchd owns the process, which is the only way it actually runs.
///
/// `JETTY_BIN` wins when set, so an unusual install is one env var away rather
/// than a code change.
fn jetty_bin() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("JETTY_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    // Order matters, and not for the usual reason. Jetty can be installed more
    // than once on a machine — its own `doctor` warns about exactly this — and
    // the copies drift: here a Composer-global v0.1.60 sat alongside a v0.1.61
    // phar, and the older one crashed resuming a tunnel
    // (`attachTunnel(): $tunnelId must be of type string, int given`), which
    // presents as a tunnel that connects and then dies in a loop. So prefer the
    // installer's own location over Composer's, which is where a stale copy
    // tends to linger after switching install methods.
    let home = paddock_core::paths::home(None).ok();
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(h) = &home {
        candidates.push(h.join(".local/bin/jetty"));
    }
    if let Some(found) = paddock_core::tools::which("jetty") {
        candidates.push(found);
    }
    if let Some(h) = &home {
        candidates.push(h.join(".composer/vendor/bin/jetty"));
        candidates.push(h.join(".config/composer/vendor/bin/jetty"));
    }
    candidates.push(PathBuf::from("/opt/homebrew/bin/jetty"));
    candidates.push(PathBuf::from("/usr/local/bin/jetty"));
    candidates.into_iter().find(|p| p.is_file())
}

/// The Composer package behind the `jetty` CLI, for running it through cpx.
const JETTY_PACKAGE: &str = "jetty/client";

/// How to invoke the Jetty CLI: a program plus any arguments that must precede
/// the ones we want to pass.
///
/// Two shapes, in preference order. An installed binary is used directly. If
/// there is none, the tool is run through [cpx](https://cpx.dev) — `npx` for
/// Composer packages — which fetches and caches `jetty/client` on demand.
///
/// The cpx path is worth having for more than convenience. Every Jetty failure
/// this integration has hit was an *installation* problem rather than a tunnel
/// problem: a Composer-global install invisible to the daemon's launchd PATH,
/// and two installs drifting to different versions where the older one crashed
/// resuming a tunnel. cpx keeps one cached copy it updates itself, so neither
/// can happen.
fn jetty_launcher() -> Option<(PathBuf, Vec<String>)> {
    if let Some(bin) = jetty_bin() {
        return Some((bin, Vec::new()));
    }
    // Same search as the CLI itself: cpx is a Composer-global install, so the
    // daemon's minimal PATH usually can't see it either.
    let home = paddock_core::paths::home(None).ok();
    let cpx = paddock_core::tools::which("cpx").or_else(|| {
        home.as_ref().and_then(|h| {
            [
                h.join(".composer/vendor/bin/cpx"),
                h.join(".config/composer/vendor/bin/cpx"),
            ]
            .into_iter()
            .find(|p| p.is_file())
        })
    })?;
    // `-n` so a fetch never stops on a prompt no one is there to answer.
    Some((cpx, vec![JETTY_PACKAGE.to_string(), "-n".to_string()]))
}

// ---- output parsing -------------------------------------------------------------------

/// Pull the Jetty URL out of the agent's own output.
///
/// Preferred over a predicted URL because it is ground truth: if Jetty hands
/// out a different name than the label asked for — a reservation that lapsed,
/// a fallback to a random subdomain — the printed URL is the one that works.
fn scrape_jetty_url(text: &str) -> Option<String> {
    // Scan newest-first: a reconnect appends a fresh URL and the old one is
    // stale the moment it does.
    text.lines().rev().find_map(|line| {
        let idx = line.find("https://")?;
        let url: String = line[idx..]
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'')
            .collect();
        url.contains(TUNNEL_SUFFIX).then_some(url)
    })
}

/// Pull a `https://<words>.trycloudflare.com` URL out of cloudflared's output.
///
/// cloudflared prints it inside a box, e.g.
/// `INF |  https://quiet-river-1234.trycloudflare.com                |`, and also
/// mentions `trycloudflare.com` in lines that are *not* the URL
/// (`Requesting new quick Tunnel on trycloudflare.com...`, and failures that
/// quote `https://api.trycloudflare.com/tunnel`). Only a scheme-qualified,
/// non-`api` subdomain counts; the newest match wins.
pub fn parse_quick_url(text: &str) -> Option<String> {
    text.lines().rev().find_map(|line| {
        let mut rest = line;
        let mut found = None;
        while let Some(idx) = rest.find("https://") {
            let after = &rest[idx + "https://".len()..];
            let host: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '.')
                .collect();
            let host = host.trim_end_matches('.').to_lowercase();
            if let Some(sub) = host.strip_suffix(&format!(".{QUICK_SUFFIX}")) {
                if !sub.is_empty() && sub != "api" && !sub.contains('.') {
                    found = Some(format!("https://{host}"));
                }
            }
            rest = after;
        }
        found
    })
}

/// Strip ANSI colour codes, which cloudflared and PHP tools both emit.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for n in chars.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Remove every occurrence of `secret` from `text`.
fn scrub(text: &str, secret: Option<&str>) -> String {
    match secret {
        Some(s) if !s.is_empty() => text.replace(s, "[redacted]"),
        _ => text.to_string(),
    }
}

/// The newest line that reads like an error, for the status `detail`.
fn last_error_line(text: &str) -> Option<String> {
    const MARKERS: [&str; 8] = [
        "err",
        "error",
        "not reserved",
        "failed",
        "refused",
        "unauthorized",
        "invalid",
        "already in use",
    ];
    text.lines().rev().find_map(|raw| {
        let line = strip_ansi(raw);
        let line = line.trim();
        let lower = line.to_lowercase();
        // "err" alone would match "server"/"terminal"; require it as a word.
        let hit = MARKERS.iter().any(|m| {
            if *m == "err" {
                lower
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|w| w == "err")
            } else {
                lower.contains(m)
            }
        });
        hit.then(|| line.chars().take(240).collect::<String>())
    })
}

fn read_from(path: &std::path::Path, offset: u64) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let start = (offset as usize).min(bytes.len());
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

fn backoff_for(failures: u32) -> Duration {
    let idx = (failures.max(1) as usize - 1).min(BACKOFF.len() - 1);
    BACKOFF[idx]
}

fn log_path(site: &str) -> PathBuf {
    let dir = paddock_core::paths::logs_dir(None).unwrap_or_else(|_| PathBuf::from("/tmp"));
    std::fs::create_dir_all(&dir).ok();
    dir.join(format!("{site}-share.log"))
}

fn groups_file() -> Option<PathBuf> {
    let dir = paddock_core::paths::runtime_dir(None).ok()?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("share-cloudflared-groups"))
}

fn open_log(path: &std::path::Path) -> std::fs::File {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap_or_else(|_| std::fs::File::create("/dev/null").expect("/dev/null"))
}

/// Keep opted-in sites' tunnels alive for the daemon's lifetime.
pub async fn watch(state: crate::server::DaemonState) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        state.registry.lock().await.supervise_tunnels();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_agents_get_the_site_as_host_and_their_url_is_read() {
        let a = agent_args("ngrok", "", "shop.test", 80);
        assert!(a.contains(&"--host-header=shop.test".to_string()), "{a:?}");
        assert!(agent_args("pinggy", "", "shop.test", 80).contains(&"u:Host:shop.test".to_string()));
        assert_eq!(
            agent_args("expose", "demo", "shop.test", 8080),
            ["share", "http://shop.test:8080", "--subdomain=demo"]
        );
        fn url(t: &str, s: &str) -> Option<String> {
            scrape_agent_url(t, "me.example.com", s)
        }
        let ngrok = "t=1 lvl=info msg=\"update available\" url=https://ngrok.com/dl\nt=2 lvl=info msg=\"started tunnel\" obj=tunnels name=command_line addr=http://127.0.0.1:80 url=https://ab-12.ngrok-free.app\nt=3 lvl=info msg=\"started tunnel\" obj=tunnels url=https://later.ngrok-free.app\n";
        assert_eq!(
            url("ngrok", ngrok).as_deref(),
            Some("https://ab-12.ngrok-free.app"),
            "the first announcement, not a later line"
        );
        let started = " msg=\"started tunnel\" obj=tunnels url=https://";
        let line = |h: &str| format!("lvl=info{started}{h}\n");
        assert_eq!(url("ngrok", &line("evil.example")), None);
        assert!(url("ngrok", &line("me.example.com")).is_some());
        assert_eq!(
            url(
                "ngrok",
                "path=\"/?u=started tunnel url=https://x.ngrok.app\"\n"
            ),
            None
        );
        assert_eq!(
            url("expose", "  Shared site  http://shop.test\n  Public URL  https://shop.sharedwithexpose.com\n").as_deref(),
            Some("https://shop.sharedwithexpose.com")
        );
        assert_eq!(
            url("expose", "GET /Public URL https://x.sharedwithexpose.com\n"),
            None
        );
        assert_eq!(url("expose", "Public URL https://evil.example\n"), None);
        assert_eq!(
            url("pinggy", "Upgrade: https://dashboard.pinggy.io\nhttp://abc.a.free.pinggy.link\nhttps://abc.a.free.pinggy.link\n").as_deref(),
            Some("https://abc.a.free.pinggy.link")
        );
        assert_eq!(url("pinggy", "https://evil.example/x.pinggy.link\n"), None);
        let ssh = agent_args("pinggy", "", "shop.test", 80).join(" ");
        for must in [
            "-F /dev/null",
            "-a ",
            "IdentityAgent=none",
            "IdentityFile=none",
            "PubkeyAuthentication=no",
            "ForwardX11=no",
            "pinggy_known_hosts",
        ] {
            assert!(ssh.contains(must), "{must}: {ssh}");
        }
        assert_eq!(Kind::from_config("ngrok", "quick").mode(), "quick");
    }

    fn tunnel(kind: Kind) -> Tunnel {
        Tunnel {
            kind,
            host: "dply.test".into(),
            port: 80,
            child: None,
            pgid: None,
            started: Instant::now(),
            failures: 0,
            retry_at: None,
            url: None,
            detail: None,
            problem: None,
            log: PathBuf::from("/dev/null"),
            log_offset: 0,
            secret: None,
        }
    }

    #[test]
    fn a_tunnel_hostname_maps_back_to_its_site() {
        // The whole point: a request from the edge carries the public hostname,
        // and without this it matches no `.test` name and lands on the index.
        let mut t = Tunnels::new();
        t.tunnels.insert(
            "dply".to_string(),
            tunnel(Kind::Jetty {
                label: "dply-dev".into(),
            }),
        );

        assert_eq!(
            t.site_for_tunnel_host("dply-dev.tunnels.usejetty.online"),
            Some("dply".to_string())
        );
        // Ports appear on the Host header when a client sends one.
        assert_eq!(
            t.site_for_tunnel_host("dply-dev.tunnels.usejetty.online:443"),
            Some("dply".to_string())
        );
        // A label we don't hold must not be claimed, or one paddock would answer
        // for another user's tunnel.
        assert_eq!(
            t.site_for_tunnel_host("someone-else.tunnels.usejetty.online"),
            None
        );
        // Ordinary local traffic is none of this code's business.
        assert_eq!(t.site_for_tunnel_host("dply.test"), None);
    }

    #[test]
    fn cloudflare_hostnames_match_exactly_never_by_suffix() {
        let mut t = Tunnels::new();
        t.tunnels.insert(
            "a".to_string(),
            tunnel(Kind::CfNamed {
                hostname: "demo.example.com".into(),
            }),
        );
        let mut quick = tunnel(Kind::CfQuick);
        quick.url = Some("https://quiet-river-1234.trycloudflare.com".into());
        t.tunnels.insert("b".to_string(), quick);

        assert_eq!(
            t.site_for_tunnel_host("Demo.Example.com:443"),
            Some("a".into())
        );
        assert_eq!(t.site_for_tunnel_host("evil.demo.example.com"), None);
        assert_eq!(t.site_for_tunnel_host("example.com"), None);
        assert_eq!(
            t.site_for_tunnel_host("quiet-river-1234.trycloudflare.com"),
            Some("b".into())
        );
        // Another quick tunnel's URL (someone else's) is not ours.
        assert_eq!(
            t.site_for_tunnel_host("other-words.trycloudflare.com"),
            None
        );
    }

    #[test]
    fn the_announced_url_wins_over_the_predicted_one() {
        // Jetty fell back to a different name than we asked for; the printed one
        // is the only one that actually resolves.
        assert_eq!(
            scrape_jetty_url(
                "connecting…\nTunnel live at https://fallback-xyz.tunnels.usejetty.online\n"
            )
            .as_deref(),
            Some("https://fallback-xyz.tunnels.usejetty.online")
        );
        // A reconnect appends a newer URL, which supersedes the earlier one.
        assert_eq!(
            scrape_jetty_url(
                "live at https://old.tunnels.usejetty.online\nreconnected: https://new.tunnels.usejetty.online\n"
            )
            .as_deref(),
            Some("https://new.tunnels.usejetty.online")
        );
        // Unrelated URLs in the output are not tunnel URLs.
        assert_eq!(
            scrape_jetty_url("see https://usejetty.online/docs for help\n"),
            None
        );
    }

    #[test]
    fn quick_urls_parse_from_every_cloudflared_format() {
        // The boxed banner cloudflared prints.
        let banner = "2024-05-01T10:00:00Z INF Requesting new quick Tunnel on trycloudflare.com...\n\
2024-05-01T10:00:02Z INF +--------------------------------------------------------------------------------------------+\n\
2024-05-01T10:00:02Z INF |  Your quick Tunnel has been created! Visit it at (it may take some time to be reachable):  |\n\
2024-05-01T10:00:02Z INF |  https://quiet-river-1234.trycloudflare.com                                                |\n\
2024-05-01T10:00:02Z INF +--------------------------------------------------------------------------------------------+\n";
        assert_eq!(
            parse_quick_url(banner).as_deref(),
            Some("https://quiet-river-1234.trycloudflare.com")
        );
        // Bare, with ANSI-free trailing punctuation and no box.
        assert_eq!(
            parse_quick_url("Visit https://a-b-c.trycloudflare.com.").as_deref(),
            Some("https://a-b-c.trycloudflare.com")
        );
        // Newest wins after a reconnect.
        assert_eq!(
            parse_quick_url(
                "| https://old-one.trycloudflare.com |\n| https://new-one.trycloudflare.com |\n"
            )
            .as_deref(),
            Some("https://new-one.trycloudflare.com")
        );
        // Lines that mention the domain without being the URL.
        assert_eq!(
            parse_quick_url("INF Requesting new quick Tunnel on trycloudflare.com..."),
            None
        );
        assert_eq!(
            parse_quick_url(
                "ERR Error unmarshaling QuickTunnel response: Post \"https://api.trycloudflare.com/tunnel\": EOF"
            ),
            None
        );
        // Other hosts are not ours, and neither is a lookalike.
        assert_eq!(
            parse_quick_url("see https://developers.cloudflare.com/docs"),
            None
        );
        assert_eq!(
            parse_quick_url("https://evil.com/https://x.trycloudflare.com.evil.com"),
            None
        );
    }

    #[test]
    fn only_this_runs_output_is_read() {
        let dir = std::env::temp_dir().join(format!("paddock-share-offset-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("share.log");
        std::fs::write(&log, "| https://old-run.trycloudflare.com |\n").unwrap();
        let offset = std::fs::metadata(&log).unwrap().len();
        // Right after a restart nothing new has been printed: the stale URL
        // from the previous run must not be reported.
        assert_eq!(parse_quick_url(&read_from(&log, offset)), None);
        std::fs::write(
            &log,
            "| https://old-run.trycloudflare.com |\n| https://new-run.trycloudflare.com |\n",
        )
        .unwrap();
        assert_eq!(
            parse_quick_url(&read_from(&log, offset)).as_deref(),
            Some("https://new-run.trycloudflare.com")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_backoff_ladder_is_bounded_and_resets_after_a_healthy_run() {
        assert_eq!(backoff_for(0), BACKOFF[0]);
        assert_eq!(backoff_for(1), BACKOFF[0]);
        assert_eq!(backoff_for(3), BACKOFF[2]);
        assert_eq!(backoff_for(99), BACKOFF[BACKOFF.len() - 1]);

        // Quick deaths climb the ladder...
        let mut f = 0;
        for _ in 0..3 {
            f = failures_after_exit(f, Duration::from_secs(1));
        }
        assert_eq!(f, 3);
        // ...a long healthy run starts over.
        assert_eq!(failures_after_exit(f, HEALTHY_AFTER), 1);
    }

    #[test]
    fn states_cover_connecting_live_retrying_and_given_up() {
        assert_eq!(state_of(true, true, 0), "live");
        assert_eq!(state_of(true, false, 0), "connecting");
        assert_eq!(state_of(false, false, 2), "reconnecting");
        assert_eq!(state_of(false, false, MAX_FAILURES), "failed");
        // A run that reached the give-up count while still running reads live.
        assert_eq!(state_of(true, true, MAX_FAILURES), "live");
    }

    #[test]
    fn an_unreserved_jetty_label_is_explained_and_not_retried() {
        let kind = Kind::Jetty {
            label: "dply-dev".into(),
        };
        let d = diagnose(
            &kind,
            "This hostname label is not reserved for your crew. Reserve it first.",
        )
        .expect("recognised");
        assert_eq!(d.problem, "label_not_reserved");
        assert!(d.permanent);
        assert!(d.message.contains("not reserved for your crew"));
        assert!(d.message.contains("jetty domains"));
        // The same words from the wrong provider mean nothing.
        assert!(diagnose(&Kind::CfQuick, "label not reserved").is_none());
        assert!(diagnose(&kind, "connection reset by peer").is_none());
    }

    #[test]
    fn a_rejected_token_is_permanent_and_never_quotes_anything() {
        let kind = Kind::CfNamed {
            hostname: "a.example.com".into(),
        };
        let d = diagnose(
            &kind,
            "ERR Unauthorized: Invalid tunnel secret token=SECRETVALUE",
        )
        .expect("recognised");
        assert_eq!(d.problem, "token_invalid");
        assert!(d.permanent);
        // The message is ours, not the agent's line, so nothing it echoed leaks.
        assert!(!d.message.contains("SECRETVALUE"));
    }

    #[test]
    fn the_token_is_scrubbed_from_agent_output() {
        let secret = "eyJhIjoiYWJjIiwidCI6InNlY3JldCJ9";
        let text = format!("ERR connect failed with token {secret} rejected\nsecond {secret}");
        let clean = scrub(&text, Some(secret));
        assert!(!clean.contains(secret));
        assert!(clean.contains("[redacted]"));
        assert_eq!(scrub("plain", None), "plain");
    }

    #[test]
    fn error_lines_are_found_cleaned_and_bounded() {
        let text =
            "INF starting\n\u{1b}[31mERR\u{1b}[0m failed to connect to the edge\nINF retrying\n";
        assert_eq!(
            last_error_line(text).as_deref(),
            Some("ERR failed to connect to the edge")
        );
        assert_eq!(last_error_line("INF all good\nINF still good\n"), None);
        // "server" contains "err" but isn't an error.
        assert_eq!(last_error_line("INF server started\n"), None);
        let long = format!("ERR {}", "x".repeat(1000));
        assert_eq!(last_error_line(&long).unwrap().chars().count(), 240);
    }

    #[test]
    fn config_maps_to_the_right_kind() {
        assert_eq!(
            Kind::from_config("jetty", "my-label"),
            Kind::Jetty {
                label: "my-label".into()
            }
        );
        // No provider recorded = a pre-provider site = Jetty.
        assert_eq!(
            Kind::from_config("", "legacy"),
            Kind::Jetty {
                label: "legacy".into()
            }
        );
        assert_eq!(Kind::from_config("cloudflare", "quick"), Kind::CfQuick);
        assert_eq!(
            Kind::from_config("cloudflare", "Demo.Example.com"),
            Kind::CfNamed {
                hostname: "demo.example.com".into()
            }
        );
        assert!(Kind::CfQuick.predicted_url().is_none());
        assert_eq!(
            Kind::CfNamed {
                hostname: "x.example.com".into()
            }
            .predicted_url()
            .as_deref(),
            Some("https://x.example.com")
        );
    }
}
