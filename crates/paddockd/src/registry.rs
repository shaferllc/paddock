//! The daemon's live view of local sites: the persisted [`LocalConfig`], the
//! php-fpm masters, and the mutations the CLI drives (park / link / unpark /
//! unlink / secure / use-php / reload).
//!
//! Requests are served via php-fpm (see [`crate::fpm`]) + FastCGI rather than
//! `php -S`, so a warm worker pool handles each request. One master per PHP
//! binary serves every site on that version; [`Registry::resolve_request`]
//! gives the proxy the document root + FastCGI address for a host.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use paddock_core::config::LocalConfig;
use paddock_core::ipc::SiteInfo;
use paddock_core::sites::{self, ResolvedSite};
use paddock_core::xdebug::Mode;

use crate::fpm::{FpmManager, MasterKey};

/// A linked site's branch-aware-database configuration, as stored on its Link.
#[derive(Clone)]
pub struct BranchDbState {
    pub path: PathBuf,
    pub database: Option<String>,
    pub db_branch: Option<String>,
    /// Postgres port when not the default 5432.
    pub port: Option<u16>,
}

/// Everything the proxy needs to serve one request for a site.
pub struct SiteRoute {
    pub docroot: PathBuf,
    pub fpm_addr: SocketAddr,
    pub secure: bool,
    /// If set, the site runs on an Octane server at this loopback port — the
    /// proxy forwards to it instead of serving over FastCGI.
    pub upstream: Option<u16>,
    /// `PADDOCK_FLAG_*` params for this site on its checked-out branch.
    pub flags: Vec<(String, String)>,
    /// Set for a WordPress site: the network kind (subdirectory networks need the
    /// proxy to strip the sub-site prefix off core paths).
    pub wp: Option<paddock_core::wordpress::Multisite>,
}

/// Per-site routing data computed at reconcile time.
struct RouteInfo {
    /// Project root and runtime, for the queue/schedule supervisors.
    path: PathBuf,
    runtime: Option<String>,
    docroot: PathBuf,
    php_bin: PathBuf,
    /// Which php-fpm master this site belongs to, together with `php_bin` and
    /// `profile`.
    xdebug: Mode,
    /// Whether this site's master has the SPX profiler loaded.
    profile: bool,
    /// This site's opcache preload script (absolute), if any. A preloaded site
    /// belongs to its own master, so this is part of the master identity too.
    preload: Option<PathBuf>,
    /// Effective PHP extension overrides (`+name` / `-name`); part of the master
    /// identity. Empty = the shared master.
    exts: Vec<String>,
    secure: bool,
    upstream: Option<u16>,
    /// WordPress network kind, when the project is WordPress (decided at reconcile).
    wp: Option<paddock_core::wordpress::Multisite>,
}

/// Repo-derived facts about a site — its framework label, required-PHP
/// constraint, and Node pin — cached at reconcile time. Reading these means
/// touching the project's `composer.json` (twice, historically) and up to three
/// node files; `site_infos()` behind the `paddock sites` the GUI polls constantly
/// did that for every site on every call. Refreshed once per reconcile, exactly
/// like `xdebug_installed`/`spx_installed`.
#[derive(Default, Clone)]
struct SiteMeta {
    /// Framework, project kind, required PHP, and the JavaScript framework —
    /// everything read from the project's manifests in one pass.
    project: paddock_core::sites::ProjectMeta,
    node: Option<paddock_core::node::Pin>,
    /// The site's package manager, `None` when the repo has no `package.json`.
    /// Detected here rather than per request: it stats a handful of lockfiles
    /// and may read package.json, which is exactly the per-site file work this
    /// cache exists to keep off the `paddock sites` path.
    agent: Option<paddock_core::node::AgentChoice>,
    /// A site type detected in the project (`name`, `label`). Only ever shown
    /// as a suggestion: adapters run repo commands, so choosing one is the
    /// user's act (`paddock adapter set`).
    suggestion: Option<(String, String)>,
}

/// Database variables pointing a site at a running local service of the
/// adapter's engine (a managed instance first, else the engine's default port),
/// unless the project's `.env` already chose a database. Empty when there is
/// nothing to wire: no `db_env` style, a database of the user's own, or no
/// service running.
fn adapter_db_env(
    a: &paddock_core::adapter::Adapter,
    site: &str,
    project: &std::path::Path,
) -> BTreeMap<String, String> {
    let engine = a.db.as_deref().unwrap_or("postgres");
    if !paddock_core::adapter::wants_db_env(&a.db_env, project) {
        return BTreeMap::new();
    }
    let managed = paddock_core::paths::services_config(None)
        .ok()
        .and_then(|p| paddock_core::config::ServicesConfig::load(&p).ok())
        .and_then(|c| {
            c.instances
                .into_iter()
                .find(|i| i.engine == engine && crate::services::port_open(i.port))
                .map(|i| (i.engine, i.port))
        });
    let found = managed.or_else(|| {
        paddock_core::catalog::find(engine)
            .filter(|d| crate::services::port_open(d.default_port))
            .map(|d| (engine.to_string(), d.default_port))
    });
    match found {
        Some((eng, port)) => {
            paddock_core::adapter::db_env_vars(&a.db_env, &eng, port, &site.replace('-', "_"))
        }
        None => BTreeMap::new(),
    }
}

/// The adapter a non-PHP project looks like, if any.
fn suggest_adapter(
    all: &BTreeMap<String, paddock_core::adapter::Adapter>,
    path: &std::path::Path,
    project: &paddock_core::sites::ProjectMeta,
) -> Option<(String, String)> {
    if project.kind == paddock_core::sites::ProjectKind::Php {
        return None;
    }
    paddock_core::adapter::detect(path, all).map(|(n, a)| {
        let label = if a.label.is_empty() {
            n.to_string()
        } else {
            a.label.clone()
        };
        (n.to_string(), label)
    })
}

/// Normalise a single tag, rejecting input that normalises to nothing — `paddock
/// tags rename "  " x` should fail rather than quietly matching no sites.
fn one_tag(raw: &str) -> Result<String> {
    paddock_core::config::normalize_tags([raw])
        .into_iter()
        .next()
        .with_context(|| format!("`{raw}` isn't a usable tag"))
}

/// The package manager a site's repo calls for, or `None` when it has no
/// `package.json` — the distinction the GUI needs to decide whether a site has
/// any Node actions to offer at all.
fn detect_site_agent(path: &Path) -> Option<paddock_core::node::AgentChoice> {
    path.join("package.json")
        .is_file()
        .then(|| paddock_core::node::detect_agent(path))
}

pub struct Registry {
    config: LocalConfig,
    config_path: PathBuf,
    fpm: FpmManager,
    appservers: crate::appserver::AppServers,
    /// Supervised Node dev servers, one per opted-in site (see `paddock dev`).
    devservers: crate::devserver::DevServers,
    /// Supervised Laravel Reverb servers, one per site with it on (see
    /// `paddock reverb`). The same supervisor as `devservers`, with its own logs.
    reverb: crate::devserver::DevServers,
    /// Supervised Jetty tunnels, one per shared site (see `paddock share`).
    tunnels: crate::jetty::Tunnels,
    /// Running HTTP mocks as `<name>.mock` -> `http://127.0.0.1:<port>`, routed
    /// exactly like a reverse proxy but never persisted (ports change per run).
    mocks: BTreeMap<String, String>,
    /// The port the proxy is listening on, which tunnels forward to. Set once
    /// at startup; defaults to 80 for the case where nothing has said otherwise.
    http_port: u16,
    routes: BTreeMap<String, RouteInfo>,
    /// Configured TLDs (cached from config for the request hot path).
    tlds: Vec<String>,
    /// Whether Xdebug is installed, per PHP binary. Probing it runs `php --ini`,
    /// so it is resolved once per reconcile and read from here afterwards —
    /// spawning a process per site under the registry lock deadlocks the daemon.
    xdebug_installed: BTreeMap<PathBuf, bool>,
    /// Whether SPX is installed, per PHP binary. Cached for the same reason.
    spx_installed: BTreeMap<PathBuf, bool>,
    /// Per-site repo metadata (framework / required PHP / node pin), keyed by
    /// site name. Populated by [`Registry::reconcile`]; read by [`Registry::site_infos`].
    site_meta: BTreeMap<String, SiteMeta>,
    /// Installed PHP versions + the default binary, detected once per full
    /// reconcile (each detect spawns a process per version). The incremental
    /// path reads these instead of re-probing the machine on every mutation.
    php_versions: Vec<paddock_core::php::PhpVersion>,
    default_php_bin: PathBuf,
}

/// What turning sharing on reports back.
pub struct ShareOnResult {
    pub message: String,
    /// A generated basic-auth password, shown once.
    pub password: Option<String>,
    pub url: Option<String>,
}

/// Hash the credentials in `req`, generating a password when none was given.
/// Returns the stored form plus the password to show once (generated only).
fn build_auth(
    req: &paddock_core::ipc::ShareAuthRequest,
) -> Result<(paddock_core::share::ShareAuth, Option<String>)> {
    let user = req.user.trim().to_string();
    if user.is_empty() || user.contains(':') || user.chars().any(|c| c.is_control()) {
        anyhow::bail!("the auth username can't be empty or contain `:`")
    }
    match &req.password {
        Some(p) if !p.0.is_empty() => Ok((crate::shareauth::hash_password(&user, &p.0), None)),
        _ => {
            let generated = crate::shareauth::generate_password();
            Ok((
                crate::shareauth::hash_password(&user, &generated),
                Some(generated),
            ))
        }
    }
}

impl Registry {
    pub fn load() -> Result<Self> {
        let config_path = paddock_core::paths::local_config(None)?;
        let config = LocalConfig::load(&config_path)?;
        let tlds = config.tlds();
        Ok(Registry {
            config,
            config_path,
            fpm: FpmManager::new(),
            appservers: crate::appserver::AppServers::new(),
            devservers: crate::devserver::DevServers::new(),
            reverb: crate::devserver::DevServers::with_flavor("reverb", "paddock reverb restart"),
            tunnels: crate::jetty::Tunnels::new(),
            mocks: BTreeMap::new(),
            http_port: 80,
            routes: BTreeMap::new(),
            tlds,
            xdebug_installed: BTreeMap::new(),
            spx_installed: BTreeMap::new(),
            site_meta: BTreeMap::new(),
            php_versions: Vec::new(),
            default_php_bin: PathBuf::new(),
        })
    }

    /// Cached answer to "is Xdebug installed for this PHP binary?".
    fn xdebug_installed(&self, php_bin: &std::path::Path) -> bool {
        self.xdebug_installed.get(php_bin).copied().unwrap_or(false)
    }

    /// Cached answer to "is SPX installed for this PHP binary?".
    fn spx_installed(&self, php_bin: &std::path::Path) -> bool {
        self.spx_installed.get(php_bin).copied().unwrap_or(false)
    }

    /// The primary TLD (for building canonical URLs).
    pub fn primary_tld(&self) -> String {
        self.config.primary_tld()
    }

    /// If `host` (already lowercased, port-stripped) ends with a configured
    /// TLD, return the left-most label as the site name.
    pub fn site_for_host(&self, host: &str) -> Option<String> {
        if let Some(site) =
            paddock_core::domains::site_for_alias(host, &self.config.aliases, &self.tlds)
        {
            return Some(site);
        }
        for tld in &self.tlds {
            let suffix = format!(".{tld}");
            if let Some(prefix) = host.strip_suffix(&suffix) {
                if !prefix.is_empty() {
                    // A worktree site is named `<slug>.<site>`, so an exact
                    // match on the whole prefix wins over the left-most label.
                    let known = |n: &str| {
                        self.routes.contains_key(n)
                            || self.config.links.contains_key(n)
                            || self.mocks.contains_key(n)
                    };
                    // `a.blog.test` -> `blog`, when `blog` has wildcards on
                    // (and `a.blog` isn't itself a worktree site).
                    if !known(prefix) {
                        if let Some(parent) = paddock_core::domains::wildcard_parent(prefix, |n| {
                            self.config.wildcards.contains(n)
                        }) {
                            return Some(parent.to_string());
                        }
                    }
                    return Some(
                        paddock_core::worktree::route_for_prefix(prefix, known).to_string(),
                    );
                }
            }
        }
        // Traffic arriving through a Jetty tunnel carries the *public* hostname,
        // because the edge rewrites Host before forwarding. That matches no
        // configured TLD, so without this a shared site would answer with the
        // site-index page — the tunnel would be up and the site unreachable
        // through it. Checked last so a local `.test` name always wins.
        self.tunnels.site_for_tunnel_host(host)
    }

    /// Point tunnels at the port the proxy actually bound. Called once at
    /// startup, before the first reconcile starts any agents.
    pub fn set_http_port(&mut self, port: u16) {
        self.http_port = port;
    }

    /// One tunnel supervision pass: switch off sites whose share has expired,
    /// then keep the agents of the rest alive.
    pub fn supervise_tunnels(&mut self) {
        let now = chrono::Utc::now().timestamp();
        let expired: Vec<String> = self
            .config
            .links
            .iter()
            .filter(|(_, l)| l.share.is_some())
            .filter(|(_, l)| l.share_opts.expired(now))
            .map(|(n, _)| n.clone())
            .collect();
        for site in expired {
            tracing::info!(site = %site, "share expired — turning it off");
            if let Err(e) = self.set_share(&site, None) {
                tracing::warn!(site = %site, error = %e, "could not switch off an expired share");
            }
        }
        self.tunnels.supervise();
    }

    /// Every supervised tunnel with the site's auth/expiry settings, for
    /// `paddock share` and the GUI.
    pub fn share_statuses(&self) -> Vec<paddock_core::ipc::ShareStatusInfo> {
        self.tunnels
            .statuses()
            .into_iter()
            .map(|s| {
                let opts = self.config.links.get(&s.site).map(|l| &l.share_opts);
                paddock_core::ipc::ShareStatusInfo {
                    site: s.site,
                    label: s.label,
                    running: s.running,
                    pgid: s.pgid,
                    url: s.url,
                    detail: s.detail,
                    log: s.log,
                    provider: s.kind.provider().to_string(),
                    mode: s.kind.mode().to_string(),
                    state: s.state.to_string(),
                    problem: s.problem,
                    hostname: match &s.kind {
                        crate::jetty::Kind::CfNamed { hostname } => Some(hostname.clone()),
                        _ => None,
                    },
                    auth: opts.is_some_and(|o| o.share_auth.is_some()),
                    auth_user: opts
                        .and_then(|o| o.share_auth.as_ref())
                        .map(|a| a.user.clone()),
                    expires_at: opts.and_then(|o| o.share_expires_at),
                    url_changes: matches!(s.kind, crate::jetty::Kind::CfQuick),
                }
            })
            .collect()
    }

    /// The basic-auth gate for a site, if it is shared with one. Worktree
    /// sites aren't links, so they never carry one.
    pub fn share_gate(&self, site: &str) -> Option<paddock_core::share::ShareAuth> {
        let link = self.config.links.get(site)?;
        link.share.as_ref()?;
        link.share_opts.share_auth.clone()
    }

    pub fn set_worktree_auto(&mut self, site: &str, on: bool) -> Result<String> {
        let site = site.to_lowercase();
        let Some(found) = sites::resolve_one(&self.config, &site) else {
            anyhow::bail!("no local site named `{site}`. See `paddock sites`.");
        };
        if on {
            if !found.path.join(".git").is_dir() {
                anyhow::bail!("`{site}` isn't the main checkout of a git repository");
            }
            crate::autoworktree::remember_existing(&site, &found.path);
            self.config.worktree_auto.insert(site.clone());
        } else {
            self.config.worktree_auto.remove(&site);
        }
        self.save()?;
        Ok(if on {
            format!("New git worktrees of `{site}` will be served and started automatically.")
        } else {
            format!("Worktree auto-start off for `{site}`.")
        })
    }

    /// Opted-in parents (not paused) with their folders, and every site's folder.
    #[allow(clippy::type_complexity)]
    pub fn worktree_auto_view(&self) -> (Vec<(String, PathBuf)>, Vec<(String, PathBuf)>) {
        let all: Vec<(String, PathBuf)> = sites::resolve(&self.config)
            .into_iter()
            .map(|s| (s.name, s.path.canonicalize().unwrap_or(s.path)))
            .collect();
        let parents = all
            .iter()
            .filter(|(n, _)| {
                self.config.worktree_auto.contains(n) && !self.config.paused.contains(n)
            })
            .cloned()
            .collect();
        (parents, all)
    }

    /// Link a worktree with its parent's PHP version and HTTPS setting.
    pub fn link_worktree(&mut self, parent: &str, name: &str, path: &Path) -> Result<()> {
        let from = sites::resolve_one(&self.config, parent);
        self.link(Some(name), &path.to_string_lossy())?;
        if let (Some(from), Some(link)) = (from, self.config.links.get_mut(name)) {
            link.php = from.php;
            link.secure = from.secure;
            self.save()?;
            self.reconcile_site(name);
        }
        Ok(())
    }

    pub fn is_paused(&self, site: &str) -> bool {
        self.config.paused.contains(site)
    }

    pub fn set_paused(&mut self, site: &str, on: bool) -> Result<String> {
        let site = site.to_lowercase();
        if !sites::resolve(&self.config).iter().any(|s| s.name == site) {
            anyhow::bail!("no local site named `{site}`. See `paddock sites`.");
        }
        let changed = if on {
            self.config.paused.insert(site.clone())
        } else {
            self.config.paused.remove(&site)
        };
        if changed {
            self.save()?;
            // A full pass: it is what stops (or restores) every side-car.
            self.reconcile();
        }
        Ok(if on {
            format!("`{site}` is paused. `paddock unpause {site}` brings it back.")
        } else {
            format!("`{site}` is running again.")
        })
    }

    /// A paused site keeps its settings but is given nothing to run.
    fn quiet(&self, mut site: ResolvedSite) -> ResolvedSite {
        if self.config.paused.contains(&site.name) {
            site.dev = None;
            site.share = None;
            site.runtime = None;
        }
        site
    }

    /// [`Self::worker_targets`] without paused sites, for the supervisors.
    pub fn supervised_targets(&self) -> Vec<(String, PathBuf, PathBuf, Option<String>)> {
        let mut t = self.worker_targets();
        t.retain(|t| !self.is_paused(&t.0));
        t
    }

    /// Whether the site has a tunnel switched on.
    pub fn is_shared(&self, site: &str) -> bool {
        self.config
            .links
            .get(site)
            .is_some_and(|l| l.share.is_some())
    }

    /// Reconnect one site's tunnel, clearing any give-up state.
    pub fn restart_share(&mut self, site: &str) -> Result<String> {
        if self.tunnels.restart(site) {
            let quick = self.config.links.get(site).is_some_and(|l| {
                l.share_opts.provider() == paddock_core::share::PROVIDER_CLOUDFLARE
                    && l.share.as_deref() == Some(paddock_core::share::QUICK_MARKER)
            });
            let note = if quick {
                " A quick tunnel's URL changes on restart — see `paddock share`."
            } else {
                ""
            };
            Ok(format!("Reconnecting `{site}`.{note}"))
        } else {
            anyhow::bail!("`{site}` isn't shared — `paddock share on {site}` first")
        }
    }

    /// Turn sharing on (with a reserved Jetty label) or off for one linked site.
    ///
    /// Linked-only, because the label lives on the link: a parked site has no
    /// record to hold one, and a permanent URL is exactly the kind of thing that
    /// must not silently evaporate when a directory is rescanned.
    pub fn set_share(&mut self, site: &str, label: Option<&str>) -> Result<String> {
        match label {
            Some(l) => self
                .share_on(
                    site,
                    paddock_core::share::PROVIDER_JETTY,
                    Some(l),
                    None,
                    None,
                    None,
                )
                .map(|r| r.message),
            None => {
                let Some(link) = self.config.links.get_mut(site) else {
                    anyhow::bail!("`{site}` isn't a linked site — `paddock link` it first")
                };
                link.share = None;
                // Auth and expiry belong to one sharing session; leaving them
                // behind would silently gate (or time out) the next one.
                link.share_opts = Default::default();
                self.save()?;
                self.reconcile();
                Ok(format!("Sharing off for `{site}`."))
            }
        }
    }

    /// Turn sharing on for a linked site with the given provider, or change
    /// how it is shared. Options left `None` keep what the site has now.
    pub fn share_on(
        &mut self,
        site: &str,
        provider: &str,
        label: Option<&str>,
        hostname: Option<&str>,
        auth: Option<&paddock_core::ipc::ShareAuthRequest>,
        expires_secs: Option<u64>,
    ) -> Result<ShareOnResult> {
        use paddock_core::share as sh;
        let Some(existing) = self.config.links.get(site) else {
            anyhow::bail!("`{site}` isn't a linked site — `paddock link` it first")
        };
        let (share, provider) = match provider {
            sh::PROVIDER_JETTY => {
                let given = label.map(|l| l.trim().to_lowercase()).unwrap_or_default();
                let l = if given.is_empty() {
                    // Re-running `share on` with no label keeps the one it has.
                    existing
                        .share
                        .clone()
                        .filter(|_| existing.share_opts.provider() == sh::PROVIDER_JETTY)
                        .unwrap_or_default()
                } else {
                    given
                };
                if l.is_empty() {
                    anyhow::bail!(
                        "a subdomain label is required — `paddock share on {site} --label <label>` \
                         (your reserved labels: `jetty domains`)"
                    )
                }
                (l, sh::PROVIDER_JETTY)
            }
            sh::PROVIDER_CLOUDFLARE => {
                if crate::jetty::cloudflared_bin().is_none() {
                    anyhow::bail!(
                        "cloudflared isn't installed. Install it with `brew install cloudflared`, \
                         then retry (paddock never installs it for you)."
                    )
                }
                match hostname.map(str::trim).filter(|h| !h.is_empty()) {
                    Some(h) => {
                        let h = h.to_lowercase();
                        if !sh::valid_hostname(&h) {
                            anyhow::bail!(
                                "`{h}` isn't a hostname — use the public hostname you mapped to \
                                 the tunnel in Cloudflare, e.g. demo.example.com"
                            )
                        }
                        if !sh::has_token() {
                            anyhow::bail!(
                                "a named tunnel needs its connector token: \
                                 `paddock share token set cloudflare` (reads stdin), then retry."
                            )
                        }
                        (h, sh::PROVIDER_CLOUDFLARE)
                    }
                    None => (sh::QUICK_MARKER.to_string(), sh::PROVIDER_CLOUDFLARE),
                }
            }
            other => {
                let Some(tool) = sh::AGENTS.into_iter().find(|a| *a == other) else {
                    anyhow::bail!(
                        "unknown provider `{other}` — use jetty, cloudflare, ngrok, expose or pinggy"
                    )
                };
                if crate::jetty::agent_bin(tool).is_none() {
                    anyhow::bail!("{}", crate::jetty::install_hint(tool));
                }
                let given =
                    |v: Option<&str>| v.map(|v| v.trim().to_lowercase()).filter(|v| !v.is_empty());
                let name = match (tool, given(label), given(hostname)) {
                    (_, None, None) => None,
                    (sh::PROVIDER_NGROK, None, Some(h)) if sh::valid_hostname(&h) => Some(h),
                    (sh::PROVIDER_EXPOSE, Some(l), None)
                        if l.len() <= 63
                            && !l.starts_with('-')
                            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') =>
                    {
                        Some(l)
                    }
                    _ => anyhow::bail!(
                        "ngrok takes --hostname (a domain on your account), Expose takes --label \
                         (a subdomain), Pinggy takes neither"
                    ),
                };
                (name.unwrap_or_else(|| sh::QUICK_MARKER.to_string()), tool)
            }
        };

        let (new_auth, password) = match auth {
            Some(req) => {
                let (a, p) = build_auth(req)?;
                (Some(a), p)
            }
            None => (None, None),
        };

        let link = self.config.links.get_mut(site).expect("checked above");
        link.share = Some(share.clone());
        link.share_opts.share_provider =
            (provider != sh::PROVIDER_JETTY).then(|| provider.to_string());
        link.share_opts.share_hostname =
            (share.contains('.') && provider == sh::PROVIDER_CLOUDFLARE).then(|| share.clone());
        if let Some(a) = new_auth {
            link.share_opts.share_auth = Some(a);
        }
        if let Some(secs) = expires_secs {
            link.share_opts.share_expires_at = Some(chrono::Utc::now().timestamp() + secs as i64);
        }
        self.save()?;
        self.reconcile();

        let (message, url) = match (provider, share.as_str()) {
            (p, _) if sh::AGENTS.contains(&p) => (
                format!(
                    "`{site}` is being shared through {p}. The URL appears in `paddock share` in \
                     a few seconds."
                ),
                None,
            ),
            (sh::PROVIDER_JETTY, l) => {
                let url = format!("https://{l}.tunnels.usejetty.online");
                (format!("`{site}` is shared at {url}"), Some(url))
            }
            (_, sh::QUICK_MARKER) => (
                format!(
                    "`{site}` is being shared through a Cloudflare quick tunnel. The URL appears \
                     in `paddock share` in a few seconds, and it changes every time the tunnel \
                     restarts."
                ),
                None,
            ),
            (_, h) => (
                format!(
                    "`{site}` is shared through your Cloudflare named tunnel at https://{h} — in \
                     Cloudflare, point that hostname's service at http://127.0.0.1:{}",
                    self.http_port
                ),
                Some(format!("https://{h}")),
            ),
        };
        Ok(ShareOnResult {
            message,
            password,
            url,
        })
    }

    /// Set or clear a shared site's basic-auth gate.
    pub fn share_auth(
        &mut self,
        site: &str,
        auth: Option<&paddock_core::ipc::ShareAuthRequest>,
    ) -> Result<ShareOnResult> {
        let Some(link) = self.config.links.get_mut(site) else {
            anyhow::bail!("`{site}` isn't a linked site")
        };
        if link.share.is_none() {
            anyhow::bail!("`{site}` isn't shared — `paddock share on {site}` first")
        }
        let result = match auth {
            None => {
                link.share_opts.share_auth = None;
                ShareOnResult {
                    message: format!("`{site}` no longer asks for a password."),
                    password: None,
                    url: None,
                }
            }
            Some(req) => {
                let (hashed, password) = build_auth(req)?;
                let user = hashed.user.clone();
                link.share_opts.share_auth = Some(hashed);
                ShareOnResult {
                    message: format!("`{site}` now asks for a password (user `{user}`)."),
                    password,
                    url: None,
                }
            }
        };
        self.save()?;
        Ok(result)
    }

    /// Set or clear a shared site's auto-off timer.
    pub fn share_expiry(&mut self, site: &str, secs: Option<u64>) -> Result<String> {
        let Some(link) = self.config.links.get_mut(site) else {
            anyhow::bail!("`{site}` isn't a linked site")
        };
        if link.share.is_none() {
            anyhow::bail!("`{site}` isn't shared — `paddock share on {site}` first")
        }
        link.share_opts.share_expires_at = secs.map(|s| chrono::Utc::now().timestamp() + s as i64);
        self.save()?;
        Ok(match secs {
            Some(_) => format!("`{site}` will stop being shared automatically."),
            None => format!("`{site}` will stay shared until you turn it off."),
        })
    }

    fn save(&self) -> Result<()> {
        self.config
            .save(&self.config_path)
            .context("saving local config")
    }

    /// The reverse-proxy target for a site name, if one is configured.
    pub fn proxy_target(&self, site_name: &str) -> Option<String> {
        self.config
            .proxies
            .get(site_name)
            .or_else(|| self.mocks.get(site_name))
            .cloned()
    }

    /// A site's project root, for reading source around a failing line.
    pub fn site_root(&self, site_name: &str) -> Option<PathBuf> {
        self.routes.get(site_name).map(|r| r.path.clone())
    }

    /// Give the proxy the route for a host's site, if it's currently servable.
    pub fn resolve_request(&self, site_name: &str) -> Option<SiteRoute> {
        let route = self.routes.get(site_name)?;
        // Octane sites are served by proxying to their upstream port; a dummy
        // fpm_addr is fine since the proxy checks `upstream` first.
        let fpm_addr = match self.fpm.addr_for(
            &route.php_bin,
            &route.xdebug,
            route.profile,
            route.preload.as_deref(),
            &route.exts,
        ) {
            Some(a) => a,
            None if route.upstream.is_some() => SocketAddr::from(([127, 0, 0, 1], 0)),
            None => return None,
        };
        Some(SiteRoute {
            docroot: route.docroot.clone(),
            fpm_addr,
            secure: route.secure,
            upstream: route.upstream,
            wp: route.wp,
            flags: {
                let mut f = crate::flags::params(site_name, &route.path);
                f.extend(crate::outbound::params(site_name));
                // WordPress needs far bigger limits than php.ini's 2M upload / 8M post.
                if route.wp.is_some() {
                    // The user's own `paddock php ini` values win over these.
                    f.push((
                        "PHP_VALUE".into(),
                        paddock_core::phpini::without_user_keys(
                            paddock_core::wordpress::PHP_VALUES,
                            &route.exts,
                        ),
                    ));
                }
                f
            },
        })
    }

    pub fn site_infos(&self) -> Vec<SiteInfo> {
        let mut infos: Vec<SiteInfo> = sites::resolve(&self.config)
            .into_iter()
            .map(|s| {
                // Use the cached route's binary — never re-resolve PHP here.
                // `php_bin_for` spawns `which`/`php` processes, and doing that
                // per-site under the registry lock deadlocked the daemon.
                // Octane sites are "serving" when their upstream is up.
                let serving = self
                    .routes
                    .get(&s.name)
                    .map(|r| {
                        r.upstream.is_some()
                            || self
                                .fpm
                                .addr_for(
                                    &r.php_bin,
                                    &r.xdebug,
                                    r.profile,
                                    r.preload.as_deref(),
                                    &r.exts,
                                )
                                .is_some()
                    })
                    .unwrap_or(false);
                // Reuse the cached route's binary rather than re-resolving PHP.
                let (xdebug_installed, profile_installed) = self
                    .routes
                    .get(&s.name)
                    .map(|r| {
                        (
                            self.xdebug_installed(&r.php_bin),
                            self.spx_installed(&r.php_bin),
                        )
                    })
                    .unwrap_or((false, false));
                // Framework, required-PHP, and the node pin are cached per
                // reconcile (see `site_meta`) so this read-only path never
                // touches composer.json or the node files. A site that appeared
                // since the last reconcile (not yet cached) falls back to
                // reading them directly — correct, just not yet cheap.
                let meta = self.site_meta.get(&s.name);
                let project = match meta {
                    Some(m) => m.project.clone(),
                    None => sites::detect_project(&s.path),
                };
                let node_pin = match meta {
                    Some(m) => m.node.clone(),
                    None => paddock_core::node::read_pin(&s.path),
                };
                let agent = match meta {
                    Some(m) => m.agent.clone(),
                    None => detect_site_agent(&s.path),
                };
                // Show the preload script as configured (relative to the project).
                let link = self.config.links.get(&s.name);
                let preload = link
                    .and_then(|l| l.preload.as_ref())
                    .map(|p| p.to_string_lossy().into_owned());
                let (database, db_branch) = link
                    .map(|l| (l.database.clone(), l.db_branch.clone()))
                    .unwrap_or((None, None));
                let adapters_all = paddock_core::adapter::all(&self.config.adapters);
                let active = s
                    .runtime
                    .as_deref()
                    .and_then(|r| paddock_core::adapter::from_runtime(r, &adapters_all))
                    .map(|(n, a)| (n.to_string(), a.label.clone()));
                let suggested = if active.is_some() {
                    None
                } else {
                    meta.and_then(|m| m.suggestion.clone())
                };
                // Read before the struct literal moves `s.name`.
                let site_key = s.name.clone();
                let dev_running = self.devservers.is_running(&s.name);
                let dev_port = self.devservers.port(&s.name);
                let reverb = self.reverb_state(&s.name);
                SiteInfo {
                    paused: self.config.paused.contains(&s.name),
                    worktree_auto: self.config.worktree_auto.contains(&s.name),
                    command: None,
                    host: s.host(),
                    url: s.url(),
                    name: s.name,
                    path: s.path.to_string_lossy().into_owned(),
                    docroot: s.docroot.to_string_lossy().into_owned(),
                    source: s.source.as_str().to_string(),
                    php: s.php,
                    secure: s.secure,
                    serving,
                    runtime: s.runtime,
                    watch: s.watch,
                    framework: project.framework,
                    requires_php: project.requires_php,
                    kind: Some(project.kind.as_str().to_string()),
                    node_framework: project.node_framework,
                    stack: project.stack,
                    tags: s.tags,
                    project: self.config.projects.get(&site_key).cloned(),
                    group: self.config.groups.get(&site_key).cloned(),
                    // Read back through the same check as a write: a hand-edited
                    // config must not smuggle a `javascript:` link to the app.
                    links: self
                        .config
                        .site_links
                        .get(&site_key)
                        .map(|l| l.sanitized())
                        .unwrap_or_default(),
                    xdebug: Some(s.xdebug.to_string()),
                    xdebug_installed,
                    profile: s.profile,
                    profile_installed,
                    preload,
                    php_ext_on: s.php_ext_on,
                    php_ext_off: s.php_ext_off,
                    node: node_pin.as_ref().map(|p| p.version.clone()),
                    node_source: node_pin.as_ref().map(|p| p.source.as_str().to_string()),
                    node_agent: agent.as_ref().map(|a| a.agent.as_str().to_string()),
                    node_agent_source: agent.as_ref().map(|a| a.reason.as_str().to_string()),
                    dev: s.dev,
                    dev_running,
                    dev_port,
                    database,
                    db_branch,
                    site_type: active.as_ref().map(|a| a.0.clone()),
                    site_type_label: active.map(|a| a.1),
                    suggested_type: suggested.as_ref().map(|a| a.0.clone()),
                    suggested_label: suggested.map(|a| a.1),
                    reverb,
                    queue: None,
                    schedule: None,
                }
            })
            .collect();

        // Reverse proxies present as sites whose "path" is the target URL.
        let tld = self.config.primary_tld();
        for (name, target) in &self.config.proxies {
            let opts = self.config.proxy_opts.get(name);
            let secure = opts.map(|o| o.secure).unwrap_or(false);
            infos.push(SiteInfo {
                paused: false,
                worktree_auto: false,
                command: opts.and_then(|o| o.command.clone()),
                host: format!("{name}.{tld}"),
                url: format!("{}://{name}.{tld}", if secure { "https" } else { "http" }),
                name: name.clone(),
                path: target.clone(),
                docroot: target.clone(),
                source: "proxy".into(),
                php: None,
                secure,
                serving: true,
                runtime: None,
                watch: false,
                framework: None,
                requires_php: None,
                // A reverse proxy runs no PHP of ours, so Xdebug/SPX are meaningless.
                xdebug: None,
                xdebug_installed: false,
                profile: false,
                profile_installed: false,
                preload: None,
                php_ext_on: Vec::new(),
                php_ext_off: Vec::new(),
                node: None,
                node_source: None,
                node_agent: None,
                node_agent_source: None,
                dev: None,
                dev_running: self.devservers.is_running(name),
                dev_port: self.devservers.port(name),
                kind: None,
                node_framework: None,
                stack: None,
                tags: Vec::new(),
                project: None,
                group: None,
                links: Default::default(),
                database: None,
                db_branch: None,
                site_type: None,
                site_type_label: None,
                suggested_type: None,
                suggested_label: None,
                reverb: Default::default(),
                queue: None,
                schedule: None,
            });
        }
        infos.sort_by(|a, b| a.name.cmp(&b.name));
        infos
    }

    /// Number of currently-servable sites, counted straight from the routing
    /// table — the cheap equivalent of `site_infos().filter(|s| s.serving).count()`
    /// that `Request::Status` used to pay for, without building every `SiteInfo`
    /// (which reads each project's composer.json and node files). Counts live
    /// fpm/Octane routes plus the always-on reverse proxies, matching how
    /// `site_infos()` marks `serving`.
    pub fn serving_count(&self) -> usize {
        let routes = self
            .routes
            .values()
            .filter(|r| {
                r.upstream.is_some()
                    || self
                        .fpm
                        .addr_for(
                            &r.php_bin,
                            &r.xdebug,
                            r.profile,
                            r.preload.as_deref(),
                            &r.exts,
                        )
                        .is_some()
            })
            .count();
        routes + self.config.proxies.len()
    }

    /// Start php-fpm masters for every PHP version in use, stop unused ones,
    /// and rebuild the routing table. Returns the number of servable sites.
    pub fn reconcile(&mut self) -> usize {
        let _timer = crate::events::time_reconcile();
        self.tlds = self.config.tlds();
        self.sync_mocks();
        let resolved: Vec<ResolvedSite> = sites::resolve(&self.config)
            .into_iter()
            .map(|s| self.quiet(s))
            .collect();

        // Detect PHP ONCE per reconcile — `php::detect()` spawns a process per
        // installed version, so resolving it per-site (previously twice each)
        // made every mutation take tens of seconds. Cached on self so the
        // incremental path (`reconcile_site`) never re-probes at all.
        let versions = paddock_core::php::detect();
        let default_bin = paddock_core::php::default_binary();
        self.php_versions = versions.clone();
        self.default_php_bin = default_bin.clone();
        let bin_for = |site: &ResolvedSite| -> PathBuf {
            match &site.php {
                Some(v) => versions
                    .iter()
                    .find(|p| &p.version == v)
                    .map(|p| p.binary.clone())
                    .unwrap_or_else(|| default_bin.clone()),
                None => default_bin.clone(),
            }
        };

        // Push the current IDE settings down before spawning anything. If they
        // changed, every running master is holding a stale loader ini, so drop
        // them all and let the loop below respawn with the new port / IDE key.
        if self.fpm.set_xdebug_settings(self.config.xdebug.clone()) {
            self.fpm.retain(&BTreeSet::new());
        }

        // `pm.max_children` is read from the config file when a master starts,
        // so a change can only reach a pool that is restarted — drop them all
        // and let the loop below bring them back at the new ceiling.
        if self.fpm.set_max_children(self.config.fpm_max_children()) {
            self.fpm.retain(&BTreeSet::new());
        }

        // Ensure a master per distinct (PHP binary, Xdebug mode, profiler); drop the
        // rest. Remember each site's binary so we don't resolve it again for routes.
        let mut needed: BTreeSet<MasterKey> = BTreeSet::new();
        let site_bins: Vec<PathBuf> = resolved.iter().map(&bin_for).collect();
        for (site, bin) in resolved.iter().zip(&site_bins) {
            let exts = site_exts(&self.config, bin, site);
            if self
                .fpm
                .ensure(
                    bin,
                    &site.xdebug,
                    site.profile,
                    site.preload.as_deref(),
                    &exts,
                )
                .is_ok()
            {
                needed.insert((
                    bin.clone(),
                    site.xdebug.clone(),
                    site.profile,
                    site.preload.clone(),
                    exts,
                ));
            }
        }
        self.fpm.retain(&needed);

        // Refresh the extension-installed caches once per distinct binary.
        let distinct_bins: BTreeSet<&PathBuf> = site_bins.iter().collect();
        self.xdebug_installed = distinct_bins
            .iter()
            .map(|b| ((*b).clone(), paddock_core::xdebug::installed(b)))
            .collect();
        self.spx_installed = distinct_bins
            .iter()
            .map(|b| ((*b).clone(), paddock_core::spx::installed(b)))
            .collect();

        // Cache each site's repo metadata (framework / required PHP / node pin)
        // so the read-only `site_infos()` never re-reads composer.json or the
        // node files on the hot `paddock sites` path. Same rationale as the caches
        // above; refreshed here on every mutation.
        let all_adapters = paddock_core::adapter::all(&self.config.adapters);
        self.site_meta = resolved
            .iter()
            .map(|s| {
                let project = sites::detect_project(&s.path);
                let node = paddock_core::node::read_pin(&s.path);
                let agent = detect_site_agent(&s.path);
                let suggestion = suggest_adapter(&all_adapters, &s.path, &project);
                (
                    s.name.clone(),
                    SiteMeta {
                        project,
                        node,
                        agent,
                        suggestion,
                    },
                )
            })
            .collect();

        // Start/stop Octane servers for sites on a non-fpm runtime, and record
        // each one's upstream port.
        let mut octane_sites: BTreeSet<String> = BTreeSet::new();
        let mut upstreams: BTreeMap<String, u16> = BTreeMap::new();
        for (site, bin) in resolved.iter().zip(&site_bins) {
            let runtime = site.runtime.as_deref().unwrap_or("fpm");
            if runtime != "fpm" && !runtime.is_empty() && !is_adapter(runtime) {
                if let Some(port) = self
                    .appservers
                    .ensure(&site.name, runtime, &site.path, bin, site.watch)
                {
                    octane_sites.insert(site.name.clone());
                    upstreams.insert(site.name.clone(), port);
                }
            }
        }
        self.appservers.retain(&octane_sites);

        // Start/stop supervised dev servers. Unlike Octane these never affect
        // routing — a dev server is a side-car, not the site's backend.
        let mut dev_sites: BTreeSet<String> = BTreeSet::new();
        for site in resolved.iter() {
            if let Some(script) = site.dev.as_deref().filter(|s| !s.is_empty()) {
                self.devservers.ensure(&site.name, script, &site.path);
                dev_sites.insert(site.name.clone());
            }
            // Adapter sites (Rust, Go, Python, …) and proxies with a command
            // ride the same supervisor, but *do* affect routing: the site is
            // served by forwarding to the port they listen on.
            if let Some(port) = self.ensure_adapter(site) {
                upstreams.insert(site.name.clone(), port);
                dev_sites.insert(site.name.clone());
            }
        }
        for name in self.ensure_proxy_commands() {
            dev_sites.insert(name);
        }
        self.devservers.retain(&dev_sites);

        // Start/stop Jetty tunnels. Like dev servers these are side-cars: a
        // tunnel changes how a site can be *reached*, never how it is served.
        let mut shared: BTreeSet<String> = BTreeSet::new();
        for site in resolved.iter() {
            if let Some(label) = site.share.as_deref().filter(|s| !s.is_empty()) {
                let host = format!("{}.{}", site.name, site.tld);
                let provider = self
                    .config
                    .links
                    .get(&site.name)
                    .map(|l| l.share_opts.provider().to_string())
                    .unwrap_or_default();
                let kind = crate::jetty::Kind::from_config(&provider, label);
                self.tunnels
                    .ensure(&site.name, &kind, &host, self.http_port);
                shared.insert(site.name.clone());
            }
        }
        self.tunnels.retain(&shared);

        // Laravel Reverb side-cars (lazy: they start on the first websocket hit).
        for (site, bin) in resolved.iter().zip(&site_bins) {
            if !self.config.paused.contains(&site.name) {
                self.ensure_reverb(site, bin);
            }
        }
        let reverb_keep: BTreeSet<String> = resolved
            .iter()
            .map(|s| s.name.clone())
            .filter(|n| self.config.reverb.contains(n) && !self.config.paused.contains(n))
            .collect();
        self.reverb.retain(&reverb_keep);

        // Rebuild routes.
        self.routes.clear();
        for (site, bin) in resolved.iter().zip(site_bins) {
            self.routes.insert(
                site.name.clone(),
                RouteInfo {
                    path: site.path.clone(),
                    runtime: site.runtime.clone(),
                    docroot: site.docroot.clone(),
                    exts: site_exts(&self.config, &bin, site),
                    php_bin: bin,
                    xdebug: site.xdebug.clone(),
                    profile: site.profile,
                    preload: site.preload.clone(),
                    secure: site.secure,
                    upstream: upstreams.get(&site.name).copied(),
                    wp: paddock_core::wordpress::detect(&site.path).map(|l| l.multisite),
                },
            );
        }

        // In hosts-file mode, keep /etc/hosts in sync with the current sites so
        // `.test` resolves without a local DNS resolver (keeps Private Relay on).
        if self.config.uses_hosts() {
            self.sync_hosts_file(&resolved);
        }

        self.routes
            .values()
            .filter(|r| {
                self.fpm
                    .addr_for(
                        &r.php_bin,
                        &r.xdebug,
                        r.profile,
                        r.preload.as_deref(),
                        &r.exts,
                    )
                    .is_some()
            })
            .count()
    }

    /// Reconcile ONE site — the fast path for single-site mutations (secure,
    /// PHP pin, runtime, Xdebug mode, profiler, preload, link/unlink).
    ///
    /// A full [`Registry::reconcile`] re-detects PHP (a process spawn per
    /// installed version) and re-reads every site's repo metadata; at 100+
    /// sites that made each mutation pay for the whole machine. This touches
    /// only the named site and derives the keep-alive sets for php-fpm masters
    /// and Octane servers from the in-memory routing table, so unused backends
    /// are still stopped without resolving anybody else.
    pub fn reconcile_site(&mut self, name: &str) {
        let name = name.to_lowercase();
        match sites::resolve_one(&self.config, &name).map(|s| self.quiet(s)) {
            Some(site) => {
                // Binary from the cached detection; a pin to a version that
                // appeared since the last full reconcile triggers ONE refresh.
                let mut bin = self.cached_bin_for(&site);
                if bin.is_none() {
                    self.php_versions = paddock_core::php::detect();
                    bin = self.cached_bin_for(&site);
                }
                let bin = bin.unwrap_or_else(|| self.default_php_bin.clone());

                // Extension caches for a binary we haven't met yet.
                if !self.xdebug_installed.contains_key(&bin) {
                    self.xdebug_installed
                        .insert(bin.clone(), paddock_core::xdebug::installed(&bin));
                    self.spx_installed
                        .insert(bin.clone(), paddock_core::spx::installed(&bin));
                }

                let exts = site_exts(&self.config, &bin, &site);
                let _ = self.fpm.ensure(
                    &bin,
                    &site.xdebug,
                    site.profile,
                    site.preload.as_deref(),
                    &exts,
                );

                // Octane runtime for this site, if any.
                let runtime = site.runtime.as_deref().unwrap_or("fpm");
                let upstream = if runtime != "fpm" && !runtime.is_empty() && !is_adapter(runtime) {
                    self.appservers
                        .ensure(&site.name, runtime, &site.path, &bin, site.watch)
                } else {
                    None
                };
                let adapter_port = self.ensure_adapter(&site);
                let upstream = upstream.or(adapter_port);

                match site.dev.as_deref().filter(|s| !s.is_empty()) {
                    // An adapter site's process is its backend, not a side-car.
                    None if adapter_port.is_some() => {}
                    Some(script) => self.devservers.ensure(&site.name, script, &site.path),
                    // Turned off (or the site was unlinked): stop this one
                    // without disturbing every other site's dev server.
                    None => {
                        let keep: BTreeSet<String> = self
                            .devservers
                            .statuses()
                            .into_iter()
                            .map(|d| d.site)
                            .filter(|s| s != &site.name)
                            .collect();
                        self.devservers.retain(&keep);
                    }
                }

                if self.config.paused.contains(&site.name) {
                    self.reverb.remove(&site.name);
                } else {
                    self.ensure_reverb(&site, &bin);
                }

                let project = sites::detect_project(&site.path);
                let suggestion = suggest_adapter(
                    &paddock_core::adapter::all(&self.config.adapters),
                    &site.path,
                    &project,
                );
                self.site_meta.insert(
                    name.clone(),
                    SiteMeta {
                        project,
                        node: paddock_core::node::read_pin(&site.path),
                        agent: detect_site_agent(&site.path),
                        suggestion,
                    },
                );
                self.routes.insert(
                    name,
                    RouteInfo {
                        path: site.path.clone(),
                        runtime: site.runtime.clone(),
                        docroot: site.docroot,
                        php_bin: bin,
                        xdebug: site.xdebug,
                        profile: site.profile,
                        preload: site.preload,
                        exts,
                        secure: site.secure,
                        upstream,
                        wp: paddock_core::wordpress::detect(&site.path).map(|l| l.multisite),
                    },
                );
            }
            None => {
                self.routes.remove(&name);
                self.site_meta.remove(&name);
                self.reverb.remove(&name);
                let keep: BTreeSet<String> = self
                    .devservers
                    .statuses()
                    .into_iter()
                    .map(|d| d.site)
                    .filter(|s| s != &name)
                    .collect();
                self.devservers.retain(&keep);
            }
        }

        // Keep-alive sets straight from the routing table — no disk, no spawns.
        let needed: BTreeSet<MasterKey> = self
            .routes
            .values()
            .map(|r| {
                (
                    r.php_bin.clone(),
                    r.xdebug.clone(),
                    r.profile,
                    r.preload.clone(),
                    r.exts.clone(),
                )
            })
            .collect();
        self.fpm.retain(&needed);
        let octane: BTreeSet<String> = self
            .routes
            .iter()
            .filter(|(_, r)| r.upstream.is_some())
            .map(|(n, _)| n.clone())
            .collect();
        self.appservers.retain(&octane);

        // Keep /etc/hosts current in hosts mode — the site set may have changed.
        if self.config.uses_hosts() {
            let resolved = sites::resolve(&self.config);
            self.sync_hosts_file(&resolved);
        }
    }

    /// The cached binary for a site's (possibly pinned) PHP. `None` = pinned
    /// to a version the cache doesn't know (caller refreshes once).
    fn cached_bin_for(&self, site: &ResolvedSite) -> Option<PathBuf> {
        match &site.php {
            Some(v) => self
                .php_versions
                .iter()
                .find(|p| &p.version == v)
                .map(|p| p.binary.clone()),
            None => Some(self.default_php_bin.clone()),
        }
    }

    /// Rewrite the paddock-managed block of `/etc/hosts` (via the privileged helper,
    /// which a NOPASSWD sudoers rule lets us run silently) to list every site on
    /// every configured TLD. Best-effort: if the helper or sudoers rule is
    /// missing, we just skip it.
    fn sync_hosts_file(&self, sites: &[ResolvedSite]) {
        let Some(helper) = helper_path() else { return };
        let names = sites
            .iter()
            .map(|s| s.name.clone())
            .chain(self.config.proxies.keys().cloned())
            .chain(self.mocks.keys().cloned());
        let hosts =
            paddock_core::domains::hosts_file_entries(names, &self.tlds, &self.config.aliases);

        let mut args: Vec<String> = vec![
            "-n".into(),
            helper.to_string_lossy().into_owned(),
            "sync-hosts".into(),
        ];
        args.extend(hosts);
        if let Err(e) = std::process::Command::new("sudo").args(&args).output() {
            tracing::warn!(error = %e, "hosts sync failed (is the sudoers rule installed?)");
        }
    }

    // ---- mutations (each persists + reconciles) ----

    pub fn park(&mut self, path: &str) -> Result<String> {
        let path = canonicalize(path)?;
        if self.config.parked.contains(&path) {
            return Ok(format!("{} is already parked.", path.display()));
        }
        self.config.parked.push(path.clone());
        self.save()?;
        let n = self.reconcile();
        Ok(format!("Parked {}. Serving {n} site(s).", path.display()))
    }

    pub fn unpark(&mut self, path: &str) -> Result<String> {
        let path = canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
        let before = self.config.parked.len();
        let names = self.site_names();
        self.config.parked.retain(|p| p != &path);
        if self.config.parked.len() == before {
            return Ok(format!("{} was not parked.", path.display()));
        }
        self.forget_vanished(&names);
        self.save()?;
        self.reconcile();
        Ok(format!("Unparked {}.", path.display()))
    }

    pub fn link(&mut self, name: Option<&str>, path: &str) -> Result<String> {
        let path = canonicalize(path)?;
        let name = match name {
            Some(n) => n.to_lowercase(),
            None => sites::name_for(&path).context("could not derive a site name from the path")?,
        };
        // A non-PHP project that matches an adapter is only *suggested*. Adapters
        // run the repo's own start command on first visit, so linking a cloned
        // repo must not opt into that — the user runs `paddock adapter set`.
        let suggestion = suggest_adapter(
            &paddock_core::adapter::all(&self.config.adapters),
            &path,
            &sites::detect_project(&path),
        );
        self.config.links.insert(
            name.clone(),
            paddock_core::config::Link {
                dev: None,
                share: None,
                share_opts: Default::default(),
                path: path.clone(),
                php: None,
                secure: false,
                runtime: None,
                watch: None,
                xdebug: None,
                profile: false,
                preload: None,
                php_ext_on: Vec::new(),
                php_ext_off: Vec::new(),
                database: None,
                db_branch: None,
                db_port: None,
            },
        );
        self.save()?;
        self.reconcile_site(&name);
        Ok(match suggestion {
            Some((n, label)) => format!(
                "Linked {} → {}.test\nLooks like a {label} project. To run it on first visit: paddock adapter set {name} {n}",
                path.display(), name
            ),
            None => format!("Linked {} → {}.test", path.display(), name),
        })
    }

    /// Move a linked site to a different directory.
    ///
    /// Deliberately not "unlink then link": `link` writes a fresh `Link` with
    /// every setting at its default, so relinking through it would silently drop
    /// the site's PHP pin, HTTPS, runtime, Xdebug and database branch. A project
    /// that moves on disk is still the same site — only the path changes.
    pub fn relink(&mut self, name: &str, path: &str) -> Result<String> {
        let name = name.to_lowercase();
        let path = canonicalize(path)?;
        let link = self.config.links.get_mut(&name).with_context(|| {
            format!(
                "no linked site named `{name}` (try `paddock link {}`)",
                path.display()
            )
        })?;
        if link.path == path {
            return Ok(format!("{name} already points at {}.", path.display()));
        }
        let old = std::mem::replace(&mut link.path, path.clone());
        self.save()?;
        self.reconcile_site(&name);
        Ok(format!(
            "{name} now points at {} (was {}).",
            path.display(),
            old.display()
        ))
    }

    pub fn unlink(&mut self, name: &str) -> Result<String> {
        let name = name.to_lowercase();
        let before = self.site_names();
        if self.config.links.remove(&name).is_none() {
            return Ok(format!("No linked site named {name}."));
        }
        self.forget_vanished(&before);
        self.save()?;
        self.reconcile_site(&name);
        Ok(format!("Unlinked {name}."))
    }

    /// Bulk import: park many directories and link many named projects, then
    /// save + reconcile ONCE. Used by `paddock valet import` so pulling in dozens of
    /// sites costs one reconcile instead of one per site.
    pub fn import_sites(
        &mut self,
        parked: &[String],
        links: &[(String, String)],
    ) -> Result<String> {
        let mut parked_ok = 0;
        for p in parked {
            if let Ok(path) = canonicalize(p) {
                if !self.config.parked.contains(&path) {
                    self.config.parked.push(path);
                    parked_ok += 1;
                }
            }
        }
        let mut linked_ok = 0;
        for (name, path) in links {
            let Ok(path) = canonicalize(path) else {
                continue;
            };
            self.config.links.insert(
                name.to_lowercase(),
                paddock_core::config::Link {
                    path,
                    php: None,
                    secure: false,
                    runtime: None,
                    watch: None,
                    dev: None,
                    share: None,
                    share_opts: Default::default(),
                    xdebug: None,
                    profile: false,
                    preload: None,
                    php_ext_on: Vec::new(),
                    php_ext_off: Vec::new(),
                    database: None,
                    db_branch: None,
                    db_port: None,
                },
            );
            linked_ok += 1;
        }
        self.save()?;
        let n = self.reconcile();
        Ok(format!(
            "Imported {parked_ok} parked dir(s) and {linked_ok} linked site(s). Serving {n} site(s)."
        ))
    }

    /// Bulk remove: unpark directories and unlink sites (by name), saving +
    /// reconciling once. The reverse of [`import_sites`].
    pub fn remove_sites(&mut self, parked: &[String], link_names: &[String]) -> Result<String> {
        let names = self.site_names();
        let mut unparked = 0;
        for p in parked {
            let path = canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
            let before = self.config.parked.len();
            self.config.parked.retain(|x| x != &path);
            if self.config.parked.len() != before {
                unparked += 1;
            }
        }
        let mut unlinked = 0;
        for name in link_names {
            if self.config.links.remove(&name.to_lowercase()).is_some() {
                unlinked += 1;
            }
        }
        self.forget_vanished(&names);
        self.save()?;
        let n = self.reconcile();
        Ok(format!(
            "Removed {unparked} parked dir(s) and {unlinked} linked site(s). Serving {n} site(s)."
        ))
    }

    /// Set a linked site's application-server runtime.
    pub fn set_runtime(&mut self, site: &str, runtime: &str) -> Result<String> {
        let site = site.to_lowercase();
        let runtime = runtime.to_lowercase();
        const VALID: [&str; 4] = [
            "fpm",
            "octane-swoole",
            "octane-roadrunner",
            "octane-frankenphp",
        ];
        if !VALID.contains(&runtime.as_str()) {
            anyhow::bail!("unknown runtime `{runtime}` (fpm | octane-swoole | octane-roadrunner | octane-frankenphp)");
        }
        let link = self.config.links.get_mut(&site).with_context(|| {
            format!("no linked site named `{site}` (runtimes apply to linked sites)")
        })?;
        link.runtime = if runtime == "fpm" {
            None
        } else {
            Some(runtime.clone())
        };
        self.save()?;
        self.reconcile_site(&site);
        Ok(format!(
            "`{site}` now runs on {runtime}. Serving {} site(s).",
            self.serving_count()
        ))
    }

    /// Set the Xdebug mode for one linked site, or the default for all sites
    /// when `site` is `None`. `port`/`ide_key` update the shared IDE settings.
    ///
    /// Changing a mode moves the site onto a different php-fpm master, which
    /// [`Registry::reconcile`] spawns on demand; `off` is the shared, no-Xdebug
    /// master, so the common case never pays for the feature.
    pub fn set_xdebug(
        &mut self,
        mode: Option<&str>,
        site: Option<&str>,
        port: Option<u16>,
        ide_key: Option<&str>,
    ) -> Result<String> {
        let mut messages: Vec<String> = Vec::new();

        if let Some(p) = port {
            self.config.xdebug.client_port = p;
            messages.push(format!("IDE port set to {p}."));
        }
        if let Some(k) = ide_key {
            let k = k.trim().to_uppercase();
            if k.is_empty() {
                anyhow::bail!("IDE key cannot be empty");
            }
            messages.push(format!("IDE key set to {k}."));
            self.config.xdebug.ide_key = k;
        }

        if let Some(raw) = mode {
            // Parse before touching config so an invalid mode changes nothing.
            let parsed = Mode::parse(raw)?;
            let stored = (!parsed.is_off()).then(|| parsed.to_string());

            match site {
                Some(name) => {
                    let name = name.to_lowercase();
                    let link = self.config.links.get_mut(&name).with_context(|| {
                        format!(
                            "{name} is not linked (Xdebug modes apply to linked sites; \
                                 set the default with `paddock xdebug mode {parsed}`)"
                        )
                    })?;
                    link.xdebug = stored;
                    messages.push(if parsed.is_off() {
                        format!("Xdebug off for {name}.")
                    } else {
                        format!("Xdebug `{parsed}` for {name}.")
                    });
                }
                None => {
                    self.config.default_xdebug = stored;
                    messages.push(if parsed.is_off() {
                        "Xdebug off by default.".into()
                    } else {
                        format!("Xdebug `{parsed}` by default.")
                    });
                }
            }

            // Warn rather than fail: the site still serves, just without Xdebug,
            // and the user may be about to install it.
            if !parsed.is_off() {
                let bin = self
                    .routes
                    .get(site.unwrap_or_default())
                    .map(|r| r.php_bin.clone())
                    .unwrap_or_else(paddock_core::php::default_binary);
                if !paddock_core::xdebug::installed(&bin) {
                    messages.push(format!(
                        "Warning: Xdebug is not installed for {} — install it with \
                         `paddock php ext-install <version> xdebug`.",
                        bin.display()
                    ));
                }
            }
        }

        if messages.is_empty() {
            return Ok("Nothing to change.".into());
        }
        self.save()?;
        // A mode change for one site moves one pool; the shared IDE settings
        // (port / key) touch every master, so those still take the full pass.
        match (&site, port, ide_key) {
            (Some(name), None, None) => self.reconcile_site(name),
            _ => {
                self.reconcile();
            }
        }
        messages.push(format!("Serving {} site(s).", self.serving_count()));
        Ok(messages.join(" "))
    }

    /// Switch how `.test` names resolve: `hosts` (per-site /etc/hosts entries,
    /// Private-Relay-safe) or `resolver` (wildcard DNS). Writes or clears the
    /// /etc/hosts block accordingly.
    pub fn set_resolution(&mut self, mode: &str) -> Result<String> {
        let mode = if mode == "hosts" { "hosts" } else { "resolver" };
        self.config.resolution = Some(mode.to_string());
        self.save()?;
        if mode == "hosts" {
            self.reconcile(); // writes /etc/hosts for the current sites
            Ok("Now resolving .test via /etc/hosts — iCloud Private Relay stays on.".into())
        } else {
            self.clear_hosts_file(); // remove our block while sudoers still allows it
            self.reconcile();
            Ok("Now resolving .test via the local DNS resolver.".into())
        }
    }

    /// Remove the paddock-managed block from /etc/hosts (via the helper).
    fn clear_hosts_file(&self) {
        let Some(helper) = helper_path() else { return };
        let _ = std::process::Command::new("sudo")
            .args(["-n", &helper.to_string_lossy(), "clear-hosts"])
            .output();
    }

    /// Point a `.test` host at another local service.
    pub fn proxy_set(
        &mut self,
        name: &str,
        target: &str,
        secure: bool,
        command: Option<&str>,
        cwd: Option<&str>,
    ) -> Result<String> {
        let name = name.to_lowercase();
        let name = name
            .strip_suffix(&format!(".{}", self.config.primary_tld()))
            .unwrap_or(&name)
            .to_string();
        let target = normalize_target(target)?;
        let command = command.map(str::trim).filter(|c| !c.is_empty());
        if command.is_some() && paddock_core::adapter::port_of(&target).is_none() {
            anyhow::bail!(
                "`--command` needs a target with a port (e.g. 3000), so paddock knows when it is up"
            );
        }
        self.config.proxies.insert(name.clone(), target.clone());
        if secure || command.is_some() {
            self.config.proxy_opts.insert(
                name.clone(),
                paddock_core::config::ProxyOpts {
                    secure,
                    cwd: cwd.map(PathBuf::from),
                    command: command.map(str::to_string),
                    idle_timeout: None,
                },
            );
        } else {
            self.config.proxy_opts.remove(&name);
        }
        self.save()?;
        self.reconcile();
        let scheme = if secure { "https" } else { "http" };
        let how = if command.is_some() {
            " (starts on first visit)"
        } else {
            ""
        };
        Ok(format!(
            "Proxying {scheme}://{name}.{} → {target}{how}",
            self.config.primary_tld()
        ))
    }

    /// Choose (or clear) the site type of a linked site.
    pub fn set_adapter(&mut self, site: &str, adapter: Option<&str>) -> Result<String> {
        let site = site.to_lowercase();
        let all = paddock_core::adapter::all(&self.config.adapters);
        if let Some(name) = adapter {
            if !all.contains_key(name) {
                let have: Vec<&str> = all.keys().map(String::as_str).collect();
                anyhow::bail!("unknown site type `{name}` (have: {})", have.join(", "));
            }
        }
        let link = self
            .config
            .links
            .get_mut(&site)
            .with_context(|| format!("no linked site named `{site}`"))?;
        match adapter {
            Some(name) => {
                link.runtime = Some(format!("{}{name}", paddock_core::adapter::RUNTIME_PREFIX))
            }
            None => {
                if link.runtime.as_deref().map(is_adapter).unwrap_or(false) {
                    link.runtime = None;
                }
            }
        }
        self.save()?;
        self.reconcile_site(&site);
        Ok(match adapter {
            Some(name) => format!("`{site}` is now a {name} site; it starts on the first visit."),
            None => format!("`{site}` is back to a plain PHP/static site."),
        })
    }

    /// Register an adapter site's process with the supervisor and return the
    /// port the site forwards to. Lazy: nothing runs until the first visit.
    fn ensure_adapter(&mut self, site: &ResolvedSite) -> Option<u16> {
        let runtime = site.runtime.as_deref().filter(|r| is_adapter(r))?;
        let all = paddock_core::adapter::all(&self.config.adapters);
        let (name, a) = paddock_core::adapter::from_runtime(runtime, &all)?;
        let port = a
            .port
            .or_else(|| self.devservers.command_port(&site.name))
            .or_else(crate::appserver::free_port)?;
        let mut env = a.render_env(&site.name, &site.path, port);
        for (k, v) in adapter_db_env(a, &site.name, &site.path) {
            env.entry(k).or_insert(v);
        }
        // Zero-config debug tools: the clients/ kits read these (a user's own
        // adapter `env` wins).
        for (k, v) in [
            ("DUMPS_HOST", "127.0.0.1".to_string()),
            ("DUMPS_PORT", crate::dumps::port().to_string()),
            ("PADDOCK_TRACES_PORT", crate::traces::port().to_string()),
            ("PADDOCK_SITE", site.name.clone()),
        ] {
            env.entry(k.into()).or_insert(v);
        }
        let spec = crate::devserver::CommandSpec {
            label: if a.label.is_empty() {
                name.to_string()
            } else {
                a.label.clone()
            },
            command: a.render_command(&site.name, &site.path, port),
            env,
            port,
            ready: a.readiness(),
            progress: a.progress_kind(),
            idle: a.idle(),
            lazy: true,
        };
        Some(self.devservers.ensure_command(&site.name, spec, &site.path))
    }

    /// Register the `--command` of every proxy. Returns their names, so the
    /// caller keeps them out of the stale-server sweep.
    fn ensure_proxy_commands(&mut self) -> Vec<String> {
        let mut names = Vec::new();
        let proxies: Vec<(String, String, paddock_core::config::ProxyOpts)> = self
            .config
            .proxy_opts
            .iter()
            .filter(|(_, o)| o.command.is_some())
            .filter_map(|(n, o)| {
                self.config
                    .proxies
                    .get(n)
                    .map(|t| (n.clone(), t.clone(), o.clone()))
            })
            .collect();
        for (name, target, opts) in proxies {
            let (Some(port), Some(command)) = (
                paddock_core::adapter::port_of(&target),
                opts.command.as_deref(),
            ) else {
                continue;
            };
            let project = opts
                .cwd
                .clone()
                .filter(|p| p.is_dir())
                .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("/"));
            let idle = opts
                .idle_timeout
                .unwrap_or(paddock_core::adapter::DEFAULT_IDLE_SECS);
            let mut env = BTreeMap::new();
            env.insert("PORT".to_string(), port.to_string());
            let spec = crate::devserver::CommandSpec {
                label: name.clone(),
                command: command.replace("{port}", &port.to_string()),
                env,
                port,
                ready: paddock_core::adapter::Ready::Tcp,
                progress: paddock_core::adapter::Progress::None,
                idle: (idle > 0).then(|| std::time::Duration::from_secs(idle)),
                lazy: true,
            };
            self.devservers.ensure_command(&name, spec, &project);
            names.push(name);
        }
        names
    }

    /// Whether a proxy asks for HTTPS.
    pub fn proxy_secure(&self, site_name: &str) -> bool {
        self.config
            .proxy_opts
            .get(site_name)
            .map(|o| o.secure)
            .unwrap_or(false)
    }

    /// Called per request for a site that has a process of its own. Records the
    /// visit (starting the process on the first one) and returns the interim
    /// page to show while it isn't taking traffic yet — `None` means forward.
    pub fn gate(&mut self, site_name: &str) -> Option<crate::interim::Interim> {
        if !self.devservers.is_command(site_name) {
            return None;
        }
        self.devservers.touch(site_name);
        let phase = self.devservers.phase(site_name)?;
        if matches!(phase, crate::devserver::Phase::Ready) {
            return None;
        }
        let (label, progress) = self.devservers.display(site_name)?;
        let hint = self
            .config
            .links
            .get(site_name)
            .and_then(|l| l.runtime.as_deref())
            .and_then(|rt| {
                let all = paddock_core::adapter::all(&self.config.adapters);
                paddock_core::adapter::from_runtime(rt, &all).and_then(|(_, a)| a.install.clone())
            });
        Some(crate::interim::Interim {
            site: site_name.to_string(),
            label,
            progress,
            phase,
            hint,
        })
    }

    pub fn proxy_remove(&mut self, name: &str) -> Result<String> {
        let name = name.to_lowercase();
        let name = name
            .strip_suffix(&format!(".{}", self.config.primary_tld()))
            .unwrap_or(&name)
            .to_string();
        if self.config.proxies.remove(&name).is_none() {
            return Ok(format!("No proxy named {name}."));
        }
        self.config.proxy_opts.remove(&name);
        self.save()?;
        // Stops its on-demand process, if it had one.
        self.reconcile_site(&name);
        Ok(format!("Removed proxy {name}."))
    }

    pub fn use_php(&mut self, version: &str, site: Option<&str>) -> Result<String> {
        if paddock_core::php::resolve(version).is_none() {
            let have: Vec<String> = paddock_core::php::detect()
                .into_iter()
                .map(|p| p.version)
                .collect();
            anyhow::bail!(
                "PHP {version} not found. Installed: {}",
                if have.is_empty() {
                    "none".into()
                } else {
                    have.join(", ")
                }
            );
        }
        match site {
            Some(name) => {
                let name = name.to_lowercase();
                let link = self.config.links.get_mut(&name).with_context(|| {
                    format!("{name} is not linked (php pinning applies to linked sites)")
                })?;
                link.php = Some(version.to_string());
                self.save()?;
                self.reconcile_site(&name);
                Ok(format!("{name}.test now uses PHP {version}."))
            }
            None => {
                self.config.default_php = Some(version.to_string());
                self.save()?;
                self.reconcile();
                Ok(format!("Default PHP set to {version}."))
            }
        }
    }

    /// Start/stop the mock servers to match `<config dir>/mocks`.
    fn sync_mocks(&mut self) {
        let dir = self.config_path.parent().map(|d| d.join("mocks"));
        self.mocks = dir.map(|d| crate::mocks::sync(&d)).unwrap_or_default();
    }

    /// `paddock mock` changed files on disk: pick them up (no php-fpm restart).
    pub fn reload_mocks(&mut self) -> Result<String> {
        self.reconcile();
        let tld = self.config.primary_tld();
        let hosts: Vec<String> = self.mocks.keys().map(|n| format!("{n}.{tld}")).collect();
        Ok(format!(
            "Serving {} mock(s){}{}",
            hosts.len(),
            if hosts.is_empty() { "." } else { ": " },
            hosts.join(", ")
        ))
    }

    pub fn reload(&mut self) -> Result<String> {
        self.config = LocalConfig::load(&self.config_path)?;
        // Force the php-fpm pools to restart so php.ini / extension changes
        // take effect (stop all, then reconcile respawns what's needed).
        self.fpm.retain(&BTreeSet::new());
        let n = self.reconcile();
        Ok(format!("Reloaded. Serving {n} site(s)."))
    }

    /// Hard-reset every backend: stop all php-fpm masters + Octane servers,
    /// reap orphaned masters left by crashed daemons, then rebuild from scratch.
    /// The escape hatch when the machine gets into a churned/wedged state.
    pub fn repair_backends(&mut self) -> Result<String> {
        self.config = LocalConfig::load(&self.config_path)?;
        self.fpm.retain(&BTreeSet::new());
        self.appservers.retain(&BTreeSet::new());
        self.devservers.retain(&BTreeSet::new());
        // Kill stray php-fpm masters from previously-crashed daemons.
        crate::fpm::FpmManager::kill_orphans();
        let n = self.reconcile();
        Ok(format!(
            "Repaired backends — restarted php-fpm{}. Serving {n} site(s).",
            if self.appservers_active() {
                " + Octane servers"
            } else {
                ""
            }
        ))
    }

    /// Turn a site's supervised dev server on (with a package.json script) or
    /// off. The script is checked against the project so a typo fails here,
    /// loudly, instead of becoming a background process that dies five times and
    /// gives up quietly.
    pub fn set_dev(&mut self, site: &str, script: Option<&str>) -> Result<String> {
        let site = site.to_lowercase();
        let link = self.config.links.get_mut(&site).with_context(|| {
            format!("no linked site named `{site}` (dev servers apply to linked sites)")
        })?;
        let project = link.path.clone();

        match script {
            Some(script) => {
                if !project.join("package.json").is_file() {
                    anyhow::bail!(
                        "`{site}` has no package.json — nothing to run a dev server from."
                    );
                }
                let available = paddock_core::node::read_scripts(&project);
                if !available.iter().any(|s| s == script) {
                    anyhow::bail!(
                        "`{site}` has no `{script}` script. It defines: {}.",
                        if available.is_empty() {
                            "(none)".to_string()
                        } else {
                            available.join(", ")
                        }
                    );
                }
                link.dev = Some(script.to_string());
                self.save()?;
                self.reconcile_site(&site);
                let agent = paddock_core::node::detect_agent(&project)
                    .agent
                    .as_str()
                    .to_string();
                Ok(format!(
                    "`{site}` dev server on — `{agent} run {script}`, supervised. \
                     It restarts if it dies; `paddock dev` shows where it's listening."
                ))
            }
            None => {
                link.dev = None;
                self.save()?;
                self.reconcile_site(&site);
                Ok(format!("`{site}` dev server off."))
            }
        }
    }

    /// `paddock domains` listing: one `site<TAB>hosts` line per site with extras.
    pub fn domains_list(&self, site: Option<&str>) -> Vec<String> {
        let site = site.map(str::to_lowercase);
        let mut names: std::collections::BTreeSet<&String> = self.config.aliases.keys().collect();
        names.extend(self.config.wildcards.iter());
        names
            .into_iter()
            .filter(|n| site.as_ref().is_none_or(|s| s == *n))
            .map(|n| {
                let mut hosts: Vec<String> = self
                    .config
                    .aliases
                    .get(n)
                    .into_iter()
                    .flatten()
                    .flat_map(|a| paddock_core::domains::alias_hosts(a, &self.tlds))
                    .collect();
                if self.config.wildcards.contains(n) {
                    hosts.extend(self.tlds.iter().map(|t| format!("*.{n}.{t}")));
                }
                format!("{n}\t{}", hosts.join(" "))
            })
            .collect()
    }

    /// `paddock domains add|remove|wildcard`.
    pub fn domains_edit(
        &mut self,
        action: &str,
        site: Option<&str>,
        name: Option<&str>,
    ) -> Result<String> {
        let (Some(site), Some(name)) = (site, name) else {
            anyhow::bail!("usage: paddock domains {action} <site> <name>");
        };
        let site = site.to_lowercase();
        let names: std::collections::BTreeSet<String> = sites::resolve(&self.config)
            .into_iter()
            .map(|s| s.name)
            .chain(self.config.proxies.keys().cloned())
            .collect();
        if !names.contains(&site) {
            anyhow::bail!("no local site named `{site}`. See `paddock sites`.");
        }
        let msg = match action {
            "add" => {
                let a = paddock_core::domains::vet_alias(
                    &site,
                    name,
                    &self.config.aliases,
                    &names,
                    &self.tlds,
                )
                .map_err(anyhow::Error::msg)?;
                let list = self.config.aliases.entry(site.clone()).or_default();
                if list.contains(&a) {
                    anyhow::bail!("`{site}` already answers on {a}.");
                }
                list.push(a.clone());
                list.sort();
                format!("`{site}` now also answers on {a}.")
            }
            "remove" => {
                let a = paddock_core::domains::normalize_alias(name).map_err(anyhow::Error::msg)?;
                let list = self.config.aliases.entry(site.clone()).or_default();
                let before = list.len();
                list.retain(|x| *x != a);
                if list.len() == before {
                    self.config.aliases.retain(|_, l| !l.is_empty());
                    anyhow::bail!("`{site}` has no extra domain `{a}`.");
                }
                self.config.aliases.retain(|_, l| !l.is_empty());
                format!("Removed {a} from `{site}`.")
            }
            "wildcard" => match name {
                "on" => {
                    self.config.wildcards.insert(site.clone());
                    format!("`{site}` now answers on every subdomain.")
                }
                "off" => {
                    self.config.wildcards.remove(&site);
                    format!("`{site}` no longer answers on subdomains.")
                }
                _ => anyhow::bail!("usage: paddock domains wildcard <site> on|off"),
            },
            other => anyhow::bail!("unknown domains action: {other}"),
        };
        self.save()?;
        // Reconcile: hosts mode needs /etc/hosts rewritten for the new names.
        self.reconcile();
        Ok(msg)
    }

    /// Replace a linked site's tags. Tags are normalised here, at the one place
    /// they enter the config, so every reader downstream can assume they're
    /// already lowercase, deduped and sorted.
    pub fn set_tags(&mut self, site: &str, tags: &[String]) -> Result<String> {
        let site = site.to_lowercase();
        let tags = paddock_core::config::normalize_tags(tags);
        // Any served site can be tagged, parked ones included — tags describe
        // the site, not how it came to exist.
        if !sites::resolve(&self.config).iter().any(|s| s.name == site) {
            anyhow::bail!("no local site named `{site}`. See `paddock sites`.");
        }
        if tags.is_empty() {
            // Don't leave empty vectors behind: `paddock tags` and the config file
            // should show only sites that actually carry tags.
            self.config.tags.remove(&site);
        } else {
            self.config.tags.insert(site.clone(), tags.clone());
        }
        self.save()?;
        // No reconcile: `site_infos` resolves tags from the config on every
        // call, and tags change nothing the routing table or the backends care
        // about. Reconciling here would spawn work for a label change.
        Ok(if tags.is_empty() {
            format!("`{site}` has no tags now.")
        } else {
            format!("`{site}` tagged: {}.", tags.join(", "))
        })
    }

    // ---- projects, groups, links (see paddock_core::organize) ----

    fn site_names(&self) -> BTreeSet<String> {
        sites::resolve(&self.config)
            .into_iter()
            .map(|s| s.name)
            .collect()
    }

    /// Drop project/group/links/tags for sites that stopped resolving since
    /// `before` was taken, so removing a site leaves nothing dangling. Diffing
    /// (rather than "everything unresolvable") keeps the metadata of a parked
    /// folder on an unmounted drive.
    fn forget_vanished(&mut self, before: &BTreeSet<String>) {
        let now = self.site_names();
        for gone in before.difference(&now) {
            self.config.projects.remove(gone);
            self.config.groups.remove(gone);
            self.config.site_links.remove(gone);
            self.config.tags.remove(gone);
        }
    }

    fn org_map(&mut self, kind: &str) -> Result<&mut BTreeMap<String, String>> {
        match kind {
            "project" => Ok(&mut self.config.projects),
            "group" => Ok(&mut self.config.groups),
            _ => anyhow::bail!("unknown kind `{kind}` (project | group)"),
        }
    }

    fn one_name(kind: &str, raw: &str) -> Result<String> {
        paddock_core::organize::normalize_name(raw).with_context(|| {
            format!(
                "`{raw}` isn't a usable {kind} name (1-{} characters)",
                paddock_core::organize::MAX_NAME
            )
        })
    }

    /// Put a site in a project/group, or (name `None`) take it out.
    pub fn set_org(&mut self, kind: &str, site: &str, name: Option<&str>) -> Result<String> {
        let site = site.to_lowercase();
        let name = name.map(|n| Self::one_name(kind, n)).transpose()?;
        if !sites::resolve(&self.config).iter().any(|s| s.name == site) {
            anyhow::bail!("no local site named `{site}`. See `paddock sites`.");
        }
        let map = self.org_map(kind)?;
        let msg = match &name {
            Some(n) => {
                map.insert(site.clone(), n.clone());
                format!("`{site}` is in {kind} `{n}`.")
            }
            None => {
                map.remove(&site);
                format!("`{site}` is in no {kind} now.")
            }
        };
        self.save()?;
        Ok(msg)
    }

    pub fn rename_org(&mut self, kind: &str, from: &str, to: &str) -> Result<String> {
        let (from, to) = (Self::one_name(kind, from)?, Self::one_name(kind, to)?);
        if from == to {
            anyhow::bail!("`{from}` and `{to}` are the same name after normalising.");
        }
        let mut n = 0;
        for v in self.org_map(kind)?.values_mut().filter(|v| **v == from) {
            *v = to.clone();
            n += 1;
        }
        if n == 0 {
            anyhow::bail!("no site is in {kind} `{from}`. See `paddock {kind} list`.");
        }
        self.save()?;
        Ok(format!(
            "Renamed {kind} `{from}` → `{to}` ({n} site{}).",
            if n == 1 { "" } else { "s" }
        ))
    }

    pub fn delete_org(&mut self, kind: &str, name: &str) -> Result<String> {
        let name = Self::one_name(kind, name)?;
        let map = self.org_map(kind)?;
        let before = map.len();
        map.retain(|_, v| *v != name);
        let n = before - map.len();
        if n == 0 {
            anyhow::bail!("no site is in {kind} `{name}`. See `paddock {kind} list`.");
        }
        self.save()?;
        Ok(format!(
            "Deleted {kind} `{name}`; {n} site{} unassigned.",
            if n == 1 { "" } else { "s" }
        ))
    }

    /// Replace a site's links. Validated here, the one place they enter the config.
    pub fn set_links(
        &mut self,
        site: &str,
        links: &paddock_core::organize::SiteLinks,
    ) -> Result<String> {
        let site = site.to_lowercase();
        let links = links.validated().map_err(anyhow::Error::msg)?;
        if !sites::resolve(&self.config).iter().any(|s| s.name == site) {
            anyhow::bail!("no local site named `{site}`. See `paddock sites`.");
        }
        let empty = links.is_empty();
        if empty {
            self.config.site_links.remove(&site);
        } else {
            self.config.site_links.insert(site.clone(), links);
        }
        self.save()?;
        Ok(if empty {
            format!("`{site}` has no links now.")
        } else {
            format!("Saved links for `{site}`.")
        })
    }

    /// Rename a tag everywhere it appears.
    ///
    /// Normalisation makes one idea one tag; this makes *changing* that idea a
    /// single operation. Without it a mistyped tag on twenty sites is twenty
    /// edits, and the tag people actually use ends up being whichever spelling
    /// was least effort to leave alone.
    pub fn rename_tag(&mut self, from: &str, to: &str) -> Result<String> {
        let from = one_tag(from)?;
        let to = one_tag(to)?;
        if from == to {
            anyhow::bail!("`{from}` and `{to}` are the same tag after normalising.");
        }

        let mut changed = 0usize;
        let mut merged = 0usize;
        for tags in self.config.tags.values_mut() {
            if !tags.iter().any(|t| t == &from) {
                continue;
            }
            // A site already carrying the target ends up with it once, not twice.
            if tags.iter().any(|t| t == &to) {
                merged += 1;
            }
            tags.retain(|t| t != &from);
            tags.push(to.clone());
            tags.sort();
            tags.dedup();
            changed += 1;
        }
        if changed == 0 {
            anyhow::bail!("no site carries the tag `{from}`. See `paddock tags`.");
        }
        self.save()?;
        Ok(format!(
            "Renamed `{from}` → `{to}` on {changed} site{}{}.",
            if changed == 1 { "" } else { "s" },
            if merged > 0 {
                format!(" ({merged} already had `{to}`)")
            } else {
                String::new()
            }
        ))
    }

    /// Remove a tag from every site that carries it.
    pub fn delete_tag(&mut self, tag: &str) -> Result<String> {
        let tag = one_tag(tag)?;
        let mut changed = 0usize;
        for tags in self.config.tags.values_mut() {
            let before = tags.len();
            tags.retain(|t| t != &tag);
            if tags.len() != before {
                changed += 1;
            }
        }
        if changed == 0 {
            anyhow::bail!("no site carries the tag `{tag}`. See `paddock tags`.");
        }
        // Sites left with nothing shouldn't linger as empty entries in the file.
        self.config.tags.retain(|_, tags| !tags.is_empty());
        self.save()?;
        Ok(format!(
            "Removed `{tag}` from {changed} site{}.",
            if changed == 1 { "" } else { "s" }
        ))
    }

    /// Restart one site's dev server, clearing any give-up state.
    pub fn restart_dev(&mut self, site: &str) -> Result<String> {
        let site = site.to_lowercase();
        if !self.devservers.restart(&site) {
            anyhow::bail!("`{site}` has no dev server. Turn one on with `paddock dev on {site}`.");
        }
        Ok(format!("`{site}` dev server restarted."))
    }

    /// Every supervised dev server's current state.
    pub fn dev_statuses(&self) -> Vec<crate::devserver::DevInfo> {
        self.devservers.statuses()
    }

    /// One supervision pass — reap, restart, and pick up announced ports. Driven
    /// by the daemon's watch loop, because a dev server dying is not a mutation
    /// and would otherwise go unnoticed until something else reconciled.
    pub fn supervise_dev(&mut self) {
        self.devservers.supervise();
        self.reverb.supervise();
    }

    // ---- Laravel Reverb ----

    /// Register (lazily) or drop a site's Reverb server to match the config.
    fn ensure_reverb(&mut self, site: &ResolvedSite, bin: &Path) {
        if !self.config.reverb.contains(&site.name) {
            self.reverb.remove(&site.name);
            return;
        }
        let all = paddock_core::adapter::all(&self.config.adapters);
        let adapter = site
            .runtime
            .as_deref()
            .filter(|r| is_adapter(r))
            .and_then(|r| paddock_core::adapter::from_runtime(r, &all))
            .map(|(n, _)| n.to_string());
        let Ok(kind) = paddock_core::reverb::detect(&site.path, adapter.as_deref()) else {
            self.reverb.remove(&site.name);
            return;
        };
        let Some(port) = self
            .reverb
            .command_port(&site.name)
            .or_else(crate::appserver::free_port)
        else {
            return;
        };
        let args = paddock_core::reverb::start_args(port);
        let command = match kind {
            paddock_core::reverb::Kind::Php => {
                format!(
                    "exec {} artisan {}",
                    sh_quote(&bin.to_string_lossy()),
                    args.join(" ")
                )
            }
            paddock_core::reverb::Kind::Laravel => {
                let cli = std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join(".laravel/bin/laravel"))
                    .filter(|p| p.is_file());
                match adapter
                    .as_deref()
                    .and_then(|a| paddock_core::adapter::console_step(a, cli.as_deref(), &args))
                {
                    Some(step) => {
                        format!("exec {} {}", sh_quote(&step.program), step.args.join(" "))
                    }
                    None => return,
                }
            }
        };
        let mut env = BTreeMap::new();
        env.insert("REVERB_SERVER_HOST".to_string(), "127.0.0.1".to_string());
        env.insert("REVERB_SERVER_PORT".to_string(), port.to_string());
        let spec = crate::devserver::CommandSpec {
            label: "Laravel Reverb".into(),
            command,
            env,
            port,
            ready: paddock_core::adapter::Ready::Tcp,
            progress: paddock_core::adapter::Progress::None,
            // Open sockets are the activity; a quiet Reverb is not an unused one.
            idle: None,
            lazy: true,
        };
        self.reverb.ensure_command(&site.name, spec, &site.path);
    }

    /// For a request to `site` at `path`: the loopback port of its Reverb server
    /// when this is a Reverb route. Starts the server if it isn't up.
    pub fn reverb_route(&mut self, site: &str, path: &str, upgrade: bool) -> Option<u16> {
        if !self.config.reverb.contains(site) || !paddock_core::reverb::owns_path(path, upgrade) {
            return None;
        }
        let port = self.reverb.command_port(site)?;
        self.reverb.touch(site);
        Some(port)
    }

    pub fn reverb_state(&self, site: &str) -> paddock_core::ipc::ReverbState {
        let enabled = self.config.reverb.contains(site);
        paddock_core::ipc::ReverbState {
            enabled,
            running: enabled && self.reverb.is_running(site),
            port: if enabled {
                self.reverb.command_port(site)
            } else {
                None
            },
        }
    }

    /// `paddock reverb on` / `off`.
    pub fn set_reverb(&mut self, site: &str, on: bool) -> Result<String> {
        let site = site.to_lowercase();
        let link = self.config.links.get(&site).with_context(|| {
            format!("no linked site named `{site}` (Reverb applies to linked sites)")
        })?;
        let project = link.path.clone();
        let secure = link.secure;
        let adapter = self.adapter_name(link.runtime.as_deref());
        if !on {
            let was = self.config.reverb.remove(&site);
            self.save()?;
            self.reconcile_site(&site);
            return Ok(if was {
                format!("`{site}` Reverb off. Its `.env` settings are left in place.")
            } else {
                format!("`{site}` didn't have Reverb on.")
            });
        }
        paddock_core::reverb::detect(&project, adapter.as_deref())
            .map_err(|e| anyhow::anyhow!("`{site}`: {e}"))?;
        let host = format!("{site}.{}", self.config.primary_tld());
        let port = self.reverb_public_port(secure);
        let change = paddock_core::reverb::merge_env(&project, &host, secure, port)
            .with_context(|| format!("could not update {}/.env", project.display()))?;
        self.config.reverb.insert(site.clone());
        self.save()?;
        self.reconcile_site(&site);
        self.reverb.touch(&site);
        let scheme = if secure { "wss" } else { "ws" };
        let mut msg = format!(
            "`{site}` Reverb on — {scheme}://{host}/app is routed to a supervised \
             `reverb:start`."
        );
        if !change.generated.is_empty() {
            msg.push_str(&format!(
                " Generated {} in .env.",
                change.generated.join(", ")
            ));
        }
        if !secure {
            msg.push_str(" The site isn't secure, so it uses ws://; `paddock secure` then `paddock reverb on` again switches to wss.");
        }
        Ok(msg)
    }

    /// The port browsers use to reach this daemon's listener for `secure`.
    fn reverb_public_port(&self, secure: bool) -> u16 {
        match (secure, self.http_port) {
            (true, 80) => 443,
            (true, _) => 8443,
            (false, p) => p,
        }
    }

    fn adapter_name(&self, runtime: Option<&str>) -> Option<String> {
        let all = paddock_core::adapter::all(&self.config.adapters);
        runtime
            .filter(|r| is_adapter(r))
            .and_then(|r| paddock_core::adapter::from_runtime(r, &all))
            .map(|(n, _)| n.to_string())
    }

    /// `paddock reverb restart`.
    pub fn restart_reverb(&mut self, site: &str) -> Result<String> {
        let site = site.to_lowercase();
        if !self.config.reverb.contains(&site) {
            anyhow::bail!("`{site}` doesn't have Reverb on. Run `paddock reverb on {site}`.");
        }
        if !self.reverb.restart(&site) {
            self.reconcile_site(&site);
            if !self.reverb.restart(&site) {
                anyhow::bail!("`{site}`'s Reverb can't be started — see `paddock reverb status`.");
            }
        }
        Ok(format!("`{site}` Reverb restarted."))
    }

    /// Reverb state for every linked site that has it on or has the package.
    pub fn reverb_infos(&self) -> Vec<paddock_core::ipc::ReverbInfo> {
        let tld = self.config.primary_tld();
        let mut out = Vec::new();
        for (name, link) in &self.config.links {
            let enabled = self.config.reverb.contains(name);
            let adapter = self.adapter_name(link.runtime.as_deref());
            let detected = paddock_core::reverb::detect(&link.path, adapter.as_deref());
            if !enabled && detected.is_err() {
                continue;
            }
            let state = self.reverb_state(name);
            let st = self.reverb.statuses().into_iter().find(|d| &d.site == name);
            let detail = match (&detected, &st) {
                (Err(e), _) => Some(e.clone()),
                (_, Some(d)) if !d.running => d.detail.clone(),
                _ => None,
            };
            out.push(paddock_core::ipc::ReverbInfo {
                site: name.clone(),
                enabled,
                running: state.running,
                port: state.port,
                supported: detected.is_ok(),
                detail,
                config_published: paddock_core::reverb::has_config(&link.path),
                credentials: paddock_core::reverb::has_credentials(&link.path),
                url: format!(
                    "{}://{name}.{tld}/app",
                    if link.secure { "wss" } else { "ws" }
                ),
                log: crate::devserver::log_path_for(name, "reverb")
                    .to_string_lossy()
                    .into_owned(),
            });
        }
        out
    }

    /// Every PHP site's project root, cached PHP binary and runtime, for the
    /// queue and scheduler supervisors. Reads only the reconcile-time cache.
    pub fn worker_targets(&self) -> Vec<(String, PathBuf, PathBuf, Option<String>)> {
        self.routes
            .iter()
            .map(|(n, r)| {
                (
                    n.clone(),
                    r.path.clone(),
                    r.php_bin.clone(),
                    r.runtime.clone(),
                )
            })
            .collect()
    }

    /// The URL a local process uses to reach a site.
    pub fn local_url(&self, name: &str) -> String {
        let host = format!("{name}.{}", self.primary_tld());
        let secure = sites::resolve_one(&self.config, name).is_some_and(|s| s.secure);
        match (secure, self.http_port) {
            (true, _) => format!("https://{host}"),
            (false, 80) => format!("http://{host}"),
            (false, p) => format!("http://{host}:{p}"),
        }
    }

    /// Every supervised Octane server's current state.
    pub fn octane_statuses(&self) -> Vec<crate::appserver::AppServerInfo> {
        self.appservers.statuses()
    }

    /// Every php-fpm pool, with how many sites route to each.
    ///
    /// The site count is computed here rather than in the pool manager because
    /// only the registry knows the mapping: a pool is keyed by PHP version and
    /// Xdebug mode, and which sites land on it falls out of per-site config.
    pub fn fpm_pools(&self) -> Vec<paddock_core::ipc::FpmPoolInfo> {
        let mut counts: BTreeMap<crate::fpm::MasterKey, u32> = BTreeMap::new();
        // Reuse the versions cached by the last reconcile rather than calling
        // `php::detect()`, which spawns a process per installed version — this
        // runs with the registry lock held, on every `paddock fpm status`.
        for site in sites::resolve(&self.config) {
            // Octane and proxied sites are served by their own server, not a pool.
            if site.runtime.as_deref().is_some_and(|r| r != "fpm") {
                continue;
            }
            let bin = match &site.php {
                Some(v) => self
                    .php_versions
                    .iter()
                    .find(|p| &p.version == v)
                    .map(|p| p.binary.clone())
                    .unwrap_or_else(|| self.default_php_bin.clone()),
                None => self.default_php_bin.clone(),
            };
            let key = (
                bin.clone(),
                site.xdebug.clone(),
                site.profile,
                site.preload.clone(),
                site_exts(&self.config, &bin, &site),
            );
            *counts.entry(key).or_insert(0) += 1;
        }
        self.fpm.pools(&counts)
    }

    /// Ports of every live pool, for the supervision tick to scrape.
    pub fn fpm_live_ports(&self) -> Vec<u16> {
        self.fpm.live_ports()
    }

    /// Fold scraped pool status back into the manager.
    pub fn fpm_apply_stats(&mut self, scraped: &[(u16, Option<paddock_core::ipc::FpmPoolStats>)]) {
        self.fpm.apply_stats(scraped);
    }

    /// Notice pools whose master has exited. True when something died.
    pub fn fpm_supervise(&mut self) -> bool {
        self.fpm.supervise()
    }

    /// Restart pools that died, respecting their backoff.
    pub fn fpm_respawn_failed(&mut self) -> usize {
        self.fpm.respawn_failed()
    }

    /// Gracefully reload every pool's workers.
    pub fn reload_fpm(&mut self) -> Result<String> {
        let n = self.fpm.reload_all();
        Ok(match n {
            0 => "No php-fpm pools are running.".to_string(),
            1 => "Reloaded 1 php-fpm pool.".to_string(),
            n => format!("Reloaded {n} php-fpm pools."),
        })
    }

    /// Stop every pool and rebuild from config.
    pub fn restart_fpm(&mut self) -> Result<String> {
        let n = self.fpm.restart_all();
        let serving = self.reconcile();
        Ok(format!(
            "Restarted {n} php-fpm pool(s); serving {serving} site(s)."
        ))
    }

    /// The Octane sites to fingerprint this tick, with the project root to scan.
    /// Handed out so the caller can walk the tree without holding this registry.
    pub fn appserver_watch_targets(&self) -> Vec<(String, std::path::PathBuf)> {
        self.appservers.watch_targets()
    }

    /// One Octane supervision pass, given this tick's source fingerprints.
    /// Driven by the daemon's watch loop: neither a worker dying nor a file
    /// being saved is a mutation, so nothing else would notice either.
    pub fn supervise_appservers(&mut self, scans: &[(String, u64)]) {
        self.appservers.supervise(scans);
    }

    /// Gracefully reload one site's Octane workers — `paddock octane reload`.
    pub fn reload_octane(&mut self, site: &str) -> Result<String> {
        let site = site.to_lowercase();
        if !self.appservers.reload(&site) {
            anyhow::bail!(
                "`{site}` isn't running on Octane. Switch it with `paddock runtime {site} octane-frankenphp`."
            );
        }
        Ok(format!(
            "`{site}` Octane workers reloading — new code, same listener."
        ))
    }

    /// Bounce one site's Octane server outright — `paddock octane restart`.
    pub fn restart_octane(&mut self, site: &str) -> Result<String> {
        let site = site.to_lowercase();
        if !self.appservers.restart(&site) {
            anyhow::bail!(
                "`{site}` isn't running on Octane. Switch it with `paddock runtime {site} octane-frankenphp`."
            );
        }
        Ok(format!(
            "`{site}` Octane server stopping — it comes back in a second or two."
        ))
    }

    /// Turn source watching on or off for a site — `paddock octane watch`.
    pub fn set_octane_watch(&mut self, site: &str, on: bool) -> Result<String> {
        let site = site.to_lowercase();
        let link = self.config.links.get_mut(&site).with_context(|| {
            format!("no linked site named `{site}` (watching applies to linked sites)")
        })?;
        // `None` is the default (on), so only the off case needs storing.
        link.watch = if on { None } else { Some(false) };
        let runtime = link.runtime.clone();
        self.save()?;
        self.reconcile_site(&site);

        let note = match runtime.as_deref() {
            None | Some("fpm") | Some("") => {
                " (it takes effect when the site moves to an Octane runtime — php-fpm reads your code fresh on every request)"
            }
            _ => "",
        };
        Ok(if on {
            format!("`{site}` reloads its Octane workers when you save{note}.")
        } else {
            format!(
                "`{site}` no longer reloads on save — use `paddock octane reload {site}`{note}."
            )
        })
    }

    /// Whether any Octane server is currently supervised.
    fn appservers_active(&self) -> bool {
        self.routes.values().any(|r| r.upstream.is_some())
    }

    /// Current TLDs (primary first).
    pub fn tld_list(&self) -> Vec<String> {
        self.config.tlds()
    }

    /// Add a TLD. Reminds the caller it needs the resolver installed.
    pub fn tld_add(&mut self, tld: &str) -> Result<String> {
        let tld = normalize_tld(tld)?;
        let mut tlds = self.config.tlds();
        if tlds.iter().any(|t| t == &tld) {
            return Ok(format!(".{tld} is already configured."));
        }
        tlds.push(tld.clone());
        self.config.tlds = tlds;
        self.save()?;
        self.reconcile();
        Ok(format!(
            "Added .{tld}. Run `paddock setup` (or `sudo paddock-helper install-resolver {tld} {}`) so it resolves.",
            paddock_core::platform::DNS_PORT
        ))
    }

    /// Make an already-configured TLD the primary (first) one — the canonical
    /// domain used to build each site's URL. Sites still answer on every TLD.
    pub fn tld_primary(&mut self, tld: &str) -> Result<String> {
        let tld = normalize_tld(tld)?;
        let mut tlds = self.config.tlds();
        if !tlds.iter().any(|t| t == &tld) {
            anyhow::bail!(".{tld} isn't configured — add it first with `paddock tld add {tld}`.");
        }
        tlds.retain(|t| t != &tld);
        tlds.insert(0, tld.clone());
        self.config.tlds = tlds;
        self.save()?;
        self.reconcile();
        Ok(format!(
            "Primary TLD is now .{tld} — sites are canonically <name>.{tld}."
        ))
    }

    /// Remove a TLD (can't remove the last one).
    pub fn tld_remove(&mut self, tld: &str) -> Result<String> {
        let tld = normalize_tld(tld)?;
        let mut tlds = self.config.tlds();
        if tlds.len() == 1 {
            anyhow::bail!("can't remove the only TLD (.{}).", tlds[0]);
        }
        let before = tlds.len();
        tlds.retain(|t| t != &tld);
        if tlds.len() == before {
            return Ok(format!(".{tld} was not configured."));
        }
        self.config.tlds = tlds;
        self.save()?;
        self.reconcile();
        Ok(format!("Removed .{tld}."))
    }

    /// Turn the SPX profiler on/off for a site. Only linked sites persist a
    /// profiler flag; a parked site would forget it on the next reconcile.
    pub fn set_profile(&mut self, name: &str, on: bool) -> Result<String> {
        let name = name.to_lowercase();
        match self.config.links.get_mut(&name) {
            Some(link) => {
                link.profile = on;
                self.save()?;
                self.reconcile_site(&name);
                if on {
                    Ok(format!(
                        "Profiler on for {name}.test — every request is now captured. \
                         Open the flame graphs at http://{name}.test/?SPX_UI_URI=/&SPX_KEY={key}",
                        key = paddock_core::spx::KEY
                    ))
                } else {
                    Ok(format!("Profiler off for {name}.test."))
                }
            }
            None => Ok(format!(
                "the profiler applies to linked sites only; {name} is not linked."
            )),
        }
    }

    /// Record (or clear) which environment profile a site last applied.
    pub fn set_env_profile(&mut self, name: &str, profile: Option<String>) -> Result<String> {
        let name = name.to_lowercase();
        match profile {
            Some(p) => {
                self.config
                    .site_env_profile
                    .insert(name.clone(), p.to_lowercase());
            }
            None => {
                self.config.site_env_profile.remove(&name);
            }
        }
        self.save()?;
        Ok(format!("Recorded the environment profile for {name}."))
    }

    /// Set or clear (`value` = `None`) a php.ini setting, globally or for `site`.
    pub fn set_php_ini(
        &mut self,
        site: Option<&str>,
        key: &str,
        value: Option<&str>,
    ) -> Result<String> {
        paddock_core::phpini::validate(key, value.unwrap_or_default())
            .map_err(anyhow::Error::msg)?;
        let site = site.map(str::to_lowercase);
        let values = match &site {
            Some(name) => {
                if sites::resolve_one(&self.config, name).is_none() {
                    anyhow::bail!("no site named {name}");
                }
                self.config.site_php_ini.entry(name.clone()).or_default()
            }
            None => &mut self.config.php_ini,
        };
        match value {
            Some(v) => values.insert(key.to_string(), v.to_string()),
            None => values.remove(key),
        };
        self.config.site_php_ini.retain(|_, v| !v.is_empty());
        self.save()?;
        match &site {
            Some(name) => self.reconcile_site(name),
            None => {
                self.reconcile();
            }
        }
        let on = site.map_or("every site".into(), |s| format!("{s}.test"));
        Ok(match value {
            Some(v) => format!("{key} = {v} for {on}."),
            None => format!("{key} cleared for {on}."),
        })
    }

    /// Set one site's override for a PHP extension: `on`, `off`, or `inherit`
    /// (clear). The site moves to (or off) its own php-fpm master; the pool the
    /// site leaves keeps serving until the new one answers.
    pub fn set_site_php_ext(&mut self, site: &str, name: &str, state: &str) -> Result<String> {
        let site = site.to_lowercase();
        let name = name.trim().to_ascii_lowercase();
        if !paddock_core::phpext::valid_name(&name) {
            anyhow::bail!("`{name}` is not a valid extension name");
        }
        if name == "xdebug" || name == "spx" {
            anyhow::bail!(
                "{name} has its own per-site switch: `paddock xdebug mode` / `paddock profile`."
            );
        }
        let Some(link) = self.config.links.get_mut(&site) else {
            anyhow::bail!("{site} is not linked; per-site extensions apply to linked sites.");
        };
        link.php_ext_on.retain(|n| n != &name);
        link.php_ext_off.retain(|n| n != &name);
        match state {
            "on" => link.php_ext_on.push(name.clone()),
            "off" => link.php_ext_off.push(name.clone()),
            "inherit" => {}
            other => anyhow::bail!("state must be on, off or inherit (got `{other}`)"),
        }
        link.php_ext_on.sort();
        link.php_ext_off.sort();
        self.save()?;
        self.reconcile_site(&site);
        Ok(format!("{name} is {state} for {site}.test."))
    }

    /// Set or clear a site's opcache preload script (relative to the project
    /// root). Only linked sites can opt in — a parked site would forget it on the
    /// next reconcile. Enabling verifies the script exists so a typo fails loudly
    /// here rather than making php-fpm refuse to serve.
    pub fn set_preload(&mut self, name: &str, script: Option<String>) -> Result<String> {
        let name = name.to_lowercase();
        let Some(link) = self.config.links.get_mut(&name) else {
            return Ok(format!(
                "preload applies to linked sites only; {name} is not linked."
            ));
        };
        match script {
            Some(rel) => {
                let abs = link.path.join(&rel);
                if !abs.is_file() {
                    anyhow::bail!(
                        "no preload script at {}. Scaffold one with `paddock preload generate {name}`.",
                        abs.display()
                    );
                }
                link.preload = Some(rel.clone().into());
                self.save()?;
                self.reconcile_site(&name);
                Ok(format!(
                    "Preload on for {name}.test using {rel} — its own php-fpm master will \
                     compile it into opcache at startup. Preloaded code is frozen until the \
                     master restarts, so keep the script to vendor/framework, not app code."
                ))
            }
            None => {
                link.preload = None;
                self.save()?;
                self.reconcile_site(&name);
                Ok(format!(
                    "Preload off for {name}.test — it folds back into the shared master."
                ))
            }
        }
    }

    /// Apply a project's `paddock.toml` spec declaratively: the link ends up
    /// matching the spec exactly (absent keys = defaults), in one save + one
    /// reconcile. Returns (site name, warnings) — a bad preload path or an
    /// unparsable Xdebug mode degrades that one setting with a warning rather
    /// than failing the whole `paddock up`.
    pub fn apply_spec(
        &mut self,
        path: &str,
        spec: &paddock_core::spec::SiteSpec,
    ) -> Result<(String, Vec<String>)> {
        let path = canonicalize(path)?;
        let name = match &spec.name {
            Some(n) => n.to_lowercase(),
            None => sites::name_for(&path).context("could not derive a site name from the path")?,
        };
        let mut warnings: Vec<String> = Vec::new();

        // Validate the degradable settings up front.
        let xdebug = match &spec.xdebug {
            Some(m) => match Mode::parse(m) {
                Ok(parsed) if !parsed.is_off() => Some(parsed.to_string()),
                Ok(_) => None,
                Err(e) => {
                    warnings.push(format!("ignoring xdebug: {e:#}"));
                    None
                }
            },
            None => None,
        };
        let runtime = match spec.runtime.as_deref() {
            None | Some("fpm") | Some("") => None,
            Some(r @ ("octane-swoole" | "octane-roadrunner" | "octane-frankenphp")) => {
                Some(r.to_string())
            }
            Some(other) => {
                warnings.push(format!("ignoring unknown runtime `{other}`"));
                None
            }
        };
        let preload = match &spec.preload {
            Some(rel) if path.join(rel).is_file() => Some(std::path::PathBuf::from(rel)),
            Some(rel) => {
                warnings.push(format!("ignoring preload: no script at {rel}"));
                None
            }
            None => None,
        };
        // A dev script that doesn't exist would become a supervised process that
        // dies five times and gives up quietly — degrade loudly instead, exactly
        // as `preload` does for a missing script.
        let dev = match &spec.dev {
            Some(script)
                if paddock_core::node::read_scripts(&path)
                    .iter()
                    .any(|s| s == script) =>
            {
                Some(script.clone())
            }
            Some(script) if !path.join("package.json").is_file() => {
                warnings.push(format!(
                    "ignoring dev: no package.json to run `{script}` from"
                ));
                None
            }
            Some(script) => {
                warnings.push(format!(
                    "ignoring dev: no `{script}` script in package.json"
                ));
                None
            }
            None => None,
        };
        if let Some(v) = &spec.php {
            if paddock_core::php::resolve(v).is_none() {
                warnings.push(format!("PHP {v} isn't installed — the site will run on the default until it is (`paddock php install {v}`)"));
            }
        }

        // Keep the live-branch marker when the same database stays attached;
        // a new attachment starts tracking the checked-out branch.
        let db_branch = match &spec.database {
            Some(db) => match self.config.links.get(&name) {
                Some(l) if l.database.as_deref() == Some(db.as_str()) && l.db_branch.is_some() => {
                    l.db_branch.clone()
                }
                _ => paddock_core::branchdb::git_branch(&path),
            },
            None => None,
        };

        self.config.links.insert(
            name.clone(),
            paddock_core::config::Link {
                dev,
                // Not carried in a spec: a tunnel label is a reservation held by
                // one team on Jetty's side, so importing a spec must never claim
                // one — it would either fail or, worse, collide with a name the
                // importer doesn't own. Turn sharing on explicitly per machine.
                share: None,
                share_opts: Default::default(),
                path,
                php: spec.php.clone(),
                secure: spec.secure,
                runtime,
                watch: spec.watch,
                xdebug,
                profile: spec.profile,
                preload,
                php_ext_on: self
                    .config
                    .links
                    .get(&name)
                    .map(|l| l.php_ext_on.clone())
                    .unwrap_or_default(),
                php_ext_off: self
                    .config
                    .links
                    .get(&name)
                    .map(|l| l.php_ext_off.clone())
                    .unwrap_or_default(),
                database: spec.database.clone(),
                db_branch,
                db_port: spec.db_port.filter(|p| *p != 5432),
            },
        );
        self.save()?;
        self.reconcile_site(&name);
        Ok((name, warnings))
    }

    /// Capture the site linked at `path` as a `SiteSpec` (for `paddock up --save`).
    /// `services` is left empty — which engines a project needs is knowledge
    /// the machine doesn't have; the user adds them to the file.
    pub fn export_spec(&self, path: &str) -> Result<paddock_core::spec::SiteSpec> {
        let path = canonicalize(path)?;
        let (name, link) = self
            .config
            .links
            .iter()
            .find(|(_, l)| l.path == path)
            .with_context(|| {
                format!(
                    "{} is not a linked site — `paddock link` it first",
                    path.display()
                )
            })?;
        // Runtime pins (`go`, `rust`, `ruby`, `node`) live only in the file, so a
        // re-capture keeps what is already there.
        let existing = paddock_core::spec::locate(&path)
            .and_then(|(f, _)| std::fs::read_to_string(f).ok())
            .and_then(|t| paddock_core::spec::SiteSpec::from_toml(&t).ok())
            .unwrap_or_default();
        Ok(paddock_core::spec::SiteSpec {
            go: existing.go,
            rust: existing.rust,
            ruby: existing.ruby,
            node: existing.node,
            // Only carry the name when it isn't just the folder name.
            name: (sites::name_for(&path).as_deref() != Some(name.as_str())).then(|| name.clone()),
            php: link.php.clone(),
            secure: link.secure,
            runtime: link.runtime.clone(),
            watch: link.watch,
            xdebug: link.xdebug.clone(),
            profile: link.profile,
            preload: link
                .preload
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            database: link.database.clone(),
            db_port: link.db_port,
            services: Vec::new(),
            dev: link.dev.clone(),
            ..Default::default()
        })
    }

    /// A linked site's branch-DB state. `database`/`db_branch` are None until
    /// `paddock db attach`.
    pub fn branch_db_state(&self, site: &str) -> Result<BranchDbState> {
        let site = site.to_lowercase();
        let link = self.config.links.get(&site).with_context(|| {
            format!("{site} is not linked (branch databases apply to linked sites)")
        })?;
        Ok(BranchDbState {
            path: link.path.clone(),
            database: link.database.clone(),
            db_branch: link.db_branch.clone(),
            port: link.db_port,
        })
    }

    /// Every attached site, for the auto-switch watcher: (site, state).
    pub fn attached_branch_dbs(&self) -> Vec<(String, BranchDbState)> {
        self.config
            .links
            .iter()
            .filter(|(_, l)| l.database.is_some())
            .map(|(name, l)| {
                (
                    name.clone(),
                    BranchDbState {
                        path: l.path.clone(),
                        database: l.database.clone(),
                        db_branch: l.db_branch.clone(),
                        port: l.db_port,
                    },
                )
            })
            .collect()
    }

    /// Persist a site's branch-DB config: base database, instance port, and the
    /// branch currently live. All-None detaches. No reconcile — the database
    /// mapping doesn't affect how the site is served.
    pub fn set_branch_db(
        &mut self,
        site: &str,
        database: Option<String>,
        port: Option<u16>,
        branch: Option<String>,
    ) -> Result<()> {
        let site = site.to_lowercase();
        let link = self
            .config
            .links
            .get_mut(&site)
            .with_context(|| format!("{site} is not linked"))?;
        link.database = database;
        link.db_branch = branch;
        link.db_port = port;
        self.save()
    }

    pub fn set_secure(&mut self, name: &str, secure: bool) -> Result<String> {
        let name = name.to_lowercase();
        match self.config.links.get_mut(&name) {
            Some(link) => {
                link.secure = secure;
                self.save()?;
                self.reconcile_site(&name);
                Ok(format!(
                    "{name}.test is now served over {}.",
                    if secure { "HTTPS" } else { "HTTP" }
                ))
            }
            None => Ok(format!(
                "secure currently applies to linked sites only; {name} is not linked."
            )),
        }
    }
}

/// Normalize a proxy target: add `http://` if no scheme; validate it parses.
fn normalize_target(target: &str) -> Result<String> {
    paddock_core::adapter::normalize_target(target).map_err(|e| anyhow::anyhow!(e))
}

/// Single-quote a word for `/bin/sh`.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn is_adapter(runtime: &str) -> bool {
    runtime.starts_with(paddock_core::adapter::RUNTIME_PREFIX)
}

/// Normalize a TLD: strip a leading dot, lowercase, validate it's a simple
/// label so it can't break `/etc/resolver/<tld>`.
fn normalize_tld(tld: &str) -> Result<String> {
    let t = tld.trim().trim_start_matches('.').to_lowercase();
    if !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        Ok(t)
    } else {
        anyhow::bail!("invalid TLD: {tld}")
    }
}

/// Which PHP binary a site should run under.
/// Locate the `paddock-helper` binary — next to the running daemon, else on PATH.
fn helper_path() -> Option<PathBuf> {
    // An isolated daemon never reaches for sudo or /etc/hosts.
    if crate::proc::isolated() {
        return None;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cand = dir.join("paddock-helper");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let out = std::process::Command::new("/usr/bin/env")
        .args(["which", "paddock-helper"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!p.is_empty()).then(|| PathBuf::from(p))
}

/// Resolve a user-supplied path to an absolute, canonical form.
fn canonicalize(path: &str) -> Result<PathBuf> {
    let expanded = if let Some(rest) = path.strip_prefix("~/") {
        paddock_core::paths::home(None)?.join(rest)
    } else {
        PathBuf::from(path)
    };
    std::fs::canonicalize(&expanded)
        .with_context(|| format!("no such directory: {}", expanded.display()))
}
/// A site's effective PHP extension overrides: Paddock's global intent for this
/// PHP binary layered with the site's own. Empty for the (usual) site with none,
/// which keeps it on the shared master. The user's php.ini settings ride along
/// as `=key=value` tokens (see `paddock_core::phpini`).
fn site_exts(
    config: &LocalConfig,
    bin: &Path,
    site: &paddock_core::sites::ResolvedSite,
) -> Vec<String> {
    let global = if bin.as_os_str().is_empty() {
        Default::default()
    } else {
        paddock_core::phpext::load_state(None, bin)
    };
    let mut tokens =
        paddock_core::phpext::effective_tokens(&global, &site.php_ext_on, &site.php_ext_off);
    tokens.extend(paddock_core::phpini::tokens(
        &config.php_ini,
        config.site_php_ini.get(&site.name),
    ));
    tokens
}
